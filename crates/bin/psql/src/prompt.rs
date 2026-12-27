//! get_prompt (prompt.c): PROMPT1 to PROMPT3 with their % escapes. Text between
//! `HIDDEN` and `SHOWN` (%[ and %]) takes no room on the line.

use std::cell::Cell;

use pgclient::conninfo::DEFAULT_PGSOCKET_DIR;
use pgclient::{PgConn, TransactionStatus};

use crate::{connect, PsqlState};

pub const HIDDEN: u8 = 1;
pub const SHOWN: u8 = 2;

thread_local!(static PROMPT1_WIDTH: Cell<usize> = const { Cell::new(0) });

/// `name` is PROMPT1, 2 or 3, `state` what %R shows.
pub fn text(st: &PsqlState, name: &str, state: Option<char>) -> Vec<u8> {
    let template = st.vars.get(name.as_bytes()).cloned().unwrap_or_default();
    let conn = st.conn.as_ref();
    let connected = |key: &str| if conn.is_some() { connect::param(st, key).as_bytes().to_vec() } else { Vec::new() };
    let mut out = Vec::new();
    let mut rest = &template[..];
    while let Some((&c, behind)) = rest.split_first() {
        rest = behind;
        if c != b'%' {
            out.push(c);
            continue;
        }
        let Some((&c, behind)) = rest.split_first() else { break };
        rest = behind;
        // the text up to the next `end`, which goes with it
        let mut until = |end: u8| {
            let n = rest.iter().position(|&b| b == end).unwrap_or(rest.len());
            let inner = &rest[..n];
            rest = rest.get(n + 1..).unwrap_or_default();
            inner
        };
        match c {
            b'/' => out.extend(connected("dbname")),
            b'~' => {
                let db = connected("dbname");
                let home = db == connected("user") || std::env::var("PGDATABASE").is_ok_and(|v| v.as_bytes() == db);
                out.extend(if home && conn.is_some() { b"~".to_vec() } else { db });
            }
            b'w' => out.resize(out.len() + PROMPT1_WIDTH.get(), b' '),
            b'M' | b'm' => {
                let host = conn.map(|c| c.senderinfo().0);
                out.extend(match host.as_deref() {
                    None => String::new(),
                    Some("" | DEFAULT_PGSOCKET_DIR) => "[local]".into(),
                    Some(h) if h.starts_with(['/', '@']) => if c == b'm' { "[local]".into() } else { format!("[local:{h}]") },
                    Some(h) if c == b'm' => h.split('.').next().unwrap_or_default().into(),
                    Some(h) => h.into(),
                }.into_bytes());
            }
            b'>' => out.extend(conn.map(|c| c.senderinfo().1.to_string()).unwrap_or_default().into_bytes()),
            b'n' => {
                let session = conn.and_then(|c| c.parameter_status("session_authorization")).map(|u| u.as_bytes().to_vec());
                out.extend(session.unwrap_or_else(|| connected("user")));
            }
            b's' => out.extend(st.vars.get(&b"SERVICE"[..]).cloned().unwrap_or_default()),
            b'p' => out.extend(conn.map(PgConn::backend_pid).filter(|&p| p != 0).map(|p| p.to_string()).unwrap_or_default().into_bytes()),
            b'P' if conn.is_some() => out.extend(b"off"),
            b'P' | b'?' => {}
            b'0'..=b'7' => {
                let mut code = u32::from(c - b'0');
                while let Some((&d @ b'0'..=b'7', behind)) = rest.split_first() {
                    code = code.wrapping_mul(8) + u32::from(d - b'0');
                    rest = behind;
                }
                out.extend(Some(code as u8).filter(|&b| b != 0));
            }
            b'R' => out.extend(state.map(|s| s as u8)),
            b'x' => match conn.map(PgConn::transaction_status) {
                None | Some(TransactionStatus::Unknown) => out.push(b'?'),
                Some(TransactionStatus::Idle) => {}
                Some(TransactionStatus::Active | TransactionStatus::InTrans) => out.push(b'*'),
                Some(TransactionStatus::InError) => out.push(b'!'),
            },
            b'l' => out.extend(st.stmt_line.to_string().into_bytes()),
            b'#' => out.push(if conn.and_then(|c| c.parameter_status("is_superuser")) == Some("on") { b'#' } else { b'>' }),
            b'`' => out.extend(first_line_of(until(b'`'))),
            b':' => out.extend(st.vars.get(until(b':')).cloned().unwrap_or_default()),
            b'[' => out.push(HIDDEN),
            b']' => out.push(SHOWN),
            c => out.push(c),
        }
    }
    if name == "PROMPT1" {
        let last = visible(&out).rsplit(|&b| b == b'\n').next().map_or(0, |l| {
            l.utf8_chunks().map(|c| c.valid().chars().filter(|c| !c.is_control()).count()).sum()
        });
        PROMPT1_WIDTH.set(last);
    }
    out
}

/// What of a prompt takes room.
fn visible(prompt: &[u8]) -> Vec<u8> {
    let mut shown = true;
    let mut out = prompt.to_vec();
    out.retain(|&b| {
        shown = match b {
            HIDDEN => false,
            SHOWN => true,
            _ => return shown,
        };
        false
    });
    out
}

/// A prompt as a terminal without line editing gets it.
pub fn plain(prompt: &[u8]) -> Vec<u8> {
    prompt.iter().copied().filter(|b| !matches!(*b, HIDDEN | SHOWN)).collect()
}

/// The first line a shell command prints.
fn first_line_of(command: &[u8]) -> Vec<u8> {
    // SAFETY: on Unix and WASI an argument is any bytes.
    let command = unsafe { std::ffi::OsStr::from_encoded_bytes_unchecked(command) };
    let shell = std::process::Command::new("/bin/sh").arg("-c").arg(command).stdin(std::process::Stdio::inherit())
        .stderr(std::process::Stdio::inherit()).output();
    let out = shell.map(|o| o.stdout).unwrap_or_default();
    out.split(|b| matches!(b, b'\n' | b'\r')).next().unwrap_or_default().to_vec()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hidden_text_takes_no_room() {
        let prompt = b"\x01\x1b[1m\x02db\x01\x1b[0m\x02=# ";
        assert_eq!(visible(prompt), b"db=# ");
        assert_eq!(plain(prompt), b"\x1b[1mdb\x1b[0m=# ");
    }
}
