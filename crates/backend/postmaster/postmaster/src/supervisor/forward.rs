use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};

pub(super) static CHILD_PID: AtomicI32 = AtomicI32::new(0);
/// No generation follows a crash after a stop.
pub(super) static STOPPING: AtomicBool = AtomicBool::new(false);

pub(super) extern "C" fn forward_signal(sig: libc::c_int) {
    if matches!(sig, libc::SIGTERM | libc::SIGINT | libc::SIGQUIT) {
        STOPPING.store(true, Ordering::Release);
    }
    let pid = CHILD_PID.load(Ordering::Acquire);
    if pid > 0 {
        // SAFETY: a system call.
        unsafe { libc::kill(pid, sig) };
    }
}
