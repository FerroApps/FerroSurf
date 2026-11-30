//! Glue between the browser and `ferrosurf_update`: schedule, worker threads
//! for checks and installs, persistence. App-wide (one per process, in
//! `SharedUi`), never per profile.
//!
//! The UI thread never blocks here: it only reads the shared state and
//! starts `std::thread`s, which write their results back into the mutex and
//! wake the event loop (`WakeFn`). The timed checks are driven by
//! [`Updater::tick`], called from `Running::maintenance`.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use ferrosurf_update::{
    CheckOutcome, Endpoint, InstallEvent, Persisted, Phase, Platform, UpdaterState, schedule,
    state::unix_now,
};
use parking_lot::{Mutex, MutexGuard};

use crate::window::WakeFn;

/// State shared with the worker threads.
struct Shared {
    state: Mutex<UpdaterState>,
    /// A delay for the next timed check, set by the workers (start-up,
    /// after a check) and picked up by [`Updater::tick`].
    reschedule: Mutex<Option<Duration>>,
    /// Serializes writes of `updater.json`.
    save_lock: Mutex<()>,
    cancel: AtomicBool,
    /// Bumped by the workers on every change (to redraw the chrome).
    revision: AtomicU64,
    path: Option<PathBuf>,
    endpoint: Endpoint,
    wake: Option<WakeFn>,
}

impl Shared {
    fn wake(&self) {
        self.revision.fetch_add(1, Ordering::SeqCst);
        if let Some(w) = &self.wake {
            w();
        }
    }

    /// Writes the current state to `updater.json` (blocking: worker
    /// threads only).
    fn save(&self) {
        let Some(path) = &self.path else { return };
        let _guard = self.save_lock.lock();
        let snapshot = self.state.lock().persisted();
        if let Err(e) = snapshot.save(path) {
            log::warn!("update: could not save {}: {e}", path.display());
        }
    }
}

/// The browser's updater handle.
pub struct Updater {
    shared: Arc<Shared>,
    /// When the next timed check is due (UI thread only).
    next_check: Option<Instant>,
    /// The last worker revision the UI has drawn.
    seen_revision: u64,
}

impl Default for Updater {
    /// An inert updater (before start-up, and in tests): no file, no
    /// network.
    fn default() -> Self {
        Self::new(None, None, false)
    }
}

impl Updater {
    fn new(path: Option<PathBuf>, wake: Option<WakeFn>, allowed: bool) -> Self {
        Self {
            shared: Arc::new(Shared {
                state: Mutex::new(UpdaterState::new(Persisted::default(), allowed)),
                reschedule: Mutex::new(None),
                save_lock: Mutex::new(()),
                cancel: AtomicBool::new(false),
                revision: AtomicU64::new(0),
                path,
                endpoint: Endpoint::from_env(),
                wake,
            }),
            next_check: None,
            seen_revision: 0,
        }
    }

    /// Starts the updater: off the UI thread, loads `updater.json` from
    /// the data folder, detects the install method, removes a previous
    /// update's leftovers and arms the first timed check. Nothing touches
    /// the network in screenshot mode or debug builds (unless
    /// `FERRO_UPDATE_FORCE=1`).
    pub fn start(data_root: PathBuf, wake: WakeFn, screenshot: bool) -> Self {
        let allowed = schedule::auto_allowed(
            screenshot,
            cfg!(debug_assertions),
            schedule::force_from_env(),
        );
        let this = Self::new(
            Some(data_root.join(ferrosurf_update::STATE_FILE)),
            Some(wake),
            allowed,
        );
        let shared = this.shared.clone();
        spawn("ferrosurf-update-boot", move || {
            let persisted = shared
                .path
                .as_deref()
                .map(Persisted::load)
                .unwrap_or_default();
            // Local only: canonicalize the executable and probe its folder.
            let (method, exe) = ferrosurf_update::detect(None);
            if allowed {
                let removed = ferrosurf_update::cleanup(&method);
                if removed > 0 {
                    log::info!("update: removed {removed} leftovers of a previous update");
                }
            }
            let first = {
                let mut s = shared.state.lock();
                let mut fresh = UpdaterState::new(persisted, allowed);
                fresh.method = Some(method);
                fresh.exe = exe;
                // Keep anything the UI already did (a manual check).
                fresh.phase = std::mem::replace(&mut s.phase, Phase::Idle);
                if s.last_check.is_some() {
                    fresh.latest = s.latest.take();
                    fresh.etag = s.etag.take();
                    fresh.last_check = s.last_check;
                    fresh.status = s.status.clone();
                }
                *s = fresh;
                (s.auto && allowed).then(|| {
                    schedule::first_delay_after(
                        schedule::random_unit(),
                        s.since_last_check(unix_now()),
                    )
                })
            };
            if let Some(d) = first {
                log::debug!("update: first check in {} s", d.as_secs());
                *shared.reschedule.lock() = Some(d);
            }
            shared.wake();
        });
        this
    }

