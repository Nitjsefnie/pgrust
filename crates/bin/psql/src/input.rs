//! Input sources: stdin and script files, read as C reads them (fgets), and a
//! small interactive line editor with history and readline's common keys
//! — deliberately dependency-free per repo convention. Tab completion is out
//! of scope (increment 1); tabs insert literally.
//!
//! Lines are bytes: which characters they are is the server's to say.

use std::ffi::OsStr;
use std::fs::File;
use std::io::{BufRead, BufReader, ErrorKind, Write};
use std::os::fd::{AsRawFd, FromRawFd};

use crate::{cancel, prompt};

/// A FILE * that psql reads commands and COPY data from. Ctrl-C ends a read of
/// it with ErrorKind::Interrupted, also one that met the end or a last line.
pub struct Input {
    reader: BufReader<File>,
    /// Its end was met: a terminal that is asked again reads on (feof).
    ended: bool,
    pub is_stdin: bool,
}

impl Input {
    /// The process's standard input; there is one, as there is one `stdin`.
    pub fn stdin() -> Input {
        // SAFETY: descriptor 0 is open (the Rust runtime sees to it) and stays
        // so: this Input lives as long as the process.
        Input { reader: BufReader::new(unsafe { File::from_raw_fd(0) }), ended: false, is_stdin: true }
    }

    pub fn open(path: &[u8]) -> std::io::Result<Input> {
        // SAFETY: on Unix and WASI a path is any bytes.
        let path = unsafe { OsStr::from_encoded_bytes_unchecked(path) };
        Ok(Input { reader: BufReader::new(File::open(path)?), ended: false, is_stdin: false })
    }

    /// More bytes than are buffered, or the buffered ones; none at the end.
    fn fill(&mut self) -> std::io::Result<&[u8]> {
        while self.reader.buffer().is_empty() && !self.ended {
            let fd = self.reader.get_ref().as_raw_fd();
            match cancel::read_input(fd, || self.reader.fill_buf().map(<[u8]>::is_empty)) {
                None => return Err(ErrorKind::Interrupted.into()),
                Some(Err(e)) if e.kind() == ErrorKind::Interrupted => {}
                Some(read) => self.ended = read?,
            }
        }
        Ok(self.reader.buffer())
    }

