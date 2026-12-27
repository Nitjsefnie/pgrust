//! psql, ported to Rust for pgrust. Increment 1 scope (see README.md):
//! a client on crates/interfaces/pgclient, the interactive
//! REPL with psql's prompt rules, statement extraction, the core
//! meta-commands, and print.c-fidelity result rendering.

#![allow(clippy::too_many_lines)]

// std's panic where the output is closed or full; C goes on.
macro_rules! print {
    ($($t:tt)*) => {{ let _ = std::io::Write::write_fmt(&mut std::io::stdout(), format_args!($($t)*)); }};
}
macro_rules! println {
    () => { print!("\n") };
    ($($t:tt)*) => {{ print!($($t)*); print!("\n"); }};
}
macro_rules! eprintln {
    ($($t:tt)*) => {{ let _ = std::io::Write::write_all(&mut std::io::stderr(), (format!($($t)*) + "\n").as_bytes()); }};
}

mod args;
mod cancel;
mod commands;
mod conditional;
mod connect;
mod describe;
mod help;
mod input;
mod lexer;
mod log;
mod mainloop;
mod print;
mod query;
mod sprompt;

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::io::{IsTerminal, Write};
use std::rc::Rc;

use input::Input;
use lexer::{Quote, Scanner};
use pgclient::{PgConn, TransactionStatus};
use print::PrintOptions;

/// The psql version whose behavior this port tracks.
pub const PSQL_VERSION: &str = "18.7";

// Exit statuses (settings.h).
pub const EXIT_FAILURE: i32 = 1;
pub const EXIT_BADCONN: i32 = 2;
pub const EXIT_USER: i32 = 3;

pub struct PsqlState {
    pub conn: Option<PgConn>,
    /// PQconninfo of the last connection, for \connect to re-use, the
    /// prompt and \conninfo.
    pub conninfo: Vec<(String, String)>,
    /// get_progname(argv[0]) (startup.c:152), the fallback application name.
    pub progname: String,
    pub vars: BTreeMap<Vec<u8>, Vec<u8>>,
    /// The variable ON_ERROR_STOP, which has a hook.
    pub on_error_stop: bool,
    /// The variable AUTOCOMMIT, which has a hook.
    pub autocommit: bool,
    /// The variable ON_ERROR_ROLLBACK: always (Some(true)) or only for what a
    /// user types.
    pub on_error_rollback: Option<bool>,
    /// The script used what this port lacks (`commands::unsupported`).
    pub unsupported: bool,
    /// A psqlrc is read, which an unsupported command does not end.
    pub in_psqlrc: bool,
    /// The open \if blocks of the current source.
    pub conditions: Vec<conditional::Condition>,
    /// The key of \restrict while in restricted mode.
    pub restrict_key: Option<Vec<u8>>,
    pub popt: PrintOptions,
    pub timing: bool,
    pub quiet: bool,
    /// -W and -w: whether to ask for a password (pset.getPassword); None = when
    /// the server wants one and none is given.
    pub ask_password: Option<bool>,
    /// Whether the current source is one a user types (pset.cur_cmd_interactive).
    pub interactive: bool,
    /// stdin is a terminal (PSQL_INTERACTIVE overrides the fd report).
    pub stdin_is_tty: bool,
    pub stdin: Rc<RefCell<Input>>,
    /// Where commands and COPY data come from (pset.cur_cmd_source).
    pub source: Rc<RefCell<Input>>,
    pub history: Vec<Vec<u8>>,
    /// wasm raw-fd transport override (fd 3 read / fd 4 write).
    pub fd_transport: Option<(i32, i32)>,
}

impl PsqlState {
    /// standard_strings (common.c:2642).
    pub fn standard_strings(&self) -> bool {
        self.conn.as_ref().and_then(|c| c.parameter_status("standard_conforming_strings")) == Some("on")
    }

    /// psql_get_variable (common.c:190).
    pub fn variable(&self, name: &[u8], quote: Quote) -> Option<Vec<u8>> {
        if !self.branch_active() {
            return None;
        }
        let value = self.vars.get(name);
        if quote == Quote::Test {
            return Some(if value.is_some() { b"TRUE".to_vec() } else { b"FALSE".to_vec() });
        }
        let value = value?;
        match quote {
            Quote::Plain | Quote::Test => Some(value.clone()),
            Quote::Literal => self.escape_literal(value),
            Quote::Ident => self.escape_with(value, PgConn::escape_identifier),
        }
    }

