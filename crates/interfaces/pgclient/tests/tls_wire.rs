//! What reaches the wire around TLS, seen from a server of the test's own: no
//! database is needed.
#![cfg(not(target_family = "wasm"))]

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use openssl::asn1::Asn1Time;
use openssl::hash::MessageDigest;
use openssl::pkey::PKey;
use openssl::rsa::Rsa;
use openssl::ssl::{Ssl, SslContext, SslMethod, SslStream};
use openssl::x509::X509;

const SSL_REQUEST: i32 = 80877103;
const CANCEL_REQUEST: i32 = 80877102;
const TICK: std::time::Duration = std::time::Duration::from_millis(100);

fn tls_context() -> SslContext {
    let key = PKey::from_rsa(Rsa::generate(2048).unwrap()).unwrap();
    let mut cert = X509::builder().unwrap();
    cert.set_pubkey(&key).unwrap();
    cert.set_not_before(&Asn1Time::days_from_now(0).unwrap()).unwrap();
    cert.set_not_after(&Asn1Time::days_from_now(1).unwrap()).unwrap();
    cert.sign(&key, MessageDigest::sha256()).unwrap();
    let mut ctx = SslContext::builder(SslMethod::tls_server()).unwrap();
    ctx.set_certificate(&cert.build()).unwrap();
    ctx.set_private_key(&key).unwrap();
    ctx.build()
}

enum Wire {
    Plain(TcpStream),
    Tls(SslStream<TcpStream>),
}

/// One connection of the server, with what the client sent on any of them.
struct Peer {
    wire: Wire,
    seen: Arc<Mutex<Vec<String>>>,
}

impl Peer {
    fn note(&self, what: &str) {
        let how = if matches!(self.wire, Wire::Tls(_)) { "tls" } else { "plain" };
        self.seen.lock().unwrap().push(format!("{how} {what}"));
    }

    fn read(&mut self, n: usize) -> Vec<u8> {
        let mut b = vec![0; n];
        match &mut self.wire {
            Wire::Plain(s) => s.read_exact(&mut b).unwrap(),
            Wire::Tls(s) => s.read_exact(&mut b).unwrap(),
        }
        b
    }

    fn send(&mut self, b: &[u8]) {
        match &mut self.wire {
            Wire::Plain(s) => s.write_all(b).unwrap(),
            Wire::Tls(s) => s.write_all(b).unwrap(),
        }
    }

    fn password(&mut self) {
        assert_eq!(self.read(1), b"p");
        let n = i32::from_be_bytes(self.read(4).try_into().unwrap()) as usize - 4;
        let password = self.read(n);
        self.note(&format!("password {}", String::from_utf8_lossy(&password[..n - 1])));
    }
}

/// A server that takes TLS and hands each started connection to `serve`;
/// gives its port and what it saw.
fn server(serve: fn(Peer)) -> (u16, Arc<Mutex<Vec<String>>>) {
    server_granting(usize::MAX, serve)
}

/// The same server, but TLS is there for the first `tls` that ask for it only.
fn server_granting(mut tls: usize, serve: fn(Peer)) -> (u16, Arc<Mutex<Vec<String>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let log = Arc::clone(&seen);
    let ctx = tls_context();
    std::thread::spawn(move || {
        for s in listener.incoming() {
            let mut peer = Peer { wire: Wire::Plain(s.unwrap()), seen: Arc::clone(&log) };
            let started = loop {
                let n = i32::from_be_bytes(peer.read(4).try_into().unwrap()) as usize - 4;
                let packet = peer.read(n);
                if packet[..4] == CANCEL_REQUEST.to_be_bytes() {
                    peer.note(&format!("cancel {:?}", &packet[4..]));
                    break false;
                }
                if packet[..4] != SSL_REQUEST.to_be_bytes() {
                    peer.note(if packet[..4] == [0, 3, 0, 0] { "startup" } else { "startup of another version" });
                    break true;
                }
                if tls == 0 {
                    peer.send(b"N");
                    continue;
                }
                tls -= 1;
                peer.send(b"S");
                let Wire::Plain(s) = peer.wire else { panic!("SSLRequest inside TLS") };
                peer.wire = Wire::Tls(Ssl::new(&ctx).unwrap().accept(s).unwrap());
            };
            if started {
                serve(peer);
            } else if let Wire::Tls(mut s) = peer.wire {
                let _ = s.shutdown();
            }
        }
    });
    (port, seen)
}

fn msg(t: u8, body: &[u8]) -> Vec<u8> {
    let mut m = vec![t];
    m.extend_from_slice(&(body.len() as u32 + 4).to_be_bytes());
    m.extend_from_slice(body);
    m
}

fn auth(code: i32) -> Vec<u8> {
    msg(b'R', &code.to_be_bytes())
}

fn fatal(sqlstate: &str) -> Vec<u8> {
    msg(b'E', format!("SFATAL\0C{sqlstate}\0Mno entry\0\0").as_bytes())
}

/// Connects as to `hosts` equal servers; gives the error.
fn refused(port: u16, hosts: usize) -> String {
    let conninfo =
        format!("host={} port={port} user=u password=secret", vec!["127.0.0.1"; hosts].join(","));
    let we = pgclient::WaitEvents { connect: 0, receive: 0 };
    match pgclient::connect_db(&conninfo, None, we).unwrap() {
        Ok(_) => panic!("connected"),
        Err(e) => e,
    }
}

