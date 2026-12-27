//! Input sources: stdin and script files, read as C reads them (fgets), and a
//! small interactive line editor with history (arrows/backspace/Ctrl-C/Ctrl-D)
//! — deliberately dependency-free per repo convention. Tab completion is out
//! of scope (increment 1); tabs insert literally.
//!
//! Lines are bytes: which characters they are is the server's to say.

use std::ffi::OsStr;
use std::fs::File;
use std::io::{BufRead, BufReader, ErrorKind, Write};
use std::os::fd::{AsRawFd, FromRawFd};

use crate::cancel;

/// A FILE * that psql reads commands and COPY data from. Ctrl-C ends a read of
/// it with ErrorKind::Interrupted, also one that met the end or a last line.
pub struct Input {
    reader: BufReader<File>,
    pub is_stdin: bool,
}

impl Input {
    /// The process's standard input; there is one, as there is one `stdin`.
    pub fn stdin() -> Input {
        // SAFETY: descriptor 0 is open (the Rust runtime sees to it) and stays
        // so: this Input lives as long as the process.
        Input { reader: BufReader::new(unsafe { File::from_raw_fd(0) }), is_stdin: true }
    }

    pub fn open(path: &[u8]) -> std::io::Result<Input> {
        // SAFETY: on Unix and WASI a path is any bytes.
        let path = unsafe { OsStr::from_encoded_bytes_unchecked(path) };
        Ok(Input { reader: BufReader::new(File::open(path)?), is_stdin: false })
    }

    /// More bytes than are buffered, or the buffered ones; none at the end.
    fn fill(&mut self) -> std::io::Result<&[u8]> {
        let interrupted = || Err(std::io::Error::from(ErrorKind::Interrupted));
        if self.reader.buffer().is_empty() {
            loop {
                if !cancel::wait_input(self.reader.get_ref().as_raw_fd()) {
                    return interrupted();
                }
                match self.reader.fill_buf() {
                    Err(e) if e.kind() == ErrorKind::Interrupted => {}
                    Err(e) => return Err(e),
                    Ok(_) => break,
                }
            }
        }
        if cancel::pressed() {
            return interrupted();
        }
        Ok(self.reader.buffer())
    }

    /// fgets(buf, size, stream), appended to `out`: at most size - 1 bytes, up
    /// to and with a newline. The caller sees them as C does, up to the first
    /// NUL, so that a NUL takes the rest of this read with it. false = EOF.
    pub fn fgets(&mut self, size: usize, out: &mut Vec<u8>) -> std::io::Result<bool> {
        let start = out.len();
        let mut left = size - 1;
        let mut done = false;
        while left > 0 && !done {
            let chunk = match self.fill() {
                Ok(c) => &c[..c.len().min(left)],
                Err(e) => {
                    out.truncate(start);
                    return Err(e);
                }
            };
            let newline = chunk.iter().position(|&b| b == b'\n');
            let n = newline.map_or(chunk.len(), |i| i + 1);
            done = newline.is_some() || n == 0;
            out.extend_from_slice(&chunk[..n]);
            self.reader.consume(n);
            left -= n;
        }
        let got = out.len() > start;
        if let Some(nul) = out[start..].iter().position(|&b| b == 0) {
            out.truncate(start + nul);
        }
        Ok(got)
    }

    /// gets_fromFile (input.c:186): the next line, without its newline.
    pub fn line(&mut self) -> std::io::Result<Option<Vec<u8>>> {
        let mut line = Vec::new();
        while self.fgets(1024, &mut line)? {
            if line.last() == Some(&b'\n') {
                line.pop();
                return Ok(Some(line));
            }
        }
        Ok(Some(line).filter(|l| !l.is_empty()))
    }

    /// fread: some bytes, none at EOF.
    pub fn read_some(&mut self) -> std::io::Result<Vec<u8>> {
        let bytes = self.fill()?.to_vec();
        self.reader.consume(bytes.len());
        Ok(bytes)
    }

    /// gets_interactive: a line with prompt, editing and history, or a plain
    /// read where standard input is no terminal.
    pub fn line_interactive(&mut self, prompt: &[u8], history: &mut Vec<Vec<u8>>) -> std::io::Result<Typed> {
        if let Some(typed) = read_line_edited(prompt, history) {
            if let Typed::Line(l) = &typed {
                if !l.trim_ascii().is_empty() {
                    history.push(l.clone());
                }
            }
            return Ok(typed);
        }
        crate::put(prompt);
        let _ = std::io::stdout().flush();
        Ok(self.line()?.map_or(Typed::Eof, Typed::Line))
    }
}

/// strerror's text, without the "(os error N)" Rust adds.
pub fn os_error(e: &std::io::Error) -> String {
    let Some(code) = e.raw_os_error() else { return e.to_string() };
    // SAFETY: strerror returns a NUL-terminated string, copied out at once.
    unsafe { std::ffi::CStr::from_ptr(libc::strerror(code)) }.to_string_lossy().into_owned()
}