    /// The state, for drawing. Do not hold the guard across calls to the
    /// other methods.
    pub fn state(&self) -> MutexGuard<'_, UpdaterState> {
        self.shared.state.lock()
    }

    /// Timed checks: called often from the UI thread, never blocks.
    pub fn tick(&mut self) {
        if let Some(d) = self.shared.reschedule.lock().take() {
            self.next_check = Some(Instant::now() + d);
        }
        let Some(due) = self.next_check else { return };
        if Instant::now() < due {
            return;
        }
        self.next_check = None;
        let (auto, allowed, busy) = {
            let s = self.state();
            (
                s.auto,
                s.allowed,
                s.phase.busy() || matches!(s.phase, Phase::Ready { .. }),
            )
        };
        if !auto || !allowed {
            return;
        }
        if busy {
            self.next_check = Some(Instant::now() + schedule::next_delay(schedule::random_unit()));
            return;
        }
        self.start_check(false);
    }

    /// When [`Self::tick`] next needs to run (to wake the event loop).
    pub fn next_check_at(&self) -> Option<Instant> {
        self.next_check
    }

    /// Whether a worker changed the state since the last call (the
    /// chrome then needs a redraw).
    pub fn poll_changed(&mut self) -> bool {
        let r = self.shared.revision.load(Ordering::SeqCst);
        let changed = r != self.seen_revision;
        self.seen_revision = r;
        changed
    }

    /// Ajustes → Actualizaciones → "Buscar actualizaciones".
    pub fn check_now(&mut self) {
        {
            let mut s = self.state();
            if !s.allowed {
                s.status = ferrosurf_update::CheckStatus::Off;
                return;
            }
            if s.phase.busy() {
                return;
            }
        }
        self.start_check(true);
    }

    fn start_check(&mut self, manual: bool) {
        let (etag, exe) = {
            let mut s = self.state();
            s.phase = Phase::Checking { manual };
            (s.etag.clone(), s.exe.clone())
        };
        let shared = self.shared.clone();
        spawn("ferrosurf-update-check", move || {
            let (method, exe) = ferrosurf_update::detect(exe);
            let result = ferrosurf_update::net::check(&shared.endpoint, etag.as_deref());
            let (changed, auto) = {
                let mut s = shared.state.lock();
                s.method = Some(method);
                if s.exe.is_none() {
                    s.exe = exe;
                }
                let changed = s.apply_check(&result, unix_now());
                match &result {
                    Ok(CheckOutcome::RateLimited(_)) => {
                        log::info!("update check rate-limited (manual: {manual}); backing off");
                    }
                    Err(e) => log::warn!("update check failed (manual: {manual}): {e}"),
                    Ok(_) => match s.available() {
                        Some(r) => log::info!("update available: {}", r.version),
                        None => log::info!("no update available"),
                    },
                }
                (changed, s.auto && s.allowed)
            };
            if changed {
                shared.save();
            }
            if auto {
                let delay = match &result {
                    Ok(CheckOutcome::RateLimited(d)) => schedule::backoff(*d),
                    Err(_) => schedule::MIN_BACKOFF,
                    Ok(_) => schedule::next_delay(schedule::random_unit()),
                };
                *shared.reschedule.lock() = Some(delay);
            }
            shared.wake();
        });
    }

    /// [Actualizar]: downloads, verifies and installs the available
    /// version on a worker thread.
    pub fn start_install(&mut self) {
        let (release, method) = {
            let mut s = self.state();
            if !s.allowed || s.phase.busy() || !s.can_self_update() {
                return;
            }
            let (Some(release), Some(method)) = (s.available().cloned(), s.method.clone()) else {
                return;
            };
            s.phase = Phase::Downloading {
                received: 0,
                total: None,
            };
            s.restart_later = false;
            (release, method)
        };
        log::info!("update: installing {}", release.version);
        self.shared.cancel.store(false, Ordering::SeqCst);
        let shared = self.shared.clone();
        spawn("ferrosurf-update-install", move || {
            let report = |ev: InstallEvent| {
                shared.state.lock().apply_install(ev);
                shared.wake();
            };
            let r = ferrosurf_update::perform_install(
                &shared.endpoint,
                &release,
                &method,
                Platform::current(),
                &shared.cancel,
                report,
            );
            if let Err(e) = &r {
                log::warn!("update failed: {e}");
            }
            shared.state.lock().apply_install(InstallEvent::Done(r));
            shared.wake();
        });
    }

    /// Cancels a running download.
    pub fn cancel(&mut self) {
        if matches!(self.state().phase, Phase::Downloading { .. }) {
            log::info!("update: download cancelled");
            self.shared.cancel.store(true, Ordering::SeqCst);
        }
    }

    /// The banner's ×.
    pub fn dismiss(&mut self) {
        if self.state().dismiss() {
            self.save_in_background();
        }
    }

    /// "Buscar actualizaciones automáticamente".
    pub fn set_auto(&mut self, on: bool) {
        let allowed = {
            let mut s = self.state();
            if s.auto == on {
                return;
            }
            s.auto = on;
            s.allowed
        };
        self.next_check = (on && allowed)
            .then(|| Instant::now() + schedule::first_delay(schedule::random_unit()));
        self.save_in_background();
    }

    /// The installed binary and whether a restart into it is possible now.
    pub fn restart_target(&self) -> Option<PathBuf> {
        let s = self.state();
        if !matches!(s.phase, Phase::Ready { .. }) {
            return None;
        }
        ferrosurf_update::restart_target(s.method.as_ref(), s.exe.as_deref())
            .filter(|p| p.is_file())
    }

    /// Restarting failed: say so (the new version runs at the next start).
    pub fn restart_failed(&mut self, why: &str) {
        self.state().phase = Phase::Failed(format!(
            "no se pudo iniciar la nueva versión ({why}); se usará en el próximo arranque"
        ));
    }

    /// The release page (falls back to the releases list).
    pub fn release_page(&self) -> String {
        self.state().release_page()
    }

    /// The command shown for `cargo install` copies.
    pub fn cargo_command() -> String {
        ferrosurf_update::method::cargo_command()
    }

    fn save_in_background(&self) {
        let shared = self.shared.clone();
        spawn("ferrosurf-update-save", move || shared.save());
    }
}

fn spawn(name: &str, f: impl FnOnce() + Send + 'static) {
    if let Err(e) = std::thread::Builder::new().name(name.to_owned()).spawn(f) {
        log::error!("update: could not start a thread: {e}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_inert_updater_never_checks() {
        let mut u = Updater::default();
        assert!(!u.state().allowed);
        u.check_now();
        assert_eq!(u.state().status, ferrosurf_update::CheckStatus::Off);
        assert_eq!(u.state().phase, Phase::Idle);
        u.set_auto(true);
        u.tick();
        assert_eq!(u.next_check_at(), None);
        u.start_install();
        assert_eq!(u.state().phase, Phase::Idle);
        assert!(u.restart_target().is_none());
    }
}
