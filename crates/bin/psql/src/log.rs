//! common/logging.c as psql sets it up: messages on stderr, headed by the
//! program and "error: " for the options and `-f`, by the script's name and
//! line inside a file, and by nothing on standard input and for `-c`.

use std::cell::RefCell;
use std::io::Write;

struct Locus {
    progname: String,
    /// PG_LOG_FLAG_TERSE.
    terse: bool,
    /// pset.inputfile and pset.lineno.
    file: Option<Vec<u8>>,
    line: u64,
}

thread_local!(static LOCUS: RefCell<Locus> =
    const { RefCell::new(Locus { progname: String::new(), terse: false, file: None, line: 0 }) });

pub fn init(progname: &str) {
    LOCUS.with_borrow_mut(|l| l.progname = progname.to_string());
}

pub fn set_terse(terse: bool) {
    LOCUS.with_borrow_mut(|l| l.terse = terse);
}

/// Sets the script's name and returns the one before.
pub fn set_file(file: Option<Vec<u8>>) -> Option<Vec<u8>> {
    LOCUS.with_borrow_mut(|l| {
        l.terse = file.is_none();
        std::mem::replace(&mut l.file, file)
    })
}

pub fn set_line(line: u64) -> u64 {
    LOCUS.with_borrow_mut(|l| std::mem::replace(&mut l.line, line))
}

/// Counts one more line and returns its number.
pub fn next_line() -> u64 {
    LOCUS.with_borrow_mut(|l| {
        l.line += 1;
        l.line
    })
}

/// pg_log_generic_v. `label` is "error: " and the like.
fn log(label: &str, message: &[u8]) {
    let _ = std::io::stdout().flush();
    let mut out = Vec::new();
    LOCUS.with_borrow(|l| {
        if !l.terse {
            out.extend_from_slice(l.progname.as_bytes());
            out.push(b':');
        }
        if let Some(file) = &l.file {
            out.extend_from_slice(file);
            out.push(b':');
            if l.line > 0 {
                out.extend_from_slice(format!("{}:", l.line).as_bytes());
            }
        }
        if !out.is_empty() {
            out.push(b' ');
        }
        if !l.terse {
            out.extend_from_slice(label.as_bytes());
        }
    });
    out.extend_from_slice(message.strip_suffix(b"\n").unwrap_or(message));
    out.push(b'\n');
    let _ = std::io::stderr().write_all(&out);
}

pub fn error(message: impl AsRef<[u8]>) {
    log("error: ", message.as_ref());
}

pub fn warning(message: impl AsRef<[u8]>) {
    log("warning: ", message.as_ref());
}

pub fn hint(message: impl AsRef<[u8]>) {
    log("hint: ", message.as_ref());
}

/// For text with a severity of its own: what the server says.
pub fn info(message: impl AsRef<[u8]>) {
    log("", message.as_ref());
}
