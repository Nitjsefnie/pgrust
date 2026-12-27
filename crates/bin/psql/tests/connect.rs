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
    let out = first.psql(&["-q", "-w", &start], script.as_bytes());
    let err = String::from_utf8_lossy(&out.stderr).into_owned();
    assert_eq!(first.seen(b'p'), vec![b"pw\0".to_vec(); 2], "{err}");
    assert!(other.seen(b'p').is_empty());
    assert!(err.contains("no password supplied"), "{err}");
    assert_eq!(out.status.code(), Some(2));
}

#[test]
fn a_password_is_asked_for_when_the_server_wants_one() {
    let server = password_server();
    let ask = |args: &[&str], stdin: &[u8]| {
        let out = server.psql_with(&[("PGSSLMODE", "disable")], args, stdin);
        (out.status.code(), String::from_utf8_lossy(&out.stderr).into_owned())
    };
    assert_eq!(ask(&["-c", "select 1"], b"pw\r\n"), (Some(0), "Password for user tester: \n".into()));
    assert_eq!((server.seen(STARTUP).len(), server.seen(b'p')), (2, vec![b"pw\0".to_vec()]));
    // -W asks first, -w never, and nobody is asked twice.
    assert_eq!(ask(&["-W", "-c", "select 1"], b"pw2\n"), (Some(0), "Password: \n".into()));
    assert_eq!((server.seen(STARTUP).len(), server.seen(b'p').len()), (3, 2));
    let (code, err) = ask(&["-w", "-c", "select 1"], b"pw\n");
    assert!(code == Some(2) && err.ends_with(" failed: fe_sendauth: no password supplied\n"), "{err}");
    let (code, err) = ask(&["-c", "select 1"], b"\n");
    assert!(code == Some(2) && err.ends_with(" failed: fe_sendauth: no password supplied\n"), "{err}");
    assert_eq!(err.matches("Password").count(), 1);
    assert_eq!(server.seen(b'p').len(), 2);
}

#[test]
fn a_server_that_speaks_of_a_missing_password_gets_none() {
    // The words are pgclient's own for a password it was asked for and has not.
    for error in [&b"SFATAL\0C28000\0Mfe_sendauth: no password supplied\0\0"[..], b"Mfe_sendauth: no password supplied\0\0"] {
        let server = Server::with_auth(msg(b'E', error), "UTF8", |_| Vec::new());
        let out = server.psql_with(&[("PGSSLMODE", "disable")], &[], b"alter role admin password 'secret';\n");
        let err = String::from_utf8_lossy(&out.stderr).into_owned();
        assert_eq!((out.status.code(), err.contains("Password")), (Some(2), false), "{err}");
        assert_eq!((server.seen(STARTUP).len(), server.seen(b'p').len()), (1, 0));
    }
}

#[test]
fn connect_asks_for_the_password_of_another_server() {
    let (first, other) = (password_server(), password_server());
    let start = format!("host=127.0.0.1 port={} user=bob password=pw dbname=shop sslmode=disable", first.port);
    let script = format!("\\c - - - {}\nsecond\n\\c again\nselect 1;\n", other.port);
    let out = first.psql(&["-q", &start], script.as_bytes());
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(String::from_utf8_lossy(&out.stderr), "Password for user bob: \n");
    assert_eq!(other.seen(b'p'), vec![b"second\0".to_vec(); 2]);
    assert_eq!(other.queries(), ["select 1;"]);
}

#[test]
fn a_password_typed_at_the_terminal_is_not_shown() {
    use std::io::{Read, Write};
    use std::os::fd::{AsRawFd, FromRawFd};
    use std::os::unix::process::CommandExt;

    let server = password_server();
    let (mut master, mut slave) = (0, 0);
    use std::ptr::null_mut as null;
    // SAFETY: openpty fills both descriptors, which are then owned by the Files.
    let (mut master, slave) = unsafe {
        assert_eq!(libc::openpty(&mut master, &mut slave, null(), null(), null()), 0);
        (std::fs::File::from_raw_fd(master), std::fs::File::from_raw_fd(slave))
    };
    let tty = slave.as_raw_fd();
    let mut cmd = server.command(&[("PGSSLMODE", "disable")], &["-c", "select 1"]);
    // SAFETY: both calls are async-signal-safe.
    unsafe {
        cmd.pre_exec(move || {
            if libc::setsid() < 0 || libc::ioctl(tty, libc::TIOCSCTTY as _, 0) < 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let child = cmd.stdin(std::process::Stdio::null()).spawn().unwrap();
    let mut shown = Vec::new();
    let mut read = |master: &mut std::fs::File, want: &[u8]| {
        while !shown.ends_with(want) {
            let mut b = [0];
            master.read_exact(&mut b).unwrap();
            shown.push(b[0]);
        }
    };
    read(&mut master, b"Password for user tester: ");
    master.write_all(b"secret\n").unwrap();
    read(&mut master, b"\r\n");
    let out = child.wait_with_output().unwrap();
    assert_eq!((out.status.code(), out.stderr), (Some(0), Vec::new()));
    assert_eq!(shown, b"Password for user tester: \r\n");
    assert_eq!(server.seen(b'p'), [b"secret\0"]);
    drop(slave);
}

// libpq's EnvironmentOptions: a date in a script means the day the user's settings say.
#[test]
fn the_environment_s_settings_go_along() {
    let server = Server::start("UTF8", |_| Vec::new());
    let env = [("PGDATESTYLE", "ISO, DMY"), ("PGTZ", "Asia/Tokyo"), ("PGGEQO", "Default")];
    server.psql_with(&env, &["-c", "select 1"], b"");
    let startup = String::from_utf8(server.seen(STARTUP).pop().unwrap()).unwrap();
    assert!(startup.contains("\0datestyle\0ISO, DMY\0timezone\0Asia/Tokyo\0") && !startup.contains("geqo"), "{startup:?}");
}
