//! Putting a verified, extracted release in place.
//!
//! Every file is first written next to its target under a temporary name
//! (same directory, so the final `rename` is atomic), then all targets
//! are switched. If any switch fails, the ones already done are rolled
//! back from the old copies, so a failure leaves the current install
//! untouched.
//!
//! - `install.sh` layout (Linux): the files and paths `install.sh` writes,
//!   each renamed over its target (renaming over a running ELF is fine).
//! - Windows zip folder: a running or locked `.exe` / `.dll` cannot be
//!   replaced, but it can be renamed: each shipped file is moved aside to
//!   `<name>.old` and the new one moved in; the `.old` files are deleted on
//!   the next start.

use ferrosurf_core::i18n::tr;
use std::path::{Path, PathBuf};

use crate::method::ScriptLayout;
use crate::version::Version;
use crate::{APP_ID, CRATE, UpdateError};

/// Plain files a Windows release folder ships next to the executable.
const WINDOWS_DOCS: [&str; 2] = ["README.md", "LICENSE"];

/// Whether `name` is a top-level file of the Windows zip that an update
/// replaces: the executable, its DLLs and the docs `release.yml` copies.
pub fn is_shipped_windows_file(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower == format!("{CRATE}.exe") || lower.ends_with(".dll") || WINDOWS_DOCS.contains(&name)
}

/// One file to switch: `staged` (already complete, same directory) becomes
/// `target`.
#[derive(Debug, Clone)]
pub struct Step {
    pub staged: PathBuf,
    pub target: PathBuf,
}

/// How targets are switched.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Strategy {
    /// Hard-link (or copy) the old file to a backup, then rename the new
    /// one over the target: the target never disappears (Unix).
    RenameOver,
    /// Rename the old file aside to `<name>.old`, then move the new one in
    /// (Windows: running executables can be renamed, not overwritten).
    MoveAside,
}

/// Where the previous version of a switched target went.
#[derive(Debug)]
struct Done {
    target: PathBuf,
    old: Option<PathBuf>,
}

fn pid() -> u32 {
    std::process::id()
}

fn sibling(target: &Path, name: String) -> PathBuf {
    target.with_file_name(name)
}