pub enum Typed {
    Line(Vec<u8>),
    /// Ctrl-C: the line and the query so far are given up.
    Interrupt,
    Eof,
}

// The terminal line's characters: UTF-8 ones, and any other byte by itself.
#[cfg(unix)]
fn characters(text: &[u8]) -> Vec<Vec<u8>> {
    let mut out = Vec::new();
    for chunk in text.utf8_chunks() {
        out.extend(chunk.valid().chars().map(|c| c.to_string().into_bytes()));
        out.extend(chunk.invalid().iter().map(|&b| vec![b]));
    }
    out
}

/// None: standard input is no terminal.
#[cfg(unix)]
fn read_line_edited(prompt: &[u8], history: &[Vec<u8>]) -> Option<Typed> {
    let stdin_fd = 0;
    // Raw mode.
    let mut orig: libc::termios = unsafe { std::mem::zeroed() };
    if unsafe { libc::tcgetattr(stdin_fd, &mut orig) } != 0 {
        return None;
    }
    let mut raw = orig;
    raw.c_lflag &= !(libc::ECHO | libc::ICANON | libc::ISIG);
    raw.c_iflag &= !(libc::IXON | libc::ICRNL);
    unsafe { libc::tcsetattr(stdin_fd, libc::TCSANOW, &raw) };

    let restore = |orig: &libc::termios| unsafe {
        libc::tcsetattr(stdin_fd, libc::TCSANOW, orig);
    };

    let mut buf: Vec<Vec<u8>> = Vec::new();
    let mut pos = 0usize;
    let mut hist_idx = history.len();
    let mut saved_line: Option<Vec<Vec<u8>>> = None;
    let mut out = std::io::stdout();
    let redraw = |out: &mut std::io::Stdout, buf: &[Vec<u8>], pos: usize| {
        let _ = out.write_all(&[b"\r\x1b[K", prompt, &buf.concat()].concat());
        let back = buf.len() - pos;
        if back > 0 {
            let _ = write!(out, "\x1b[{back}D");
        }
        let _ = out.flush();
    };
    let _ = out.write_all(prompt);
    let _ = out.flush();

    let mut byte = [0u8; 1];
    let mut pending: Vec<u8> = Vec::new();
    loop {
        // The terminal sends ^C as a character here; the signal is another's.
        if !cancel::wait_input(stdin_fd) {
            restore(&orig);
            let _ = writeln!(out);
            return Some(Typed::Interrupt);
        }
        let n = unsafe { libc::read(stdin_fd, byte.as_mut_ptr().cast(), 1) };
        if n <= 0 {
            restore(&orig);
            let _ = writeln!(out);
            return Some(if buf.is_empty() { Typed::Eof } else { Typed::Line(buf.concat()) });
        }
        let b = byte[0];
        match b {
            b'\r' | b'\n' => {
                restore(&orig);
                let _ = writeln!(out);
                let _ = out.flush();
                buf.push(pending); // a character the line's end cut short
                return Some(Typed::Line(buf.concat()));
            }
            0x03 => {
                // Ctrl-C: abandon the line.
                restore(&orig);
                let _ = writeln!(out, "^C");
                let _ = out.flush();
                return Some(Typed::Interrupt);
            }
            0x04 => {
                // Ctrl-D on empty line = EOF.
                if buf.is_empty() {
                    restore(&orig);
                    let _ = writeln!(out);
                    return Some(Typed::Eof);
                }
            }
            0x7f | 0x08 => {
                if pos > 0 {
                    buf.remove(pos - 1);
                    pos -= 1;
                    redraw(&mut out, &buf, pos);
                }
            }
            0x01 => {
                pos = 0;
                redraw(&mut out, &buf, pos);
            }
            0x05 => {
                pos = buf.len();
                redraw(&mut out, &buf, pos);
            }
            0x0b => {
                buf.truncate(pos);
                redraw(&mut out, &buf, pos);
            }
            0x15 => {
                buf.drain(..pos);
                pos = 0;
                redraw(&mut out, &buf, pos);
            }
            0x1b => {
                let mut next = || {
                    let mut b = [0u8; 1];
                    // SAFETY: one byte is read into a buffer of one.
                    (unsafe { libc::read(stdin_fd, b.as_mut_ptr().cast(), 1) } > 0).then_some(b[0])
                };
                let Some(key) = escaped_key(&mut next) else { continue };
                match key {
                    b'A' => {
                        // Up: previous history entry.
                        if hist_idx > 0 {
                            if hist_idx == history.len() {
                                saved_line = Some(buf.clone());
                            }
                            hist_idx -= 1;
                            buf = characters(&history[hist_idx]);
                            pos = buf.len();
                            redraw(&mut out, &buf, pos);
                        }
                    }
                    b'B' => {
                        if hist_idx < history.len() {
                            hist_idx += 1;
                            buf = if hist_idx == history.len() {
                                saved_line.take().unwrap_or_default()
                            } else {
                                characters(&history[hist_idx])
                            };
                            pos = buf.len();
                            redraw(&mut out, &buf, pos);
                        }
                    }
                    b'C' => {
                        if pos < buf.len() {
                            pos += 1;
                            redraw(&mut out, &buf, pos);
                        }
                    }
                    b'D' => {
                        if pos > 0 {
                            pos -= 1;
                            redraw(&mut out, &buf, pos);
                        }
                    }
                    b'~' => {
                        // Delete.
                        if pos < buf.len() {
                            buf.remove(pos);
                            redraw(&mut out, &buf, pos);
                        }
                    }
                    b'H' => {
                        pos = 0;
                        redraw(&mut out, &buf, pos);
                    }
                    b'F' => {
                        pos = buf.len();
                        redraw(&mut out, &buf, pos);
                    }
                    _ => {}
                }
            }
            _ => {
                pending.push(b);
                // An unfinished UTF-8 sequence waits for its next byte.
                if std::str::from_utf8(&pending).is_err_and(|e| e.valid_up_to() == 0 && e.error_len().is_none()) {
                    continue;
                }
                for c in characters(&std::mem::take(&mut pending)) {
                    buf.insert(pos, c);
                    pos += 1;
                }
                redraw(&mut out, &buf, pos);
            }
        }
    }
}

