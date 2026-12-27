//! A script reaches the server as it is written: byte for byte, all of it, and
//! a failure on the way shows in the exit status as C psql's does.

mod fake_server;
use fake_server::{msg, one_value, Server};
use std::process::Output;

fn answer(query: &[u8]) -> Vec<u8> {
    match query {
        q if q.starts_with(b"bad") => msg(b'E', b"SERROR\0C42601\0Mno good \xe9\0\0"),
        q if q.starts_with(b"show") => one_value(b"n\xe9", b"v\xff\xfe"),
        _ => Vec::new(),
    }
}

fn server() -> Server {
    Server::start("LATIN1", answer)
}

struct File(std::path::PathBuf);

impl File {
    fn new(name: &str, content: &[u8]) -> File {
        let p = std::env::temp_dir().join(format!("psql_script_{name}_{}", std::process::id()));
        std::fs::write(&p, content).unwrap();
        File(p)
    }

    fn path(&self) -> &str {
        self.0.to_str().unwrap()
    }
}

impl Drop for File {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

fn status(out: &Output) -> i32 {
    out.status.code().unwrap_or(-1)
}

fn stderr(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).into_owned()
}

const COPY: &[u8] = b"create table t (a text);\ncopy t from stdin;\nok\ncaf\xe9\ndrop table t;\n\\\\echo x\n\\.\nselect 'last \xe9';\n";
const ROWS: &[u8] = b"ok\ncaf\xe9\ndrop table t;\n\\\\echo x\n";

#[test]
fn copy_data_that_is_not_utf8_stays_data() {
    let file = File::new("copy", COPY);
    let include = format!("\\i {}\n", file.path());
    for (args, stdin) in [
        (vec!["-q"], COPY),
        (vec!["-q", "-f", file.path()], b"".as_slice()),
        (vec!["-q", "-f", "-"], COPY),
        (vec!["-q"], include.as_bytes()),
    ] {
        let server = server();
        let out = server.psql(&args, stdin);
        assert_eq!((status(&out), stderr(&out)), (0, String::new()), "{args:?}");
        assert_eq!(server.copied(), ROWS, "{args:?}");
        let want: [&[u8]; 3] = [b"create table t (a text);\0", b"copy t from stdin;\0", b"select 'last \xe9';\0"];
        assert_eq!(server.seen(b'Q'), want, "{args:?}");
    }
}

#[test]
fn a_command_s_copy_reads_standard_input() {
    let server = server();
    let out = server.psql(&["-c", "copy t from stdin", "-c", "select 1"], b"a\xe9\nb\n");
    assert_eq!(status(&out), 0, "{}", stderr(&out));
    assert_eq!(server.copied(), b"a\xe9\nb\n");
    assert_eq!(server.queries().len(), 2);
}

#[test]
fn values_names_and_messages_are_shown_as_their_bytes() {
    let server = server();
    let out = server.psql(&["-A", "-c", "show", "-c", "bad"], b"");
    assert_eq!(out.stdout, b"n\xe9\nv\xff\xfe\n(1 row)\n");
    assert_eq!(out.stderr, b"ERROR:  no good \xe9\n");
}

#[test]
fn options_and_variables_are_bytes() {
    use std::os::unix::ffi::OsStrExt;
    let server = server();
    let arg = |b: &'static [u8]| std::ffi::OsStr::from_bytes(b);
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_psql"))
        .args(["-h", "127.0.0.1", "-p", &server.port.to_string(), "-U", "u", "-q"])
        .args([arg(b"-vv=\xe9"), arg(b"-c"), arg(b"select '\xe9'"), arg(b"-c"), arg(b"\\echo :v"), arg(b"d")])
        .output()
        .unwrap();
    assert_eq!((status(&out), stderr(&out)), (0, String::new()));
    assert_eq!(server.seen(b'Q'), [b"select '\xe9'\0"]);
    assert_eq!(out.stdout, b"\xe9\n");
}

#[test]
fn a_read_error_is_no_end_of_file() {
    let server = server();
    let out = server.psql(&["-f", "/"], b"");
    assert_eq!((status(&out), stderr(&out).as_str()), (1, "psql:/: error: could not read from input file: Is a directory\n"));
    let out = server.psql(&["-f", "/nonexistent.sql"], b"");
    assert_eq!((status(&out), stderr(&out).as_str()), (1, "psql: error: /nonexistent.sql: No such file or directory\n"));
    assert!(server.queries().is_empty());
}