fn file_name(p: &Path) -> String {
    p.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// A free `<name>.old` (or `<name>.<n>.old` while an older `.old` is still
/// locked by a process that has not restarted yet).
pub fn free_old_name(target: &Path) -> PathBuf {
    let name = file_name(target);
    let first = sibling(target, format!("{name}.old"));
    if !first.exists() || std::fs::remove_file(&first).is_ok() {
        return first;
    }
    (1..100)
        .map(|n| sibling(target, format!("{name}.{n}.old")))
        .find(|p| !p.exists() || std::fs::remove_file(p).is_ok())
        .unwrap_or_else(|| sibling(target, format!("{name}.{}.old", pid())))
}

/// Switches every step, or none: on error the targets switched so far get
/// their previous file back and the remaining staged files are removed.
pub fn commit(steps: &[Step], strategy: Strategy) -> Result<(), UpdateError> {
    let mut done: Vec<Done> = Vec::with_capacity(steps.len());
    for (i, step) in steps.iter().enumerate() {
        match switch(step, strategy) {
            Ok(d) => done.push(d),
            Err(e) => {
                log::warn!(
                    "update: switch of {} failed ({e}), rolling back",
                    file_name(&step.target)
                );
                rollback(&done, strategy);
                for s in &steps[i..] {
                    let _ = std::fs::remove_file(&s.staged);
                }
                return Err(UpdateError::io(e));
            }
        }
    }
    // Success: drop the backups (a running Windows exe keeps its `.old`
    // until the next start, see `cleanup`).
    for d in &done {
        if let Some(old) = &d.old {
            let _ = std::fs::remove_file(old);
        }
    }
    Ok(())
}

fn switch(step: &Step, strategy: Strategy) -> std::io::Result<Done> {
    let exists = std::fs::symlink_metadata(&step.target).is_ok();
    match strategy {
        Strategy::RenameOver => {
            let old = if exists {
                let backup = sibling(
                    &step.target,
                    format!(".{}.old.{}", file_name(&step.target), pid()),
                );
                let _ = std::fs::remove_file(&backup);
                if std::fs::hard_link(&step.target, &backup).is_err() {
                    std::fs::copy(&step.target, &backup)?;
                }
                Some(backup)
            } else {
                None
            };
            if let Err(e) = std::fs::rename(&step.staged, &step.target) {
                if let Some(b) = &old {
                    let _ = std::fs::remove_file(b);
                }
                return Err(e);
            }
            Ok(Done {
                target: step.target.clone(),
                old,
            })
        }
        Strategy::MoveAside => {
            let old = if exists {
                let aside = free_old_name(&step.target);
                std::fs::rename(&step.target, &aside)?;
                Some(aside)
            } else {
                None
            };
            if let Err(e) = std::fs::rename(&step.staged, &step.target) {
                if let Some(a) = &old {
                    let _ = std::fs::rename(a, &step.target);
                }
                return Err(e);
            }
            Ok(Done {
                target: step.target.clone(),
                old,
            })
        }
    }
}

fn rollback(done: &[Done], strategy: Strategy) {
    for d in done.iter().rev() {
        match (&d.old, strategy) {
            (Some(old), Strategy::RenameOver) => {
                if let Err(e) = std::fs::rename(old, &d.target) {
                    log::error!("update: rollback of {} failed: {e}", file_name(&d.target));
                }
            }
            (Some(old), Strategy::MoveAside) => {
                // The new file was never started: it can be removed.
                let _ = std::fs::remove_file(&d.target);
                if let Err(e) = std::fs::rename(old, &d.target) {
                    log::error!("update: rollback of {} failed: {e}", file_name(&d.target));
                }
            }
            (None, _) => {
                let _ = std::fs::remove_file(&d.target);
            }
        }
    }
}

/// Copies `src` to `dir/.<name>.new.<pid>` (the temporary name `install.sh`
/// uses) and returns the step that puts it at `dir/<name>`.
fn stage_copy(src: &Path, dir: &Path, name: &str, executable: bool) -> Result<Step, UpdateError> {
    let staged = dir.join(format!(".{name}.new.{}", pid()));
    std::fs::copy(src, &staged).map_err(UpdateError::io)?;
    set_executable(&staged, executable)?;
    Ok(Step {
        staged,
        target: dir.join(name),
    })
}

fn stage_bytes(bytes: &[u8], dir: &Path, name: &str) -> Result<Step, UpdateError> {
    let staged = dir.join(format!(".{name}.new.{}", pid()));
    std::fs::write(&staged, bytes).map_err(UpdateError::io)?;
    Ok(Step {
        staged,
        target: dir.join(name),
    })
}

#[cfg(unix)]
fn set_executable(p: &Path, executable: bool) -> Result<(), UpdateError> {
    use std::os::unix::fs::PermissionsExt;
    let mode = if executable { 0o755 } else { 0o644 };
    std::fs::set_permissions(p, std::fs::Permissions::from_mode(mode)).map_err(UpdateError::io)
}

#[cfg(not(unix))]
fn set_executable(_p: &Path, _executable: bool) -> Result<(), UpdateError> {
    Ok(())
}

/// `install.sh`'s desktop entry rewrite (`sub(/^Exec=[^ ]*/, ...)`): the
/// program of every `Exec=` line (main entry and actions) becomes the
/// absolute binary path, quoted when it holds a space; each line keeps its
/// own arguments.
pub fn render_desktop(template: &str, bin_path: &Path) -> String {
    let bin = bin_path.display().to_string();
    let exec_bin = if bin.contains(' ') {
        format!("\"{bin}\"")
    } else {
        bin
    };
    let mut out = String::with_capacity(template.len() + 64);
    for line in template.lines() {
        if let Some(rest) = line.strip_prefix("Exec=") {
            out.push_str("Exec=");
            out.push_str(&exec_bin);
            if let Some(i) = rest.find(' ') {
                out.push_str(&rest[i..]);
            }
        } else {
            out.push_str(line);
        }
        out.push('\n');
    }
    out
}

/// Installs the extracted package `pkg` into an `install.sh` layout, as
/// `install.sh` would: the binary, the desktop entry, the icon and
/// `installed-version`, then refreshes the desktop caches.
pub fn install_script(
    layout: &ScriptLayout,
    pkg: &Path,
    version: Version,
) -> Result<(), UpdateError> {
    let desktop_src = pkg.join("packaging").join(format!("{APP_ID}.desktop"));
    let icon_src = pkg.join("packaging").join(format!("{APP_ID}.svg"));
    if !pkg.join(CRATE).is_file() {
        return Err(UpdateError::BadArchive(format!(
            "no {CRATE} binary in the release"
        )));
    }
    if !desktop_src.is_file() || !icon_src.is_file() {
        return Err(UpdateError::BadArchive(
            tr("la versión no incluye entrada de escritorio ni icono").into(),
        ));
    }
    let (apps, icons, state) = (layout.apps_dir(), layout.icon_dir(), layout.state_dir());
    for d in [&layout.bin_dir, &apps, &icons, &state] {
        std::fs::create_dir_all(d).map_err(UpdateError::io)?;
    }
    let template = std::fs::read_to_string(&desktop_src).map_err(UpdateError::io)?;
    let desktop = render_desktop(&template, &layout.bin_path(CRATE));

    let mut steps = Vec::new();
    let staged = (|| -> Result<(), UpdateError> {
        steps.push(stage_copy(&pkg.join(CRATE), &layout.bin_dir, CRATE, true)?);
        steps.push(stage_bytes(
            desktop.as_bytes(),
            &apps,
            &format!("{APP_ID}.desktop"),
        )?);
        steps.push(stage_copy(
            &icon_src,
            &icons,
            &format!("{APP_ID}.svg"),
            false,
        )?);
        steps.push(stage_bytes(
            format!("{version}\n").as_bytes(),
            &state,
            "installed-version",
        )?);
        Ok(())
    })();
    if let Err(e) = staged {
        for s in &steps {
            let _ = std::fs::remove_file(&s.staged);
        }
        return Err(e);
    }
    commit(&steps, Strategy::RenameOver)?;
    refresh_caches(layout);
    Ok(())
}

/// `install.sh`'s `refresh_caches` (best effort; missing tools are fine).
fn refresh_caches(layout: &ScriptLayout) {
    if std::env::var_os("FERRO_UPDATE_NO_CACHE_REFRESH").is_some() {
        return;
    }
    let run = |cmd: &str, args: &[&std::ffi::OsStr]| -> bool {
        std::process::Command::new(cmd)
            .args(args)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .is_ok()
    };
    let apps = layout.apps_dir();
    run("update-desktop-database", &[apps.as_os_str()]);
    let hicolor = layout.data_dir.join("icons/hicolor");
    run(
        "gtk-update-icon-cache",
        &["-f".as_ref(), "-t".as_ref(), hicolor.as_os_str()],
    );
    if !run("kbuildsycoca6", &[]) {
        run("kbuildsycoca5", &[]);
    }
}

/// Installs the extracted package `pkg` into the Windows zip folder `dir`:
/// the executable, its DLLs and docs are each moved aside and replaced.
pub fn install_zip(dir: &Path, pkg: &Path) -> Result<(), UpdateError> {
    let app = format!("{CRATE}.exe");
    if !pkg.join(&app).is_file() {
        return Err(UpdateError::BadArchive(format!("no {app} in the release")));
    }
    let mut files: Vec<String> = Vec::new();
    for e in std::fs::read_dir(pkg).map_err(UpdateError::io)? {
        let e = e.map_err(UpdateError::io)?;
        let name = e.file_name().to_string_lossy().into_owned();
        if e.file_type().map_err(UpdateError::io)?.is_file() && is_shipped_windows_file(&name) {
            files.push(name);
        }
    }
    // The executable first: if it cannot be switched nothing else is.
    files.sort_by_key(|n| (n.to_ascii_lowercase() != app, n.clone()));
    let mut steps = Vec::new();
    for file in &files {
        let exec = !WINDOWS_DOCS.contains(&file.as_str());
        match stage_copy(&pkg.join(file), dir, file, exec) {
            Ok(s) => steps.push(s),
            Err(e) => {
                for s in &steps {
                    let _ = std::fs::remove_file(&s.staged);
                }
                return Err(e);
            }
        }
    }
    commit(&steps, Strategy::MoveAside)
}

/// Start-up cleanup in the install folder: `.old` files left by a Windows
/// update and temporary folders of an interrupted update.
/// `windows_olds` is set for a Windows zip folder only (the Linux bin
/// folder is shared with other programs). Returns how many entries were
/// removed.
pub fn cleanup(dir: &Path, windows_olds: bool) -> usize {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return 0;
    };
    let mine = format!(".{CRATE}-update-{}-", pid());
    let mut removed = 0;
    for e in rd.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        let path = e.path();
        let is_old = windows_olds && old_of(&name).is_some_and(is_shipped_windows_file);
        let stale_tmp = name.starts_with(&format!(".{CRATE}-update-")) && !name.starts_with(&mine);
        let gone = if is_old {
            std::fs::remove_file(&path).is_ok()
        } else {
            stale_tmp
                && e.file_type().is_ok_and(|t| t.is_dir())
                && std::fs::remove_dir_all(&path).is_ok()
        };
        removed += usize::from(gone);
    }
    removed
}

