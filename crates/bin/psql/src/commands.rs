//! Meta-command (backslash command) parsing and execution, mirroring psql's
//! command.c semantics for the increment-1 command set:
//!   \q \c[onnect] \conninfo \l \d \dt \di \dv \ds \df \dn \? \timing \x \a \t
//!   \echo \i \set \unset \restrict \unrestrict \if \elif \else \endif \r
//! A name psql does not know gets its "invalid command" error. A command psql
//! has and this port lacks ends the script that uses it (`unsupported`).

use std::io::Write;

use crate::lexer::{OptionKind, Scanner};
use crate::{conditional, connect, describe, expand_tilde, help, log, mainloop, print, put, widen, PsqlState};

/// backslashResult, as far as this port's commands go.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Outcome {
    Skip,
    Terminate,
    Error,
}

impl From<bool> for Outcome {
    fn from(ok: bool) -> Self {
        if ok {
            Outcome::Skip
        } else {
            Outcome::Error
        }
    }
}

/// HandleSlashCmds: `scan` stands behind the backslash; on return it stands
/// behind the command, or at the line's end after a failed one.
pub fn handle_slash(st: &mut PsqlState, scan: &mut Scanner, query: &mut Vec<u8>) -> Outcome {
    let cmd = scan.slash_command();
    let outcome = if st.restrict_key.is_some() && cmd != b"unrestrict" {
        log::error("backslash commands are restricted; only \\unrestrict is allowed");
        Outcome::Error
    } else if st.evaluates(&cmd) && cmd != b"unrestrict" && scan.backquote_ahead() {
        unsupported(st, &[b"\\", &cmd[..], b": a command in backquotes"].concat());
        Outcome::Error
    } else {
        exec_command(st, &cmd, scan, query)
    };
    if st.unsupported {
        query.clear(); // C would have done something with it
        scan.reset();
        if matches!(&cmd[..], b"if" | b"elif") {
            conditional::undecided(st, &cmd, scan);
        }
    }
    if st.unsupported && st.in_psqlrc {
        // C runs what stands behind it on the line.
        st.unsupported = false;
        st.ignoring(scan, |st, scan| {
            whole_line_argument(st, &cmd, scan);
            while option(st, scan, OptionKind::Normal, false).is_some() {}
        });
        scan.slash_command_end();
        return Outcome::Skip;
    }
    if outcome == Outcome::Error {
        // Throw away the rest of the line: a command after the failed one
        // must not run.
        while option(st, scan, OptionKind::WholeLine, false).is_some() {}
    } else {
        // They are not evaluated.
        let active = st.branch_active();
        st.ignoring(scan, |st, scan| {
            while let Some(arg) = option(st, scan, OptionKind::Normal, false) {
                if active {
                    log::warning([b"\\", &cmd[..], b": extra argument \"", &arg, b"\" ignored"].concat());
                }
            }
        });
    }
    scan.slash_command_end();
    let _ = std::io::stdout().flush();
    outcome
}

/// A script written for C's psql uses what this port lacks. Going on without
/// it could do damage (`\copy t to 'backup'` and then `truncate t`), so the
/// script ends there with status 3, whatever ON_ERROR_STOP says, and so does
/// one whose psqlrc uses it; an interactive user is told.
pub fn unsupported(st: &mut PsqlState, what: &[u8]) {
    log::error([what, b" is not supported by this psql"].concat());
    st.unsupported = true;
}

/// Whether C's psql has backslash command `cmd` (command.c exec_command).
fn known_to_c(cmd: &[u8]) -> bool {
    const REST: &str = " ! ? C H T a bind bind_named c cd close_prepared connect conninfo copy copyright crosstabview e \
        echo edit ef elif else encoding endif endpipeline errverbose ev f flush flushrequest g gdesc getenv \
        getresults gexec gset gx h help html i if include include_relative ir l l+ l+x list list+ list+x listx \
        listx+ lx lx+ o out p parse password print prompt pset q qecho quit r reset restrict s sendpipeline set \
        setenv sf sf+ startpipeline sv sv+ syncpipeline t timing unrestrict unset w warn watch write x z zS zSx \
        zx zxS ";
    !cmd.contains(&b' ') && (cmd.starts_with(b"d") || cmd.starts_with(b"lo_") || REST.split_ascii_whitespace().any(|c| c.as_bytes() == cmd))
}

