//! The updater's state machine (what the chrome shows) and the small JSON
//! file it persists. Pure: the app drives it from its UI thread and from
//! the worker threads that run checks and installs.

use ferrosurf_core::i18n::tr;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::method::InstallMethod;
use crate::net::CheckOutcome;
use crate::release::Release;
use crate::version::Version;
use crate::{RELEASES_PAGE, UpdateError};

/// Largest state file read (it holds one cached release document).
const MAX_STATE_FILE: u64 = 2 * 1024 * 1024;

/// What the updater remembers between runs (`updater.json`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Persisted {
    /// "Buscar actualizaciones automáticamente" (default on).
    pub auto: bool,
    /// The version whose banner was closed with ×.
    pub dismissed: Option<Version>,
    /// ETag of the cached `release` (for `If-None-Match`).
    pub etag: Option<String>,
    /// The last release seen.
    pub release: Option<Release>,
    /// When the last successful check ran (seconds since the Unix epoch).
    pub last_check: Option<u64>,
}

impl Default for Persisted {
    fn default() -> Self {
        Self {
            auto: true,
            dismissed: None,
            etag: None,
            release: None,
            last_check: None,
        }
    }
}

impl Persisted {
    /// Reads `path`; a missing, oversized or unreadable file gives the
    /// defaults (and is rewritten on the next save).
    pub fn load(path: &Path) -> Self {
        let read = || -> Option<Self> {
            let meta = std::fs::metadata(path).ok()?;
            if meta.len() > MAX_STATE_FILE {
                return None;
            }
            serde_json::from_slice(&std::fs::read(path).ok()?).ok()
        };
        let mut p = read().unwrap_or_default();
        // An ETag without the release it describes is useless (a 304 would
        // leave nothing to show).
        if p.release.is_none() {
            p.etag = None;
        }
        p
    }

    /// Writes `path` atomically (temporary file + rename).
    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let json = serde_json::to_vec_pretty(self).map_err(std::io::Error::other)?;
        let tmp = path.with_extension(format!("json.tmp.{}", std::process::id()));
        std::fs::write(&tmp, json)?;
        std::fs::rename(&tmp, path).inspect_err(|_| {
            let _ = std::fs::remove_file(&tmp);
        })
    }
}

/// Seconds since the Unix epoch.
pub fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// What the updater is doing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Phase {
    Idle,
    Checking {
        manual: bool,
    },
    Downloading {
        received: u64,
        total: Option<u64>,
    },
    Verifying,
    Installing,
    /// Installed: "Reiniciar para aplicar".
    Ready {
        version: Version,
    },
    /// The install failed; the current install is untouched.
    Failed(String),
}

impl Phase {
    pub fn busy(&self) -> bool {
        matches!(
            self,
            Self::Checking { .. } | Self::Downloading { .. } | Self::Verifying | Self::Installing
        )
    }

    pub fn installing(&self) -> bool {
        matches!(
            self,
            Self::Downloading { .. } | Self::Verifying | Self::Installing
        )
    }

    /// "Descargando… 45 % (12,3 MB de 27,0 MB)".
    pub fn progress_text(&self) -> String {
        let mb = |b: u64| format!("{:.1} MB", b as f64 / 1_000_000.0).replace('.', ",");
        match self {
            Self::Downloading {
                received,
                total: Some(t),
            } if *t > 0 => format!(
                "Descargando… {} % ({} de {})",
                (received.saturating_mul(100) / t).min(100),
                mb(*received),
                mb(*t)
            ),
            Self::Downloading { received, .. } => format!("Descargando… {}", mb(*received)),
            Self::Verifying => tr("Comprobando la suma SHA-256…").to_owned(),
            Self::Installing => "Instalando…".to_owned(),
            Self::Checking { .. } => "Buscando actualizaciones…".to_owned(),
            _ => String::new(),
        }
    }

    /// Download progress in `[0, 1]`, when known.
    pub fn fraction(&self) -> Option<f32> {
        match self {
            Self::Downloading {
                received,
                total: Some(t),
            } if *t > 0 => Some((*received as f64 / *t as f64).clamp(0.0, 1.0) as f32),
            _ => None,
        }
    }
}

/// Result of the last check, shown next to "Buscar actualizaciones".
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CheckStatus {
    Never,
    UpToDate,
    Available(Version),
    /// Screenshot mode or a debug build: no network.
    Off,
    Error(String),
}