/// `name` of `<name>.old` or `<name>.<n>.old`.
fn old_of(file: &str) -> Option<&str> {
    let base = file.strip_suffix(".old")?;
    if let Some((name, n)) = base.rsplit_once('.')
        && !n.is_empty()
        && n.bytes().all(|b| b.is_ascii_digit())
    {
        return Some(name);
    }
    Some(base)
}

#[cfg(unix)]
fn restrict_permissions(dir: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))
}

#[cfg(not(unix))]
fn restrict_permissions(_dir: &Path) -> std::io::Result<()> {
    Ok(())
}

/// A private temporary folder inside `dir` (so every rename stays on one
/// filesystem), removed when dropped.
pub struct TempDir {
    path: PathBuf,
}

impl TempDir {
    pub fn new_in(dir: &Path) -> Result<Self, UpdateError> {
        std::fs::create_dir_all(dir).map_err(UpdateError::io)?;
        for _ in 0..8 {
            let path = dir.join(format!(
                ".{CRATE}-update-{}-{:08x}",
                pid(),
                fastrand::u32(..)
            ));
            match std::fs::create_dir(&path) {
                Ok(()) => {
                    restrict_permissions(&path).map_err(UpdateError::io)?;
                    return Ok(Self { path });
                }
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(UpdateError::io(e)),
            }
        }
        Err(UpdateError::Io(
            tr("no se pudo crear una carpeta temporal").into(),
        ))
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(p: &Path, s: &str) {
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, s).unwrap();
    }