// The text of each read of 1024 bytes ends at its first NUL.
#[test]
fn a_nul_ends_the_text_of_its_read() {
    let server = server();
    server.psql(&["-q"], b"select 1\0 junk;\n;\ncopy t from stdin;\na\0b\nc\n\\.\n");
    assert_eq!(server.queries(), ["select 1;", "copy t from stdin;"]);
    assert_eq!(server.copied(), b"ac\n");
}

#[test]
fn blank_lines_in_a_literal_are_kept() {
    let server = server();
    server.psql(&["-q"], b"select 'a\n\n\nb';\n\n\nselect\n\n2;");
    assert_eq!(server.queries(), ["select 'a\n\n\nb';", "select\n2;"]);
}

#[test]
fn a_very_long_line_arrives_whole() {
    let server = server();
    let line = format!("select '{}';", "\u{e9}'';".repeat(500_000));
    server.psql(&["-q"], line.as_bytes());
    assert_eq!(server.queries(), [line]);
}

#[test]
fn a_double_backslash_goes_back_to_sql() {
    let server = server();
    let out = server.psql(&["-q"], b"\\echo a b \\\\ select 1; \\echo c\nselect 2 \\echo d\n;\n");
    assert_eq!(out.stdout, b"a b\nc\nd\n");
    assert_eq!(server.queries(), ["select 1;", "select 2 \n;"]);
}

#[test]
fn the_rest_of_a_line_behind_a_failed_command_is_dropped() {
    let server = server();
    let out = server.psql(&["-q"], b"\\nonsense \\echo x \\\\ select 1;\nselect 2;\n");
    assert_eq!((status(&out), stderr(&out).as_str()), (0, "invalid command \\nonsense\n"));
    assert!(out.stdout.is_empty());
    assert_eq!(server.queries(), ["select 2;"]);
}

#[test]
fn an_error_stops_a_script_that_asks_for_it() {
    let inner = File::new("inner", b"bad;\nselect 'inner';\n");
    let include = format!("\\i {}\nselect 'after';\n", inner.path());
    for (script, stops) in [
        ("bad;\nselect 1;", 3),
        ("\\nonsense\nselect 1;", 3),
        ("\\set ON_ERROR_STOP nonsense\nselect 1;", 3),
        (&include, 3),
        ("bad", 3),
    ] {
        let server = server();
        assert_eq!(status(&server.psql(&["-q"], script.as_bytes())), 0, "{script}");
        for set in ["\\set ON_ERROR_STOP\n", "\\set ON_ERROR_STOP yes\n"] {
            let server = self::server();
            let script = format!("{set}{script}");
            assert_eq!(status(&server.psql(&["-q"], script.as_bytes())), stops, "{script}");
            assert!(server.queries().iter().all(|q| q.starts_with("bad")), "{script}");
        }
    }
}

#[test]
fn orders_run_in_turn_and_the_last_one_tells_the_status() {
    let file = File::new("order", b"select 'file';\n");
    let run = |args: &[&str]| {
        let server = server();
        let out = server.psql(args, b"");
        (status(&out), server.queries())
    };
    let f = file.path();
    assert_eq!(run(&["-c", "select 1", "-f", f, "-c", "select 2"]).1, ["select 1", "select 'file';", "select 2"]);
    assert_eq!(run(&["-c", "bad", "-c", "select 1"]), (0, vec!["bad".into(), "select 1".into()]));
    assert_eq!(run(&["-c", "select 1", "-c", "bad"]).0, 1);
    assert_eq!(run(&["-v", "ON_ERROR_STOP=1", "-c", "bad", "-c", "select 1"]), (1, vec!["bad".into()]));
    assert_eq!(run(&["-c", "\\nonsense"]).0, 1);
    assert_eq!(run(&["-v", "ON_ERROR_STOP=1", "-c", "\\nonsense", "-f", f]), (1, vec![]));
    assert_eq!(run(&["-v", "bad name=1", "-c", "select 1"]), (1, vec![]));
}