    /// PQescapeLiteral; None = no connection or text the client encoding does
    /// not allow, which is reported here.
    pub fn escape_literal(&self, text: &[u8]) -> Option<Vec<u8>> {
        self.escape_with(text, PgConn::escape_literal)
    }

    fn escape_with(
        &self,
        text: &[u8],
        escape: fn(&PgConn, &[u8]) -> Result<Vec<u8>, &'static str>,
    ) -> Option<Vec<u8>> {
        let Some(conn) = &self.conn else {
            log::error("cannot escape without active connection");
            return None;
        };
        escape(conn, text).map_err(log::info).ok()
    }

    /// SetVariable (variables.c:282); None deletes. false = refused, which is
    /// reported here.
    pub fn set_variable(&mut self, name: Vec<u8>, value: Option<Vec<u8>>) -> bool {
        let valid = |b: &u8| b.is_ascii_alphanumeric() || *b == b'_' || *b >= 0x80;
        if name.is_empty() || !name.iter().all(valid) {
            if value.is_some() {
                log::error([b"invalid variable name: \"", &name[..], b"\""].concat());
            }
            return value.is_none();
        }
        let mut value = value;
        if let b"ON_ERROR_STOP" | b"AUTOCOMMIT" | b"ON_ERROR_ROLLBACK" | b"QUIET" | b"SINGLESTEP" | b"SINGLELINE" = &name[..] {
            // bool_substitute_hook and the variables' own hooks (startup.c).
            let set = match value {
                None => b"off".to_vec(),
                Some(v) if v.is_empty() => b"on".to_vec(),
                Some(v) => v,
            };
            let only_typed = name == b"ON_ERROR_ROLLBACK" && set.eq_ignore_ascii_case(b"interactive");
            let on = match commands::parse_bool(if only_typed { b"on" } else { &set }, &String::from_utf8_lossy(&name)) {
                Some(on) => on,
                None => return false,
            };
            match &name[..] {
                b"AUTOCOMMIT" => self.autocommit = on,
                b"ON_ERROR_STOP" => self.on_error_stop = on,
                b"ON_ERROR_ROLLBACK" => self.on_error_rollback = on.then_some(!only_typed),
                b"QUIET" => self.quiet = on,
                _ if on => {
                    commands::unsupported(self, &name);
                    return false;
                }
                _ => {}
            }
            value = Some(set);
        }
        match value {
            Some(v) => self.vars.insert(name, v),
            None => self.vars.remove(&name),
        };
        true
    }
}

impl PsqlState {
    /// SetVariable for what psql tells a script by itself.
    pub fn tell(&mut self, name: &str, value: impl Into<Vec<u8>>) {
        self.vars.insert(name.into(), value.into());
    }
}

/// What C's psql sets before it reads a word (main and EstablishVariableSpace).
const VARIABLES: [(&str, &str); 31] = [
    ("AUTOCOMMIT", "on"), ("COMP_KEYWORD_CASE", "preserve-upper"), ("ECHO", "none"), ("ECHO_HIDDEN", "off"),
    ("FETCH_COUNT", "0"), ("HIDE_TABLEAM", "off"), ("HIDE_TOAST_COMPRESSION", "off"), ("HISTCONTROL", "none"),
    ("HISTSIZE", "500"), ("IGNOREEOF", "0"), ("LASTOID", "0"), ("LAST_ERROR_MESSAGE", ""),
    ("LAST_ERROR_SQLSTATE", "00000"), ("ON_ERROR_ROLLBACK", "off"), ("ON_ERROR_STOP", "off"),
    ("PIPELINE_COMMAND_COUNT", "0"), ("PIPELINE_RESULT_COUNT", "0"), ("PIPELINE_SYNC_COUNT", "0"),
    ("PROMPT1", "%/%R%x%# "), ("PROMPT2", "%/%R%x%# "), ("PROMPT3", ">> "), ("QUIET", "off"),
    ("SHOW_ALL_RESULTS", "on"), ("SHOW_CONTEXT", "errors"), ("SINGLELINE", "off"), ("SINGLESTEP", "off"),
    ("VERBOSITY", "default"), ("VERSION", concat!("PostgreSQL 18.7 (pgrust)")), ("VERSION_NAME", "18.7"),
    ("VERSION_NUM", "180007"), ("WATCH_INTERVAL", "2"),
];

/// fputs(text, stdout) for text that need not be UTF-8.
pub fn put(text: impl AsRef<[u8]>) {
    let _ = std::io::stdout().write_all(text.as_ref());
}