/// Install progress, reported by the install worker.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InstallEvent {
    Progress(u64, Option<u64>),
    Verifying,
    Installing,
    Done(Result<Version, UpdateError>),
}

/// What the banner under the toolbar shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Banner {
    /// A newer version; the buttons depend on the install method.
    Available {
        version: Version,
        self_update: bool,
        cargo: bool,
    },
    Progress(Phase),
    Ready(Version),
    Failed(String),
}

/// Updater state kept by the app (behind a mutex shared with the workers).
#[derive(Debug, Clone)]
pub struct UpdaterState {
    pub current: Version,
    /// "Buscar actualizaciones automáticamente".
    pub auto: bool,
    /// The updater may use the network (not screenshot mode / debug).
    pub allowed: bool,
    pub method: Option<InstallMethod>,
    /// `current_exe()` captured before any install (a replaced Linux
    /// binary reads as "(deleted)" afterwards).
    pub exe: Option<PathBuf>,
    pub latest: Option<Release>,
    pub dismissed: Option<Version>,
    pub etag: Option<String>,
    pub last_check: Option<u64>,
    pub phase: Phase,
    pub status: CheckStatus,
    /// The ready banner was closed: the new version runs at the next start.
    pub restart_later: bool,
}

impl UpdaterState {
    pub fn new(p: Persisted, allowed: bool) -> Self {
        Self {
            current: Version::current(),
            auto: p.auto,
            allowed,
            method: None,
            exe: None,
            latest: p.release,
            dismissed: p.dismissed,
            etag: p.etag,
            last_check: p.last_check,
            phase: Phase::Idle,
            status: if allowed {
                CheckStatus::Never
            } else {
                CheckStatus::Off
            },
            restart_later: false,
        }
    }

    /// What to write to `updater.json`.
    pub fn persisted(&self) -> Persisted {
        Persisted {
            auto: self.auto,
            dismissed: self.dismissed,
            etag: self.etag.clone(),
            release: self.latest.clone(),
            last_check: self.last_check,
        }
    }

    /// How long ago the last check ran (`None` if never, or if the clock
    /// went backwards).
    pub fn since_last_check(&self, now: u64) -> Option<Duration> {
        let last = self.last_check?;
        now.checked_sub(last).map(Duration::from_secs)
    }

    /// The latest release, when it is newer than this build.
    pub fn available(&self) -> Option<&Release> {
        self.latest
            .as_ref()
            .filter(|r| r.is_newer_than(self.current))
    }

    pub fn release_page(&self) -> String {
        self.latest
            .as_ref()
            .map_or_else(|| RELEASES_PAGE.to_owned(), Release::page)
    }

    pub fn can_self_update(&self) -> bool {
        self.method
            .as_ref()
            .is_some_and(InstallMethod::can_self_update)
    }

    /// The banner to show, if any.
    pub fn banner(&self) -> Option<Banner> {
        match &self.phase {
            p if p.installing() => return Some(Banner::Progress(p.clone())),
            Phase::Ready { version } if !self.restart_later => {
                return Some(Banner::Ready(*version));
            }
            Phase::Ready { .. } => return None,
            Phase::Failed(e) => return Some(Banner::Failed(e.clone())),
            _ => {}
        }
        let r = self.available()?;
        if self.dismissed == Some(r.version) {
            return None;
        }
        Some(Banner::Available {
            version: r.version,
            self_update: self.can_self_update(),
            cargo: self.method == Some(InstallMethod::Cargo),
        })
    }

    /// The banner's ×: a failed install goes back to idle, a finished one
    /// waits for the next start, and an offered version is dismissed until
    /// a newer one appears. Returns whether something must be persisted.
    pub fn dismiss(&mut self) -> bool {
        match self.phase {
            Phase::Failed(_) => {
                self.phase = Phase::Idle;
                false
            }
            Phase::Ready { .. } => {
                self.restart_later = true;
                false
            }
            _ => match self.available().map(|r| r.version) {
                Some(v) => {
                    self.dismissed = Some(v);
                    true
                }
                None => false,
            },
        }
    }

