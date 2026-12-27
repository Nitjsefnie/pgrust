//! psql, ported to Rust for pgrust. Increment 1 scope (see README.md):
//! a client on crates/interfaces/pgclient, the interactive
//! REPL with psql's prompt rules, statement extraction, the core
//! meta-commands, and print.c-fidelity result rendering.

#![allow(clippy::too_many_lines)]

mod args;
mod commands;
mod connect;
mod describe;
mod help;
mod input;
mod lexer;
mod print;

use std::collections::HashMap;
use std::io::{IsTerminal, Write};

use lexer::{ScanItem, ScanState};
use print::PrintOptions;
use pgclient::{CopyData, ExecStatus, PgConn, QueryResult, TransactionStatus};

/// The psql version whose behavior this port tracks.
pub const PSQL_VERSION: &str = "18.7";

pub struct PsqlState {
    pub conn: Option<PgConn>,
    /// PQconninfo of the last connection, for \connect to re-use, the
    /// prompt and \conninfo.
    pub conninfo: Vec<(String, String)>,
    /// get_progname(argv[0]) (startup.c:152), the fallback application name.
    pub progname: String,
    pub vars: HashMap<String, String>,
    pub popt: PrintOptions,
    pub timing: bool,
    pub quiet: bool,
    pub interactive: bool,
    /// stdin is a terminal (PSQL_INTERACTIVE overrides the fd report).
    pub stdin_is_tty: bool,
    pub last_error: bool,
    /// wasm raw-fd transport override (fd 3 read / fd 4 write).
    pub fd_transport: Option<(i32, i32)>,
    /// Lines pending from \i etc. are handled by the caller's input stack.
    pub quit: bool,
    pub exit_code: i32,
}

impl PsqlState {
    fn var_bool(&self, name: &str) -> bool {
        matches!(
            self.vars.get(name).map(|s| s.as_str()),
            Some("on") | Some("true") | Some("1") | Some("yes")
        )
    }
}

// ------------------------------------------------------------ query results

fn field_align(type_oid: u32) -> char {
    // printquery.c column alignment: numerics are right-aligned.
    match type_oid {
        20 | 21 | 23 | 26 | 28 | 29 | 700 | 701 | 790 | 1700 | 5069 => 'r',
        _ => 'l',
    }
}

/// `conn` is the connection `r` is the last rowset of.
pub fn result_to_table(conn: &PgConn, r: &QueryResult) -> print::Table {
    let columns = conn.result_columns();
    print::Table {
        title: None,
        headers: columns.iter().map(|(n, _)| String::from_utf8_lossy(n).into_owned()).collect(),
        aligns: columns.iter().map(|(_, t)| field_align(*t)).collect(),
        cells: r
            .rows
            .iter()
            .map(|row| {
                row.iter()
                    .map(|c| {
                        c.as_ref().map(|b| String::from_utf8_lossy(b).into_owned())
                    })
                    .collect()
            })
            .collect(),
        footers: None,
    }
}

/// PrintTiming (common.c).
fn print_timing(elapsed_ms: f64) {
    if elapsed_ms < 1000.0 {
        println!("Time: {elapsed_ms:.3} ms");
        return;
    }
    let seconds = elapsed_ms / 1000.0;
    if seconds < 60.0 {
        let minutes = (seconds / 60.0) as i64;
        println!("Time: {elapsed_ms:.3} ms ({:02}:{:06.3})", minutes, seconds - (minutes as f64) * 60.0);
        return;
    }
    let minutes = (seconds / 60.0) as i64;
    let seconds = seconds - (minutes as f64) * 60.0;
    if minutes < 60 {
        println!("Time: {elapsed_ms:.3} ms ({minutes:02}:{seconds:06.3})");
        return;
    }
    let hours = minutes / 60;
    let minutes = minutes % 60;
    if hours < 24 {
        println!("Time: {elapsed_ms:.3} ms ({hours:02}:{minutes:02}:{seconds:06.3})");
    } else {
        let days = hours / 24;
        let hours = hours % 24;
        println!(
            "Time: {elapsed_ms:.3} ms ({days:.0} d {hours:02}:{minutes:02}:{seconds:06.3})"
        );
    }
}

