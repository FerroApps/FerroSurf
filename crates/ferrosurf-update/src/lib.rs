//! FerroSurf's in-app updater: checks GitHub Releases for a newer version
//! and, when the install method allows it, installs the release itself
//! (the same files `install.sh` writes on Linux, the zip folder on
//! Windows). See README.md, "Actualizaciones".
//!
//! No engine or UI dependency: pure logic (version compare, asset
//! selection, install-method detection, schedule, banner state) plus
//! blocking network and disk functions that the app runs on worker
//! threads. Nothing here touches the network until the app calls
//! [`net::check`] or [`perform_install`].

use ferrosurf_core::i18n::tr;
pub mod extract;
pub mod install;
pub mod method;
pub mod net;
pub mod release;
pub mod schedule;
pub mod state;
pub mod version;

use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

pub use method::{InstallMethod, ManualReason, ScriptLayout};
pub use net::{CheckOutcome, Endpoint};
pub use release::{Asset, Platform, Release};
pub use state::{Banner, CheckStatus, InstallEvent, Persisted, Phase, UpdaterState};
pub use version::Version;

/// The GitHub repository releases come from.
pub const REPO: &str = "FerroApps/FerroSurf";
/// Crate / binary name (release asset prefix).
pub const CRATE: &str = "ferrosurf";
/// Desktop entry / icon id (`packaging/<APP_ID>.desktop`).
pub const APP_ID: &str = "dev.ferro.ferrosurf";
pub const APP_NAME: &str = "FerroSurf";
/// `releases/latest` of [`REPO`].
pub const API_URL: &str = "https://api.github.com/repos/FerroApps/FerroSurf/releases/latest";
/// Fallback release page.
pub const RELEASES_PAGE: &str = "https://github.com/FerroApps/FerroSurf/releases";
/// File name of the persisted state inside the app's data folder.
pub const STATE_FILE: &str = "updater.json";

/// Why an update step failed (user-facing, in Spanish, via `Display`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpdateError {
    Network(String),
    Http(u16),
    RateLimited,
    TooLarge,
    /// A URL or redirect outside the allowed GitHub hosts.
    Insecure(String),
    /// The release has no archive for this platform.
    NoAsset,
    /// Checksum missing, unreadable or not matching.
    Checksum,
    BadArchive(String),
    Io(String),
    Cancelled,
    /// This install method does not self-update.
    NotSupported,
}

impl UpdateError {
    pub fn io(e: std::io::Error) -> Self {
        Self::Io(e.to_string())
    }
}

impl std::error::Error for UpdateError {}

impl fmt::Display for UpdateError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Network(e) => write!(f, "error de red: {e}"),
            Self::Http(s) => write!(f, "GitHub respondió HTTP {s}"),
            Self::RateLimited => f.write_str(tr(
                "GitHub está limitando las comprobaciones; inténtalo más tarde",
            )),
            Self::TooLarge => write!(f, "la descarga es más grande de lo esperado"),
            Self::Insecure(h) => {
                write!(f, "se rechazó una descarga desde un sitio inesperado ({h})")
            }
            Self::NoAsset => write!(f, "esta versión no tiene compilación para este sistema"),
            Self::Checksum => write!(f, "la descarga no coincide con su suma SHA-256"),
            Self::BadArchive(e) => write!(f, "el archivo de la versión no es válido: {e}"),
            Self::Io(e) => write!(f, "no se pudieron escribir los archivos nuevos: {e}"),
            Self::Cancelled => write!(f, "cancelado"),
            Self::NotSupported => write!(f, "esta instalación no puede actualizarse sola"),
        }
    }
}

/// Detects how this copy was installed (blocking: canonicalizes paths
/// and probes files; run it off the UI thread). `exe` is a previously
/// captured executable path, if any.
pub fn detect(exe: Option<PathBuf>) -> (InstallMethod, Option<PathBuf>) {
    let exe = exe.or_else(method::current_exe);
    let m = match &exe {
        Some(e) => method::detect(&method::gather(e)),
        None => InstallMethod::Manual(ManualReason::SystemPath),
    };
    (m, exe)
}

/// The folder an install writes to (temp files go there too, so every
/// rename stays on one filesystem).
pub fn install_dir(method: &InstallMethod) -> Option<&Path> {
    match method {
        InstallMethod::Script(l) => Some(&l.bin_dir),
        InstallMethod::WindowsZip { dir } => Some(dir),
        _ => None,
    }
}

/// Start-up cleanup of a previous update's leftovers (blocking).
pub fn cleanup(method: &InstallMethod) -> usize {
    match install_dir(method) {
        Some(dir) => install::cleanup(dir, matches!(method, InstallMethod::WindowsZip { .. })),
        None => 0,
    }
}

