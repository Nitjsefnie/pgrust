//! Running a query and showing what comes of it (common.c, copy.c).

use std::io::{BufWriter, ErrorKind, Write};

use pgclient::{CopyData, ExecStatus, PgConn, QueryResult, TransactionStatus};

use crate::input::{os_error, Input};
use crate::lexer::Scanner;
use crate::print::{self, PrintOptions};
use crate::{cancel, connect, log, prompt, put, PsqlState, EXIT_BADCONN};

fn field_align(type_oid: u32) -> char {
    // printquery.c column alignment: numerics are right-aligned.
    match type_oid {
        20 | 21 | 23 | 26 | 28 | 29 | 700 | 701 | 790 | 1700 | 5069 => 'r',
        _ => 'l',
    }
}

pub fn result_to_table(r: QueryResult) -> print::Table {
    let (headers, types): (Vec<_>, Vec<_>) = r.columns.into_iter().unzip();
    print::Table {
        title: None,
        headers,
        aligns: types.into_iter().map(field_align).collect(),
        cells: r.rows,
        footers: None,
    }
}

/// PrintQueryTuples: false = the output could not be written, which is
/// reported here.
pub fn print_table(popt: &PrintOptions, t: &mut print::Table) -> bool {
    let mut out = BufWriter::new(std::io::stdout());
    let written = print::print_table(t, popt, &mut out).and_then(|()| out.flush());
    if let Err(e) = &written {
        log::error(format!("could not print result table: {}", os_error(e)));
    }
    written.is_ok()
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
        let payload: &[&[u8]] =
            if n.extra.is_empty() { &[] } else { &[b" with payload \"", &n.raw_extra, b"\""] };
        put([b"Asynchronous notification \"", &n.raw_channel[..], b"\"", &payload.concat()].concat());
        println!(" received from server process with PID {}.", n.be_pid);
    }
    let _ = std::io::stdout().flush();
}

/// PQresultErrorMessage: the server's error, or the connection's. `told` is
/// what pgclient's message, which grows over a query, held before.
pub fn error_text(conn: &PgConn, r: &QueryResult, told: &str) -> Vec<u8> {
    if r.diag.is_some() {
        return conn.last_error().to_vec();
    }
    let new = r.err.strip_prefix(told).unwrap_or(&r.err).trim_start_matches('\n');
    // This line is PQgetResult's inside a server; other clients see none.
    new.strip_suffix("\ninvalid socket").unwrap_or(new).into()
}

/// CheckConnection: a script whose connection is lost ends here; an
/// interactive session gets a new one, or goes on without.
pub fn check_connection(st: &mut PsqlState) {
    if !st.conn.as_ref().is_some_and(PgConn::connection_bad) {
        return;
    }
    if !st.interactive {
        log::error("connection to server was lost");
        std::process::exit(EXIT_BADCONN);
    }
    let _ = write!(std::io::stderr(), "The connection to the server was lost. Attempting reset: ");
    connect::reset(st);
}

/// command_no_begin (common.c): whether AUTOCOMMIT off sends no BEGIN before
/// `query`: it controls transactions itself, or cannot run inside one.
fn no_begin(query: &[u8]) -> bool {
    let mut rest = query;
    let mut word = || {
        rest = skip_blank(rest);
        let len = rest.iter().position(|b| !b.is_ascii_alphabetic()).unwrap_or(rest.len());
        let (word, behind) = rest.split_at(len);
        rest = behind;
        word.to_ascii_lowercase()
    };
    match &word()[..] {
        b"abort" | b"begin" | b"start" | b"commit" | b"end" | b"rollback" | b"vacuum" => true,
        b"prepare" => word() == b"transaction",
        b"cluster" => word().is_empty(),
        b"alter" => word() == b"system",
        b"discard" => word() == b"all",
        b"create" => {
            let mut what = word();
            if what == b"unique" {
                what = word();
            }
            matches!(&what[..], b"database" | b"tablespace") || what == b"index" && word() == b"concurrently"
        }
        b"drop" | b"reindex" => {
            let what = word();
            matches!(&what[..], b"database" | b"system" | b"tablespace")
                || matches!(&what[..], b"index" | b"table") && word() == b"concurrently"
        }
        _ => false,
    }
}