    fn read(p: &Path) -> String {
        std::fs::read_to_string(p).unwrap()
    }

    fn names(d: &Path) -> Vec<String> {
        let mut v: Vec<String> = std::fs::read_dir(d)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        v.sort();
        v
    }

    #[test]
    fn desktop_entry_matches_install_sh() {
        let t = "[Desktop Entry]\nName=FerroSurf\nExec=ferrosurf %U\nIcon=x\n";
        assert_eq!(
            render_desktop(t, Path::new("/home/u/.local/bin/ferrosurf")),
            "[Desktop Entry]\nName=FerroSurf\nExec=/home/u/.local/bin/ferrosurf %U\nIcon=x\n"
        );
        assert_eq!(
            render_desktop("Exec=ferrosurf\n", Path::new("/home/my user/bin/ferrosurf")),
            "Exec=\"/home/my user/bin/ferrosurf\"\n"
        );
        // Every Exec= line keeps its own arguments, like the awk
        // `sub(/^Exec=[^ ]*/, ...)` of install.sh.
        assert_eq!(
            render_desktop(
                "Exec=ferrosurf %U\n[Desktop Action new-window]\nExec=ferrosurf --new-window\n[Desktop Action guest]\nExec=ferrosurf\n",
                Path::new("/b/f")
            ),
            "Exec=/b/f %U\n[Desktop Action new-window]\nExec=/b/f --new-window\n[Desktop Action guest]\nExec=/b/f\n"
        );
        // Lines that merely mention Exec are untouched.
        assert_eq!(
            render_desktop("TryExec=ferrosurf\n X-Exec=a\n", Path::new("/b/f")),
            "TryExec=ferrosurf\n X-Exec=a\n"
        );
    }