    /// Applies a check result. Returns whether the persisted state changed.
    pub fn apply_check(&mut self, result: &Result<CheckOutcome, UpdateError>, now: u64) -> bool {
        if matches!(self.phase, Phase::Checking { .. }) {
            self.phase = Phase::Idle;
        }
        match result {
            Ok(CheckOutcome::Release { release, etag }) => {
                self.latest = Some(release.clone());
                self.etag = etag.clone();
            }
            Ok(CheckOutcome::NoRelease) => {
                self.latest = None;
                self.etag = None;
            }
            Ok(CheckOutcome::NotModified) => {}
            Ok(CheckOutcome::RateLimited(_)) => {
                self.status = CheckStatus::Error(UpdateError::RateLimited.to_string());
                return false;
            }
            Err(e) => {
                self.status = CheckStatus::Error(e.to_string());
                return false;
            }
        }
        self.last_check = Some(now);
        self.status = match self.available() {
            Some(r) => CheckStatus::Available(r.version),
            None => CheckStatus::UpToDate,
        };
        true
    }

    /// Applies an install event.
    pub fn apply_install(&mut self, ev: InstallEvent) {
        if !self.phase.installing() {
            // A late event after a cancel.
            return;
        }
        self.phase = match ev {
            InstallEvent::Progress(received, total) => Phase::Downloading { received, total },
            InstallEvent::Verifying => Phase::Verifying,
            InstallEvent::Installing => Phase::Installing,
            InstallEvent::Done(Ok(version)) => Phase::Ready { version },
            InstallEvent::Done(Err(UpdateError::Cancelled)) => Phase::Idle,
            InstallEvent::Done(Err(e)) => Phase::Failed(e.to_string()),
        };
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::method::ScriptLayout;

    fn rel(tag: &str) -> Release {
        let version = Version::parse(tag).unwrap();
        Release {
            tag: tag.into(),
            version,
            html_url: format!("https://github.com/FerroApps/FerroSurf/releases/tag/{tag}"),
            notes: String::new(),
            assets: vec![],
        }
    }

    fn updater() -> UpdaterState {
        let mut u = UpdaterState::new(Persisted::default(), true);
        u.current = Version::parse("0.17.1").unwrap();
        u
    }

    fn found(r: Release) -> Result<CheckOutcome, UpdateError> {
        Ok(CheckOutcome::Release {
            release: r,
            etag: Some("\"e1\"".into()),
        })
    }

    #[test]
    fn a_newer_release_shows_the_banner() {
        let mut u = updater();
        assert_eq!(u.banner(), None);
        assert!(u.apply_check(&found(rel("v0.18.0")), 100));
        assert_eq!(u.last_check, Some(100));
        assert_eq!(u.status, CheckStatus::Available(rel("v0.18.0").version));
        assert_eq!(
            u.banner(),
            Some(Banner::Available {
                version: rel("v0.18.0").version,
                self_update: false,
                cargo: false
            })
        );
        u.method = Some(InstallMethod::Cargo);
        assert!(matches!(
            u.banner(),
            Some(Banner::Available {
                cargo: true,
                self_update: false,
                ..
            })
        ));
        u.method = Some(InstallMethod::Script(ScriptLayout {
            bin_dir: "/b".into(),
            data_dir: "/d".into(),
        }));
        assert!(matches!(
            u.banner(),
            Some(Banner::Available {
                self_update: true,
                ..
            })
        ));
    }

    #[test]
    fn the_same_or_older_release_is_up_to_date() {
        let mut u = updater();
        u.apply_check(&found(rel("v0.17.1")), 1);
        assert_eq!(u.status, CheckStatus::UpToDate);
        assert_eq!(u.banner(), None);
        u.apply_check(&found(rel("v0.16.0")), 2);
        assert_eq!(u.banner(), None);
    }

    #[test]
    fn dismissing_hides_that_version_until_a_newer_one() {
        let mut u = updater();
        u.apply_check(&found(rel("v0.18.0")), 1);
        assert!(u.dismiss());
        assert_eq!(u.dismissed, Some(rel("v0.18.0").version));
        assert_eq!(u.banner(), None);
        // The same release again (or 304): still hidden.
        u.apply_check(&Ok(CheckOutcome::NotModified), 2);
        assert_eq!(u.banner(), None);
        u.apply_check(&found(rel("v0.18.1")), 3);
        assert!(u.banner().is_some());
    }

    #[test]
    fn state_persists_across_restarts() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("sub").join("updater.json");
        let mut u = updater();
        u.apply_check(&found(rel("v0.18.0")), 42);
        u.dismiss();
        u.auto = false;
        u.persisted().save(&path).unwrap();
        // Only the file itself is left (no temporary file).
        assert_eq!(
            std::fs::read_dir(path.parent().unwrap()).unwrap().count(),
            1
        );
        let p = Persisted::load(&path);
        assert_eq!(p.dismissed, Some(rel("v0.18.0").version));
        assert!(!p.auto);
        assert_eq!(p.release.as_ref(), Some(&rel("v0.18.0")));
        assert_eq!(p.etag.as_deref(), Some("\"e1\""));
        assert_eq!(p.last_check, Some(42));
        let mut u = UpdaterState::new(p, true);
        u.current = Version::parse("0.17.1").unwrap();
        assert_eq!(u.banner(), None, "dismissed version stays hidden");
        assert_eq!(u.since_last_check(100), Some(Duration::from_secs(58)));
        assert_eq!(u.since_last_check(10), None);

        // Defaults: auto on, nothing dismissed; an ETag without its release
        // is dropped; garbage and unknown fields are tolerated.
        std::fs::write(&path, r#"{"etag":"\"abc\"","future_field":1}"#).unwrap();
        let p = Persisted::load(&path);
        assert!(p.auto && p.dismissed.is_none() && p.etag.is_none());
        std::fs::write(&path, "not json").unwrap();
        assert_eq!(Persisted::load(&path), Persisted::default());
        assert_eq!(
            Persisted::load(&tmp.path().join("missing.json")),
            Persisted::default()
        );
    }

    #[test]
    fn failures_and_rate_limits_keep_the_last_release() {
        let mut u = updater();
        u.apply_check(&found(rel("v0.18.0")), 1);
        assert!(!u.apply_check(&Err(UpdateError::Http(500)), 2));
        assert!(matches!(u.status, CheckStatus::Error(_)));
        assert!(u.available().is_some());
        assert_eq!(u.last_check, Some(1));
        assert!(!u.apply_check(&Ok(CheckOutcome::RateLimited(None)), 3));
        assert!(u.available().is_some());
        // No release any more (deleted / only a pre-release).
        assert!(u.apply_check(&Ok(CheckOutcome::NoRelease), 4));
        assert_eq!(u.banner(), None);
        assert_eq!(u.status, CheckStatus::UpToDate);
    }

    #[test]
    fn progress_ready_and_failure_banners() {
        let mut u = updater();
        u.apply_check(&found(rel("v0.18.0")), 1);
        u.phase = Phase::Downloading {
            received: 0,
            total: None,
        };
        u.apply_install(InstallEvent::Progress(1, Some(2)));
        assert_eq!(
            u.banner(),
            Some(Banner::Progress(Phase::Downloading {
                received: 1,
                total: Some(2)
            }))
        );
        u.apply_install(InstallEvent::Verifying);
        u.apply_install(InstallEvent::Installing);
        u.apply_install(InstallEvent::Done(Ok(rel("v0.18.0").version)));
        assert_eq!(u.banner(), Some(Banner::Ready(rel("v0.18.0").version)));
        // A late event does not leave Ready.
        u.apply_install(InstallEvent::Progress(5, None));
        assert!(matches!(u.phase, Phase::Ready { .. }));
        assert!(!u.dismiss());
        assert_eq!(u.banner(), None);
        u.phase = Phase::Failed("x".into());
        assert_eq!(u.banner(), Some(Banner::Failed("x".into())));
        assert!(!u.dismiss());
        assert_eq!(u.phase, Phase::Idle);
        // A cancelled download goes back to idle without an error.
        u.phase = Phase::Downloading {
            received: 0,
            total: None,
        };
        u.apply_install(InstallEvent::Done(Err(UpdateError::Cancelled)));
        assert_eq!(u.phase, Phase::Idle);
    }

    #[test]
    fn progress_texts() {
        assert_eq!(
            Phase::Downloading {
                received: 13_500_000,
                total: Some(27_000_000)
            }
            .progress_text(),
            "Descargando… 50 % (13,5 MB de 27,0 MB)"
        );
        assert_eq!(
            Phase::Downloading {
                received: 1_000_000,
                total: None
            }
            .progress_text(),
            "Descargando… 1,0 MB"
        );
        assert_eq!(
            Phase::Verifying.progress_text(),
            "Comprobando la suma SHA-256…"
        );
        assert_eq!(Phase::Idle.progress_text(), "");
        assert_eq!(
            Phase::Downloading {
                received: 1,
                total: Some(4)
            }
            .fraction(),
            Some(0.25)
        );
    }

    #[test]
    fn screenshot_or_debug_mode_reports_checks_off() {
        let u = UpdaterState::new(Persisted::default(), false);
        assert_eq!(u.status, CheckStatus::Off);
    }
}