// A script for C's psql uses what this port lacks: nothing behind it runs,
// whatever ON_ERROR_STOP says, nor the statement it stood in.
#[test]
fn a_script_ends_at_what_psql_lacks() {
    for what in [
        "\\copy t to 'backup'", "\\copy t from stdin", "\\o backup", "\\! dump t", "\\gset", "begin \\g", "select 1 \\gexec",
        "delete from t \\gdesc", "\\cd sub", "\\ir guard.sql", "\\encoding LATIN1", "\\dRp", "\\pset null x", "\\set v `echo a`",
        "\\if `true`", "\\if off\n\\elif `true`", "\\set SINGLESTEP on", "\\set SINGLELINE",
    ] {
        let inner = File::new("lacks", format!("{what}\ntruncate t;\n").as_bytes());
        let include = format!("\\i {}\ntruncate t;\n", inner.path());
        for (args, script) in [(vec!["-q"], include.as_str()), (vec!["-q", "-f", inner.path(), "-c", "truncate t"], "")] {
            let server = server();
            let out = server.psql(&args, script.as_bytes());
            assert_eq!((status(&out), server.queries()), (3, vec![]), "{what}");
            assert!(stderr(&out).ends_with(" is not supported by this psql\n"), "{what}: {}", stderr(&out));
        }
    }
}

#[test]
fn what_is_not_run_may_use_anything() {
    let script = "\\if off\n\\copy t to 'f'\n\\set v `echo a`\n\\gexec\n\\endif\n\\if on\n\\elif `echo a`\n\\endif\n\\echo 'a `quoted` one' \"b`\" \\\\ select '`';\n";
    assert_eq!(sent(script), (vec!["select '`';".into()], String::new()));
    // C's psql does not know this one in any branch.
    let (queries, err) = sent("\\if off\n\\nonsense\n\\endif\nselect 1;\n");
    assert_eq!((queries, err.as_str()), (vec!["select 1;".into()], "invalid command \\nonsense\n"));
}

#[test]
fn a_script_can_ask_how_a_statement_went() {
    let script = "\\if :{?SERVER_VERSION_NUM}\n\\echo :SERVER_VERSION_NUM :DBNAME :LAST_ERROR_SQLSTATE\n\\endif\nshow;\n\
                  \\echo :ERROR :ROW_COUNT\nbad;\n\\echo :ERROR :SQLSTATE :ROW_COUNT\n\\if :ERROR\n\\q\n\\endif\ntruncate t;\n";
    let server = server();
    let out = server.psql(&["-qAt", "d"], script.as_bytes());
    assert_eq!(out.stdout, b"180007 d 00000\nv\xff\xfe\nfalse 1\ntrue 42601 0\n");
    assert_eq!(server.queries(), ["show;", "bad;"]);
}

#[test]
fn a_psqlrc_is_read_and_ends_nothing() {
    let rc = File::new("rc", b"\\nonsense\n\\set AUTOCOMMIT off\n\\set ON_ERROR_STOP on\n");
    let run = |args: &[&str]| {
        let server = server();
        let out = server.psql_with(&[("PSQLRC", rc.path())], args, b"bad;\nselect 1;\n");
        (status(&out), server.queries())
    };
    assert_eq!(run(&["-q"]), (3, vec!["BEGIN".into(), "bad;".into()]));
    assert_eq!(run(&["-qX"]), (0, vec!["bad;".into(), "select 1;".into()]));
}

// C would have set up something the statements count on.
#[test]
fn a_psqlrc_that_uses_what_psql_lacks_ends_a_script() {
    for text in ["\\pset null x\n\\set AUTOCOMMIT off\n", "\\if `false`\ndelete from t;\n\\endif\n", "select 1 \\gset\n"] {
        let rc = File::new("rc_lacks", text.as_bytes());
        let server = server();
        let out = server.psql_with(&[("PSQLRC", rc.path())], &["-q"], b"delete from t;\n");
        assert_eq!((status(&out), server.queries()), (3, vec![]), "{text}");
    }
}

#[test]
fn a_value_psql_does_not_know_fails_the_command() {
    for set in [
        "VERBOSITY bogus", "ECHO x", "HISTCONTROL x", "FETCH_COUNT x", "SHOW_ALL_RESULTS x", "SHOW_CONTEXT x", "WATCH_INTERVAL x",
        "ECHO_HIDDEN x", "HIDE_TABLEAM x",
    ] {
        let server = server();
        let out = server.psql(&["-q"], format!("\\set ON_ERROR_STOP on\n\\set {set}\ndelete from t;\n").as_bytes());
        assert_eq!((status(&out), server.queries()), (3, vec![]), "{set}");
    }
    for pattern in ["a.b.c.d", "other.public.t"] {
        let server = server();
        let out = server.psql(&["-q"], format!("\\set ON_ERROR_STOP on\n\\dt {pattern}\ndelete from t;\n").as_bytes());
        assert_eq!((status(&out), server.queries()), (3, vec![]), "{pattern}");
    }
}

