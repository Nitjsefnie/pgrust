//! What a client process of its own (bin/psql) needs of a connection: waits
//! without a backend latch, text as bytes, COPY FROM STDIN, parameter arrays,
//! a pipe for a transport, and libpq's quoting.
use std::io::{Read, Write};
use std::os::fd::AsRawFd;

use crate::tests::test_conn;
use crate::*;

fn ready() -> Vec<u8> {
    msg(b'Z', b"I")
}

#[test]
fn a_client_without_a_latch_waits_for_the_answer() {
    let (mut conn, mut server) = test_conn();
    assert!(conn.send_query("select 1"));
    let t = std::thread::spawn(move || {
        let mut query = [0u8; 14];
        server.read_exact(&mut query).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(50));
        server.write_all(&[msg(b'C', b"SELECT 1\0"), ready()].concat()).unwrap();
        server.read_exact(&mut query).unwrap();
    });
    assert_eq!(conn.get_result().unwrap().unwrap().cmd_tag, "SELECT 1");
    assert!(conn.get_result().unwrap().is_none());
    // The server gone.
    assert!(conn.send_query("select 1"));
    let r = conn.get_result().unwrap().unwrap();
    assert!(r.err.starts_with(SERVER_CLOSED_MSG), "{}", r.err);
    assert!(conn.connection_bad());
    t.join().unwrap();
}

#[test]
fn copy_in_is_served_only_through_its_own_method() {
    let (mut conn, mut server) = test_conn();
    assert!(conn.send_query("select 1"));
    conn.inbuf = msg(b'G', &[1, 0, 0]);
    let r = conn.get_result().unwrap().unwrap();
    assert_eq!(r.status, ExecStatus::Error);
    assert_eq!(r.err, "unexpected message type \"G\" from server");
    assert!(conn.connection_bad());
    assert!(conn.get_result().unwrap().is_none(), "a drain loop ends");
    drop(server);

    (conn, server) = test_conn();
    assert!(conn.send_query("copy t from stdin"));
    conn.inbuf = msg(b'G', &[0, 0, 1, 0, 0]);
    for _ in 0..2 {
        assert_eq!(conn.get_result_or_copy_in().unwrap().unwrap().status, ExecStatus::CopyIn);
    }
    assert!(!conn.copy_is_binary());
    conn.put_copy_data(b"caf\xe9\n").unwrap();
    conn.put_copy_end().unwrap();
    // A second COPY in the same command string, failed by the client.
    conn.inbuf = [msg(b'C', b"COPY 1\0"), msg(b'G', &[1, 0, 0])].concat();
    assert_eq!(conn.get_result_or_copy_in().unwrap().unwrap().cmd_tag, "COPY 1");
    assert_eq!(conn.get_result_or_copy_in().unwrap().unwrap().status, ExecStatus::CopyIn);
    assert!(conn.copy_is_binary());
    conn.put_copy_fail("no").unwrap();
    conn.inbuf = [msg(b'E', b"SERROR\0Mfailed: no\0\0"), ready()].concat();
    assert_eq!(conn.get_result_or_copy_in().unwrap().unwrap().status, ExecStatus::Error);
    assert!(conn.get_result_or_copy_in().unwrap().is_none());
    drop(conn);
    let mut wire = Vec::new();
    server.read_to_end(&mut wire).unwrap();
    let want = [msg(b'Q', b"copy t from stdin\0"), msg(b'd', b"caf\xe9\n"), msg(b'c', b""), msg(b'f', b"no\0"), msg(b'X', b"")];
    assert_eq!(wire, want.concat());
}

// The server fills both socket buffers with notices before it reads on.
#[test]
fn a_blocked_send_takes_in_what_the_server_has_sent() {
    let (mut conn, mut server) = test_conn();
    assert!(conn.send_query("copy t from stdin"));
    conn.set_notice_processor(|_| {});
    let t = std::thread::spawn(move || {
        let notice = msg(b'N', format!("SNOTICE\0M{}\0\0", "x".repeat(1 << 20)).as_bytes());
        for _ in 0..16 {
            server.write_all(&notice).unwrap();
        }
        server.write_all(&[msg(b'C', b"COPY 1\0"), ready()].concat()).unwrap();
        let mut sink = Vec::new();
        server.read_to_end(&mut sink).unwrap();
    });
    conn.put_copy_data(&vec![b'y'; 16 << 20]).unwrap();
    assert_eq!(conn.get_result().unwrap().unwrap().cmd_tag, "COPY 1");
    drop(conn);
    t.join().unwrap();
}