/// The key behind an ESC: `[`, parameters and the byte that ends them, or `O`
/// and one byte. All of it is taken, for the rest of a key that means nothing
/// here would stand in the statement. `~` is Delete, `H` and `F` the line's ends.
#[cfg(unix)]
fn escaped_key(next: &mut dyn FnMut() -> Option<u8>) -> Option<u8> {
    let kind = next().filter(|k| matches!(k, b'[' | b'O'))?;
    let mut parameters = Vec::new();
    let last = loop {
        match next()? {
            c @ 0x20..=0x3f if kind == b'[' => parameters.push(c),
            c => break c,
        }
    };
    match (&parameters[..], last) {
        (b"1" | b"7", b'~') => Some(b'H'),
        (b"4" | b"8", b'~') => Some(b'F'),
        (b"", _) | (b"3", b'~') => Some(last),
        _ => None,
    }
}

#[cfg(not(unix))]
fn read_line_edited(_prompt: &[u8], _history: &[Vec<u8>]) -> Option<Typed> {
    None
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    fn input(name: &str, content: &[u8]) -> Input {
        let p = std::env::temp_dir().join(format!("psql_input_{name}_{}", std::process::id()));
        std::fs::write(&p, content).unwrap();
        let i = Input::open(p.as_os_str().as_encoded_bytes()).unwrap();
        std::fs::remove_file(&p).unwrap();
        i
    }

    fn lines(name: &str, content: &[u8]) -> Vec<Vec<u8>> {
        let mut i = input(name, content);
        std::iter::from_fn(|| i.line().unwrap()).collect()
    }

    #[test]
    fn lines_are_bytes_and_end_at_the_newline_alone() {
        assert_eq!(lines("bytes", b"caf\xe9\n\xff\xfe\n\nx\r\nlast"), [&b"caf\xe9"[..], b"\xff\xfe", b"", b"x\r", b"last"]);
        let long = [vec![b'y'; 5000], b"\nz".to_vec()].concat();
        assert_eq!(lines("long", &long), [vec![b'y'; 5000], b"z".to_vec()]);
    }

    // A NUL ends the text of one fgets, and its newline is in that text too.
    #[test]
    fn a_nul_hides_the_rest_of_its_read() {
        assert_eq!(lines("nul", b"ab\0cd\nef\n\0\ngh\n"), [&b"abef"[..], b"gh"]);
        let far = [b"a\0".to_vec(), vec![b'b'; 1021], b"tail\n".to_vec()].concat();
        assert_eq!(lines("far", &far), [b"atail".to_vec()]);
    }

    #[test]
    fn a_key_is_taken_whole() {
        for (typed, key) in [
            (&b"[Dx"[..], Some(b'D')), (b"OHx", Some(b'H')), (b"[1~x", Some(b'H')), (b"[3~x", Some(b'~')), (b"[1;5Dx", None), (b"[15~x", None),
        ] {
            let mut rest = typed.iter().copied();
            assert_eq!(escaped_key(&mut || rest.next()), key);
            assert_eq!(rest.next(), Some(b'x'), "{typed:?}");
        }
    }

    #[test]
    fn a_read_error_is_not_the_end_of_the_file() {
        let mut dir = Input::open(b"/").unwrap();
        assert_eq!(os_error(&dir.line().unwrap_err()), "Is a directory");
    }

    #[test]
    fn typed_characters_that_are_not_utf8_are_kept() {
        assert_eq!(characters("a\u{e9}".as_bytes()), [&b"a"[..], "\u{e9}".as_bytes()]);
        assert_eq!(characters(b"a\xe9b\xc3"), [&b"a"[..], b"\xe9", b"b", b"\xc3"]);
    }
}