/// Bytes as a String of as many characters, for code that works on `str` and
/// looks at ASCII ones alone; `narrow` turns it back.
pub fn widen(bytes: &[u8]) -> String {
    bytes.iter().map(|&b| b as char).collect()
}

pub fn narrow(text: &str) -> Vec<u8> {
    text.chars().map(|c| c as u8).collect()
}

fn prompt(st: &PsqlState, scan: &Scanner, first: bool) -> String {
    let db = connect::param(st, "dbname");
    let txn = match st.conn.as_ref().map(PgConn::transaction_status) {
        Some(TransactionStatus::InTrans) => "*",
        Some(TransactionStatus::InError) => "!",
        _ => "",
    };
    let superuser = st.conn.as_ref().and_then(|c| c.parameter_status("is_superuser")) == Some("on");
    let mark = if superuser { "#" } else { ">" };
    let state = match first {
        true if !st.branch_active() => '@',
        true => '=',
        false => scan.prompt2_char(),
    };
    format!("{db}{state}{txn}{mark} ")
}

// --------------------------------------------------------------------- main

/// What -c and -f ask for, in their order (SimpleActionList).
enum Action {
    Query(Vec<u8>),
    /// A backslash command, without its backslash.
    Slash(Vec<u8>),
    /// None: standard input, for want of other orders.
    File(Option<Vec<u8>>),
}

fn fail(message: &str) -> ! {
    log::error(message);
    std::process::exit(EXIT_FAILURE);
}