#[test]
fn text_stays_the_bytes_of_the_client_encoding() {
    thread_local!(static SEEN: std::cell::RefCell<Vec<u8>> = const { std::cell::RefCell::new(Vec::new()) });
    let (mut conn, mut server) = test_conn();
    assert!(conn.send_query(b"select '\xe9' as \"\xe9\" x"));
    conn.set_notice_processor(|m| SEEN.with_borrow_mut(|s| s.extend_from_slice(m)));
    let mut desc = vec![0, 1, 0xe9, 0];
    desc.extend_from_slice(&[0, 0, 0, 0, 0, 0, 0, 0, 0, 25, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0, 0]);
    conn.inbuf = [
        msg(b'S', b"client_encoding\0LATIN1\0"),
        msg(b'N', b"SNOTICE\0Mn\xe9\0\0"),
        msg(b'T', &desc),
        msg(b'C', b"SELECT 0\0"),
        msg(b'E', b"SERROR\0Mat \xe9\0P20\0\0"),
        ready(),
    ]
    .concat();
    assert_eq!(conn.get_result().unwrap().unwrap().status, ExecStatus::TuplesOk);
    assert_eq!(conn.client_encoding_id(), wchar::PG_LATIN1);
    assert_eq!(conn.result_columns(), [(b"\xe9".to_vec(), 25)]);
    SEEN.with_borrow(|s| assert_eq!(s, b"NOTICE:  n\xe9\n"));
    let r = conn.get_result().unwrap().unwrap();
    assert_eq!(r.diag.unwrap().primary, "at \u{fffd}");
    assert_eq!(conn.last_error(), b"ERROR:  at \xe9\nLINE 1: select '\xe9' as \"\xe9\" x\n                           ^\n");
    let mut wire = [0u8; 64];
    let n = server.read(&mut wire).unwrap();
    assert_eq!(wire[..n], msg(b'Q', b"select '\xe9' as \"\xe9\" x\0"));
}

#[test]
fn quoting_follows_pqescapeinternal() {
    let lit = |s: &[u8], enc| escape_internal(s, enc, false);
    let id = |s: &[u8], enc| escape_internal(s, enc, true);
    let utf8 = wchar::PG_UTF8;
    assert_eq!(lit(b"a'b", utf8).unwrap(), b"'a''b'");
    assert_eq!(lit(b"\\' or 1=1 --", utf8).unwrap(), b" E'\\\\'' or 1=1 --'");
    assert_eq!(id(b"a\"b\\c'", utf8).unwrap(), b"\"a\"\"b\\c'\"");
    assert_eq!(lit("é\\".as_bytes(), utf8).unwrap(), " E'é\\\\'".as_bytes());
    assert_eq!(lit(b"\xc3", utf8), Err("incomplete multibyte character"));
    assert_eq!(lit(b"\xc3' or 1=1 --", utf8), Err("invalid multibyte character"));
    assert_eq!(id(b"\xc3\"x", utf8), Err("invalid multibyte character"));
    // SJIS 0x83 0x5c is one character: its second byte is no backslash.
    assert_eq!(lit(b"\x83\x5c", wchar::PG_SJIS).unwrap(), b"'\x83\x5c'");
    assert_eq!(lit(b"\x83\x5c\\", wchar::PG_SJIS).unwrap(), b" E'\x83\x5c\\\\'");
    assert_eq!(lit(b"\xe9'", wchar::PG_LATIN1).unwrap(), b"'\xe9'''");
}

