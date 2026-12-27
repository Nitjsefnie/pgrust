//! A server that speaks enough of the protocol for psql to run against it,
//! and writes down what psql sends: the tests need no database.
#![allow(dead_code)] // each test file uses its part

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::os::unix::process::CommandExt;
use std::process::{Command, Output, Stdio};
use std::sync::{Arc, Mutex};

/// The first packet of a connection (SSLRequest or StartupMessage).
pub const STARTUP: u8 = 0;
pub const SSL_REQUEST: [u8; 4] = 80877103u32.to_be_bytes();

pub struct Server {
    pub port: u16,
    seen: Arc<Mutex<Vec<(u8, Vec<u8>)>>>,
}

pub fn msg(t: u8, body: &[u8]) -> Vec<u8> {
    let mut m = vec![t];
    m.extend_from_slice(&(body.len() as u32 + 4).to_be_bytes());
    m.extend_from_slice(body);
    m
}

/// A result of one text column `name` with one value.
pub fn one_value(name: &[u8], value: &[u8]) -> Vec<u8> {
    let mut desc = vec![0, 1];
    desc.extend_from_slice(name);
    desc.extend_from_slice(&[0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 25, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0, 0]);
    let mut row = vec![0, 1];
    row.extend_from_slice(&(value.len() as u32).to_be_bytes());
    row.extend_from_slice(value);
    [msg(b'T', &desc), msg(b'D', &row), msg(b'C', b"SELECT 1\0")].concat()
}

impl Server {
    /// Trusts everybody; COPY FROM STDIN is taken in, `reply` answers any
    /// other command (an empty reply stands for "OK").
    pub fn start(encoding: &'static str, reply: fn(&[u8]) -> Vec<u8>) -> Server {
        Self::with_auth(msg(b'R', &[0, 0, 0, 0]), encoding, reply)
    }

    /// `auth` is what the server answers to the startup packet; a password it
    /// asks for is written down like any message.
    pub fn with_auth(auth: Vec<u8>, encoding: &'static str, reply: fn(&[u8]) -> Vec<u8>) -> Server {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let log = Arc::clone(&seen);
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let (auth, log) = (auth.clone(), Arc::clone(&log));
                std::thread::spawn(move || serve(stream.unwrap(), &auth, encoding, reply, &log));
            }
        });
        Server { port, seen }
    }

    pub fn seen(&self, kind: u8) -> Vec<Vec<u8>> {
        self.seen.lock().unwrap().iter().filter(|(t, _)| *t == kind).map(|(_, b)| b.clone()).collect()
    }

    /// The query texts, without their NUL.
    pub fn queries(&self) -> Vec<String> {
        self.seen(b'Q').iter().map(|q| String::from_utf8_lossy(&q[..q.len() - 1]).into_owned()).collect()
    }

    pub fn copied(&self) -> Vec<u8> {
        self.seen(b'd').concat()
    }

    /// psql on this server, `stdin` on its standard input.
    pub fn psql(&self, args: &[&str], stdin: &[u8]) -> Output {
        self.psql_with(&[], args, stdin)
    }

    pub fn psql_with(&self, env: &[(&str, &str)], args: &[&str], stdin: &[u8]) -> Output {
        let mut cmd = self.command(env, args);
        // No controlling terminal: a password is asked for on stderr and read
        // from standard input, whoever runs the tests.
        // SAFETY: setsid is async-signal-safe.
        unsafe { cmd.pre_exec(|| if libc::setsid() < 0 { Err(std::io::Error::last_os_error()) } else { Ok(()) }) };
        let mut child = cmd.spawn().expect("run psql");
        let _ = child.stdin.take().unwrap().write_all(stdin);
        child.wait_with_output().unwrap()
    }

    pub fn command(&self, env: &[(&str, &str)], args: &[&str]) -> Command {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_psql"));
        for (k, _) in std::env::vars_os().filter(|(k, _)| k.to_string_lossy().starts_with("PG")) {
            cmd.env_remove(k);
        }
        cmd.env("PSQL_INTERACTIVE", "0")
            .env("PGHOST", "127.0.0.1")
            .env("PGPORT", self.port.to_string())
            .env("PGUSER", "tester")
            .env("HOME", "/nonexistent")
            .envs(env.iter().copied())
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        cmd
    }
}

fn read_exact(s: &mut TcpStream, n: usize) -> Option<Vec<u8>> {
    let mut b = vec![0; n];
    s.read_exact(&mut b).ok()?;
    Some(b)
}

fn read_sized(s: &mut TcpStream) -> Option<Vec<u8>> {
    let len = u32::from_be_bytes(read_exact(s, 4)?.try_into().unwrap());
    read_exact(s, len as usize - 4)
}

fn serve(
    mut s: TcpStream,
    auth: &[u8],
    encoding: &str,
    reply: fn(&[u8]) -> Vec<u8>,
    log: &Mutex<Vec<(u8, Vec<u8>)>>,
) -> Option<()> {
    let note = |t: u8, b: Vec<u8>| log.lock().unwrap().push((t, b));
    loop {
        let first = read_sized(&mut s)?;
        note(STARTUP, first.clone());
        if first != SSL_REQUEST {
            break;
        }
        s.write_all(b"N").ok()?;
    }
    s.write_all(auth).ok()?;
    if auth != msg(b'R', &[0, 0, 0, 0]) {
        let t = read_exact(&mut s, 1)?[0];
        let password = read_sized(&mut s)?;
        note(t, password);
        s.write_all(&msg(b'R', &[0, 0, 0, 0])).ok()?;
    }
    for (k, v) in [("client_encoding", encoding), ("standard_conforming_strings", "on"), ("server_version", "18.7")] {
        s.write_all(&msg(b'S', format!("{k}\0{v}\0").as_bytes())).ok()?;
    }
    s.write_all(&msg(b'Z', b"I")).ok()?;
    loop {
        let t = read_exact(&mut s, 1)?[0];
        let body = read_sized(&mut s)?;
        note(t, body.clone());
        let answer = match t {
            b'Q' if String::from_utf8_lossy(&body).to_lowercase().contains("from stdin") => {
                s.write_all(&msg(b'G', &[0, 0, 1, 0, 0])).ok()?;
                continue;
            }
            b'Q' => match reply(&body[..body.len() - 1]) {
                a if a.is_empty() => msg(b'C', b"OK\0"),
                a => a,
            },
            b'c' => msg(b'C', b"COPY 1\0"),
            b'f' => msg(b'E', b"SERROR\0Mcopy failed\0\0"),
            _ => continue,
        };
        s.write_all(&[answer, msg(b'Z', b"I")].concat()).ok()?;
    }
}