/// skip_white_space (common.c): blanks and comments, which may nest.
fn skip_blank(mut s: &[u8]) -> &[u8] {
    loop {
        s = &s[s.iter().take_while(|b| b.is_ascii_whitespace() || **b == 0x0b).count()..];
        if s.starts_with(b"--") {
            s = &s[s.iter().position(|&b| b == b'\n').unwrap_or(s.len())..];
        } else if s.starts_with(b"/*") {
            let mut depth = 0;
            while !s.is_empty() {
                let step = match s {
                    [b'/', b'*', ..] => 1,
                    [b'*', b'/', ..] => -1,
                    _ => 0,
                };
                depth += step;
                s = &s[if step == 0 { 1 } else { 2 }..];
                if depth == 0 {
                    break;
                }
            }
        } else {
            return s;
        }
    }
}

/// A command of psql's own around the user's; false = it failed, which is
/// reported here.
fn control(conn: &mut PgConn, command: &str) -> bool {
    let failed = match conn.exec(command) {
        Ok(r) if r.status == ExecStatus::CommandOk => return true,
        Ok(r) => error_text(conn, &r, ""),
        Err(e) => format!("{e:?}").into(),
    };
    log::info(failed);
    false
}

type Vars = std::collections::BTreeMap<Vec<u8>, Vec<u8>>;

/// PQcmdTuples, "0" where it has none.
fn row_count(tag: &str) -> &str {
    let count = match tag.split_once(' ') {
        Some(("INSERT", rest)) => rest.split_once(' ').map(|(_, count)| count),
        Some(("SELECT" | "UPDATE" | "DELETE" | "MERGE" | "FETCH" | "MOVE" | "COPY", count)) => Some(count),
        _ => None,
    };
    count.filter(|c| !c.is_empty() && c.bytes().all(|b| b.is_ascii_digit())).unwrap_or("0")
}

/// PQoidValue, "0" where it has none.
fn last_oid(tag: &str) -> &str {
    let oid = tag.strip_prefix("INSERT ").and_then(|rest| rest.split(' ').next());
    oid.filter(|o| o.parse::<u32>().is_ok() && !o.starts_with('+')).unwrap_or("0")
}

/// SetResultVariables of a success.
fn tell_success(vars: &mut Vars, count: &str) {
    for (name, value) in [("ERROR", "false"), ("SQLSTATE", "00000"), ("ROW_COUNT", count)] {
        vars.insert(name.into(), value.into());
    }
}

/// SetResultVariables of a failure, the server's or (None) the client's.
fn tell_failure(vars: &mut Vars, diag: Option<&pgclient::ErrorFields>) {
    let (state, message) = diag.map_or(("", ""), |d| (&d.sqlstate, &d.primary));
    for (name, value) in [
        ("ERROR", "true"), ("SQLSTATE", state), ("ROW_COUNT", "0"),
        ("LAST_ERROR_SQLSTATE", state), ("LAST_ERROR_MESSAGE", message),
    ] {
        vars.insert(name.into(), value.into());
    }
}

