//! MainLoop (mainloop.c) and process_file (command.c): lines of a source are
//! scanned and run until it ends. Re-entrant: `\i` runs its file through it
//! and the rest of its own line after that.

use std::cell::RefCell;
use std::io::{ErrorKind, Write};
use std::rc::Rc;

use crate::commands::{handle_slash, Outcome};
use crate::input::{drop_typed, os_error, Input, Typed};
use crate::lexer::{Scanned, Scanner};
use crate::query::send_query;
use crate::{cancel, log, prompt, put, PsqlState, EXIT_BADCONN, EXIT_FAILURE, EXIT_USER};

/// process_file: 0, or what stopped it. `None` is standard input as psql reads
/// it when told nothing, "-" the same under a name.
pub fn process_file(st: &mut PsqlState, filename: Option<&[u8]>) -> i32 {
    let (source, name) = match filename {
        None => (Rc::clone(&st.stdin), None),
        Some(b"-") => (Rc::clone(&st.stdin), Some(b"<stdin>".to_vec())),
        Some(f) => {
            // The path is taken apart at ASCII characters only.
            let path = crate::narrow(&pg_path::canonicalize_path(&crate::widen(f)));
            match Input::open(&path) {
                Ok(i) => (Rc::new(RefCell::new(i)), Some(path)),
                Err(e) => {
                    log::error([&path[..], b": ", os_error(&e).as_bytes()].concat());
                    return EXIT_FAILURE;
                }
            }
        }
    };
    let outer = log::set_file(name);
    let result = main_loop(st, source);
    log::set_file(outer);
    result
}

/// 0 when the source ended or \q was met, else EXIT_FAILURE for a read error,
/// EXIT_USER for a failure under ON_ERROR_STOP, EXIT_BADCONN for a lost
/// connection.
pub fn main_loop(st: &mut PsqlState, source: Rc<RefCell<Input>>) -> i32 {
    let interactive = source.borrow().is_stdin && st.stdin_is_tty;
    let outer_source = std::mem::replace(&mut st.source, Rc::clone(&source));
    let outer_interactive = std::mem::replace(&mut st.interactive, interactive);
    let outer_line = log::set_line(0);
    let outer_conditions = std::mem::take(&mut st.conditions);

    let mut scan = Scanner::new();
    let mut query: Vec<u8> = Vec::new();
    let mut result = 0;
    let mut quit = false;
    let mut die_on_error = false;
    let mut ends_ignored = 0;
    st.stmt_line = 1;
    while result == 0 && !quit {
        if cancel::pressed() {
            if !interactive {
                result = EXIT_USER; // a script stopped with Ctrl-C
                break;
            }
            cancel::clear();
        }
        let _ = std::io::stdout().flush();
        let read = if interactive {
            let p = if query.is_empty() {
                let state = if !st.branch_active() { '@' } else if st.conn.is_none() { '!' } else { '=' };
                prompt::text(st, "PROMPT1", Some(state))
            } else {
                prompt::text(st, "PROMPT2", Some(scan.prompt2_char()))
            };
            source.borrow_mut().line_interactive(&p, &mut st.history)
        } else {
            source.borrow_mut().line().map(|l| l.map_or(Typed::Eof, Typed::Line))
        };
        let read = match read {
            Err(e) if e.kind() == ErrorKind::Interrupted => Ok(Typed::Interrupt),
            read => read,
        };
        let mut line = match read {
            Ok(Typed::Line(l)) => l,
            Ok(Typed::Eof) if interactive => {
                ends_ignored += 1;
                if st.vars.get(&b"IGNOREEOF"[..]).and_then(|n| crate::integer(n)).is_some_and(|n| ends_ignored < n) {
                    if !st.quiet {
                        println!("Use \"\\q\" to leave {}.", st.progname);
                    }
                    continue;
                }
                println!("{}", if st.quiet { "" } else { "\\q" });
                break;
            }
            Ok(Typed::Eof) => break,
            Ok(Typed::Interrupt) if !interactive => {
                result = EXIT_USER; // a script stopped with Ctrl-C
                break;
            }
            Ok(Typed::Interrupt) => {
                scan.reset();
                query.clear();
                (ends_ignored, st.stmt_line) = (0, 1);
                if st.conditions.pop().is_some() {
                    log::error("\\if: escaped");
                }
                continue;
            }
            Err(e) => {
                log::error(format!("could not read from input file: {}", os_error(&e)));
                result = EXIT_FAILURE;
                break;
            }
        };
        ends_ignored = 0;
        if log::next_line() == 1 {
            if st.popt.encoding == wchar::PG_UTF8 && line.starts_with(b"\xef\xbb\xbf") {
                line.drain(..3);
            }
            if !interactive && line.starts_with(b"PGDMP") {
                println!(
                    "The input is a PostgreSQL custom-format dump.\n\
                     Use the pg_restore command-line client to restore this dump to a database.\n"
                );
                result = EXIT_FAILURE;
                break;
            }
        }
        // No further processing of empty lines, unless within a literal.
        if line.is_empty() && !scan.in_quote() {
            continue;
        }
        if !interactive && st.is_set_to("ECHO", "all") {
            put([&line[..], b"\n"].concat());
        }
        if interactive {
            match assisted(&line, query.is_empty(), scan.prompt2_char()) {
                Some(true) => break,
                Some(false) => continue,
                None => {}
            }
        }

        // A newline between source lines, taken back when only a backslash
        // command follows it.
        let mut added_newline = None;
        if !query.is_empty() {
            query.push(b'\n');
            added_newline = Some(query.len());
        }
        // Setting this will not have effect until the next line.
        die_on_error = st.on_error_stop;
        scan.setup(&line, st.popt.encoding, st.standard_strings());
        let mut success = true;
        while success || !die_on_error {
            match scan.scan(&mut query, &|name, quote| st.variable(name, quote)) {
                Scanned::Semicolon if !st.branch_active() => {
                    if interactive {
                        log::error("query ignored; use \\endif or Ctrl-C to exit current \\if block");
                    }
                    success = true;
                }
                Scanned::Semicolon => {
                    success = send_query(st, &query, scan.count_copy_from_stdin());
                    query.clear();
                    scan.reset();
                    st.stmt_line = 1;
                    added_newline = None;
                }
                Scanned::Backslash => {
                    if added_newline.take() == Some(query.len()) {
                        query.pop();
                    }
                    let outcome = handle_slash(st, &mut scan, &mut query);
                    st.stmt_line = 1;
                    success = outcome != Outcome::Error;
                    if st.unsupported {
                        break;
                    }
                    if outcome == Outcome::Terminate {
                        quit = true;
                        break;
                    }
                }
                Scanned::Eol { .. } => {
                    st.stmt_line += 1;
                    break;
                }
            }
        }
        scan.finish();
        if interactive && std::mem::take(&mut st.unsupported) && drop_typed() {
            log::info("The lines typed or pasted behind it are dropped: they may count on it."); // or be its data
        }
        if st.unsupported {
            result = EXIT_USER;
        } else if !quit && !interactive {
            result = stopped(st, success, die_on_error);
        }
    }

    // A query without its semicolon at the end of a script is run too.
    if !query.is_empty() && !interactive && result == 0 {
        let success = !st.branch_active() || send_query(st, &query, scan.count_copy_from_stdin());
        result = stopped(st, success, die_on_error);
    }
    if !quit && result != EXIT_USER && !st.conditions.is_empty() {
        log::error("reached EOF without finding closing \\endif(s)");
        if die_on_error && !interactive {
            result = EXIT_USER;
        }
    }
    st.conditions = outer_conditions;

    st.source = outer_source;
    st.interactive = outer_interactive;
    log::set_line(outer_line);
    result
}