pub fn option(st: &PsqlState, scan: &mut Scanner, kind: OptionKind, semicolon: bool) -> Option<Vec<u8>> {
    scan.slash_option(kind, semicolon, &|name, quote| st.variable(name, quote)).map(|(text, _)| text)
}

fn on_off(b: bool) -> &'static str {
    if b {
        "on"
    } else {
        "off"
    }
}

/// ParseVariableBool: any unambiguous beginning of true, false, yes, no, on
/// and off, or 1 and 0.
pub fn bool_word(value: &[u8]) -> Option<bool> {
    let begins = |word: &str, at_least: usize| {
        value.len() >= at_least
            && word.as_bytes().get(..value.len()).is_some_and(|w| w.eq_ignore_ascii_case(value))
    };
    if begins("true", 1) || begins("yes", 1) || begins("on", 2) || value == b"1" {
        Some(true)
    } else if begins("false", 1) || begins("no", 1) || begins("off", 2) || value == b"0" {
        Some(false)
    } else {
        None
    }
}

/// The same; anything else is reported.
pub fn parse_bool(value: &[u8], name: &str) -> Option<bool> {
    let on = bool_word(value);
    if on.is_none() {
        let shown = [b"unrecognized value \"", value, b"\" for \"", name.as_bytes(), b"\": Boolean expected"];
        log::error(shown.concat());
    }
    on
}

/// PsqlVarEnumError.
pub fn not_among(name: &str, value: &[u8], words: &str) {
    let shown = [b"unrecognized value \"", value, b"\" for \"", name.as_bytes(), b"\"\nAvailable values are: ", words.as_bytes(), b"."];
    log::error(shown.concat());
}

/// A switch without an argument is thrown, with one it is set.
fn switch(arg: Option<Vec<u8>>, name: &str, now: &mut bool) -> bool {
    match arg {
        None => *now = !*now,
        Some(v) => match parse_bool(&v, name) {
            Some(b) => *now = b,
            None => return false,
        },
    }
    true
}

/// A command in a branch that is not taken: only its arguments are passed
/// over, as far as each command takes them.
fn ignore_command(st: &PsqlState, cmd: &[u8], scan: &mut Scanner) -> Outcome {
    if st.interactive {
        log::warning([b"\\", cmd, b" command ignored; use \\endif or Ctrl-C to exit current \\if block"].concat());
    }
    whole_line_argument(st, cmd, scan);
    Outcome::Skip
}

/// Passes over the argument of a command that takes the rest of its line.
fn whole_line_argument(st: &PsqlState, cmd: &[u8], scan: &mut Scanner) {
    let whole_line = match cmd {
        b"!" | b"copy" | b"h" | b"help" | b"ef" | b"ev" | b"sf" | b"sf+" | b"sv" | b"sv+" | b"unrestrict" => true,
        // OT_FILEPIPE: a pipe's command is the rest of the line; process_command_g_options stand before \g's.
        b"g" | b"gx" => {
            if scan.at(b'(') {
                while option(st, scan, OptionKind::Normal, false).is_some_and(|o| !o.ends_with(b")")) {}
            }
            scan.at(b'|')
        }
        b"o" | b"out" | b"w" | b"write" => scan.at(b'|'),
        _ => false,
    };
    if whole_line {
        option(st, scan, OptionKind::WholeLine, false);
    }
}