#[test]
fn a_file_s_tilde_is_the_home() {
    let file = File::new("tilde", b"begin;\n");
    let (home, name) = file.path().rsplit_once('/').unwrap();
    let server = server();
    let out = server.psql_with(&[("HOME", home)], &["-qX"], format!("\\i ~/{name}\n\\x auto \\\\ select 1;\n").as_bytes());
    assert_eq!((status(&out), server.queries()), (0, vec!["begin;".into(), "select 1;".into()]), "{}", stderr(&out));
}

#[test]
fn echo_shows_what_it_is_asked_for() {
    let out = |script: &str| {
        let out = server().psql(&["-q"], script.as_bytes());
        (String::from_utf8_lossy(&out.stdout).into_owned(), stderr(&out))
    };
    assert_eq!(out("\\set ECHO queries\nselect 1;\n\\echo x\n").0, "select 1;\nx\n");
    assert_eq!(out("\\set ECHO all\nselect 1;\n\\echo x\n").0, "select 1;\n\\echo x\nx\n");
    assert!(out("\\set ECHO errors\nbad;\n").1.ends_with("STATEMENT:  bad;\n"));
    let (shown, _) = out("\\set ECHO_HIDDEN noexec\n\\dn\n");
    assert!(shown.starts_with("/******** QUERY *********/\nSELECT n.nspname"), "{shown}");
}

#[test]
fn messages_are_as_long_as_verbosity_says() {
    for (verbosity, want) in [("terse", "ERROR:  no good"), ("sqlstate", "ERROR:  42601\n"), ("verbose", "ERROR:  42601: no good")] {
        let out = server().psql(&["-q"], format!("\\set VERBOSITY {verbosity}\nbad;\n").as_bytes());
        assert!(stderr(&out).starts_with(want), "{}", stderr(&out));
    }
}

#[test]
fn an_empty_statement_went_well() {
    let out = server().psql(&["-q"], b"\\echo :LASTOID\nbad;\n;\n\\echo :ERROR :SQLSTATE\n\\unset ENCODING\nselect 1;\n\\echo :ENCODING\n");
    assert_eq!(out.stdout, b":LASTOID\nfalse 00000\n:ENCODING\n", "{}", stderr(&out));
}

