//! Bounded shutdown.
//!
//! Quitting happens in two phases:
//!
//! 1. FerroSurf's own state (session, settings, history, the MCP endpoint marker) is saved and
//!    the windows are destroyed (`App::quit`): a few milliseconds, and the window is gone.
//! 2. Servo shuts down (dropping the last `Servo` handle). Only then does its network thread write
//!    the cookie jar, HSTS list and auth cache to disk, so this phase is worth waiting for. But
//!    Servo waits, without a timeout, for every script thread to exit (upstream TODO in the
//!    constellation's `handle_exit`): a page or worker blocked in a synchronous XHR to a server
//!    that never answers kept the process alive forever after the window had closed.
//!
//! The [`Watchdog`] bounds phase 2: if Servo is not done within [`ENGINE_SHUTDOWN_DEADLINE`], the
//! process exits anyway (after starting a pending update restart). Everything FerroSurf owns was
//! persisted in phase 1, so only that last engine flush can be lost, and only when Servo is stuck.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::time::Duration;

/// How long Servo may take to shut down before the process exits without it. A normal shutdown
/// takes well under a second even with heavy tabs; the windows are already gone by then.
pub const ENGINE_SHUTDOWN_DEADLINE: Duration = Duration::from_secs(2);

/// Runs `on_expire` on its own thread unless disarmed (dropped) before `deadline`.
///
/// Exactly one side wins: either the watchdog fires, or the owner disarms it. When the watchdog
/// has already fired, dropping it parks the calling thread instead of returning, so the owner never
/// runs its normal epilogue (e.g. a second update restart) while `on_expire` is exiting the process.
pub struct Watchdog {
    claimed: Arc<AtomicBool>,
    /// Dropping the sender wakes the watchdog thread so it ends without firing.
    stop: Option<mpsc::Sender<()>>,
}

impl Watchdog {
    pub fn arm(deadline: Duration, on_expire: impl FnOnce() + Send + 'static) -> Self {
        let claimed = Arc::new(AtomicBool::new(false));
        let (stop, stopped) = mpsc::channel::<()>();
        let claim = claimed.clone();
        let spawned = std::thread::Builder::new()
            .name("ferrosurf-shutdown-watchdog".into())
            .spawn(move || {
                if let Err(RecvTimeoutError::Timeout) = stopped.recv_timeout(deadline)
                    && !claim.swap(true, Ordering::SeqCst)
                {
                    on_expire();
                }
            });
        if let Err(e) = spawned {
            log::error!("Could not start the shutdown watchdog: {e}");
        }
        Watchdog {
            claimed,
            stop: Some(stop),
        }
    }
}

impl Drop for Watchdog {
    fn drop(&mut self) {
        drop(self.stop.take());
        if self.claimed.swap(true, Ordering::SeqCst) {
            // The watchdog fired first and is ending the process: never race it.
            loop {
                std::thread::park();
            }
        }
    }
}

/// Ends the process after a stuck engine shutdown. The update restart (if any) is started first,
/// as `main` would have done after a clean exit.
pub fn force_exit(restart: Option<(std::path::PathBuf, Vec<String>)>) -> ! {
    log::warn!(
        "Servo did not shut down within {ENGINE_SHUTDOWN_DEADLINE:?}; exiting without waiting for it"
    );
    if let Some((target, args)) = restart {
        match ferrosurf_update::spawn_restart(&target, &args) {
            Ok(()) => log::info!("update: restarted into {}", target.display()),
            Err(e) => log::error!("update: could not start {}: {e}", target.display()),
        }
    }
    hard_exit(0)
}

/// Exits without running atexit handlers or C++ static destructors: with Servo's threads still
/// running, SpiderMonkey's destructors abort ("pthread_mutex_destroy failed") and the process
/// crashed with SIGSEGV instead of exiting.
#[cfg(unix)]
fn hard_exit(code: i32) -> ! {
    // SAFETY: `_exit` has no preconditions; it ends the process immediately.
    unsafe { libc::_exit(code) }
}

#[cfg(windows)]
fn hard_exit(code: i32) -> ! {
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, TerminateProcess};
    // SAFETY: the pseudo handle of the current process is always valid.
    unsafe {
        TerminateProcess(GetCurrentProcess(), code as u32);
    }
    std::process::exit(code)
}

#[cfg(not(any(unix, windows)))]
fn hard_exit(code: i32) -> ! {
    std::process::exit(code)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;
    use std::time::Instant;

    #[test]
    fn fires_after_the_deadline() {
        let (tx, rx) = mpsc::channel();
        let start = Instant::now();
        let dog = Watchdog::arm(Duration::from_millis(50), move || {
            let _ = tx.send(start.elapsed());
        });
        let elapsed = rx
            .recv_timeout(Duration::from_secs(5))
            .expect("watchdog fired");
        assert!(elapsed >= Duration::from_millis(50), "{elapsed:?}");
        // Dropping it now would park this thread forever: the watchdog already won.
        std::mem::forget(dog);
    }

    #[test]
    fn disarming_in_time_never_fires() {
        let fired = Arc::new(AtomicUsize::new(0));
        let f = fired.clone();
        let start = Instant::now();
        let dog = Watchdog::arm(Duration::from_millis(200), move || {
            f.fetch_add(1, Ordering::SeqCst);
        });
        drop(dog);
        // Dropping returns at once (no waiting for the deadline) ...
        assert!(start.elapsed() < Duration::from_millis(150));
        // ... and the callback never runs afterwards.
        std::thread::sleep(Duration::from_millis(400));
        assert_eq!(fired.load(Ordering::SeqCst), 0);
    }
}