fn exec_command(st: &mut PsqlState, cmd: &[u8], scan: &mut Scanner, query: &mut Vec<u8>) -> Outcome {
    use OptionKind::{Normal, WholeLine};
    let missing = || {
        log::error([b"\\", cmd, b": missing required argument"].concat());
        Outcome::Error
    };
    if let Some(ok) = conditional::command(st, cmd, scan, query) {
        return ok.into();
    }
    if !st.branch_active() && known_to_c(cmd) {
        return ignore_command(st, cmd, scan);
    }
    match cmd {
        b"q" | b"quit" => return Outcome::Terminate,
        b"r" | b"reset" => {
            query.clear();
            scan.reset();
            if !st.quiet {
                println!("Query buffer reset (cleared).");
            }
        }
        b"x" => {
            // do_pset's "expanded": on, off, or auto.
            let arg = option(st, scan, Normal, true);
            let now = st.popt.expanded || st.popt.auto;
            (st.popt.expanded, st.popt.auto) = match arg.as_deref() {
                None => (!now, false),
                Some(v) if v.eq_ignore_ascii_case(b"auto") => (false, true),
                Some(v) => match bool_word(v) {
                    Some(on) => (on, false),
                    None => {
                        not_among("expanded", v, "on, off, auto");
                        return Outcome::Error;
                    }
                },
            };
            if st.quiet {
            } else if st.popt.auto {
                println!("Expanded display is used automatically.");
            } else {
                println!("Expanded display is {}.", on_off(st.popt.expanded));
            }
        }
        b"a" => {
            st.popt.format = if st.popt.format == print::FORMAT_ALIGNED {
                print::FORMAT_UNALIGNED
            } else {
                print::FORMAT_ALIGNED
            };
            if !st.quiet {
                if st.popt.format == print::FORMAT_ALIGNED {
                    println!("Output format is aligned.");
                } else {
                    println!("Output format is unaligned.");
                }
            }
        }
        b"t" => {
            let arg = option(st, scan, Normal, true);
            let thrown = arg.is_none();
            if !switch(arg, "tuples_only", &mut st.popt.tuples_only) {
                return Outcome::Error;
            }
            // do_pset says nothing when it was given a value (command.c:5260).
            if thrown && !st.quiet {
                println!("Tuples only is {}.", on_off(st.popt.tuples_only));
            }
        }
        b"timing" => {
            let ok = switch(option(st, scan, Normal, false), "\\timing", &mut st.timing);
            if !st.quiet {
                println!("Timing is {}.", on_off(st.timing));
            }
            return ok.into();
        }
        b"echo" => {
            // \echo [-n] args...
            let mut items = Vec::new();
            let mut newline: &[u8] = b"\n";
            while let Some((item, quoted)) = scan.slash_option(Normal, false, &|n, q| st.variable(n, q)) {
                if items.is_empty() && !newline.is_empty() && !quoted && item == b"-n" {
                    newline = b"";
                } else {
                    items.push(item);
                }
            }
            put([items.join(&b' '), newline.to_vec()].concat());
        }
        b"set" => {
            let Some(name) = option(st, scan, Normal, false) else {
                for (name, value) in &st.vars {
                    put([name, &b" = '"[..], value, b"'\n"].concat());
                }
                return Outcome::Skip;
            };
            let mut value = Vec::new();
            while let Some(more) = option(st, scan, Normal, false) {
                value.extend_from_slice(&more);
            }
            return st.set_variable(name, Some(value)).into();
        }
        b"unset" => {
            return match option(st, scan, Normal, false) {
                None => missing(),
                Some(name) => st.set_variable(name, None).into(),
            }
        }
        b"i" | b"include" => {
            return match option(st, scan, Normal, true) {
                None => missing(),
                Some(name) => (mainloop::process_file(st, Some(&expand_tilde(name))) == 0).into(),
            }
        }
        b"restrict" => {
            // The argument may be expanded: in restricted mode this command
            // is refused before it is read.
            match option(st, scan, Normal, true).filter(|key| !key.is_empty()) {
                None => return missing(),
                key => st.restrict_key = key,
            }
        }
        b"unrestrict" => {
            // Taken as it stands, so that nothing the key's place holds is
            // evaluated.
            let given = match option(st, scan, WholeLine, true).filter(|key| !key.is_empty()) {
                None => return missing(),
                given => given,
            };
            if st.restrict_key.is_none() {
                log::error("\\unrestrict: not currently in restricted mode");
                return Outcome::Error;
            }
            if given != st.restrict_key {
                log::error("\\unrestrict: wrong key");
                return Outcome::Error;
            }
            st.restrict_key = None;
        }
        b"?" => {
            let _ = option(st, scan, Normal, false);
            let db = st.conn.is_some().then(|| connect::param(st, "dbname"));
            print!("{}", help::slash_usage(db));
        }
        b"conninfo" => describe::conninfo(st),
        b"c" | b"connect" => return connect_command(st, scan).into(),
        b"l" | b"list" | b"l+" | b"list+" => {
            let pattern = option(st, scan, Normal, true);
            return describe::list_databases(st, pattern.as_deref(), cmd.ends_with(b"+")).is_ok().into();
        }
        b"d" | b"d+" | b"dt" | b"dt+" | b"di" | b"di+" | b"dv" | b"dv+" | b"ds" | b"ds+" | b"dn" | b"dn+"
        | b"df" | b"df+" => {
            let pattern = option(st, scan, Normal, true);
            let pattern = pattern.as_deref();
            let plus = cmd.ends_with(b"+");
            let done = match cmd.strip_suffix(b"+").unwrap_or(cmd) {
                b"d" => describe::d_command(st, pattern, plus),
                b"dn" => describe::list_schemas(st, pattern, plus),
                b"df" => describe::list_functions(st, pattern, plus),
                // t / i / v / s
                base => describe::list_relations(st, &widen(&base[1..]), pattern, plus),
            };
            return done.is_ok().into();
        }
        b"password" => {
            let user = option(st, scan, OptionKind::SqlId, true);
            return connect::change_password(st, user).into();
        }
        _ if known_to_c(cmd) => {
            unsupported(st, &[b"\\", cmd].concat());
            return Outcome::Error;
        }
        _ => {
            log::error([b"invalid command \\", cmd].concat());
            if st.interactive {
                log::hint("Try \\? for help.");
            }
            return Outcome::Error;
        }
    }
    Outcome::Skip
}

