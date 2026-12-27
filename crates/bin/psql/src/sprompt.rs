//! simple_prompt (src/common/sprompt.c), as psql asks for a password.

use std::cell::RefCell;
use std::fs::OpenOptions;
use std::io::Write;
use std::os::fd::AsRawFd;

use crate::cancel;
use crate::input::Input;

/// A line typed at /dev/tty without echo; without a terminal the prompt goes
/// to stderr and the answer is `stdin`'s next line. None: Ctrl-C.
pub fn password(prompt: &str, stdin: &RefCell<Input>) -> Option<Vec<u8>> {
    let tty = OpenOptions::new()
        .write(true)
        .open("/dev/tty")
        .and_then(|out| Ok((out, Input::open(b"/dev/tty")?)));
    match tty {
        Ok((mut out, mut input)) => ask(prompt, out.as_raw_fd(), &mut out, &mut input),
        Err(_) => ask(prompt, 0, &mut std::io::stderr(), &mut stdin.borrow_mut()),
    }
}

fn ask(prompt: &str, fd: i32, out: &mut dyn Write, input: &mut Input) -> Option<Vec<u8>> {
    let mut line = without_echo(fd, || {
        let _ = out.write_all(prompt.as_bytes());
        let _ = out.flush();
        // On a terminal the poll is for a whole line; `input` holds none yet.
        (fd == 0 || cancel::wait_input(fd)).then(|| input.line().ok().flatten().unwrap_or_default())
    });
    let _ = out.write_all(b"\n");
    while line.as_ref().is_some_and(|l| l.last() == Some(&b'\r')) {
        line.as_mut()?.pop();
    }
    line
}

#[cfg(unix)]
fn without_echo<T>(fd: i32, read: impl FnOnce() -> T) -> T {
    // SAFETY: termios is plain data, and only used once tcgetattr filled it.
    let mut term: libc::termios = unsafe { std::mem::zeroed() };
    let is_tty = unsafe { libc::tcgetattr(fd, &mut term) } == 0;
    let set = |t: &libc::termios| {
        if is_tty {
            // SAFETY: t is a terminal state tcgetattr returned.
            unsafe { libc::tcsetattr(fd, libc::TCSAFLUSH, t) };
        }
    };
    let mut silent = term;
    silent.c_lflag &= !libc::ECHO;
    set(&silent);
    let line = read();
    set(&term);
    line
}

#[cfg(not(unix))]
fn without_echo<T>(_fd: i32, read: impl FnOnce() -> T) -> T {
    read()
}
