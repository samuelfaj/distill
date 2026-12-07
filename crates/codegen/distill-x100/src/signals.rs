// Modified for Distill by Samuel Fajreldines, 2026.
//! Cleanup that must run when a command is interrupted (Ctrl-C, SIGTERM,
//! SIGHUP) or panics, as the upstream tool's `process.on('SIGINT')` handlers
//! do: kill the children a command started and remove its temporary folders.
//! The workspace builds with `panic = "abort"`, so `Drop` alone never runs
//! on a panic; under abort the panic hook runs the same cleanups first. Under
//! unwind (test builds) a panic ends only its own thread and `Drop` runs, so
//! no hook is installed: it would kill the children of every other thread.
//!
//! Handlers are installed only by the standalone `100x` command, in
//! `cli::main`. Library code that runs inside the Distill TUI or a session
//! (extraction, the harness) registers cleanups and never turns the host's
//! signals into an exit.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, Once};

type Cleanup = Box<dyn Fn() + Send>;

static CLEANUPS: Mutex<BTreeMap<u64, Cleanup>> = Mutex::new(BTreeMap::new());
static NEXT: AtomicU64 = AtomicU64::new(1);
static INSTALL: Once = Once::new();

/// Removes its cleanup when dropped, after the work finished normally.
#[must_use = "the cleanup is removed as soon as the guard is dropped"]
pub struct Guard(u64);

impl Drop for Guard {
    fn drop(&mut self) {
        if let Ok(mut cleanups) = CLEANUPS.lock() {
            cleanups.remove(&self.0);
        }
    }
}

/// Installs the signal thread and the panic hook. Only the standalone `100x`
/// command calls this: a library that runs inside a long-lived host process
/// must never turn its signals into an exit.
pub fn install_handlers() {
    install();
}

/// Registers `cleanup` to run if the process is interrupted or panics before
/// the returned guard is dropped. It installs no handler: `install_handlers`
/// does, once, at the top of the standalone command.
pub fn on_interrupt(cleanup: impl Fn() + Send + 'static) -> Guard {
    let id = NEXT.fetch_add(1, Ordering::Relaxed);
    if let Ok(mut cleanups) = CLEANUPS.lock() {
        cleanups.insert(id, Box::new(cleanup));
    }
    Guard(id)
}

/// Runs every registered cleanup once, newest first, so a command's children
/// die before the folders they work in are removed. A cleanup that is still
/// running in another thread (the lock is held) is skipped rather than waited on.
fn run_all() {
    let taken = match CLEANUPS.try_lock() {
        Ok(mut cleanups) => std::mem::take(&mut *cleanups),
        Err(_) => return,
    };
    for cleanup in taken.values().rev() {
        cleanup();
    }
}

fn install() {
    INSTALL.call_once(|| {
        #[cfg(panic = "abort")]
        {
            let previous = std::panic::take_hook();
            std::panic::set_hook(Box::new(move |info| {
                run_all();
                previous(info);
            }));
        }
        #[cfg(unix)]
        {
            use signal_hook::consts::{SIGHUP, SIGINT, SIGTERM};
            if let Ok(mut signals) = signal_hook::iterator::Signals::new([SIGINT, SIGTERM, SIGHUP])
            {
                std::thread::spawn(move || {
                    if let Some(signal) = signals.forever().next() {
                        run_all();
                        // The shell convention: 128 plus the signal number.
                        std::process::exit(128 + signal);
                    }
                });
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::AtomicUsize;
    use std::sync::{MutexGuard, PoisonError};

    /// `run_all` drains every cleanup in the process, so tests that call it
    /// must not run at the same time.
    static SERIAL: Mutex<()> = Mutex::new(());

    fn serial() -> MutexGuard<'static, ()> {
        SERIAL.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn handlers_installed() -> bool {
        INSTALL.is_completed()
    }

    #[test]
    fn a_dropped_guard_removes_its_cleanup_and_run_all_runs_the_rest_once() {
        let _serial = serial();
        let count = Arc::new(AtomicUsize::new(0));
        let kept = {
            let count = Arc::clone(&count);
            on_interrupt(move || {
                count.fetch_add(1, Ordering::SeqCst);
            })
        };
        let dropped = {
            let count = Arc::clone(&count);
            on_interrupt(move || {
                count.fetch_add(10, Ordering::SeqCst);
            })
        };
        drop(dropped);
        run_all();
        run_all();
        assert_eq!(count.load(Ordering::SeqCst), 1);
        drop(kept);
    }

    #[test]
    fn registering_a_cleanup_installs_no_handlers_and_install_handlers_does() {
        let _serial = serial();
        assert!(!handlers_installed());
        let guard = on_interrupt(|| {});
        assert!(
            !handlers_installed(),
            "registering a cleanup must not install signal handlers"
        );
        drop(guard);
        install_handlers();
        assert!(handlers_installed());
    }

    #[test]
    fn cleanups_run_in_reverse_registration_order() {
        let _serial = serial();
        let order = Arc::new(std::sync::Mutex::new(Vec::new()));
        let first = {
            let order = Arc::clone(&order);
            on_interrupt(move || order.lock().expect("order").push("first"))
        };
        let second = {
            let order = Arc::clone(&order);
            on_interrupt(move || order.lock().expect("order").push("second"))
        };
        run_all();
        assert_eq!(*order.lock().expect("order"), vec!["second", "first"]);
        drop((first, second));
    }
}
