//! fe_utils/cancel.c: Ctrl-C cancels the running query instead of ending psql.
//!
//! C sends the request from the signal handler. Here a thread waits for
//! SIGINT, which every other thread blocks, so the request goes over a
//! connection as encrypted as the session's.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;

use pgclient::{CancelTarget, PgConn};

/// cancelConn: the connection whose query runs.
static RUNNING: Mutex<Option<CancelTarget>> = Mutex::new(None);
/// cancel_pressed.
static PRESSED: AtomicBool = AtomicBool::new(false);

#[cfg(unix)]
const TIMEOUT_MS: i64 = 30_000;

pub fn pressed() -> bool {
    PRESSED.load(Ordering::Relaxed)
}

pub fn clear() {
    PRESSED.store(false, Ordering::Relaxed);
}

/// SetCancelConn; the drop is ResetCancelConn, which waits for a request that
/// is under way, so that it cannot meet the next query.
pub struct Cancellable(());

impl Cancellable {
    pub fn new(conn: &PgConn) -> Cancellable {
        *RUNNING.lock().unwrap_or_else(|e| e.into_inner()) = Some(conn.cancel_target());
        Cancellable(())
    }
}

impl Drop for Cancellable {
    fn drop(&mut self) {
        *RUNNING.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }
}

/// psql_setup_cancel_handler: from here on SIGINT no longer ends the process.
#[cfg(unix)]
pub fn setup() {
    // SAFETY: a signal set is plain data that sigemptyset fills; the threads
    // to come inherit this one's mask.
    let set = unsafe {
        let mut set: libc::sigset_t = std::mem::zeroed();
        libc::sigemptyset(&mut set);
        libc::sigaddset(&mut set, libc::SIGINT);
        libc::pthread_sigmask(libc::SIG_BLOCK, &set, std::ptr::null_mut());
        set
    };
    std::thread::spawn(move || loop {
        let mut signal = 0;
        // SAFETY: both point to live values of this thread.
        if unsafe { libc::sigwait(&set, &mut signal) } != 0 {
            continue;
        }
        PRESSED.store(true, Ordering::Relaxed);
        let running = RUNNING.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(target) = &*running {
            match target.cancel(TIMEOUT_MS) {
                Ok(None) => eprintln!("Cancel request sent"),
                Ok(Some(e)) => eprintln!("Could not send cancel request: {e}"),
                Err(e) => eprintln!("Could not send cancel request: {e:?}"),
            }
        }
    });
}

#[cfg(not(unix))]
pub fn setup() {}

/// Waits for input on `fd`; false = Ctrl-C came first.
#[cfg(unix)]
pub fn wait_input(fd: i32) -> bool {
    loop {
        if pressed() {
            return false;
        }
        let mut p = libc::pollfd { fd, events: libc::POLLIN, revents: 0 };
        // SAFETY: p is one valid pollfd.
        if unsafe { libc::poll(&mut p, 1, 100) } != 0 {
            return true; // input, its end, or an error the read will tell
        }
    }
}

#[cfg(not(unix))]
pub fn wait_input(_fd: i32) -> bool {
    true
}