fn print_notifications(conn: &mut PgConn) {
    while let Some(n) = conn.next_notify() {
        if n.extra.is_empty() {
            println!(
                "Asynchronous notification \"{}\" received from server process with PID {}.",
                n.channel, n.be_pid
            );
        } else {
            println!(
                "Asynchronous notification \"{}\" with payload \"{}\" received from server process with PID {}.",
                n.channel, n.extra, n.be_pid
            );
        }
    }
    let _ = std::io::stdout().flush();
}

/// Send one SQL statement (simple protocol) and render every result, as
/// psql's SendQuery/SendQueryAndProcessResults does. Returns success.
/// `num_copy_from_stdin`: COPY ... FROM STDIN commands in `query`, or -1.
pub fn send_query(
    st: &mut PsqlState,
    query: &str,
    input: &mut input::InputStack,
    num_copy_from_stdin: i32,
) -> bool {
    let Some(conn) = st.conn.as_mut() else {
        eprintln!("You are currently not connected to a database.");
        return false;
    };
    // upstream 29921259e83b (18.6): Teach psql to skip in-line COPY ... FROM STDIN data after a failure.
    let mut num_copy_from_stdin = if num_copy_from_stdin < 0 {
        let standard_strings =
            conn.parameter_status("standard_conforming_strings").map(|v| v == "on").unwrap_or(true);
        ScanState::count_copy_from_stdin_in_string(query, standard_strings)
    } else {
        num_copy_from_stdin
    };
    let start = std::time::Instant::now();
    if !conn.send_query(query) {
        eprintln!("{}", conn.error_message());
        st.conn = None;
        return false;
    }
    let mut ok = true;
    let mut suppress_next_tag = false;
    loop {
        match conn.get_result_or_copy_in() {
            Err(e) => {
                eprintln!("{e:?}");
                ok = false;
                break;
            }
            Ok(None) => break,
            Ok(Some(r)) => match r.status {
                ExecStatus::TuplesOk => {
                    let t = result_to_table(conn, &r);
                    let mut out = std::io::stdout();
                    let _ = print::print_table(&t, &st.popt, &mut out);
                    let _ = out.flush();
                    // psql also prints the command tag after RETURNING
                    // result sets (PrintQueryResult, common.c).
                    if !st.quiet
                        && ["INSERT ", "UPDATE ", "DELETE ", "MERGE "]
                            .iter()
                            .any(|p| r.cmd_tag.starts_with(p))
                    {
                        println!("{}", r.cmd_tag);
                        let _ = std::io::stdout().flush();
                    }
                }
                ExecStatus::CommandOk => {
                    if !st.quiet && !st.popt.tuples_only && !r.cmd_tag.is_empty() && !suppress_next_tag {
                        println!("{}", r.cmd_tag);
                        let _ = std::io::stdout().flush();
                    }
                    suppress_next_tag = false;
                }
                ExecStatus::Empty => {}
                ExecStatus::Error => {
                    eprintln!("{}", error_text(conn, &r));
                    ok = false;
                }
                ExecStatus::CopyBoth => {
                    eprintln!("unexpected PQresultStatus: 8");
                    std::process::exit(2);
                }
                ExecStatus::CopyIn => {
                    // upstream 29921259e83b (18.6): an unrequested COPY_IN
                    // is a broken or malicious server; C exits EXIT_BADCONN.
                    if num_copy_from_stdin <= 0 {
                        eprintln!("unexpected COPY_IN result, aborting connection");
                        let _ = std::io::stderr().flush();
                        std::process::exit(2);
                    }
                    num_copy_from_stdin -= 1;
                    handle_copy_in(Some(conn), input);
                }
                ExecStatus::CopyOut => {
                    ok &= handle_copy_out(conn);
                    suppress_next_tag = true;
                }
            },
        }
    }
    if conn.connection_bad() {
        st.conn = None;
        if !st.interactive {
            st.quit = true;
            st.exit_code = 2;
        } else {
            eprintln!("The connection to the server was lost. Attempting reset: Failed.");
        }
    }
    // upstream 29921259e83b (18.6): eat the in-line data of COPY FROM STDIN
    // command(s) that failed before COPY_IN (text assumed); not from a tty.
    let discard_from_tty = input.current_is_stdin() && st.stdin_is_tty;
    while num_copy_from_stdin > 0 {
        if !discard_from_tty {
            handle_copy_in(None, input);
        }
        num_copy_from_stdin -= 1;
    }
    if st.timing {
        print_timing(start.elapsed().as_secs_f64() * 1000.0);
    }
    if let Some(conn) = st.conn.as_mut() {
        print_notifications(conn);
    }
    st.last_error = !ok;
    ok
}

