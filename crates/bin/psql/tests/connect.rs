//! What the environment, the options and a connection string ask of the
//! connection holds: nothing goes out in clear text that sslmode, require_auth
//! or channel_binding forbids, and a connection string is not a database name.

mod fake_server;
use fake_server::{msg, Server, SSL_REQUEST, STARTUP};

const ASK_CLEARTEXT_PASSWORD: [u8; 4] = [0, 0, 0, 3];

fn password_server() -> Server {
    Server::with_auth(msg(b'R', &ASK_CLEARTEXT_PASSWORD), "UTF8", |_| Vec::new())
}

fn refused(server: &Server, env: &[(&str, &str)], args: &[&str], why: &str) {
    let env = [&[("PGPASSWORD", "secret")], env].concat();
    let out = server.psql_with(&env, args, b"");
    let err = String::from_utf8_lossy(&out.stderr).into_owned();
    assert_eq!(out.status.code(), Some(2), "{err}");
    assert!(err.contains(why), "{err}");
    assert!(server.seen(b'p').is_empty(), "the password was sent");
    assert!(server.queries().is_empty());
}

#[test]
fn a_required_tls_connection_is_never_made_in_clear_text() {
    for mode in ["require", "verify-ca", "verify-full"] {
        let server = password_server();
        // A root certificate that exists: the refusal is the server's.
        let ca = ("PGSSLROOTCERT", "/dev/null");
        let why = "server does not support SSL, but SSL was required";
        refused(&server, &[("PGSSLMODE", mode), ca], &["-c", "select 1"], why);
        assert_eq!(server.seen(STARTUP), [SSL_REQUEST]);
        let url = format!("postgresql://tester@127.0.0.1:{}/d?sslmode={mode}", server.port);
        refused(&server, &[ca], &["-c", "select 1", &url], why);
        refused(&server, &[ca], &["-c", "select 1", "-d", &format!("dbname=d sslmode={mode}")], why);
        assert_eq!(server.seen(STARTUP), [SSL_REQUEST; 3]);
    }
}

#[test]
fn an_unknown_sslmode_is_an_error() {
    let server = password_server();
    refused(&server, &[("PGSSLMODE", "verify_full")], &["-c", "select 1"], "invalid sslmode value: \"verify_full\"");
    assert!(server.seen(STARTUP).is_empty());
}

#[test]
fn require_auth_and_channel_binding_keep_the_password_back() {
    let server = password_server();
    let plain = ("PGSSLMODE", "disable");
    let why = "authentication method requirement \"scram-sha-256\" failed: server requested a cleartext password";
    refused(&server, &[plain, ("PGREQUIREAUTH", "scram-sha-256")], &["-c", "select 1"], why);
    let why = "channel binding required but not supported by server's authentication request";
    refused(&server, &[plain, ("PGCHANNELBINDING", "require")], &["-c", "select 1"], why);
}

#[test]
fn a_connection_string_names_server_and_database() {
    let (server, decoy) = (password_server(), password_server());
    let url = format!("postgresql://bob:pw@127.0.0.1:{}/shop?sslmode=disable&application_name=till", server.port);
    let pairs = format!("host=127.0.0.1 port={} user=bob password=pw dbname=shop sslmode=disable application_name=till", server.port);
    for string in [&url, &pairs] {
        for args in [vec!["-c", "select 1", string], vec!["-c", "select 1", "-d", string]] {
            let out = decoy.psql(&args, b"");
            assert_eq!(out.status.code(), Some(0), "{}", String::from_utf8_lossy(&out.stderr));
        }
    }
    assert!(decoy.seen(STARTUP).is_empty());
    let want = b"\0\x03\0\0user\0bob\0database\0shop\0application_name\0till\0\0".to_vec();
    assert_eq!(server.seen(STARTUP), vec![want; 4]);
    assert_eq!(server.seen(b'p'), vec![b"pw\0".to_vec(); 4]);
}

#[test]
fn connect_takes_the_password_only_to_the_same_server() {
    let (first, other) = (password_server(), password_server());
    let start = format!("host=127.0.0.1 port={} user=bob password=pw dbname=shop sslmode=disable", first.port);
    let script = format!("\\c shop2\n\\c - - - {}\n", other.port);
    let out = first.psql(&["-q", &start], script.as_bytes());
    let err = String::from_utf8_lossy(&out.stderr).into_owned();
    assert_eq!(first.seen(b'p'), vec![b"pw\0".to_vec(); 2], "{err}");
    assert!(other.seen(b'p').is_empty());
    assert!(err.contains("no password supplied"), "{err}");
    assert_eq!(out.status.code(), Some(2));
}