    #[test]
    fn the_shipped_desktop_entry_renders_like_install_sh() {
        let shipped = include_str!("../../../packaging/dev.ferro.ferrosurf.desktop");
        let out = render_desktop(shipped, Path::new("/home/u/.local/bin/ferrosurf"));
        for (a, b) in shipped.lines().zip(out.lines()) {
            match a.strip_prefix("Exec=") {
                Some(rest) => {
                    let args = rest.find(' ').map_or("", |i| &rest[i..]);
                    assert_eq!(b, format!("Exec=/home/u/.local/bin/ferrosurf{args}"));
                }
                None => assert_eq!(a, b),
            }
        }
        assert_eq!(shipped.lines().count(), out.lines().count());
    }

    fn steps_in(dir: &Path, names: &[&str]) -> Vec<Step> {
        names
            .iter()
            .map(|n| {
                let staged = dir.join(format!(".{n}.new"));
                write(&staged, &format!("new {n}"));
                Step {
                    staged,
                    target: dir.join(n),
                }
            })
            .collect()
    }

    #[test]
    fn commit_switches_every_file() {
        for strategy in [Strategy::RenameOver, Strategy::MoveAside] {
            let tmp = tempfile::tempdir().unwrap();
            let d = tmp.path();
            write(&d.join("a"), "old a");
            let steps = steps_in(d, &["a", "b"]);
            commit(&steps, strategy).unwrap();
            assert_eq!(read(&d.join("a")), "new a");
            assert_eq!(read(&d.join("b")), "new b");
            // No staged files or backups are left behind.
            assert_eq!(names(d), ["a", "b"], "{strategy:?}");
        }
    }

    #[test]
    fn a_failed_switch_rolls_everything_back() {
        for strategy in [Strategy::RenameOver, Strategy::MoveAside] {
            let tmp = tempfile::tempdir().unwrap();
            let d = tmp.path();
            write(&d.join("a"), "old a");
            write(&d.join("c"), "old c");
            let steps = steps_in(d, &["a", "b", "c"]);
            // The last staged file vanished: its switch fails after `a`
            // and `b` were already switched.
            std::fs::remove_file(&steps[2].staged).unwrap();
            assert!(commit(&steps, strategy).is_err(), "{strategy:?}");
            assert_eq!(read(&d.join("a")), "old a", "{strategy:?}");
            assert!(!d.join("b").exists(), "{strategy:?}");
            assert_eq!(read(&d.join("c")), "old c", "{strategy:?}");
            for s in &steps {
                assert!(!s.staged.exists(), "{strategy:?}: staged file left");
            }
            assert_eq!(names(d), ["a", "c"], "{strategy:?}");
        }
    }