/// exec_command_connect: \c [-reuse-previous=on|off] [dbname [user [host
/// [port]]]], where an unquoted '-' keeps the current value.
fn connect_command(st: &mut PsqlState, scan: &mut Scanner) -> bool {
    let mut arg = || {
        let given = scan.slash_option(OptionKind::SqlIdHack, true, &|n, q| st.variable(n, q))?;
        Some(given).filter(|(text, quoted)| *quoted || (!text.is_empty() && text != b"-")).map(|(text, _)| text)
    };
    let mut first = arg();
    let mut reuse = None;
    if let Some(value) = first.as_ref().and_then(|f| f.strip_prefix(b"-reuse-previous=")) {
        reuse = parse_bool(value, "-reuse-previous");
        if reuse.is_none() {
            return false;
        }
        first = arg();
    }
    let args = [first, arg(), arg(), arg()].map(|a| a.map(String::from_utf8).transpose());
    match args {
        [Ok(dbname), Ok(user), Ok(host), Ok(port)] => connect::reconnect(st, reuse, [dbname, user, host, port]),
        _ => connect::not_connected(st, connect::NOT_UTF8),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn booleans_may_be_abbreviated() {
        for (word, want) in [
            ("t", true), ("TRUE", true), ("y", true), ("on", true), ("1", true),
            ("f", false), ("no", false), ("n", false), ("of", false), ("OFF", false), ("0", false),
        ] {
            assert_eq!(parse_bool(word.as_bytes(), "x"), Some(want), "{word}");
        }
        for word in ["", "o", "truely", "2", "\u{e9}"] {
            assert_eq!(parse_bool(word.as_bytes(), "x"), None, "{word}");
        }
    }
}