/// handleCopyIn: lines of the current input source up to "\." or its EOF
/// go to the server; with `conn` None they are read and discarded
/// (upstream 29921259e83b, 18.6: the COPY failed before COPY_IN).
fn handle_copy_in(mut conn: Option<&mut PgConn>, input: &mut input::InputStack) {
    loop {
        match input.read_line_current() {
            None => {
                if let Some(c) = conn.as_deref_mut() {
                    let _ = c.put_copy_end();
                }
                break;
            }
            Some(line) => {
                if line == "\\." {
                    if let Some(c) = conn.as_deref_mut() {
                        let _ = c.put_copy_end();
                    }
                    break;
                }
                if let Some(c) = conn.as_deref_mut() {
                    let mut data = line.into_bytes();
                    data.push(b'\n');
                    let _ = c.put_copy_data(&data);
                }
            }
        }
    }
}

/// PQresultErrorMessage: the server's error, or the connection's.
pub fn error_text(conn: &PgConn, r: &QueryResult) -> String {
    match r.diag {
        Some(_) => String::from_utf8_lossy(conn.last_error()).trim_end().to_string(),
        // pgclient's second line is PQgetResult's inside a server; libpq's
        // clients see the first alone.
        None => r.err.strip_suffix("\ninvalid socket").unwrap_or(&r.err).to_string(),
    }
}

/// handleCopyOut: false = the server or the connection failed.
fn handle_copy_out(conn: &mut PgConn) -> bool {
    let mut out = std::io::stdout();
    let ok = loop {
        match conn.get_copy_data() {
            Ok(CopyData::Msg(d)) => {
                let _ = out.write_all(&d);
            }
            Ok(CopyData::End) => break true,
            Ok(CopyData::Block) => {
                if conn.wait_readable().is_err() || !conn.consume_input() {
                    eprintln!("COPY data transfer failed: {}", conn.error_message());
                    break false;
                }
            }
            Err(e) => {
                eprintln!("{e}");
                conn.drain();
                break false;
            }
        }
    };
    let _ = out.flush();
    ok
}

// ------------------------------------------------------------------ prompts

fn prompt(st: &PsqlState, scan: &ScanState, first: bool) -> String {
    let db = connect::param(st, "dbname");
    let txn = match st.conn.as_ref().map(PgConn::transaction_status) {
        Some(TransactionStatus::InTrans) => "*",
        Some(TransactionStatus::InError) => "!",
        _ => "",
    };
    let superuser = st
        .conn
        .as_ref()
        .and_then(|c| c.parameter_status("is_superuser"))
        .map(|v| v == "on")
        .unwrap_or(false);
    let mark = if superuser { "#" } else { ">" };
    if first {
        format!("{db}={txn}{mark} ")
    } else {
        format!("{db}{}{txn}{mark} ", scan.prompt2_char())
    }
}

// --------------------------------------------------------------------- main