    /// clearerr: what is typed behind the end is read again.
    pub fn clear_end(&mut self) {
        self.ended = false;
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
        crate::put(prompt::plain(prompt));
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

/// Where the cursor stands, counted from the row the prompt begins on.
#[cfg(unix)]
struct Screen {
    cols: usize,
    row: usize,
    col: usize,
    /// The row the terminal's cursor is on, once `redraw` went back.
    cursor_row: usize,
}

#[cfg(unix)]
impl Screen {
    fn new() -> Screen {
        // SAFETY: winsize is plain data the call fills.
        let cols = unsafe {
            let mut size: libc::winsize = std::mem::zeroed();
            if libc::ioctl(1, libc::TIOCGWINSZ, &mut size) == 0 { size.ws_col } else { 0 }
        };
        Screen { cols: if cols == 0 { 80 } else { cols.into() }, row: 0, col: 0, cursor_row: 0 }
    }

    /// Prints one character; at the margin the terminal goes on in the next row.
    fn put(&mut self, out: &mut Vec<u8>, c: &[u8]) {
        if c == b"\t" {
            for _ in 0..8 - self.col % 8 {
                self.put(out, b" ");
            }
            return;
        }
        let width = match c {
            [0x80..=0xff, ..] => wchar::pg_encoding_dsplen(wchar::PG_UTF8, c).max(0) as usize,
            _ => 1,
        };
        if self.col + width > self.cols {
            (self.row, self.col) = (self.row + 1, 0);
        }
        self.col += width;
        out.extend_from_slice(c);
    }

    /// Behind the last character: a cursor at the margin has not moved on yet.
    fn settle(&mut self, out: &mut Vec<u8>) {
        if self.col >= self.cols {
            (self.row, self.col) = (self.row + 1, 0);
            out.push(b'\n');
        }
        self.cursor_row = self.row;
    }

    fn prompt(&mut self, out: &mut Vec<u8>, prompt: &[u8]) {
        let mut shown = true;
        for c in characters(prompt) {
            match c[0] {
                prompt::HIDDEN => shown = false,
                prompt::SHOWN => shown = true,
                b'\n' => {
                    (self.row, self.col) = (self.row + 1, 0);
                    out.push(b'\n');
                }
                0x20.. if shown => self.put(out, &c),
                _ => out.extend_from_slice(&c),
            }
        }
    }

    /// Prints prompt and line anew over the old ones, the cursor before the
    /// character at `pos`.
    fn redraw(&mut self, out: &mut Vec<u8>, prompt: &[u8], line: &[Vec<u8>], pos: usize) {
        if self.cursor_row > 0 {
            out.extend_from_slice(format!("\x1b[{}A", self.cursor_row).as_bytes());
        }
        out.extend_from_slice(b"\r\x1b[J");
        *self = Screen::new();
        self.prompt(out, prompt);
        let mut at = None;
        for (i, c) in line.iter().enumerate() {
            if i == pos {
                at = Some(if self.col >= self.cols { (self.row + 1, 0) } else { (self.row, self.col) });
            }
            self.put(out, c);
        }
        self.settle(out);
        let Some((row, col)) = at else { return };
        if self.row > row {
            out.extend_from_slice(format!("\x1b[{}A", self.row - row).as_bytes());
        }
        out.push(b'\r');
        if col > 0 {
            out.extend_from_slice(format!("\x1b[{col}C").as_bytes());
        }
        self.cursor_row = row;
    }
}

/// None: standard input is no terminal.
#[cfg(unix)]
fn read_line_edited(prompt: &[u8], history: &[Vec<u8>]) -> Option<Typed> {
    // SAFETY: termios is plain data, and only used once tcgetattr filled it.
    let mut orig: libc::termios = unsafe { std::mem::zeroed() };
    if unsafe { libc::tcgetattr(0, &mut orig) } != 0 {
        return None;
    }
    let mut raw = orig;
    raw.c_lflag &= !(libc::ECHO | libc::ICANON | libc::ISIG);
    raw.c_iflag &= !(libc::IXON | libc::ICRNL);
    // SAFETY: both are terminal states tcgetattr returned.
    unsafe { libc::tcsetattr(0, libc::TCSANOW, &raw) };
    let typed = edit_line(prompt, history);
    unsafe { libc::tcsetattr(0, libc::TCSANOW, &orig) };
    Some(typed)
}

/// A byte of the terminal: Ctrl-C too where a signal said so, None at the end.
#[cfg(unix)]
fn typed_byte() -> Option<u8> {
    let read = || {
        let mut b = [0u8; 1];
        // SAFETY: one byte is read into a buffer of one.
        (unsafe { libc::read(0, b.as_mut_ptr().cast(), 1) } > 0).then_some(b[0])
    };
    cancel::read_input(0, read).unwrap_or(Some(CTRL_C))
}

/// Drops what was typed or pasted ahead of the next prompt; whether there was any.
#[cfg(unix)]
pub fn drop_typed() -> bool {
    let mut dropped = false;
    loop {
        let mut p = libc::pollfd { fd: 0, events: libc::POLLIN, revents: 0 };
        // SAFETY: p is one valid pollfd; the terminal's queue is emptied. A long paste comes in pieces.
        let more = unsafe { libc::poll(&mut p, 1, 100) > 0 && p.revents == libc::POLLIN };
        if unsafe { libc::tcflush(0, libc::TCIFLUSH) } != 0 || !more {
            return dropped;
        }
        dropped = true;
    }
}

#[cfg(not(unix))]
pub fn drop_typed() -> bool {
    false
}

/// Whether more was typed, or pasted, than was read.
#[cfg(unix)]
fn more_typed() -> bool {
    let mut p = libc::pollfd { fd: 0, events: libc::POLLIN, revents: 0 };
    // SAFETY: p is one valid pollfd.
    unsafe { libc::poll(&mut p, 1, 0) > 0 }
}

#[cfg(unix)]
const CTRL_C: u8 = 0x03;

#[cfg(unix)]
fn edit_line(prompt: &[u8], history: &[Vec<u8>]) -> Typed {
    let show = |text: &mut Vec<u8>| {
        let mut out = std::io::stdout();
        let _ = out.write_all(text);
        let _ = out.flush();
        text.clear();
    };
    let mut buf: Vec<Vec<u8>> = Vec::new();
    let mut pos = 0;
    let mut hist_idx = history.len();
    let mut saved_line = Vec::new();
    let mut pending: Vec<u8> = Vec::new();
    let mut out = Vec::new();
    let mut screen = Screen::new();
    screen.prompt(&mut out, prompt);
    screen.settle(&mut out);
    show(&mut out);
    // The line on the screen is not the one held.
    let mut stale = false;
    loop {
        if stale && !more_typed() {
            screen.redraw(&mut out, prompt, &buf, pos);
            show(&mut out);
            stale = false;
        }
        let b = typed_byte();
        if let Some(b @ (b'\t' | 0x20..=0x7e | 0x80..)) = b {
            pending.push(b);
            // An unfinished UTF-8 sequence waits for its next byte.
            if std::str::from_utf8(&pending).is_err_and(|e| e.valid_up_to() == 0 && e.error_len().is_none()) {
                continue;
            }
            for c in characters(&std::mem::take(&mut pending)) {
                if !stale && pos == buf.len() {
                    screen.put(&mut out, &c);
                    screen.settle(&mut out);
                    show(&mut out);
                } else {
                    stale = true;
                }
                buf.insert(pos, c);
                pos += 1;
            }
            continue;
        }
        // Keys that do the same share the letter an arrow or the like ends with.
        let key = match b {
            Some(0x1b) => escaped_key(&mut typed_byte).unwrap_or(0),
            Some(0x01) => b'H',
            Some(0x02) => b'D',
            Some(0x04) if !buf.is_empty() => b'~',
            Some(0x05) => b'F',
            Some(0x06) => b'C',
            Some(0x0e) => b'B',
            Some(0x10) => b'A',
            Some(b) => b,
            None => 0x04,
        };
        if matches!(key, b'\r' | b'\n' | CTRL_C | 0x04) {
            if pos < buf.len() || stale {
                screen.redraw(&mut out, prompt, &buf, buf.len());
            }
            out.extend_from_slice(if key == CTRL_C { b"^C\n" } else if key == 0x04 && buf.is_empty() { b"" } else { b"\n" });
            show(&mut out);
            buf.insert(pos, pending); // a character the line's end cut short
            return match key {
                CTRL_C => Typed::Interrupt,
                0x04 if buf.concat().is_empty() => Typed::Eof,
                _ => Typed::Line(buf.concat()),
            };
        }
        let before = pos;
        let mut changed = true;
        match key {
            0x7f | 0x08 if pos > 0 => {
                buf.remove(pos - 1);
                pos -= 1;
            }
            b'~' if pos < buf.len() => drop(buf.remove(pos)),
            0x0b => buf.truncate(pos),
            0x15 => {
                buf.drain(..pos);
                pos = 0;
            }
            0x17 => {
                let blank = |c: &Vec<u8>| matches!(&c[..], b" " | b"\t");
                let word = buf[..pos].iter().rposition(|c| !blank(c)).map_or(0, |i| i + 1);
                pos = buf[..word].iter().rposition(blank).map_or(0, |i| i + 1);
                buf.drain(pos..before);
            }
            b'A' if hist_idx > 0 => {
                if hist_idx == history.len() {
                    saved_line = std::mem::take(&mut buf);
                }
                hist_idx -= 1;
                buf = characters(&history[hist_idx]);
                pos = buf.len();
            }
            b'B' if hist_idx < history.len() => {
                hist_idx += 1;
                buf = history.get(hist_idx).map_or_else(|| std::mem::take(&mut saved_line), |line| characters(line));
                pos = buf.len();
            }
            b'C' if pos < buf.len() => pos += 1,
            b'D' if pos > 0 => pos -= 1,
            b'H' => pos = 0,
            b'F' => pos = buf.len(),
            _ => changed = false, // no other control character gets into a statement
        }
        stale |= changed;
    }
}

/// The key behind an ESC: `[`, parameters and the byte that ends them, or `O`
/// and one byte. All of it is taken, for the rest of a key that means nothing
/// here would stand in the statement. `~` is Delete, `H` and `F` the line's
/// ends; Ctrl-C is itself wherever it comes.
#[cfg(unix)]
fn escaped_key(next: &mut dyn FnMut() -> Option<u8>) -> Option<u8> {
    let kind = loop {
        match next()? {
            0x1b => {}
            CTRL_C => return Some(CTRL_C),
            kind @ (b'[' | b'O') => break kind,
            _ => return None,
        }
    };
    let mut parameters = Vec::new();
    let last = loop {
        match next()? {
            CTRL_C => return Some(CTRL_C),
            0x1b => return escaped_key(next),
            c @ 0x20..=0x3f if kind == b'[' => parameters.push(c),
            c => break c,
        }
    };
    match (&parameters[..], last) {
        (b"1" | b"7", b'~') => Some(b'H'),
        (b"4" | b"8", b'~') => Some(b'F'),
        (b"", b'A'..=b'D' | b'F' | b'H') | (b"3", b'~') => Some(last),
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
            (b"\x1b[Dx", Some(b'D')), (b"\x1b\x1b\x03x", Some(CTRL_C)), (b"[1\x03x", Some(CTRL_C)), (b"O\x03x", Some(CTRL_C)), (b"[1\x1b[Cx", Some(b'C')),
            (b"[\rx", None), (b"[\x7fx", None),
        ] {
            let mut rest = typed.iter().copied();
            assert_eq!(escaped_key(&mut || rest.next()), key);
            assert_eq!(rest.next(), Some(b'x'), "{typed:?}");
        }
    }

    #[test]
    fn a_long_line_is_drawn_over_itself() {
        let line = characters("abcdefgh\u{4e2d}\t".as_bytes());
        let mut screen = Screen { cols: 6, row: 0, col: 0, cursor_row: 0 };
        let mut out = Vec::new();
        screen.prompt(&mut out, b"\x01\x1b[1m\x02> ");
        for c in &line[..8] {
            screen.put(&mut out, c);
        }
        assert_eq!((screen.row, screen.col), (1, 4));
        screen.put(&mut out, &line[8]);
        assert_eq!((screen.row, screen.col), (1, 6));
        screen.settle(&mut out);
        assert_eq!((screen.row, screen.col, screen.cursor_row), (2, 0, 2));
        assert_eq!(out, "\x1b[1m> abcdefgh\u{4e2d}\n".as_bytes());
        screen.put(&mut out, &line[9]);
        assert_eq!((screen.row, screen.col), (3, 2));
    }

    #[test]
    fn the_end_stays_met_until_it_is_cleared() {
        use std::io::{Seek, SeekFrom};
        let mut i = input("end", b"half");
        let mut got = Vec::new();
        assert!(i.fgets(100, &mut got).unwrap());
        // what a terminal would give after the end
        i.reader.get_mut().seek(SeekFrom::Start(0)).unwrap();
        assert!(!i.fgets(100, &mut got).unwrap(), "one end, not two");
        i.clear_end();
        assert!(i.fgets(100, &mut got).unwrap());
        assert_eq!(got, b"halfhalf");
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