/// psql reading a pipe that stays open: `typed` arrives, then Ctrl-C with
/// `last` and the pipe's end behind it.
fn interrupted(typed: &[u8], last: &[u8]) -> (Option<i32>, Server) {
    use std::io::Write;
    use std::time::Duration;
    let server = server();
    let mut child = server.command(&[], &["-q"]).spawn().unwrap();
    let mut stdin = child.stdin.take().unwrap();
    stdin.write_all(typed).unwrap();
    for _ in 0..200 {
        if server.queries().last().is_some_and(|q| q == "select 1;" || q == "copy t from stdin;") {
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    std::thread::sleep(Duration::from_millis(100)); // it waits for its input now
    // SAFETY: the child has not been waited for, so the number is still its.
    unsafe { libc::kill(child.id() as i32, libc::SIGINT) };
    let _ = stdin.write_all(last);
    drop(stdin);
    (child.wait().unwrap().code(), server)
}

#[test]
fn ctrl_c_drops_what_was_read_of_a_statement() {
    for last in [&b""[..], b" where id = 1;\n", b";\ntruncate t;\n"] {
        let (status, server) = interrupted(b"select 1;\ndelete from t", last);
        assert_eq!((status, server.queries()), (Some(3), vec!["select 1;".into()]));
    }
}

#[test]
fn ctrl_c_fails_the_copy_it_interrupts() {
    // The copy alone: what stands behind it runs, as behind any other failure.
    let (status, server) = interrupted(b"copy t from stdin;\na\nb\n", b"select 2;\n");
    assert_eq!((status, server.seen(b'f')), (Some(0), vec![b"canceled by user\0".to_vec()]));
    assert!(server.seen(b'c').is_empty());
    assert_eq!(server.queries(), ["copy t from stdin;", "select 2;"]);
}

#[test]
fn a_connect_that_cannot_be_read_leaves_a_script_without_a_connection() {
    for name in [&b"\"dbname=x usr=postgres\""[..], b"\"postgresql://h:port:x/\"", b"-reuse-previous=on \"a=b\"", b"caf\xe9"] {
        let server = server();
        let out = server.psql(&["-q"], &[b"\\c ", name, b"\ndelete from t;\n"].concat());
        assert_eq!((status(&out), server.queries().len()), (2, 0), "{}", stderr(&out));
    }
}

#[test]
fn bytes_the_encoding_refuses_are_left_to_the_server() {
    let server = Server::start("UTF8", answer);
    server.psql(&["-q"], b"\\dt \xe9\n");
    let queries = server.seen(b'Q');
    assert!(queries.len() == 1 && queries[0].windows(4).any(|w| w == b"'\xc0 '"), "a query that fails, not none");
}

#[test]
fn a_dump_in_custom_format_is_not_run() {
    let server = server();
    let out = server.psql(&["-q"], b"PGDMP\x01\x0e;\nselect 1;\n");
    assert_eq!(status(&out), 1);
    assert!(server.queries().is_empty());
}

#[test]
fn a_backslash_d_outlives_answers_of_too_few_columns() {
    let kinds: [fn(&[u8]) -> Vec<u8>; 5] = [
        |_| one_value(b"x", b"r"),
        |_| one_value(b"x", b"v"),
        |_| one_value(b"x", b"i"),
        |_| one_value(b"x", b"S"),
        // The relation is there, and nothing else about it is.
        |q| if q.starts_with(b"SELECT c.oid") { one_value(b"x", b"1") } else { msg(b'C', b"SELECT 0\0") },
    ];
    for (i, reply) in kinds.into_iter().enumerate() {
        let out = Server::start("UTF8", reply).psql(&["-c", "\\d t"], b"");
        assert_eq!(status(&out), 0, "{i}: {}", stderr(&out));
    }
}

/// The queries a script sends, and what psql says on standard error.
fn sent(script: &str) -> (Vec<String>, String) {
    let server = server();
    let out = server.psql(&["-q"], script.as_bytes());
    assert_eq!(status(&out), 0, "{script}");
    (server.queries(), stderr(&out))
}

#[test]
fn a_branch_not_taken_is_not_run() {
    let script = "\\set v 1\n\\if false\ndrop table a;\n\\set v 2\n\\if true\ndrop table b;\n\\else\ndrop table c;\n\\endif\n\
                  \\elif :{?none}\ndrop table d;\n\\elif :{?v}\nselect :v;\n\\elif on\ndrop table e;\n\\else\ndrop table f;\n\\endif\n\
                  select 2 \\if 0 \\\\ + ( 3 \\else \\\\ + 4 \\endif \\\\ + 5;\n";
    let (queries, err) = sent(script);
    assert_eq!((queries, err.as_str()), (vec!["select 1;".into(), "select 2  + 4  + 5;".into()], ""));
    for g in ["\\g (format=csv) |cat", "\\gx (format=csv title='a b') |cat", "\\g ( format=csv border=2 ) |cat", "\\g |cat"] {
        assert_eq!(sent(&format!("\\if false\nselect 1 {g} \\endif\nselect 2;\n\\endif\n")), (Vec::new(), String::new()), "{g}");
    }
    let (queries, err) = sent("\\endif\n\\if maybe\nselect 1;\n");
    assert!(queries.is_empty());
    assert_eq!(
        err,
        "\\endif: no matching \\if\nunrecognized value \"maybe\" for \"\\if expression\": Boolean expected\n\
         reached EOF without finding closing \\endif(s)\n"
    );
}

// libpq hashes it: the password itself leaves for nowhere.
#[test]
fn a_new_password_is_sent_as_its_hash() {
    fn shown(query: &[u8]) -> Vec<u8> {
        if query.starts_with(b"show") { one_value(b"password_encryption", b"scram-sha-256") } else { Vec::new() }
    }
    let server = Server::start("UTF8", shown);
    let out = server.psql(&["-q", "-c", "\\password Bob"], b"s3cret\ns3cret\n");
    assert_eq!(status(&out), 0, "{}", stderr(&out));
    let queries = server.queries();
    assert!(queries[1].starts_with("ALTER USER \"bob\" PASSWORD 'SCRAM-SHA-256$4096:"), "{queries:?}");
    assert!(!queries.concat().contains("s3cret"));
    let out = server.psql(&["-q", "-c", "\\password bob"], b"a\nb\n");
    assert_eq!((status(&out), server.queries().len()), (1, 2), "{}", stderr(&out));
}

#[test]
fn a_reset_query_is_not_sent() {
    assert_eq!(sent("drop table a\n\\r\nselect 1;\n").0, ["select 1;"]);
}

#[test]
fn without_autocommit_a_statement_begins_a_transaction() {
    let (queries, _) = sent("\\set AUTOCOMMIT off\ndelete from t;\nvacuum t;\n\\set AUTOCOMMIT on\nselect 1;\n");
    assert_eq!(queries, ["BEGIN", "delete from t;", "vacuum t;", "select 1;"]);
}

#[test]
fn an_empty_part_of_a_name_matches_nothing() {
    let server = Server::start("UTF8", |_| msg(b'C', b"SELECT 0\0"));
    server.psql(&["-q"], b"\\set t ''\n\\dt :t\n\\dt public.\n\\dt ''\n\\dt *\n");
    let queries = server.queries();
    assert_eq!(queries.len(), 4);
    for q in &queries[..3] {
        assert!(q.contains("c.relname OPERATOR(pg_catalog.~) '^()$'"), "{q}");
    }
    assert!(!queries[3].contains("^("), "{}", queries[3]);
}

#[test]
fn echo_hidden_noexec_changes_no_password() {
    let server = server();
    let out = server.psql(&["-q", "-c", "\\set ECHO_HIDDEN noexec", "-c", "\\password"], b"s3cret\ns3cret\n");
    assert_eq!((status(&out), server.queries()), (1, vec![]), "{}", stderr(&out));
}

#[test]
fn service_is_a_variable_only_with_one() {
    let file = File::new("service", b"[box]\nuser=bob\n");
    let script = b"\\echo :SERVICE :USER\n";
    let with = server().psql_with(&[("PGSERVICEFILE", file.path()), ("PGSERVICE", "box")], &["-q"], script);
    assert!(with.stdout.starts_with(b"box "), "{:?}", with.stdout);
    assert!(server().psql(&["-q"], script).stdout.starts_with(b":SERVICE "));
}

// What a psqlrc has behind such a command may keep the user from damage.
#[test]
fn a_line_of_a_psqlrc_goes_on_behind_what_psql_lacks() {
    let rc = File::new("rc_line", b"\\pset null x \\\\ \\set A 1\n\\set SINGLESTEP on \\\\ \\set B 2\n\\echo `x` \\\\ \\set C 3\n\\! x \\\\ \\set D 4\n\\set ON_ERROR_STOP on\n\\pset null x \\\\ \\set E 5\n\\set F 6\n");
    let env = [("PSQLRC", rc.path()), ("PSQL_INTERACTIVE", "1")];
    let out = server().psql_with(&env, &["-q"], b"\\echo :A :B :C :D :E :F\n");
    let shown = String::from_utf8_lossy(&out.stdout).into_owned();
    assert!(shown.contains("1 2 3 :D 5 6\n"), "{shown} {}", stderr(&out));
}

/// psql with two actions, the first of them ended by Ctrl-C.
fn interrupted_action(second: &[&str], stdin: &[u8]) -> (Option<i32>, Vec<String>, Server) {
    use std::time::Duration;
    fn slow(query: &[u8]) -> Vec<u8> {
        if query.starts_with(b"select") {
            std::thread::sleep(Duration::from_millis(600));
        }
        Vec::new()
    }
    use std::io::Write;
    let server = Server::start("UTF8", slow);
    let mut child = server.command(&[], &[&["-q", "-c", "select 1"], second].concat()).spawn().unwrap();
    child.stdin.take().unwrap().write_all(stdin).unwrap();
    while server.queries().is_empty() {
        std::thread::sleep(Duration::from_millis(20));
    }
    std::thread::sleep(Duration::from_millis(100));
    // SAFETY: the child has not been waited for, so the number is still its.
    unsafe { libc::kill(child.id() as i32, libc::SIGINT) };
    let status = child.wait().unwrap().code();
    (status, server.queries(), server)
}

#[test]
fn ctrl_c_in_a_command_keeps_the_files_behind_it_from_running() {
    let file = File::new("after", b"truncate t;\n");
    let (status, queries, _) = interrupted_action(&["-c", "delete from t", "-f", file.path()], b"");
    assert_eq!((status, queries), (Some(3), vec!["select 1".into(), "delete from t".into()]));
}

// Its data would be the next command's text.
#[test]
fn an_old_ctrl_c_leaves_a_copy_its_data() {
    let (_, queries, server) = interrupted_action(&["-c", "copy t from stdin"], b"a\n\\.\n");
    assert_eq!(queries, ["select 1", "copy t from stdin"]);
    assert_eq!((server.copied(), server.seen(b'f').len()), (b"a\n".to_vec(), 0));
}
