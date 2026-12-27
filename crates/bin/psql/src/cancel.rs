//! fe_utils/cancel.c: Ctrl-C cancels the running query instead of ending psql.
//!
//! C sends the request from the signal handler. Here the handler, which runs on
//! the main thread, only notes the signal and wakes a thread that sends it, so
//! the request goes over a connection as encrypted as the session's. A read
//! the main thread waits in ends with it, as in C, where the handler jumps out.

use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::sync::Mutex;

use pgclient::{CancelTarget, PgConn};

/// cancelConn: the connection whose query runs.
static RUNNING: Mutex<Option<CancelTarget>> = Mutex::new(None);
/// cancel_pressed.
static PRESSED: AtomicBool = AtomicBool::new(false);
/// A connection is being made, which no server can be asked to cancel.
static CONNECTING: AtomicBool = AtomicBool::new(false);
/// Where the handler wakes the thread that sends requests.
#[cfg(unix)]
static WAKE: AtomicI32 = AtomicI32::new(-1);

#[cfg(unix)]
const TIMEOUT_MS: i64 = 30_000;

pub fn pressed() -> bool {
    PRESSED.load(Ordering::Relaxed)
}

pub fn clear() {
    PRESSED.store(false, Ordering::Relaxed);
}

/// Runs `read`, a wait for input that only a Ctrl-C of its own ends, not one
/// left over from an earlier command (C's sigint_interrupt_jmp).
pub fn fresh<T>(read: impl FnOnce() -> T) -> T {
    let before = PRESSED.swap(false, Ordering::Relaxed);
    let done = read();
    PRESSED.fetch_or(before, Ordering::Relaxed);
    done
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

/// Runs `connect`, which Ctrl-C ends (wait_until_connected).
pub fn connecting<T>(connect: impl FnOnce() -> T) -> T {
    CONNECTING.store(true, Ordering::Relaxed);
    let done = connect();
    CONNECTING.store(false, Ordering::Relaxed);
    done
}

#[cfg(unix)]
extern "C" fn on_sigint(_: libc::c_int) {
    PRESSED.store(true, Ordering::Relaxed);
    // SAFETY: write is async-signal-safe; the pipe stays open.
    unsafe { libc::write(WAKE.load(Ordering::Relaxed), b"!".as_ptr().cast(), 1) };
}

/// psql_setup_cancel_handler: from here on SIGINT no longer ends the process.
#[cfg(unix)]
pub fn setup() {
    pgclient::set_give_up(|| CONNECTING.load(Ordering::Relaxed) && pressed());
    let mut ends = [0; 2];
    // SAFETY: plain system calls on values of this frame. The thread is started
    // with SIGINT blocked, which it keeps: the main thread takes the signal.
    // Without SA_RESTART a read it waits in ends.
    let wake = unsafe {
        if libc::pipe(ends.as_mut_ptr()) != 0 {
            return;
        }
        for end in ends {
            libc::fcntl(end, libc::F_SETFD, libc::FD_CLOEXEC);
        }
        WAKE.store(ends[1], Ordering::Relaxed);
        let mut action: libc::sigaction = std::mem::zeroed();
        action.sa_sigaction = on_sigint as extern "C" fn(libc::c_int) as usize;
        libc::sigemptyset(&mut action.sa_mask);
        libc::sigaddset(&mut action.sa_mask, libc::SIGINT);
        libc::pthread_sigmask(libc::SIG_BLOCK, &action.sa_mask, std::ptr::null_mut());
        libc::sigaction(libc::SIGINT, &action, std::ptr::null_mut());
        ends[0]
    };
    std::thread::spawn(move || loop {
        let mut byte = 0u8;
        // SAFETY: one byte into a value of this thread.
        if unsafe { libc::read(wake, (&raw mut byte).cast(), 1) } != 1 {
            continue;
        }
        let running = RUNNING.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(target) = &*running {
            match target.cancel(TIMEOUT_MS) {
                Ok(None) => eprintln!("Cancel request sent"),
                Ok(Some(e)) => eprintln!("Could not send cancel request: {e}"),
                Err(e) => eprintln!("Could not send cancel request: {e:?}"),
            }
        }
    });
    // SAFETY: as above, for this thread alone.
    unsafe {
        let mut set: libc::sigset_t = std::mem::zeroed();
        libc::sigemptyset(&mut set);
        libc::sigaddset(&mut set, libc::SIGINT);
        libc::pthread_sigmask(libc::SIG_UNBLOCK, &set, std::ptr::null_mut());
    }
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
        let ready = unsafe { libc::poll(&mut p, 1, 100) };
        // a signal is no input: the read would wait on, and take the line typed next
        if ready > 0 || ready < 0 && std::io::Error::last_os_error().kind() != std::io::ErrorKind::Interrupted {
            return true; // input, its end, or an error the read will tell
        }
    }
}

#[cfg(not(unix))]
pub fn wait_input(_fd: i32) -> bool {
    true
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn ctrl_c_ends_a_wait_before_the_next_line_is_read() {
        setup();
        let mut ends = [0; 2];
        // SAFETY: plain system calls on values of this frame.
        let me = unsafe {
            assert_eq!(libc::pipe(ends.as_mut_ptr()), 0);
            libc::pthread_self() as usize
        };
        let typed = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(30));
            // SAFETY: the test's thread waits for this one; the pipe is open.
            unsafe {
                libc::pthread_kill(me as libc::pthread_t, libc::SIGINT);
                std::thread::sleep(std::time::Duration::from_millis(300));
                libc::write(ends[1], b"begin;\n".as_ptr().cast(), 7);
            }
        });
        assert!(!wait_input(ends[0]), "the signal, not the line typed after it");
        clear();
        typed.join().unwrap();
    }
}