/// What "help", "quit", "exit" and "\q" at a line's beginning come to: they
/// may have blanks and a semicolon behind them, and with a statement begun they
/// are its text, of which the user is told.
fn assisted(line: &[u8], empty: bool, state: char) -> Option<bool> {
    let word = line.get(..4).unwrap_or(line).to_ascii_lowercase();
    let blank = |s: &[u8]| s.iter().position(|b| !b.is_ascii_whitespace() && *b != 0x0b).unwrap_or(s.len());
    let mut rest = line.get(4..).unwrap_or_default();
    rest = &rest[blank(rest)..];
    rest = rest.strip_prefix(b";").unwrap_or(rest);
    let alone = blank(rest) == rest.len();
    // where \q is a command, not a part of a quote or comment
    let active = matches!(state, '-' | '(');
    match &word[..] {
        b"help" if alone && empty => {
            println!("You are using psql, the command-line interface to PostgreSQL.");
            println!("Type:  \\copyright for distribution terms");
            println!("       \\h for help with SQL commands");
            println!("       \\? for help with psql commands");
            println!("       \\g or terminate with semicolon to execute query");
            println!("       \\q to quit");
            return Some(false);
        }
        b"help" if alone => println!("Use \\? for help or press control-C to clear the input buffer."),
        b"quit" | b"exit" if alone && empty => return Some(true),
        b"quit" | b"exit" if alone && active => println!("Use \\q to quit."),
        b"quit" | b"exit" if alone => println!("Use control-D to quit."),
        _ if !empty && !active && line.starts_with(b"\\q") => println!("Use control-D to quit."),
        _ => {}
    }
    None
}

fn stopped(st: &PsqlState, success: bool, die_on_error: bool) -> i32 {
    if !success && die_on_error {
        EXIT_USER
    } else if st.conn.is_none() {
        EXIT_BADCONN
    } else {
        0
    }
}