#[test]
fn a_parameter_array_expands_the_first_dbname() {
    let get = |params: &[(&str, Option<&str>)], key: &str| {
        opt(&resolve_params(params, true).unwrap(), key).map(str::to_string)
    };
    let url = [
        ("host", Some("h")),
        ("port", None),
        ("user", Some("")),
        ("dbname", Some("postgresql://u:p@other/db?sslmode=verify-full")),
        ("fallback_application_name", Some("psql")),
    ];
    for (key, want) in [
        ("host", "other"),
        ("user", "u"),
        ("password", "p"),
        ("dbname", "db"),
        ("sslmode", "verify-full"),
        ("fallback_application_name", "psql"),
    ] {
        assert_eq!(get(&url, key).as_deref(), Some(want), "{key}");
    }
    assert_eq!(get(&[("dbname", Some("host=h2 user=v"))], "dbname").as_deref(), Some("v"));
    // Only the first one, and only when asked to.
    assert_eq!(get(&[("dbname", Some("d")), ("dbname", Some("host=x"))], "dbname").as_deref(), Some("host=x"));
    let plain = resolve_params(&[("dbname", Some("host=x"))], false).unwrap();
    assert_eq!(opt(&plain, "dbname"), Some("host=x"));
    assert_eq!(
        resolve_params(&[("dbname", Some("bogus=1"))], true).unwrap_err(),
        "invalid connection option \"bogus\""
    );
}

#[test]
fn a_pair_of_pipes_is_a_transport() {
    let (server_in, to_server) = std::io::pipe().unwrap();
    let (from_server, server_out) = std::io::pipe().unwrap();
    let t = std::thread::spawn(move || {
        let (mut rd, mut wr) = (server_in, server_out);
        let mut len = [0u8; 4];
        rd.read_exact(&mut len).unwrap();
        let mut startup = vec![0u8; be_i32(&len) as usize - 4];
        rd.read_exact(&mut startup).unwrap();
        wr.write_all(&[msg(b'R', &[0, 0, 0, 0]), ready()].concat()).unwrap();
        let mut query = [0u8; 14];
        rd.read_exact(&mut query).unwrap();
        wr.write_all(&[msg(b'C', b"SELECT 1\0"), ready()].concat()).unwrap();
        let mut rest = Vec::new();
        rd.read_to_end(&mut rest).unwrap();
        (startup, query.to_vec(), rest)
    });
    let opts = resolve_params(&[("user", Some("u")), ("dbname", Some("d"))], true).unwrap();
    let mut conn = connect_pipe(from_server.as_raw_fd(), to_server.as_raw_fd(), opts).unwrap().ok().unwrap();
    assert!(conn.send_query("select 1"));
    assert_eq!(conn.get_result().unwrap().unwrap().cmd_tag, "SELECT 1");
    assert!(conn.get_result().unwrap().is_none());
    drop(conn);
    drop(to_server);
    let (startup, query, rest) = t.join().unwrap();
    assert!(startup.windows(9).any(|w| w == b"user\0u\0da"), "{startup:?}");
    assert_eq!(query, msg(b'Q', b"select 1\0"));
    assert_eq!(rest, msg(b'X', b""));
}

// Listens, takes connections into its backlog and says nothing.
fn silent_server() -> (std::net::TcpListener, u16) {
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = l.local_addr().unwrap().port();
    (l, port)
}

fn try_connect(conninfo: String) -> Result<PgConn, String> {
    let opts = parse_conninfo(&conninfo).unwrap();
    connect(opts, &[("user", "u")], WaitEvents { connect: 0, receive: 0 }).unwrap()
}

#[test]
fn connect_timeout_ends_each_attempt_that_gets_no_answer() {
    let (_silent, p) = silent_server();
    let start = std::time::Instant::now();
    // The answer to the SSLRequest, to the ClientHello, to the startup packet.
    for how in ["sslmode=prefer", "sslmode=require sslnegotiation=direct", "sslmode=disable"] {
        let err = try_connect(format!("host=127.0.0.1 port={p} connect_timeout=1 {how}")).err().unwrap();
        assert_eq!(err, format!("connection to server at \"127.0.0.1\", port {p} failed: timeout expired"), "{how}");
    }
    let took = start.elapsed().as_secs_f64();
    assert!((2.9..20.0).contains(&took), "{took}");
}