/// Send one SQL statement (simple protocol) and render every result, as
/// psql's SendQuery/ExecQueryAndProcessResults does. Returns success.
/// `num_copy_from_stdin`: COPY ... FROM STDIN commands in `query`, or -1.
pub fn send_query(st: &mut PsqlState, query: &[u8], num_copy_from_stdin: i32) -> bool {
    let std_strings = st.standard_strings();
    // upstream 29921259e83b (18.6): Teach psql to skip in-line COPY ... FROM STDIN data after a failure.
    let mut num_copy_from_stdin = if num_copy_from_stdin < 0 {
        Scanner::count_copy_from_stdin_in(query, st.popt.encoding, std_strings)
    } else {
        num_copy_from_stdin
    };
    let copy_prompt = (num_copy_from_stdin != 0 && st.source.borrow().is_stdin && st.stdin_is_tty)
        .then(|| prompt::plain(&prompt::text(st, "PROMPT3", None)));
    let Some(conn) = st.conn.as_mut() else {
        log::error("You are currently not connected to a database.");
        return false;
    };
    // ECHO, of which mainloop.rs and main.rs do "all".
    let echo = st.vars.get(&b"ECHO"[..]).map(|v| v.to_ascii_lowercase()).unwrap_or_default();
    if echo == b"queries" {
        put([query, b"\n"].concat());
        let _ = std::io::stdout().flush();
    }
    let cancellable = cancel::Cancellable::new(conn);
    if !st.autocommit && conn.transaction_status() == TransactionStatus::Idle && !no_begin(query) {
        if !control(conn, "BEGIN") {
            return false; // a lost connection is the next statement's to find, which then does not run either
        }
    }
    // ON_ERROR_ROLLBACK: a failed statement takes only itself back.
    let savepoint = st.on_error_rollback.is_some_and(|always| always || st.interactive)
        && conn.transaction_status() == TransactionStatus::InTrans;
    if savepoint && !control(conn, "SAVEPOINT pg_psql_temporary_savepoint") {
        return false;
    }
    let mut savepoint_gone = false;
    let start = std::time::Instant::now();
    if !conn.send_query(query) {
        log::info(conn.error_message());
        tell_failure(&mut st.vars, None);
        check_connection(st);
        return false;
    }
    let mut ok = true;
    // COPY OUT's tag would go to the same place as its data just went.
    let mut hide_tag = false;
    let mut told = String::new();
    loop {
        let r = match conn.get_result_or_copy_in() {
            Ok(Some(r)) => r,
            Ok(None) => break,
            Err(e) => {
                log::error(format!("{e:?}"));
                ok = false;
                break;
            }
        };
        match r.status {
            ExecStatus::TuplesOk | ExecStatus::CommandOk => {
                // Of rows' tags only INSERT, UPDATE, DELETE and MERGE
                // RETURNING's are shown (PrintQueryStatus).
                let returning = ["INSERT", "UPDATE", "DELETE", "MERGE"].iter().any(|p| r.cmd_tag.starts_with(p));
                let tag = (!st.quiet && !hide_tag && (r.status == ExecStatus::CommandOk || returning))
                    .then(|| r.cmd_tag.clone());
                if ok {
                    savepoint_gone |= ["COMMIT", "SAVEPOINT", "RELEASE", "ROLLBACK"].contains(&&r.cmd_tag[..]);
                    tell_success(&mut st.vars, if hide_tag { "0" } else { row_count(&r.cmd_tag) });
                    if !hide_tag && (r.status == ExecStatus::CommandOk || returning) {
                        st.vars.insert(b"LASTOID".to_vec(), last_oid(&r.cmd_tag).into());
                    }
                    if r.status == ExecStatus::TuplesOk {
                        ok = print_table(&st.popt, &mut result_to_table(r));
                    }
                }
                hide_tag = false;
                if !ok {
                    tell_failure(&mut st.vars, None);
                    continue;
                }
                if let Some(tag) = tag {
                    put(tag + "\n");
                    let _ = std::io::stdout().flush();
                }
            }
            ExecStatus::Empty if ok => tell_success(&mut st.vars, "0"),
            ExecStatus::Empty => {}
            ExecStatus::Error => {
                log::info(error_text(conn, &r, &told));
                tell_failure(&mut st.vars, r.diag.as_ref());
                told = r.err;
                ok = false;
            }
            ExecStatus::CopyBoth => {
                log::error("unexpected PQresultStatus: 8");
                std::process::exit(EXIT_BADCONN);
            }
            ExecStatus::CopyIn => {
                // upstream 29921259e83b (18.6): an unrequested COPY_IN
                // is a broken or malicious server; C exits EXIT_BADCONN.
                if num_copy_from_stdin <= 0 {
                    log::info("unexpected COPY_IN result, aborting connection");
                    std::process::exit(EXIT_BADCONN);
                }
                num_copy_from_stdin -= 1;
                let binary = conn.copy_is_binary();
                if copy_prompt.is_some() && !st.quiet {
                    println!("Enter data to be copied followed by a newline.\nEnd with a backslash and a period on a line by itself, or an EOF signal.");
                }
                ok &= handle_copy_in(Some(conn), &mut st.source.borrow_mut(), binary, copy_prompt.as_deref());
            }
            ExecStatus::CopyOut => {
                ok &= handle_copy_out(conn);
                hide_tag = true;
            }
        }
    }
    if !ok && echo == b"errors" {
        log::info([b"STATEMENT:  ", query].concat());
    }
    if savepoint {
        ok &= match conn.transaction_status() {
            TransactionStatus::InError => control(conn, "ROLLBACK TO pg_psql_temporary_savepoint"),
            TransactionStatus::InTrans if !savepoint_gone => control(conn, "RELEASE pg_psql_temporary_savepoint"),
            _ => true,
        };
    }
    drop(cancellable);
    check_connection(st);
    // upstream 29921259e83b (18.6): eat the in-line data of COPY FROM STDIN
    // command(s) that failed before COPY_IN (text assumed).
    for _ in 0..num_copy_from_stdin {
        discard_copy_data(st);
    }
    if st.timing {
        print_timing(start.elapsed().as_secs_f64() * 1000.0);
    }
    if let Some(conn) = st.conn.as_mut() {
        // SET client_encoding takes effect on what is read and shown next.
        let encoding = conn.client_encoding_id();
        if st.popt.encoding != encoding {
            st.popt.encoding = encoding;
            st.vars.insert(b"ENCODING".to_vec(), mbutils::pg_encoding_to_char(encoding).into());
        }
        if st.fd_transport.is_none() {
            conn.consume_input(); // on descriptors that block it would wait
        }
        print_notifications(conn);
    }
    // Ctrl-C came too late for the statement, and stops what follows it.
    ok && !cancel::pressed()
}