fn main() {
    // C psql runs with SIGPIPE at its default: writing to a closed stdout pipe
    // (`psql -f script.sql | head -1`) kills the process, so the rest of the
    // script never executes. It ignores SIGPIPE only while writing to a pipe it
    // opened itself (\o |cmd and the pager: disable_sigpipe_trap in
    // fe_utils/print.c, common.c setQFout); this port has neither yet. Rust's
    // runtime sets SIGPIPE to SIG_IGN before main, which made the port get
    // EPIPE, keep running the script, then panic in println!. Restore the
    // default before anything is written.
    #[cfg(unix)]
    // SAFETY: single-threaded at this point; SIG_DFL is a valid disposition.
    unsafe {
        libc::signal(libc::SIGPIPE, libc::SIG_DFL);
    }
    let mut args = std::env::args();
    let progname = pg_path::get_progname(&args.next().unwrap_or_default()).to_string();
    let mut host: Option<String> = None;
    let mut port: Option<String> = None;
    let mut user: Option<String> = None;
    let mut dbname: Option<String> = None;
    let mut commands: Vec<String> = Vec::new();
    let mut files: Vec<String> = Vec::new();
    let mut quiet = false;
    let mut set_vars: Vec<(String, String)> = Vec::new();
    let mut popt = PrintOptions::default();
    let mut fd_transport: Option<(i32, i32)> = None;
    let mut positional: Vec<String> = Vec::new();

    // startup.c:536 getopt_long: bundled short options, attached or next-word arguments, `--`.
    let argv: Vec<String> = args.collect();
    let parsed = args::getopt_long(&argv).unwrap_or_else(|m| {
        eprintln!("psql: {m}");
        eprintln!("psql: hint: Try \"psql --help\" for more information.");
        std::process::exit(1);
    });
    for tok in parsed {
        let (a, mut val) = match tok {
            args::Arg::Operand(p) => {
                positional.push(p);
                continue;
            }
            args::Arg::Opt(name, val) => (name, val),
        };
        // getopt_long hands every argument-taking option its argument.
        let mut need = || val.take().unwrap_or_default();
        match a.as_str() {
            "-h" | "--host" => host = Some(need()),
            "-p" | "--port" => port = Some(need()),
            "-U" | "--username" => user = Some(need()),
            "-d" | "--dbname" => dbname = Some(need()),
            "-c" | "--command" => commands.push(need()),
            "-f" | "--file" => files.push(need()),
            "-X" | "--no-psqlrc" => {}
            "-q" | "--quiet" => quiet = true,
            "-t" | "--tuples-only" => popt.tuples_only = true,
            "-A" | "--no-align" => popt.format = print::FORMAT_UNALIGNED,
            "-x" | "--expanded" => popt.expanded = true,
            "-v" | "--set" | "--variable" => {
                let kv = need();
                match kv.split_once('=') {
                    Some((k, v)) => set_vars.push((k.to_string(), v.to_string())),
                    None => set_vars.push((kv, String::new())),
                }
            }
            "--fd-wire" => {
                // Raw-fd/pipe transport: "R,W" fd numbers. Default 4,5 —
                // NOT 3: in the wasm host (tools/wasm-web/pgrust-wasi.js)
                // fd 3 is the WASI "/" preopen directory.
                let v = need();
                let (r, w) = v.split_once(',').unwrap_or(("4", "5"));
                fd_transport = Some((r.parse().unwrap_or(4), w.parse().unwrap_or(5)));
            }
            "--version" | "-V" => {
                println!("psql (PostgreSQL) {PSQL_VERSION} (pgrust)");
                return;
            }
            "--help" | "-?" => {
                println!("psql is the PostgreSQL interactive terminal (pgrust port).\n\nUsage:\n  psql [OPTION]... [DBNAME [USERNAME]]\n\nRun \\? inside psql for meta-command help.");
                return;
            }
            _ => {
                eprintln!("psql: error: unrecognized option \"{a}\"");
                std::process::exit(1);
            }
        }
    }
    // startup.c:715: operands fill dbname, then the user name.
    for p in positional {
        if dbname.is_none() {
            dbname = Some(p);
        } else if user.is_none() {
            user = Some(p);
        } else if !quiet {
            eprintln!("psql: warning: extra command-line argument \"{p}\" ignored");
        }
    }

    // wasm32-wasip1 has no sockets: default to the raw-fd transport on
    // fd 4 (read from server) / fd 5 (write to server); the host
    // cross-connects these to the server instance's stdout/stdin.
    #[cfg(target_family = "wasm")]
    let fd_transport = Some(fd_transport.unwrap_or((4, 5)));

    // PSQL_INTERACTIVE overrides isatty where the host's fd report is absent
    // or wrong (wasm hosts report stdin as a character device even when the
    // input is a piped script): "1" forces interactive (prompts, banner),
    // "0" forces script mode; unset defers to isatty.
    let tty = match std::env::var("PSQL_INTERACTIVE").as_deref() {
        Ok("1") => true,
        Ok("0") => false,
        _ => std::io::stdin().is_terminal(),
    };
    let interactive = commands.is_empty() && files.is_empty() && tty;

    let mut st = PsqlState {
        conn: None,
        conninfo: Vec::new(),
        progname,
        vars: HashMap::new(),
        popt,
        timing: false,
        quiet,
        interactive,
        stdin_is_tty: tty,
        last_error: false,
        fd_transport,
        quit: false,
        exit_code: 0,
    };
    for (k, v) in set_vars {
        st.vars.insert(k, v);
    }

    let params = [
        ("host", host.as_deref()),
        ("port", port.as_deref()),
        ("user", user.as_deref()),
        ("dbname", dbname.as_deref()),
        ("fallback_application_name", Some(st.progname.as_str())),
    ];
    let conn = connect::open(&st, &params, true).unwrap_or_else(|e| {
        eprintln!("psql: error: {e}");
        std::process::exit(2);
    });
    // The banner comes first, printSSLInfo's line behind it.
    st.conn = Some(conn);

    if st.interactive && !st.quiet {
        let sv = st
            .conn
            .as_ref()
            .and_then(|c| c.parameter_status("server_version"))
            .unwrap_or("");
        if server_major(sv) == client_major() {
            println!("psql ({PSQL_VERSION})");
        } else {
            println!("psql ({PSQL_VERSION}, server {sv})");
        }
    }
    let conn = st.conn.take().expect("connected above");
    connect::adopt(&mut st, conn);
    if st.interactive && !st.quiet {
        println!("Type \"help\" for help.");
        println!();
    }

    // -c commands: each is sent as ONE simple query (psql -c semantics).
    if !commands.is_empty() {
        let mut input = input::InputStack::empty();
        let mut rc = 0;
        for c in &commands {
            if let Some(rest) = c.trim_start().strip_prefix('\\') {
                let mut scan = ScanState::new();
                commands::exec_meta(&mut st, rest, &mut input, &mut scan);
            } else if !send_query(&mut st, c, &mut input, -1) {
                rc = 1;
            }
            if st.quit {
                break;
            }
        }
        st.conn = None;
        std::process::exit(if st.exit_code != 0 { st.exit_code } else { rc });
    }

    // -f files then stdin.
    let mut input = if files.is_empty() {
        input::InputStack::stdin()
    } else {
        match input::InputStack::files(&files) {
            Ok(i) => i,
            Err(e) => {
                eprintln!("psql: error: {e}");
                std::process::exit(1);
            }
        }
    };

    main_loop(&mut st, &mut input);

    st.conn = None; // process::exit runs no destructor: say goodbye here
    std::process::exit(st.exit_code);
}

