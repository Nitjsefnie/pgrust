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

// Not supported, and refused with its data: that must not run as SQL.
#[test]
fn the_data_of_a_refused_copy_command_is_dropped() {
    let server = server();
    let out = server.psql(&["-q"], b"\\copy t from stdin\ndrop table t;\n\\.\n\\copy t from 'f'\nselect 1;\n");
    assert_eq!(stderr(&out), "\\copy: not supported by this psql port yet\n".repeat(2));
    assert_eq!(server.queries(), ["select 1;"]);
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
    let (queries, err) = sent("\\endif\n\\if maybe\nselect 1;\n");
    assert!(queries.is_empty());
    assert_eq!(
        err,
        "\\endif: no matching \\if\nunrecognized value \"maybe\" for \"\\if expression\": Boolean expected\n\
         reached EOF without finding closing \\endif(s)\n"
    );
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