/// The in-line data of a COPY that does not happen is read and dropped; a
/// terminal is not asked for any.
pub fn discard_copy_data(st: &PsqlState) {
    let mut source = st.source.borrow_mut();
    if !(source.is_stdin && st.stdin_is_tty) {
        handle_copy_in(None, &mut source, false, None);
    }
}

const COPYBUFSIZ: usize = 8192;

/// handleCopyIn: the current command source up to "\." or its end goes to the
/// server as it is, or nowhere when `conn` is None. `prompt`: a user types it.
fn handle_copy_in(conn: Option<&mut PgConn>, input: &mut Input, binary: bool, prompt: Option<&[u8]>) -> bool {
    let done = copy_in(conn, input, binary, prompt);
    input.clear_end();
    done
}

fn copy_in(mut conn: Option<&mut PgConn>, input: &mut Input, binary: bool, prompt: Option<&[u8]>) -> bool {
    let ask = || {
        put(prompt.unwrap_or_default());
        let _ = std::io::stdout().flush();
    };
    if binary {
        ask();
    }
    let mut read_ok = true;
    let mut why = "";
    let failure = |e: std::io::Error| match e.kind() {
        ErrorKind::Interrupted => "canceled by user",
        _ => "aborted because of read failure",
    };
    let mut sent = true;
    let mut buf = Vec::with_capacity(COPYBUFSIZ);
    let mut at_line_begin = true;
    let mut done = false;
    while !done && sent {
        if binary {
            match input.read_some() {
                Ok(b) => buf = b,
                Err(e) => {
                    (read_ok, why) = (false, failure(e));
                    buf.clear();
                }
            }
            done = buf.is_empty() || !read_ok;
        } else {
            let start = buf.len();
            if at_line_begin {
                ask();
            }
            match input.fgets(COPYBUFSIZ - start, &mut buf) {
                Ok(more) => done = !more,
                Err(e) => (done, read_ok, why) = (true, false, failure(e)),
            }
            if !done {
                let ends = buf.last() == Some(&b'\n');
                if ends && at_line_begin && matches!(&buf[start..], b"\\.\n" | b"\\.\r\n") {
                    done = true;
                    buf.truncate(start);
                }
                if ends {
                    log::next_line();
                }
                at_line_begin = ends;
            }
        }
        // Room is left for a marker, so that no two reads share one.
        if binary || buf.len() >= COPYBUFSIZ - 5 || done {
            if let Some(c) = conn.as_deref_mut().filter(|_| !buf.is_empty()) {
                sent = c.put_copy_data(&buf).is_ok();
            }
            buf.clear();
        }
    }
    let Some(conn) = conn else { return read_ok };
    // The result, good or bad, is the caller's to fetch.
    let ended = if read_ok { conn.put_copy_end() } else { conn.put_copy_fail(why) };
    read_ok && sent && ended.is_ok()
}