    #[test]
    fn move_aside_keeps_old_copies_free() {
        let tmp = tempfile::tempdir().unwrap();
        let t = tmp.path().join("ferrosurf.exe");
        write(&t, "x");
        assert_eq!(free_old_name(&t), tmp.path().join("ferrosurf.exe.old"));
        // A removable stale `.old` is reused.
        write(&tmp.path().join("ferrosurf.exe.old"), "stale");
        assert_eq!(free_old_name(&t), tmp.path().join("ferrosurf.exe.old"));
        assert!(!tmp.path().join("ferrosurf.exe.old").exists());
    }

    #[test]
    fn shipped_windows_files() {
        for n in [
            "ferrosurf.exe",
            "FerroSurf.EXE",
            "libEGL.dll",
            "x.DLL",
            "README.md",
            "LICENSE",
        ] {
            assert!(is_shipped_windows_file(n), "{n}");
        }
        for n in ["other.exe", "notes.txt", "ferrosurf", "settings.json"] {
            assert!(!is_shipped_windows_file(n), "{n}");
        }
    }

    #[test]
    fn cleanup_removes_old_files_and_stale_temp_dirs_only() {
        let tmp = tempfile::tempdir().unwrap();
        let d = tmp.path();
        for f in [
            "ferrosurf.exe.old",
            "libEGL.dll.3.old",
            "README.md.old",
            "ferrosurf.exe",
            "notes.old",
            "ferrosurf.exe.x.old",
            "other.exe.old",
        ] {
            write(&d.join(f), "x");
        }
        std::fs::create_dir(d.join(".ferrosurf-update-1-deadbeef")).unwrap();
        let mine = TempDir::new_in(d).unwrap();
        assert_eq!(cleanup(d, true), 4);
        assert!(d.join("ferrosurf.exe").exists());
        assert!(d.join("notes.old").exists());
        assert!(d.join("ferrosurf.exe.x.old").exists());
        assert!(d.join("other.exe.old").exists());
        assert!(!d.join("ferrosurf.exe.old").exists());
        assert!(!d.join("libEGL.dll.3.old").exists());
        assert!(!d.join(".ferrosurf-update-1-deadbeef").exists());
        assert!(mine.path().exists(), "the running update's folder stays");
        let p = mine.path().to_path_buf();
        drop(mine);
        assert!(!p.exists());
    }

    #[test]
    fn cleanup_of_a_shared_bin_dir_keeps_old_files() {
        let tmp = tempfile::tempdir().unwrap();
        let d = tmp.path();
        write(&d.join("foo.dll.old"), "x");
        std::fs::create_dir(d.join(".ferrosurf-update-1-deadbeef")).unwrap();
        assert_eq!(cleanup(d, false), 1);
        assert!(d.join("foo.dll.old").exists());
    }

    fn fake_pkg(root: &Path, windows: bool) -> PathBuf {
        let pkg = root.join("pkg");
        if windows {
            write(&pkg.join("ferrosurf.exe"), "v2 ferrosurf");
            write(&pkg.join("libEGL.dll"), "v2 dll");
        } else {
            write(&pkg.join("ferrosurf"), "v2 ferrosurf");
        }
        write(&pkg.join("README.md"), "v2 readme");
        write(&pkg.join("LICENSE"), "v2 license");
        write(
            &pkg.join("packaging/dev.ferro.ferrosurf.desktop"),
            "[Desktop Entry]\nExec=ferrosurf %U\n",
        );
        write(&pkg.join("packaging/dev.ferro.ferrosurf.svg"), "<svg/>");
        write(
            &pkg.join("packaging/dev.ferro.ferrosurf.metainfo.xml"),
            "<x/>",
        );
        pkg
    }

    fn no_cache_refresh() {
        // SAFETY: test-only; the variable only skips the desktop cache
        // refresh, so a concurrent reader sees either value harmlessly.
        unsafe { std::env::set_var("FERRO_UPDATE_NO_CACHE_REFRESH", "1") };
    }