fn server_major(v: &str) -> i32 {
    v.split(|c: char| !c.is_ascii_digit()).next().and_then(|s| s.parse().ok()).unwrap_or(0)
}

fn client_major() -> i32 {
    PSQL_VERSION.split('.').next().and_then(|s| s.parse().ok()).unwrap_or(0)
}

fn main_loop(st: &mut PsqlState, input: &mut input::InputStack) {
    let mut scan = ScanState::new();
    loop {
        if st.quit {
            break;
        }
        // Track standard_conforming_strings from the server.
        if let Some(c) = st.conn.as_ref() {
            scan.standard_strings =
                c.parameter_status("standard_conforming_strings").map(|v| v == "on").unwrap_or(true);
        }
        let line = if st.interactive {
            let p = prompt(st, &scan, scan.buffer_empty() && scan.buf.is_empty());
            input.read_line_interactive(&p)
        } else {
            input.read_line_raw()
        };
        let Some(line) = line else {
            // EOF: a non-empty query buffer is executed even without its
            // terminating semicolon (psql MainLoop's EOF arm).
            if !scan.buffer_empty() {
                let q = std::mem::take(&mut scan.buf);
                // upstream 29921259e83b (18.6): a trailing COPY counts too.
                let ncopy = scan.count_copy_from_stdin();
                send_query(st, &q, input, ncopy);
            }
            scan.reset_buffer();
            if input.pop() {
                continue;
            }
            break;
        };

        // Interactive convenience words (psql: only when buffer is empty).
        if st.interactive && scan.buf.is_empty() {
            let t = line.trim();
            if t == "quit" || t == "exit" {
                break;
            }
            if t == "help" {
                println!("You are using psql, the command-line interface to PostgreSQL.");
                println!("Type:  \\copyright for distribution terms");
                println!("       \\h for help with SQL commands");
                println!("       \\? for help with psql commands");
                println!("       \\g or terminate with semicolon to execute query");
                println!("       \\q to quit");
                continue;
            }
        }

        let vars = st.vars.clone();
        for item in scan.scan_line(&line, &vars) {
            match item {
                ScanItem::Statement(s, ncopy) => {
                    send_query(st, &s, input, ncopy);
                    if st.var_bool("ON_ERROR_STOP") && st.last_error {
                        st.quit = true;
                        st.exit_code = 3;
                    }
                }
                ScanItem::Backslash(rest) => {
                    commands::exec_meta(st, &rest, input, &mut scan);
                }
            }
            if st.quit {
                break;
            }
        }
    }
}