/// handleCopyOut: false = the server, the connection or the output failed.
fn handle_copy_out(conn: &mut PgConn) -> bool {
    let mut out = BufWriter::new(std::io::stdout());
    let mut ok = true;
    let mut written = |r: std::io::Result<()>| {
        if let (true, Err(e)) = (ok, r) {
            log::error(format!("could not write COPY data: {}", os_error(&e)));
            ok = false; // complain only once, keep reading
        }
    };
    let failure = loop {
        match conn.get_copy_data() {
            Ok(CopyData::Msg(d)) => written(out.write_all(&d)),
            Ok(CopyData::End) => break None,
            Ok(CopyData::Block) => {
                written(out.flush());
                if conn.wait_readable().is_err() || !conn.consume_input() {
                    break Some([b"COPY data transfer failed: ", conn.error_message().as_bytes()].concat());
                }
            }
            Err(_) if conn.connection_bad() => {
                break Some([b"COPY data transfer failed: ", conn.error_message().as_bytes()].concat());
            }
            Err(_) => break Some(conn.last_error().to_vec()),
        }
    };
    written(out.flush());
    if let Some(message) = failure {
        log::info(message);
        conn.drain(); // the error was the result; nothing but its end follows
        ok = false;
    }
    ok
}

#[cfg(test)]
mod tests {
    use super::{last_oid, no_begin, row_count};

    #[test]
    fn a_row_count_is_a_number() {
        for (tag, count) in [
            ("INSERT 0 3", "3"), ("SELECT 12", "12"), ("COPY 7", "7"), ("CREATE TABLE", "0"), ("INSERT 3", "0"), ("SELECT", "0"),
            ("SELECT 1;truncate/**/pay", "0"), ("SELECT 1 truncate", "0"), ("UPDATE ", "0"), ("", "0"),
        ] {
            assert_eq!(row_count(tag), count, "{tag}");
        }
    }

    #[test]
    fn an_insert_tells_its_row_s_oid() {
        for (tag, oid) in [("INSERT 16405 1", "16405"), ("INSERT 0 3", "0"), ("INSERT 4294967296 1", "0"), ("INSERT x 1", "0"), ("UPDATE 7", "0")] {
            assert_eq!(last_oid(tag), oid, "{tag}");
        }
    }

    #[test]
    fn begin_is_not_sent_before_what_controls_or_refuses_a_transaction() {
        for q in [
            "begin", " /* a /* b */ */ -- c\n START transaction", "end;", "Prepare Transaction 'x'", "vacuum t", "cluster;",
            "create unique index concurrently i on t(a)", "create database d", "drop index concurrently i",
            "reindex table concurrently t", "drop database d", "alter system set a=1", "discard all", "\x0bcommit",
        ] {
            assert!(no_begin(q.as_bytes()), "{q}");
        }
        for q in [
            "", "beginx", "prepare p as select 1", "cluster t", "create index i on t(a)", "drop table t", "discard plans",
            "alter table t add a int", "savepoint s", "/* begin", "delete from t",
        ] {
            assert!(!no_begin(q.as_bytes()), "{q}");
        }
    }
}