    #[test]
    fn install_script_writes_what_install_sh_writes() {
        let tmp = tempfile::tempdir().unwrap();
        let layout = ScriptLayout {
            bin_dir: tmp.path().join("bin"),
            data_dir: tmp.path().join("share"),
        };
        write(&layout.bin_path("ferrosurf"), "v1");
        write(&layout.version_file(), "0.1.0\n");
        let pkg = fake_pkg(tmp.path(), false);
        no_cache_refresh();
        install_script(&layout, &pkg, Version::parse("0.2.0").unwrap()).unwrap();
        assert_eq!(read(&layout.bin_path("ferrosurf")), "v2 ferrosurf");
        assert_eq!(read(&layout.version_file()), "0.2.0\n");
        let desktop = read(&layout.apps_dir().join("dev.ferro.ferrosurf.desktop"));
        assert!(desktop.contains(&format!(
            "Exec={} %U",
            layout.bin_path("ferrosurf").display()
        )));
        assert_eq!(
            read(&layout.icon_dir().join("dev.ferro.ferrosurf.svg")),
            "<svg/>"
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let m = std::fs::metadata(layout.bin_path("ferrosurf")).unwrap();
            assert_eq!(m.permissions().mode() & 0o777, 0o755);
            let m = std::fs::metadata(layout.icon_dir().join("dev.ferro.ferrosurf.svg")).unwrap();
            assert_eq!(m.permissions().mode() & 0o777, 0o644);
        }
        // Only the binary in the bin dir: no README, staged or backup files.
        assert_eq!(names(&layout.bin_dir), ["ferrosurf"]);
        assert_eq!(names(&layout.state_dir()), ["installed-version"]);
    }

    #[test]
    fn install_script_refuses_an_incomplete_package() {
        let tmp = tempfile::tempdir().unwrap();
        let layout = ScriptLayout {
            bin_dir: tmp.path().join("bin"),
            data_dir: tmp.path().join("share"),
        };
        let pkg = fake_pkg(tmp.path(), false);
        std::fs::remove_file(pkg.join("packaging/dev.ferro.ferrosurf.svg")).unwrap();
        let v = Version::parse("0.2.0").unwrap();
        assert!(matches!(
            install_script(&layout, &pkg, v),
            Err(UpdateError::BadArchive(_))
        ));
        assert!(!layout.bin_path("ferrosurf").exists());
        write(&pkg.join("packaging/dev.ferro.ferrosurf.svg"), "<svg/>");
        std::fs::remove_file(pkg.join("ferrosurf")).unwrap();
        assert!(matches!(
            install_script(&layout, &pkg, v),
            Err(UpdateError::BadArchive(_))
        ));
    }

    #[test]
    fn install_zip_moves_shipped_files_aside() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("FerroSurf");
        write(&dir.join("ferrosurf.exe"), "v1");
        write(&dir.join("libEGL.dll"), "v1 dll");
        write(&dir.join("user-notes.txt"), "mine");
        let pkg = fake_pkg(tmp.path(), true);
        install_zip(&dir, &pkg).unwrap();
        assert_eq!(read(&dir.join("ferrosurf.exe")), "v2 ferrosurf");
        assert_eq!(read(&dir.join("libEGL.dll")), "v2 dll");
        assert_eq!(read(&dir.join("README.md")), "v2 readme");
        assert_eq!(read(&dir.join("user-notes.txt")), "mine");
        // Not running here, so the `.old` copies were deleted right away;
        // the packaging folder is not part of the Windows layout.
        assert_eq!(
            names(&dir),
            [
                "LICENSE",
                "README.md",
                "ferrosurf.exe",
                "libEGL.dll",
                "user-notes.txt"
            ]
        );
    }

    #[test]
    fn install_zip_needs_the_executable() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("FerroSurf");
        write(&dir.join("ferrosurf.exe"), "v1");
        let pkg = fake_pkg(tmp.path(), true);
        std::fs::remove_file(pkg.join("ferrosurf.exe")).unwrap();
        assert!(matches!(
            install_zip(&dir, &pkg),
            Err(UpdateError::BadArchive(_))
        ));
        assert_eq!(read(&dir.join("ferrosurf.exe")), "v1");
    }
}