/// Downloads, verifies and installs `release` (blocking). `on_event` gets
/// progress; setting `cancel` stops the download. Any failure leaves the
/// install untouched and removes the temporary folder.
pub fn perform_install(
    endpoint: &Endpoint,
    release: &Release,
    method: &InstallMethod,
    platform: Platform,
    cancel: &AtomicBool,
    mut on_event: impl FnMut(InstallEvent),
) -> Result<Version, UpdateError> {
    let dir = install_dir(method).ok_or(UpdateError::NotSupported)?;
    let (archive, sum) = release.assets_for(platform).ok_or(UpdateError::NoAsset)?;
    if archive.size > net::MAX_DOWNLOAD {
        return Err(UpdateError::TooLarge);
    }
    let tmp = install::TempDir::new_in(dir)?;
    let sum_text = net::fetch_text(endpoint, &sum.url)?;
    let expected = release::parse_sha256(&sum_text, &archive.name).ok_or(UpdateError::Checksum)?;
    let archive_path = tmp.path().join(&archive.name);
    let mut last_step = u64::MAX;
    let digest = net::download(
        endpoint,
        &archive.url,
        &archive_path,
        cancel,
        |got, total| {
            // About one event per percent (or per MiB without a length).
            let step = total.map_or(1 << 20, |t| (t / 100).max(64 * 1024));
            if got == 0 || got / step != last_step || Some(got) == total {
                last_step = got / step;
                on_event(InstallEvent::Progress(got, total));
            }
        },
    )?;
    on_event(InstallEvent::Verifying);
    if digest != expected {
        log::warn!("update: checksum mismatch for {}, aborting", archive.name);
        return Err(UpdateError::Checksum);
    }
    on_event(InstallEvent::Installing);
    let out = tmp.path().join("x");
    std::fs::create_dir(&out).map_err(UpdateError::io)?;
    if archive.name.ends_with(".zip") {
        extract::extract_zip(&archive_path, &out, extract::LIMITS)?;
    } else {
        extract::extract_tar_gz(&archive_path, &out, extract::LIMITS)?;
    }
    let pkg = extract::package_root(&out)?;
    match method {
        InstallMethod::Script(layout) => install::install_script(layout, &pkg, release.version)?,
        InstallMethod::WindowsZip { dir } => install::install_zip(dir, &pkg)?,
        _ => return Err(UpdateError::NotSupported),
    }
    drop(tmp);
    log::info!("update: installed {}", release.version);
    Ok(release.version)
}

/// The binary to start after an install: the path the install wrote (not
/// `current_exe()`, which reads "(deleted)" on Linux or `.old` on Windows
/// afterwards).
pub fn restart_target(method: Option<&InstallMethod>, exe: Option<&Path>) -> Option<PathBuf> {
    match method {
        Some(InstallMethod::Script(l)) => Some(l.bin_path(CRATE)),
        Some(InstallMethod::WindowsZip { dir }) => Some(dir.join(format!("{CRATE}.exe"))),
        _ => exe.map(Path::to_path_buf),
    }
}

/// Starts the new version, detached, with `args`. The caller has already
/// saved its session and given up its single-instance endpoint.
pub fn spawn_restart(target: &Path, args: &[String]) -> std::io::Result<()> {
    std::process::Command::new(target)
        .args(args)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn restart_targets_the_installed_binary() {
        let l = ScriptLayout {
            bin_dir: "/h/.local/bin".into(),
            data_dir: "/h/.local/share".into(),
        };
        assert_eq!(
            restart_target(
                Some(&InstallMethod::Script(l)),
                Some(Path::new("/x (deleted)"))
            ),
            Some(PathBuf::from("/h/.local/bin/ferrosurf"))
        );
        let w = InstallMethod::WindowsZip { dir: "/w".into() };
        assert_eq!(
            restart_target(Some(&w), None),
            Some(PathBuf::from("/w/ferrosurf.exe"))
        );
        assert_eq!(
            restart_target(None, Some(Path::new("/e"))),
            Some(PathBuf::from("/e"))
        );
    }

    #[test]
    fn errors_read_in_spanish() {
        assert_eq!(
            UpdateError::Checksum.to_string(),
            "la descarga no coincide con su suma SHA-256"
        );
        assert_eq!(
            UpdateError::Http(500).to_string(),
            "GitHub respondió HTTP 500"
        );
    }

    #[test]
    fn manual_installs_are_not_installed_to() {
        let cancel = AtomicBool::new(false);
        let r = Release {
            tag: "v99.0.0".into(),
            version: Version::parse("99.0.0").unwrap(),
            html_url: String::new(),
            notes: String::new(),
            assets: vec![],
        };
        for m in [
            InstallMethod::Cargo,
            InstallMethod::Manual(ManualReason::SystemPath),
        ] {
            assert_eq!(
                perform_install(
                    &Endpoint::default(),
                    &r,
                    &m,
                    Platform::LinuxX64,
                    &cancel,
                    |_| {}
                ),
                Err(UpdateError::NotSupported)
            );
            assert_eq!(cleanup(&m), 0);
        }
    }
}