fn parameter(value: Vec<u8>) -> String {
    String::from_utf8(value).unwrap_or_else(|_| fail(connect::NOT_UTF8))
}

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
    let mut args = std::env::args_os().map(|a| a.into_encoded_bytes());
    let argv0 = args.next().unwrap_or_default();
    let progname = pg_path::get_progname(&String::from_utf8_lossy(&argv0)).to_string();
    log::init(&progname);
    let mut host: Option<String> = None;
    let mut port: Option<String> = None;
    let mut user: Option<String> = None;
    let mut dbname: Option<String> = None;
    let mut actions: Vec<Action> = Vec::new();
    let mut quiet = false;
    let mut psqlrc = true;
    let mut ask_password: Option<bool> = None;
    let mut set_vars: Vec<(Vec<u8>, Option<Vec<u8>>)> = Vec::new();
    let mut popt = PrintOptions::default();
    let mut fd_transport: Option<(i32, i32)> = None;
    let mut positional: Vec<Vec<u8>> = Vec::new();

    // startup.c:536 getopt_long: bundled short options, attached or next-word arguments, `--`.
    let argv: Vec<Vec<u8>> = args.collect();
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
            "-h" | "--host" => host = Some(parameter(need())),
            "-p" | "--port" => port = Some(parameter(need())),
            "-U" | "--username" => user = Some(parameter(need())),
            "-d" | "--dbname" => dbname = Some(parameter(need())),
            "-c" | "--command" => {
                let text = need();
                actions.push(match text.strip_prefix(b"\\") {
                    Some(command) => Action::Slash(command.to_vec()),
                    None => Action::Query(text),
                });
            }
            "-f" | "--file" => actions.push(Action::File(Some(need()))),
            "-X" | "--no-psqlrc" => psqlrc = false,
            "-q" | "--quiet" => quiet = true,
            "-w" | "--no-password" => ask_password = Some(false),
            "-W" | "--password" => ask_password = Some(true),
            "-t" | "--tuples-only" => popt.tuples_only = true,
            "-A" | "--no-align" => popt.format = print::FORMAT_UNALIGNED,
            "-x" | "--expanded" => popt.expanded = true,
            "-v" | "--set" | "--variable" => {
                let kv = need();
                set_vars.push(match kv.iter().position(|&b| b == b'=') {
                    Some(i) => (kv[..i].to_vec(), Some(kv[i + 1..].to_vec())),
                    None => (kv, None), // deletes it (startup.c:653)
                });
            }
            "--fd-wire" => {
                // Raw-fd/pipe transport: "R,W" fd numbers. Default 4,5 —
                // NOT 3: in the wasm host (tools/wasm-web/pgrust-wasi.js)
                // fd 3 is the WASI "/" preopen directory.
                let v = parameter(need());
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
    // startup.c:733: operands fill dbname, then the user name.
    for p in positional {
        if dbname.is_none() {
            dbname = Some(parameter(p));
        } else if user.is_none() {
            user = Some(parameter(p));
        } else if !quiet {
            log::warning([b"extra command-line argument \"", &p[..], b"\" ignored"].concat());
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
    // startup.c:217: without orders a script on standard input is one.
    if actions.is_empty() && !tty {
        actions.push(Action::File(None));
    }
    let interactive = actions.is_empty();
    let stdin = Rc::new(RefCell::new(Input::stdin()));

    let mut st = PsqlState {
        conn: None,
        conninfo: Vec::new(),
        progname,
        vars: VARIABLES.iter().map(|(n, v)| (n.as_bytes().to_vec(), v.as_bytes().to_vec())).collect(),
        on_error_stop: false,
        autocommit: true,
        on_error_rollback: None,
        unsupported: false,
        in_psqlrc: false,
        conditions: Vec::new(),
        restrict_key: None,
        popt,
        timing: false,
        quiet,
        ask_password,
        interactive,
        stdin_is_tty: tty,
        source: Rc::clone(&stdin),
        stdin,
        history: Vec::new(),
        fd_transport,
    };
    if quiet {
        st.tell("QUIET", "on");
    }
    for (k, v) in set_vars {
        if !st.set_variable(k, v) {
            std::process::exit(EXIT_FAILURE);
        }
    }

    let params = [
        ("host", host.as_deref()),
        ("port", port.as_deref()),
        ("user", user.as_deref()),
        ("dbname", dbname.as_deref()),
        ("fallback_application_name", Some(st.progname.as_str())),
    ];
    let conn = connect::open(&st, &params, true, None).unwrap_or_else(|e| {
        log::error(e);
        std::process::exit(EXIT_BADCONN);
    });
    cancel::setup();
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

    if psqlrc {
        process_psqlrc(&mut st, &String::from_utf8_lossy(&argv0));
    }

    let mut result = 0;
    let mut cancelled = false;
    for action in &actions {
        result = match action {
            Action::Query(text) => {
                log::set_terse(true);
                cancel::clear();
                i32::from(!query::send_query(&mut st, text, -1))
            }
            Action::Slash(command) => {
                log::set_terse(true);
                let mut scan = Scanner::new();
                scan.setup(command, st.popt.encoding, st.standard_strings());
                let failed = commands::handle_slash(&mut st, &mut scan, &mut Vec::new()) == commands::Outcome::Error;
                st.conditions.clear();
                i32::from(failed)
            }
            Action::File(name) => mainloop::process_file(&mut st, name.as_deref()),
        };
        cancelled |= cancel::pressed();
        if st.unsupported {
            result = EXIT_USER;
        }
        if result != 0 && (st.on_error_stop || st.unsupported) {
            break;
        }
    }
    // As in C, where what follows a cancelled command counts as failed too.
    if cancelled && result == 0 {
        result = EXIT_FAILURE;
    }
    if actions.is_empty() {
        log::set_terse(true);
        let stdin = Rc::clone(&st.stdin);
        result = mainloop::main_loop(&mut st, stdin);
    }

    st.conn = None; // process::exit runs no destructor: say goodbye here
    std::process::exit(result);
}

/// process_psqlrc: the system's file, then $PSQLRC or ~/.psqlrc, each in the
/// form for this very version where there is one. Its failures end nothing.
fn process_psqlrc(st: &mut PsqlState, argv0: &str) {
    let home = pg_path::get_home_path();
    let system = pg_path::find_my_exec(argv0, |_, _| {}).ok().map(|exec| pg_path::get_etc_path(&exec) + "/psqlrc");
    let own = match std::env::var("PSQLRC").ok().filter(|rc| !rc.is_empty()) {
        Some(rc) => Some(match (rc.strip_prefix("~/"), &home) {
            (Some(rest), Some(home)) => format!("{home}/{rest}"),
            _ => rc,
        }),
        None => home.map(|home| home + "/.psqlrc"),
    };
    st.in_psqlrc = true;
    for rc in [system, own].into_iter().flatten() {
        let named = [format!("{rc}-{PSQL_VERSION}"), format!("{rc}-{}", client_major()), rc];
        if let Some(rc) = named.iter().find(|rc| std::fs::File::open(rc).is_ok()) {
            mainloop::process_file(st, Some(rc.as_bytes()));
        }
    }
    st.in_psqlrc = false;
    st.unsupported = false;
}

fn server_major(v: &str) -> i32 {
    v.split(|c: char| !c.is_ascii_digit()).next().and_then(|s| s.parse().ok()).unwrap_or(0)
}

fn client_major() -> i32 {
    PSQL_VERSION.split('.').next().and_then(|s| s.parse().ok()).unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn widened_bytes_come_back() {
        let all: Vec<u8> = (0..=255).collect();
        assert_eq!(narrow(&widen(&all)), all);
    }
}