#[test]
fn an_error_behind_authentication_ok_is_final() {
    for (sqlstate, serve) in [
        ("3D000", (|mut p| {
            p.send(&auth(3));
            p.password();
            p.send(&[auth(0), fatal("3D000")].concat());
        }) as fn(Peer)),
        ("57P03", |mut p| {
            p.send(&auth(3));
            p.password();
            p.send(&[auth(0), fatal("57P03")].concat());
        }),
    ] {
        let (port, seen) = server(serve);
        assert!(refused(port, 2).ends_with("FATAL:  no entry"));
        assert_eq!(*seen.lock().unwrap(), ["tls startup", "tls password secret"], "{sqlstate}");
    }
}

#[test]
fn an_error_before_authentication_ok_tries_the_next_way_in() {
    // sslmode=prefer: a server that refuses the encrypted connection may take one without TLS.
    let (port, seen) = server(|mut p| p.send(&fatal("28000")));
    refused(port, 1);
    assert_eq!(*seen.lock().unwrap(), ["tls startup", "plain startup"]);
    // "cannot connect now" goes on to the next host.
    let (port, seen) = server(|mut p| p.send(&fatal("57P03")));
    refused(port, 2);
    assert_eq!(*seen.lock().unwrap(), ["tls startup", "tls startup"]);
}

/// Lets everybody in, with a key to cancel by, and closes.
fn login(mut p: Peer) {
    p.send(&[auth(0), msg(b'K', &[0, 0, 0, 7, 1, 2, 3, 4]), msg(b'Z', b"I")].concat());
    std::thread::sleep(TICK); // the client has read that by now, and not the end
}

fn connect(port: u16, options: &str) -> pgclient::PgConn {
    let we = pgclient::WaitEvents { connect: 0, receive: 0 };
    let conninfo = format!("host=127.0.0.1 port={port} user=u {options}");
    pgclient::connect_db(&conninfo, None, we).unwrap().unwrap()
}

#[test]
fn a_cancel_request_travels_as_its_connection_does() {
    for (sslmode, how) in [("require", "tls"), ("prefer", "tls"), ("disable", "plain")] {
        let (port, seen) = server(login);
        assert_eq!(connect(port, &format!("sslmode={sslmode}")).cancel(10_000).unwrap(), None);
        let want = [format!("{how} startup"), format!("{how} cancel [0, 0, 0, 7, 1, 2, 3, 4]")];
        assert_eq!(*seen.lock().unwrap(), want, "{sslmode}");
    }
    // TLS refused where it is demanded: the key stays here.
    let (port, seen) = server_granting(1, login);
    let conn = connect(port, "sslmode=require");
    let e = conn.cancel(10_000).unwrap().unwrap();
    assert!(e.ends_with("server does not support SSL, but SSL was required"), "{e}");
    drop(conn);
    assert_eq!(*seen.lock().unwrap(), ["tls startup"]);
}

#[test]
fn a_server_gone_raises_no_sigpipe() {
    static RAISED: AtomicUsize = AtomicUsize::new(0);
    extern "C" fn count(_: libc::c_int) {
        RAISED.fetch_add(1, Ordering::Relaxed);
    }
    // SAFETY: an atomic addition is async-signal-safe. The runtime had the signal ignored.
    unsafe { libc::signal(libc::SIGPIPE, count as extern "C" fn(libc::c_int) as libc::sighandler_t) };
    let (port, _) = server(login);
    let mut conn = connect(port, "sslmode=require");
    // The first write to a closed socket is answered by a reset, the next fails.
    std::thread::sleep(2 * TICK);
    conn.send_query("select 1");
    std::thread::sleep(TICK);
    drop(conn);
    assert_eq!(RAISED.load(Ordering::Relaxed), 0);
}

#[test]
fn the_key_log_is_for_its_owner_alone() {
    use std::os::unix::fs::PermissionsExt;
    let path = std::env::temp_dir().join(format!("pgclient_keylog_{}", std::process::id()));
    let _ = std::fs::remove_file(&path);
    let (port, _) = server(login);
    connect(port, &format!("sslmode=require sslkeylogfile={}", path.display()));
    let made = std::fs::metadata(&path).unwrap();
    std::fs::remove_file(&path).unwrap();
    assert!(made.len() > 0);
    assert_eq!(made.permissions().mode() & 0o777, 0o600);
}

#[test]
fn a_demanded_protocol_version_is_asked_for() {
    let (port, seen) = server(login);
    connect(port, "min_protocol_version=3.2");
    connect(port, "");
    assert_eq!(*seen.lock().unwrap(), ["tls startup of another version", "tls startup"]);
}

#[test]
fn a_cancel_ends_at_its_deadline_wherever_it_waits() {
    // The server answers a cancel connection's SSLRequest with nothing.
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        let (s, _) = listener.accept().unwrap();
        let mut peer = Peer { wire: Wire::Plain(s), seen: Default::default() };
        let n = i32::from_be_bytes(peer.read(4).try_into().unwrap()) as usize - 4;
        peer.read(n);
        let ctx = tls_context();
        peer.send(b"S");
        let Wire::Plain(s) = peer.wire else { unreachable!() };
        peer.wire = Wire::Tls(Ssl::new(&ctx).unwrap().accept(s).unwrap());
        let n = i32::from_be_bytes(peer.read(4).try_into().unwrap()) as usize - 4;
        peer.read(n);
        login(peer);
        let (_silent, _) = listener.accept().unwrap();
        std::thread::sleep(50 * TICK);
    });
    let conn = connect(port, "sslmode=require");
    assert_eq!(conn.cancel(200).unwrap(), Some("cancel request timed out".into()));
}