#[test]
fn after_the_timeout_the_next_host_gets_its_turn_and_the_session_has_none() {
    let (_silent, p) = silent_server();
    let (live, q) = silent_server();
    let t = std::thread::spawn(move || {
        let (mut s, _) = live.accept().unwrap();
        let mut startup = [0u8; 16];
        s.read_exact(&mut startup).unwrap();
        s.write_all(&[msg(b'R', &[0; 4]), ready()].concat()).unwrap();
        let mut query = [0u8; 14];
        s.read_exact(&mut query).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(1200));
        s.write_all(&[msg(b'C', b"SELECT 1\0"), ready()].concat()).unwrap();
        let _ = s.read(&mut query);
    });
    let hosts = format!("host=127.0.0.1,127.0.0.1 port={p},{q} connect_timeout=1 sslmode=disable");
    let mut conn = try_connect(hosts).unwrap();
    assert_eq!(conn.senderinfo().1, i32::from(q));
    assert!(conn.send_query("select 1"));
    assert_eq!(conn.get_result().unwrap().unwrap().cmd_tag, "SELECT 1");
    drop(conn);
    t.join().unwrap();
}

#[test]
fn a_connect_timeout_that_is_no_number_is_an_error() {
    let (_silent, p) = silent_server();
    for v in ["abc", "2x", "''", "99999999999"] {
        let err = try_connect(format!("host=127.0.0.1 port={p} sslmode=disable connect_timeout={v}")).err().unwrap();
        let v = v.trim_matches('\'');
        let want = format!("connection to server at \"127.0.0.1\", port {p} failed: invalid integer value \"{v}\" for connection option \"connect_timeout\"");
        assert_eq!(err, want);
    }
}

/// The error of a login at a server that answers the startup packet with
/// `answer`, and keeps the connection open.
fn login_error(answer: &[u8]) -> String {
    let (mut conn, mut server) = test_conn();
    server.write_all(answer).unwrap();
    let opts = auth::AuthOptions {
        password: Some("secret"),
        keys: auth::ScramKeys::default(),
        policy: auth::AuthPolicy::parse(None).unwrap(),
        passfile: None,
    };
    conn.deadline = Some(pg_clock::mono_ns() + 10_000_000_000);
    auth::handshake(&mut conn, "u", &opts).unwrap().unwrap_err()
}

#[test]
fn a_server_not_yet_authenticated_is_refused_at_its_first_wrong_byte() {
    let head = |t: u8, len: i32| [&[t][..], &len.to_be_bytes()].concat();
    assert_eq!(login_error(b"H"), "expected authentication request from server, but received H");
    for len in [-1, 7, 2001, MAX_MESSAGE_LEN] {
        assert_eq!(login_error(&head(b'R', len)), "received invalid authentication request");
        assert_eq!(login_error(&head(b'v', len)), "received invalid protocol negotiation message");
    }
    let endless = [head(b'E', MAX_MESSAGE_LEN), vec![b'x'; 40_000]].concat();
    assert_eq!(login_error(&endless), "received invalid error message");
    // The error of a server before 14 that could not serve the connection.
    let old = b"Ecould not fork new process for connection: no memory\n\0";
    assert_eq!(login_error(old), "could not fork new process for connection: no memory");
    // An error of any length that is allowed arrives whole, in the exchange too.
    let long = "x".repeat(29_000);
    let error = msg(b'E', format!("SFATAL\0C28000\0M{long}\0\0").as_bytes());
    assert_eq!(login_error(&error), format!("FATAL:  {long}"));
    let sasl = msg(b'R', b"\0\0\0\x0aSCRAM-SHA-256\0\0");
    assert_eq!(login_error(&[&sasl[..], &error].concat()), format!("FATAL:  {long}"));
    assert_eq!(login_error(&[&sasl[..], &head(b'R', 1 << 29)].concat()), "received invalid authentication request");
}

#[test]
fn a_flood_is_taken_in_by_portions() {
    let (mut conn, mut server) = test_conn();
    let flood = std::thread::spawn(move || {
        let some = vec![b'x'; 1 << 20];
        (0..64).take_while(|_| server.write_all(&some).is_ok()).count()
    });
    for _ in 0..5 {
        conn.wait_readable().unwrap();
        let before = conn.inbuf.len();
        assert!(conn.consume_input());
        assert!(conn.inbuf.len() - before <= MAX_READ + 16384, "{}", conn.inbuf.len() - before);
    }
    drop(conn);
    assert!(flood.join().unwrap() < 64);
}
