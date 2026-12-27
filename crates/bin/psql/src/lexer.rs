//! psqlscan.l and psqlscanslash.l, by hand: `Scanner::scan` moves one input
//! line's text into the query buffer up to a semicolon, a backslash or the
//! line's end, expanding :var, :'var' and :"var"; the `slash_*` methods then
//! take a backslash command's name and arguments off the same line. Both work
//! on bytes, as flex does.

use std::rc::Rc;

use crate::log;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum State {
    Initial,
    /// Inside B'...' or X'...'.
    Bits,
    /// Inside '...' or U&'...': a backslash is itself.
    Single,
    /// Inside E'...', and '...' without standard_conforming_strings.
    Escape,
    /// Behind a closing quote: the string goes on if a newline and another
    /// quote follow.
    QuoteStop(Quoted),
    /// Inside "..." or U&"...".
    Double,
    /// Inside $tag$ ... $tag$.
    Dollar,
    /// Inside /* ... */.
    Comment,
}

/// The state a QuoteStop returns to.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Quoted {
    Bits,
    Single,
    Escape,
}

/// What a variable is wanted as (PsqlScanQuoteType).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Quote {
    Plain,
    Literal,
    Ident,
    /// `:{?name}`: whether there is such a variable, as TRUE or FALSE.
    Test,
}

/// psql_get_variable: the value in the wanted quoting, None to leave the
/// reference as it stands.
pub type Variables<'a> = &'a dyn Fn(&[u8], Quote) -> Option<Vec<u8>>;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Scanned {
    Semicolon,
    Backslash,
    /// The line's end; `complete` when nothing lexical is left open.
    Eol { complete: bool },
}

/// enum slash_option_type.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum OptionKind {
    Normal,
    /// The rest of the line as it is, no variables and no quotes.
    WholeLine,
    /// An SQL identifier: folded where it has no double quotes, which go.
    SqlId,
    /// Double quotes are taken off.
    SqlIdHack,
}

/// A line, or the value of a variable being expanded (StackElem). `text` is
/// what the rules see, `orig` what goes out: in an encoding whose multibyte
/// characters hold ASCII bytes, `text` has 0xFF for all but their first bytes.
struct Frame {
    text: Rc<[u8]>,
    orig: Rc<[u8]>,
    pos: usize,
    variable: Option<Vec<u8>>,
}

pub struct Scanner {
    state: State,
    dollar_tag: Vec<u8>,
    comment_depth: u32,
    paren_depth: u32,
    // upstream 29921259e83b (18.6): Teach psql to skip in-line COPY ... FROM STDIN data after a failure.
    // (psqlscan.l's statement-start tracking.)
    begin_depth: u32,
    copy_stdin_count: i32,
    init_idents_count: usize,
    init_idents: [u8; 8],
    frames: Vec<Frame>,
    encoding: i32,
    std_strings: bool,
}

/// PsqlScanStateSave: what \if keeps of the scanner's state to go back to.
#[derive(Clone)]
pub struct LexState {
    paren_depth: u32,
    begin_depth: u32,
    copy_stdin_count: i32,
    init_idents_count: usize,
    init_idents: [u8; 8],
}

const SPACE: &[u8] = b" \t\n\r\x0c\x0b";

fn is_ident_start(c: u8) -> bool {
    c.is_ascii_alphabetic() || c == b'_' || c >= 0x80
}

fn is_ident_cont(c: u8) -> bool {
    is_variable_char(c) || c == b'$'
}

fn is_variable_char(c: u8) -> bool {
    is_ident_start(c) || c.is_ascii_digit()
}

/// The length of the leading run of bytes `f` holds for.
fn span(s: &[u8], f: impl Fn(u8) -> bool) -> usize {
    s.iter().position(|&b| !f(b)).unwrap_or(s.len())
}

fn find(s: &[u8], what: &[u8]) -> Option<usize> {
    s.windows(what.len()).position(|w| w == what)
}

impl Scanner {
    pub fn new() -> Self {
        Scanner {
            state: State::Initial,
            dollar_tag: Vec::new(),
            comment_depth: 0,
            paren_depth: 0,
            begin_depth: 0,
            copy_stdin_count: 0,
            init_idents_count: 0,
            init_idents: [0; 8],
            frames: Vec::new(),
            encoding: wchar::PG_UTF8,
            std_strings: true,
        }
    }

    /// psql_scan_setup: `line` is what the next calls scan.
    pub fn setup(&mut self, line: &[u8], encoding: i32, std_strings: bool) {
        self.encoding = encoding;
        self.std_strings = std_strings;
        self.frames.clear();
        self.push(line, None);
    }

    /// psql_scan_finish: what is left of the line is dropped.
    pub fn finish(&mut self) {
        self.frames.clear();
    }

    /// psql_scan_reset: before a new query string starts.
    pub fn reset(&mut self) {
        self.state = State::Initial;
        self.dollar_tag.clear();
        self.comment_depth = 0;
        self.paren_depth = 0;
        self.begin_depth = 0;
        self.copy_stdin_count = 0;
        self.init_idents_count = 0;
    }

    /// psql_scan_get_lex_state.
    pub fn lex_state(&self) -> LexState {
        LexState {
            paren_depth: self.paren_depth,
            begin_depth: self.begin_depth,
            copy_stdin_count: self.copy_stdin_count,
            init_idents_count: self.init_idents_count,
            init_idents: self.init_idents,
        }
    }

    pub fn set_lex_state(&mut self, saved: &LexState) {
        self.paren_depth = saved.paren_depth;
        self.begin_depth = saved.begin_depth;
        self.copy_stdin_count = saved.copy_stdin_count;
        self.init_idents_count = saved.init_idents_count;
        self.init_idents = saved.init_idents;
    }

    /// psql_scan_in_quote.
    pub fn in_quote(&self) -> bool {
        !matches!(self.state, State::Initial | State::QuoteStop(_))
    }

    /// PROMPT2's %R character.
    pub fn prompt2_char(&self) -> char {
        match self.state {
            State::Bits | State::Single | State::Escape => '\'',
            State::Double => '"',
            State::Dollar => '$',
            State::Comment => '*',
            State::Initial | State::QuoteStop(_) if self.paren_depth > 0 => '(',
            State::Initial | State::QuoteStop(_) => '-',
        }
    }

    // psqlscan_prepare_buffer.
    fn push(&mut self, text: &[u8], variable: Option<Vec<u8>>) {
        let orig: Rc<[u8]> = text.into();
        let text = if self.encoding <= wchar::PG_ENCODING_BE_LAST {
            Rc::clone(&orig)
        } else {
            let mut masked = text.to_vec();
            let mut i = 0;
            while i < masked.len() {
                let len = wchar::pg_encoding_mblen(self.encoding, &text[i..]).max(1) as usize;
                let end = (i + len).min(masked.len());
                masked[i + 1..end].fill(0xff);
                i = end;
            }
            masked.into()
        };
        self.frames.push(Frame { text, orig, pos: 0, variable });
    }

    // The text at the scan position; a variable's value that is used up gives
    // way to what follows it. None at the line's end.
    fn here(&mut self) -> Option<(Rc<[u8]>, Rc<[u8]>, usize)> {
        while let Some(f) = self.frames.last() {
            if f.pos < f.text.len() {
                return Some((Rc::clone(&f.text), Rc::clone(&f.orig), f.pos));
            }
            if self.frames.len() == 1 {
                break;
            }
            self.frames.pop();
        }
        None
    }

    fn advance(&mut self, n: usize) {
        self.frames.last_mut().expect("scanning").pos += n;
    }

    /// psql_scan: one stretch of the line, appended to `query`.
    pub fn scan(&mut self, query: &mut Vec<u8>, variables: Variables) -> Scanned {
        while let Some((text, orig, pos)) = self.here() {
            let rest = &text[pos..];
            if self.state == State::Initial {
                if let Some(stop) = self.scan_initial(rest, &orig[pos..], query, variables) {
                    return stop;
                }
                continue;
            }
            let (len, next) = self.scan_inside(rest);
            query.extend_from_slice(&orig[pos..pos + len]);
            self.advance(len);
            self.state = next;
        }
        let open = self.in_quote() || self.paren_depth > 0 || self.begin_depth > 0;
        Scanned::Eol { complete: !open && !query.is_empty() }
    }

    // The exclusive states: how many bytes to take, and the state behind them.
    fn scan_inside(&mut self, rest: &[u8]) -> (usize, State) {
        let doubled = |q: u8| rest.get(1) == Some(&q);
        match self.state {
            State::Initial => unreachable!("scan_initial's"),
            State::Bits if rest[0] == b'\'' => (1, State::QuoteStop(Quoted::Bits)),
            State::Bits => (span(rest, |b| b != b'\''), State::Bits),
            State::Single | State::Escape if rest[0] == b'\'' && doubled(b'\'') => (2, self.state),
            State::Single if rest[0] == b'\'' => (1, State::QuoteStop(Quoted::Single)),
            State::Single => (span(rest, |b| b != b'\''), State::Single),
            State::Escape if rest[0] == b'\'' => (1, State::QuoteStop(Quoted::Escape)),
            State::Escape if rest[0] == b'\\' => (rest.len().min(2), State::Escape),
            State::Escape => (span(rest, |b| b != b'\'' && b != b'\\'), State::Escape),
            State::QuoteStop(before) => match quote_continues(rest) {
                Some(len) => (
                    len,
                    match before {
                        Quoted::Bits => State::Bits,
                        Quoted::Single => State::Single,
                        Quoted::Escape => State::Escape,
                    },
                ),
                None => (0, State::Initial),
            },
            State::Double if rest[0] == b'"' && doubled(b'"') => (2, State::Double),
            State::Double if rest[0] == b'"' => (1, State::Initial),
            State::Double => (span(rest, |b| b != b'"'), State::Double),
            State::Dollar => match find(rest, &self.dollar_tag) {
                Some(at) => (at + self.dollar_tag.len(), State::Initial),
                None => (rest.len(), State::Dollar),
            },
            State::Comment if rest.starts_with(b"/*") => {
                self.comment_depth += 1;
                (2, State::Comment)
            }
            State::Comment if rest.starts_with(b"*/") => {
                self.comment_depth -= 1;
                (2, if self.comment_depth == 0 { State::Initial } else { State::Comment })
            }
            State::Comment => (1 + span(&rest[1..], |b| b != b'*' && b != b'/'), State::Comment),
        }
    }

    // One token of the INITIAL state. Operators are taken byte by byte: what
    // ends one early is a comment's start, which the next byte sees.
    fn scan_initial(
        &mut self,
        rest: &[u8],
        orig: &[u8],
        query: &mut Vec<u8>,
        variables: Variables,
    ) -> Option<Scanned> {
        let next = rest.get(1).copied().unwrap_or(0);
        let mut state = State::Initial;
        let len = match rest[0] {
            c if SPACE.contains(&c) || rest.starts_with(b"--") => {
                let len = if c == b'-' {
                    span(rest, |b| b != b'\n' && b != b'\r')
                } else {
                    span(rest, |b| SPACE.contains(&b))
                };
                // Whitespace is dropped until some other text is there.
                if query.is_empty() {
                    self.advance(len);
                    return None;
                }
                len
            }
            b'/' if next == b'*' => {
                self.comment_depth = 1;
                state = State::Comment;
                2
            }
            b'b' | b'B' | b'x' | b'X' if next == b'\'' => {
                state = State::Bits;
                2
            }
            b'n' | b'N' if next == b'\'' => 1,
            b'e' | b'E' if next == b'\'' => {
                state = State::Escape;
                2
            }
            b'u' | b'U' if next == b'&' => match rest.get(2) {
                Some(b'\'') => {
                    state = State::Single;
                    3
                }
                Some(b'"') => {
                    state = State::Double;
                    3
                }
                _ => 1,
            },
            b'\'' => {
                state = if self.std_strings { State::Single } else { State::Escape };
                1
            }
            b'"' => {
                state = State::Double;
                1
            }
            b'$' => match dollar_tag_len(rest) {
                Some(n) => {
                    self.dollar_tag = rest[..n].to_vec();
                    state = State::Dollar;
                    n
                }
                None => 1 + number_len(&rest[1..]),
            },
            b'(' => {
                self.paren_depth += 1;
                1
            }
            b')' => {
                self.paren_depth = self.paren_depth.saturating_sub(1);
                1
            }
            b';' => {
                query.push(b';');
                self.advance(1);
                return self.end_statement().then_some(Scanned::Semicolon);
            }
            b'\\' if next == b';' || next == b':' => {
                // Force a semicolon or colon into the query buffer.
                query.push(next);
                self.advance(2);
                if next == b';' {
                    self.end_statement();
                }
                return None;
            }
            b'\\' => {
                self.advance(1);
                return Some(Scanned::Backslash);
            }
            b':' if next == b':' || next == b'=' => 2,
            b':' => match variable_reference(rest) {
                Some((len, Quote::Plain)) => {
                    let name = &orig[1..len];
                    if let Some(value) = variables(name, Quote::Plain) {
                        if self.frames.iter().any(|f| f.variable.as_deref() == Some(name)) {
                            let shown = String::from_utf8_lossy(name).into_owned();
                            log::warning(format!("skipping recursive expansion of variable \"{shown}\""));
                        } else {
                            // The value is scanned in the reference's place.
                            self.advance(len);
                            self.push(&value, Some(name.to_vec()));
                            return None;
                        }
                    }
                    len
                }
                Some((len, quote)) => {
                    self.advance(len);
                    match variables(referenced(&orig[..len], quote), quote) {
                        Some(value) => query.extend_from_slice(&value),
                        None => query.extend_from_slice(&orig[..len]),
                    }
                    return None;
                }
                None => 1,
            },
            c if is_ident_start(c) => {
                let len = span(rest, is_ident_cont);
                self.track_identifier(&rest[..len]);
                len
            }
            c if c.is_ascii_digit() || (c == b'.' && next.is_ascii_digit()) => number_len(rest),
            _ => 1,
        };
        query.extend_from_slice(&orig[..len]);
        self.advance(len);
        self.state = state;
        None
    }

    // upstream 29921259e83b (18.6): a top-level semicolon books a COPY FROM
    // STDIN and starts the tracking anew. true = the statement ends here.
    fn end_statement(&mut self) -> bool {
        if self.paren_depth > 0 || self.begin_depth > 0 {
            return false;
        }
        self.copy_stdin_count += i32::from(self.is_copy_from_stdin());
        self.init_idents_count = 0;
        true
    }

    /// psqlscan_track_identifier: the first few keywords of a statement
    /// (COPY ... FROM STDIN) and routine BEGIN/CASE ... END nesting.
    fn track_identifier(&mut self, ident: &[u8]) {
        if self.paren_depth != 0 {
            return;
        }
        if self.init_idents_count == 0 {
            self.init_idents = [0; 8];
        }
        let is = |k: &str| ident.eq_ignore_ascii_case(k.as_bytes());
        if self.init_idents_count < self.init_idents.len() {
            // Routine keywords lower case, COPY keywords upper case, else 0.
            let mark = if ["create", "function", "procedure", "or", "replace"].into_iter().any(is) {
                ident[0].to_ascii_lowercase()
            } else if ["copy", "from", "stdin", "stdout"].into_iter().any(is) {
                ident[0].to_ascii_uppercase()
            } else {
                0
            };
            self.init_idents[self.init_idents_count] = mark;
            self.init_idents_count += 1;
        }
        if is_create_routine(&self.init_idents) {
            // CASE also ends with END; it counts only inside a BEGIN.
            if is("begin") || (is("case") && self.begin_depth >= 1) {
                self.begin_depth += 1;
            } else if is("end") {
                self.begin_depth = self.begin_depth.saturating_sub(1);
            }
        }
    }

    /// psqlscan_is_copy_from_stdin: COPY, then FROM STDIN among the words.
    fn is_copy_from_stdin(&self) -> bool {
        let id = if self.init_idents_count > 0 { &self.init_idents[..] } else { &[0] };
        let from = id.iter().position(|&m| m == b'F');
        id[0] == b'C' && from.is_some_and(|i| id.get(i + 1) == Some(&b'S'))
    }

    /// psql_scan_count_copy_from_stdin (a trailing command counts once).
    pub fn count_copy_from_stdin(&mut self) -> i32 {
        self.copy_stdin_count += i32::from(self.is_copy_from_stdin());
        self.init_idents_count = 0;
        self.copy_stdin_count
    }

    /// The count over a command string psql did not cut up itself
    /// (ExecQueryAndProcessResults, common.c:1792).
    pub fn count_copy_from_stdin_in(query: &[u8], encoding: i32, std_strings: bool) -> i32 {
        let mut scan = Scanner::new();
        scan.setup(query, encoding, std_strings);
        let mut sink = Vec::new();
        loop {
            match scan.scan(&mut sink, &|_, _| None) {
                Scanned::Semicolon => {}
                // The server refuses the string whole, so no COPY starts.
                Scanned::Backslash | Scanned::Eol { complete: false } => return 0,
                Scanned::Eol { complete: true } => return scan.count_copy_from_stdin(),
            }
        }
    }

    // ------------------------------------------------ backslash commands

    /// psql_scan_slash_command: the name, up to whitespace or a backslash.
    pub fn slash_command(&mut self) -> Vec<u8> {
        let mut name = Vec::new();
        while let Some((text, orig, pos)) = self.here() {
            let len = span(&text[pos..], |b| b != b'\\' && !SPACE.contains(&b));
            name.extend_from_slice(&orig[pos..pos + len]);
            self.advance(len);
            if pos + len < text.len() {
                break;
            }
        }
        self.state = State::Initial;
        name
    }

    /// psql_scan_slash_option: the next argument and whether some of it was
    /// quoted; None when there is none, or a quote is not closed (reported
    /// here). `semicolon`: unquoted semicolons at its end are no part of it.
    pub fn slash_option(
        &mut self,
        kind: OptionKind,
        semicolon: bool,
        variables: Variables,
    ) -> Option<(Vec<u8>, bool)> {
        #[derive(PartialEq)]
        enum Within {
            Start,
            Argument,
            Single,
            Double,
            WholeLine,
        }
        let mut within = if kind == OptionKind::WholeLine { Within::WholeLine } else { Within::Start };
        let mut out: Vec<u8> = Vec::new();
        let mut quoted = false;
        // The bytes at the end of `out` that no quoting covers.
        let mut unquoted = 0;
        while let Some((text, orig, pos)) = self.here() {
            let (rest, orig) = (&text[pos..], &orig[pos..]);
            let c = rest[0];
            let len = match within {
                Within::Start => {
                    let blank = span(rest, |b| SPACE.contains(&b));
                    if blank == 0 {
                        within = Within::Argument;
                    }
                    blank
                }
                Within::Argument if c == b'\\' || SPACE.contains(&c) => break,
                Within::Argument if c == b'\'' || c == b'"' => {
                    quoted = true;
                    unquoted = 0;
                    if c == b'"' {
                        out.push(c);
                        within = Within::Double;
                    } else {
                        within = Within::Single;
                    }
                    1
                }
                Within::Argument => match variable_reference(rest) {
                    Some((len, quote)) => {
                        match variables(referenced(&orig[..len], quote), quote) {
                            Some(value) => out.extend_from_slice(&value),
                            None => out.extend_from_slice(&orig[..len]),
                        }
                        quoted = true;
                        unquoted = 0;
                        len
                    }
                    None => {
                        out.push(orig[0]);
                        unquoted += 1;
                        1
                    }
                },
                Within::Single if rest.starts_with(b"''") => {
                    out.push(b'\'');
                    2
                }
                Within::Single if c == b'\'' => {
                    within = Within::Argument;
                    1
                }
                Within::Single if c == b'\\' => {
                    let (byte, len) = escape_sequence(rest, orig);
                    out.push(byte);
                    len
                }
                Within::Double if c == b'"' => {
                    out.push(c);
                    within = Within::Argument;
                    1
                }
                Within::WholeLine if out.is_empty() && SPACE.contains(&c) => 1,
                Within::Single | Within::Double | Within::WholeLine => {
                    out.push(orig[0]);
                    1
                }
            };
            self.advance(len);
        }
        self.state = State::Initial;
        match within {
            Within::Single | Within::Double => {
                log::error("unterminated quoted string");
                return None;
            }
            Within::Argument if semicolon => {
                while unquoted > 0 && out.last() == Some(&b';') {
                    out.pop();
                    unquoted -= 1;
                }
            }
            Within::WholeLine if semicolon => {
                while out.last().is_some_and(|b| *b == b';' || SPACE.contains(b)) {
                    out.pop();
                }
            }
            _ => {}
        }
        if let Some(nul) = out.iter().position(|&b| b == 0) {
            out.truncate(nul); // from '\0' or '\x00': C's string ends there
        }
        if matches!(kind, OptionKind::SqlId | OptionKind::SqlIdHack) {
            out = dequote(&out, kind == OptionKind::SqlId);
        }
        (!out.is_empty() || quoted).then_some((out, quoted))
    }

    /// Whether a backquote stands in the arguments ahead, outside of quotes.
    pub fn backquote_ahead(&mut self) -> bool {
        let Some((text, _, pos)) = self.here() else { return false };
        let mut within = None;
        let mut rest = text[pos..].iter();
        while let Some(&c) = rest.next() {
            match (within, c) {
                (None, b'`') => return true,
                (None, b'\\') => return false,
                (None, b'\'' | b'"') => within = Some(c),
                (Some(b'\''), b'\\') => {
                    rest.next();
                }
                (Some(q), _) if q == c => within = None,
                _ => {}
            }
        }
        false
    }

    /// Whether the next argument begins with `first`.
    pub fn at(&mut self, first: u8) -> bool {
        self.here().is_some_and(|(text, _, pos)| text[pos..].iter().find(|b| !SPACE.contains(b)) == Some(&first))
    }

    /// psql_scan_slash_command_end: a double backslash ends the command and is
    /// taken; what follows is SQL again.
    pub fn slash_command_end(&mut self) {
        if let Some((text, _, pos)) = self.here() {
            if text[pos..].starts_with(b"\\\\") {
                self.advance(2);
            }
        }
    }
}

/// The name in a reference that `variable_reference` found.
fn referenced(reference: &[u8], quote: Quote) -> &[u8] {
    let len = reference.len();
    match quote {
        Quote::Plain => &reference[1..],
        Quote::Literal | Quote::Ident => &reference[2..len - 1],
        Quote::Test => &reference[3..len - 1],
    }
}

/// `:name`, `:'name'`, `:"name"` or `:{?name}` at the start of `s`, and its
/// length.
fn variable_reference(s: &[u8]) -> Option<(usize, Quote)> {
    let (&colon, name) = s.split_first()?;
    if colon != b':' {
        return None;
    }
    let quote = match name.first()? {
        b'\'' => Quote::Literal,
        b'"' => Quote::Ident,
        b'{' if name.get(1) == Some(&b'?') => {
            let len = span(&name[2..], is_variable_char);
            return (len > 0 && name.get(2 + len) == Some(&b'}')).then_some((len + 4, Quote::Test));
        }
        _ => {
            let len = span(name, is_variable_char);
            return (len > 0).then_some((1 + len, Quote::Plain));
        }
    };
    let len = span(&name[1..], is_variable_char);
    (len > 0 && name.get(1 + len) == Some(&name[0])).then_some((len + 3, quote))
}

/// A backslash sequence in a single-quoted argument: its byte and length.
fn escape_sequence(rest: &[u8], orig: &[u8]) -> (u8, usize) {
    let digits = |from: usize, max: usize, radix: u32| {
        let run = &rest[from.min(rest.len())..rest.len().min(from + max)];
        let n = span(run, |b| (b as char).is_digit(radix));
        let text = std::str::from_utf8(&run[..n]).expect("digits");
        (n > 0).then(|| (u32::from_str_radix(text, radix).expect("digits") as u8, from + n))
    };
    match rest.get(1) {
        None | Some(b'\n') => (b'\\', 1),
        Some(b'n') => (b'\n', 2),
        Some(b't') => (b'\t', 2),
        Some(b'b') => (0x08, 2),
        Some(b'r') => (b'\r', 2),
        Some(b'f') => (0x0c, 2),
        Some(b'x') => digits(2, 2, 16).unwrap_or((b'x', 2)),
        Some(_) => digits(1, 3, 8).unwrap_or((orig[1], 2)),
    }
}

/// dequote_downcase_identifier.
fn dequote(s: &[u8], downcase: bool) -> Vec<u8> {
    let mut out = Vec::with_capacity(s.len());
    let mut in_quotes = false;
    let mut i = 0;
    while i < s.len() {
        if s[i] != b'"' {
            out.push(if downcase && !in_quotes { s[i].to_ascii_lowercase() } else { s[i] });
        } else if in_quotes && s.get(i + 1) == Some(&b'"') {
            out.push(b'"');
            i += 1;
        } else {
            in_quotes = !in_quotes;
        }
        i += 1;
    }
    out
}

/// {quotecontinue}: whitespace with a newline in it, then a quote.
fn quote_continues(s: &[u8]) -> Option<usize> {
    let mut i = 0;
    let mut newline = false;
    loop {
        let blank = span(&s[i..], |b| SPACE.contains(&b));
        newline |= s[i..i + blank].iter().any(|b| matches!(b, b'\n' | b'\r'));
        i += blank;
        if !s[i..].starts_with(b"--") {
            break;
        }
        i += span(&s[i..], |b| b != b'\n' && b != b'\r');
    }
    (newline && s.get(i) == Some(&b'\'')).then_some(i + 1)
}

/// psqlscan_is_create_routine: CREATE [OR REPLACE] {FUNCTION|PROCEDURE}.
fn is_create_routine(id: &[u8; 8]) -> bool {
    id[0] == b'c'
        && (id[1] == b'f'
            || id[1] == b'p'
            || (id[1] == b'o' && id[2] == b'r' && (id[3] == b'f' || id[3] == b'p')))
}

/// {dolqdelim}: the length of $tag$ at the start of `s`, both '$' included.
fn dollar_tag_len(s: &[u8]) -> Option<usize> {
    let tag = &s[1..];
    let len = if tag.first().is_some_and(|&c| is_ident_start(c)) { span(tag, is_variable_char) } else { 0 };
    (tag.get(len) == Some(&b'$')).then_some(len + 2)
}

/// A number with whatever word sticks to it ({numeric}, {real}, the *_junk
/// and *fail rules), which is therefore no keyword.
fn number_len(s: &[u8]) -> usize {
    // An underscore between digits also begins the word of a shorter number's *_junk rule, which takes a '$' too:
    // where that word ends.
    let word = std::cell::Cell::new(0);
    let integer = |mut i: usize| {
        loop {
            i += span(&s[i.min(s.len())..], |c| c.is_ascii_digit());
            if s.get(i) != Some(&b'_') || !s.get(i + 1).is_some_and(u8::is_ascii_digit) {
                return i;
            }
            word.set(word.get().max(i + span(&s[i..], is_ident_cont)));
            i += 1;
        }
    };
    let mut i = integer(0);
    if s.get(i) == Some(&b'.') && s.get(i + 1) != Some(&b'.') {
        i = integer(i + 1);
    }
    if i == 0 {
        return 0;
    }
    if matches!(s.get(i), Some(b'e' | b'E')) && matches!(s.get(i + 1), Some(b'+' | b'-')) {
        let digits = integer(i + 2);
        if digits == i + 2 {
            return digits.max(word.get());
        }
        i = digits;
    }
    if s.get(i).is_some_and(|&c| is_ident_start(c)) {
        i += span(&s[i..], is_ident_cont);
    }
    i.max(word.get())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    type Vars = HashMap<Vec<u8>, Vec<u8>>;

    fn vars(list: &[(&str, &[u8])]) -> Vars {
        list.iter().map(|(k, v)| (k.as_bytes().to_vec(), v.to_vec())).collect()
    }

    fn lookup(vars: &Vars, name: &[u8], quote: Quote) -> Option<Vec<u8>> {
        let value = vars.get(name);
        if quote == Quote::Test {
            return Some(value.is_some().to_string().into_bytes());
        }
        let value = value?;
        Some(match quote {
            Quote::Plain | Quote::Test => value.clone(),
            Quote::Literal => [b"<", &value[..], b">"].concat(),
            Quote::Ident => [b"[", &value[..], b"]"].concat(),
        })
    }

    #[derive(Default, Debug)]
    struct Seen {
        statements: Vec<String>,
        copies: Vec<i32>,
        /// Names of backslash commands.
        commands: Vec<String>,
        rest: Vec<u8>,
    }

    /// MainLoop's way through some lines; a command's arguments are dropped.
    fn scan_lines(scan: &mut Scanner, lines: &[&[u8]], encoding: i32, vars: &Vars) -> Seen {
        let mut seen = Seen::default();
        let get = |n: &[u8], q| lookup(vars, n, q);
        for line in lines {
            if !seen.rest.is_empty() {
                seen.rest.push(b'\n');
            }
            scan.setup(line, encoding, true);
            loop {
                match scan.scan(&mut seen.rest, &get) {
                    Scanned::Semicolon => {
                        let text = std::mem::take(&mut seen.rest);
                        seen.statements.push(String::from_utf8_lossy(&text).into_owned());
                        seen.copies.push(scan.count_copy_from_stdin());
                        scan.reset();
                    }
                    Scanned::Backslash => {
                        let name = scan.slash_command();
                        seen.commands.push(String::from_utf8_lossy(&name).into_owned());
                        while scan.slash_option(OptionKind::Normal, false, &get).is_some() {}
                        scan.slash_command_end();
                    }
                    Scanned::Eol { .. } => break,
                }
            }
            scan.finish();
        }
        seen
    }

    fn scan_all(lines: &[&str]) -> (Seen, Scanner) {
        let mut scan = Scanner::new();
        let lines: Vec<&[u8]> = lines.iter().map(|l| l.as_bytes()).collect();
        let seen = scan_lines(&mut scan, &lines, wchar::PG_UTF8, &Vars::new());
        (seen, scan)
    }

    fn statements(lines: &[&str]) -> Vec<String> {
        scan_all(lines).0.statements
    }

    fn with_vars(line: &str, list: &[(&str, &[u8])]) -> Seen {
        scan_lines(&mut Scanner::new(), &[line.as_bytes()], wchar::PG_UTF8, &vars(list))
    }

    #[test]
    fn simple_split() {
        let (seen, _) = scan_all(&["select 1; select 2;"]);
        assert_eq!(seen.statements, ["select 1;", "select 2;"]);
        assert!(seen.rest.is_empty());
        assert_eq!(statements(&["select", "1;"]), ["select\n1;"]);
        assert_eq!(statements(&["select 1\\; select 2\\:3;"]), ["select 1; select 2:3;"]);
    }

    #[test]
    fn quotes_hold_semicolons() {
        for s in [
            "select 'a;b';",
            "select \"a;b\" from t;",
            "select 'a''; b';",
            "select \"a\"\"; b\";",
            "select E'a\\';b';",
            "select B'1;0';",
            "select U&'\\0041;';",
            "select U&\"a;b\";",
            "select a$b$ from t;",
            "select 1::text, a := 2;",
            "select 1.5e-3, 1..2, 0x1F;",
        ] {
            assert_eq!(statements(&[s]), [s]);
        }
        // Not an E string: the letter belongs to a word.
        assert_eq!(statements(&["select type'\\'; select 2;"]), ["select type'\\';", "select 2;"]);
    }

    #[test]
    fn a_string_goes_on_behind_a_newline() {
        let continued = |s: &str| {
            let mut scan = Scanner::new();
            scan_lines(&mut scan, &[s.as_bytes()], wchar::PG_UTF8, &Vars::new()).statements
        };
        assert_eq!(continued("select E'a' -- c\n '\\'; b';"), ["select E'a' -- c\n '\\'; b';"]);
        assert_eq!(continued("select E'a' '\\'; select 2;"), ["select E'a' '\\';", "select 2;"]);
    }

    #[test]
    fn dollar_quote() {
        assert_eq!(statements(&["select $x$ ; $ $y$ $x$;"]), ["select $x$ ; $ $y$ $x$;"]);
        let (seen, scan) = scan_all(&["select $$a;"]);
        assert!(seen.statements.is_empty());
        assert!(scan.in_quote());
        assert_eq!(scan.prompt2_char(), '$');
        assert_eq!(statements(&["select $1; select 2;"]).len(), 2);
        // {decinteger}{identifier}: the word that sticks to a number takes the '$'s.
        for number in ["1_0$$", "1_0$x$", "1.5_0$$", "1e+5_0$$", "$1_0$$", "0x1F$$", "1a$$", "1e5$$"] {
            assert_eq!(statements(&[&format!("select {number}; select 2;")]).len(), 2, "{number}");
        }
        for number in ["10$$", "1.5$$", "1e+5$$"] {
            assert_eq!(statements(&[&format!("select {number}; select 2;")]).len(), 0, "{number}");
        }
    }

    #[test]
    fn comments() {
        let (seen, _) = scan_all(&["-- nothing", "select 1 -- trailing ; not a term", "+ 1;"]);
        assert_eq!(seen.statements, ["select 1 -- trailing ; not a term\n+ 1;"]);
        for s in ["select /* ; /* nested ; */ still ; */ 1;", "select 1 +/* ; **/ 1;", "select /*/ ; */ 1;"] {
            assert_eq!(statements(&[s]), [s]);
        }
    }

    // mainloop.c drops empty lines except in here.
    #[test]
    fn an_open_quote_is_known_between_lines() {
        assert!(scan_all(&["select 'a"]).1.in_quote());
        assert!(scan_all(&["select /* a"]).1.in_quote());
        assert!(!scan_all(&["select 'a'"]).1.in_quote());
        assert_eq!(statements(&["select 'a", "", "b';"]), ["select 'a\n\nb';"]);
    }

    #[test]
    fn sql_goes_on_behind_a_double_backslash() {
        let (seen, _) = scan_all(&["select 1; \\dt foo \\echo x \\\\ select 2;"]);
        assert_eq!(seen.statements, ["select 1;", "select 2;"]);
        assert_eq!(seen.commands, ["dt", "echo"]);
    }

    #[test]
    fn interpolation() {
        let list: &[(&str, &[u8])] = &[("who", b"wor'ld"), ("two", b"1; select 2")];
        assert_eq!(
            with_vars("select :'who', :\"who\", :two, :missing, :'missing', a::who;", list).statements,
            ["select <wor'ld>, [wor'ld], 1;", " select 2, :missing, :'missing', a::who;".trim_start()]
        );
        // A plain value is scanned: what it opens stays open.
        assert_eq!(with_vars("select :who;' ;", list).statements, ["select wor'ld;' ;"]);
        // No variable is expanded within itself.
        assert_eq!(with_vars(":r;", &[("r", b"a :r")]).statements, ["a :r;"]);
        assert_eq!(with_vars(":c hi \\\\ select 1;", &[("c", b"\\echo")]).commands, ["echo"]);
    }

    #[test]
    fn bytes_that_are_not_utf8_pass_through() {
        let mut scan = Scanner::new();
        let mut out = Vec::new();
        scan.setup(b"select '\xe9;' as \xff\xfe;", wchar::PG_LATIN1, true);
        assert_eq!(scan.scan(&mut out, &|_, _| None), Scanned::Semicolon);
        assert_eq!(out, b"select '\xe9;' as \xff\xfe;");
    }

    // SJIS 0x83 0x5c and 0x83 0x7c: ASCII bytes that are half a character.
    #[test]
    fn half_a_character_is_no_syntax() {
        let mut scan = Scanner::new();
        let get = |n: &[u8], _| (n == b"\x83\x5c").then(|| b"found".to_vec());
        let mut out = Vec::new();
        scan.setup(b"select E'\x83\x5c', \x83\x5c, :\x83\x5c;", wchar::PG_SJIS, true);
        assert_eq!(scan.scan(&mut out, &get), Scanned::Semicolon);
        assert_eq!(out, b"select E'\x83\x5c', \x83\x5c, found;");
        scan.setup(b"echo a\x83\x5cb 'c\x83\x5c' \\q", wchar::PG_SJIS, true);
        assert_eq!(scan.slash_command(), b"echo");
        let mut option = || scan.slash_option(OptionKind::Normal, false, &get);
        assert_eq!(option(), Some((b"a\x83\x5cb".to_vec(), false)));
        assert_eq!(option(), Some((b"c\x83\x5c".to_vec(), true)));
        assert_eq!(option(), None);
    }

    fn options(line: &str, kind: OptionKind, semicolon: bool, list: &[(&str, &[u8])]) -> Vec<String> {
        let vars = vars(list);
        let mut scan = Scanner::new();
        scan.setup(line.as_bytes(), wchar::PG_UTF8, true);
        let mut out = Vec::new();
        while let Some((o, _)) = scan.slash_option(kind, semicolon, &|n, q| lookup(&vars, n, q)) {
            out.push(String::from_utf8_lossy(&o).into_owned());
        }
        out
    }

    #[test]
    fn slash_options() {
        let normal = |line: &str| options(line, OptionKind::Normal, false, &[("v", b"a b"), ("e", b"")]);
        assert_eq!(normal(" a  'b c'd \"E f\" ; \\x y"), ["a", "b cd", "\"E f\"", ";"]);
        assert_eq!(normal("'it''s' '\\n\\101\\x41\\q\\'' ''"), ["it's", "\nAAq'", ""]);
        assert_eq!(normal(":v x:v:v :'v' :\"v\" :nope :'nope' : :e"), ["a b", "xa ba b", "<a b>", "[a b]", ":nope", ":'nope'", ":", ""]);
        assert!(normal("'open").is_empty());
        assert_eq!(options("a;; b;';' ;", OptionKind::Normal, true, &[]), ["a", "b;;"]);
        assert_eq!(options("Foo\"B\"\"x\"", OptionKind::SqlIdHack, true, &[]), ["FooB\"x"]);
    }

    // The argument of \unrestrict: nothing in it is evaluated.
    #[test]
    fn a_whole_line_is_taken_as_it_is() {
        let whole = |line: &str| options(line, OptionKind::WholeLine, true, &[("v", b"x")]);
        assert_eq!(whole("  key ;; \r"), ["key"]);
        assert_eq!(whole("a :v 'b' \\q ;"), ["a :v 'b' \\q"]);
        assert!(whole(" ; ").is_empty());
    }

    // upstream 29921259e83b (18.6): Teach psql to skip in-line COPY ... FROM STDIN data after a failure.
    #[test]
    fn copy_from_stdin_is_counted_per_statement() {
        let counts = |lines: &[&str]| scan_all(lines).0.copies;
        assert_eq!(counts(&["copy t from stdin;"]), [1]);
        assert_eq!(counts(&["COPY BINARY public.t FROM STDIN;"]), [1]);
        assert_eq!(counts(&["copy t (a, b) from stdin with (format csv);"]), [1]);
        assert_eq!(counts(&["copy t", "from", "stdin;"]), [1]);
        assert_eq!(counts(&["copy t to stdout;"]), [0]);
        assert_eq!(counts(&["copy (select 1) to stdout;"]), [0]);
        assert_eq!(counts(&["select 'copy t from stdin';"]), [0]);
        assert_eq!(counts(&["select E'x' from stdin;"]), [0]);
        assert_eq!(counts(&["select 1; copy t from stdin; select 2;"]), [0, 1, 0]);
        assert_eq!(counts(&["copy t from stdin\\; copy t from stdin;"]), [2]);
        // C counts the COPY again for the empty command, and then takes what
        // follows its data in the script for data that was not wanted.
        assert_eq!(counts(&["copy t from stdin;;"]), [1, 0]);
        assert_eq!(counts(&["copy t from stdin", "copy t from stdin;"]), [1]);
        assert_eq!(counts(&["copy a b c d e f g from stdin;"]), [0]);
        assert_eq!(with_vars(":cmd;", &[("cmd", b"copy t from stdin")]).copies, [1]);
    }

    #[test]
    fn trailing_copy_from_stdin_counts_once_at_eof() {
        let (seen, mut scan) = scan_all(&["copy t from stdin"]);
        assert!(seen.statements.is_empty());
        assert_eq!(scan.count_copy_from_stdin(), 1);
        assert_eq!(scan.count_copy_from_stdin(), 1);
        scan.reset();
        assert_eq!(scan.count_copy_from_stdin(), 0);
    }

    // Every command of the string counts, as in 18.7.
    #[test]
    fn count_copy_from_stdin_in_a_string() {
        let count = |q: &str| Scanner::count_copy_from_stdin_in(q.as_bytes(), wchar::PG_UTF8, true);
        assert_eq!(count("copy t from stdin"), 1);
        assert_eq!(count("copy t from stdin;\nselect 1"), 1);
        assert_eq!(count("select 1; copy t from stdin"), 1);
        assert_eq!(count("copy t from stdin; copy t from stdin"), 2);
        assert_eq!(count("copy t from stdin \\echo x"), 0);
        assert_eq!(count("copy t from stdin where a = 'x"), 0);
        assert_eq!(count("select 1"), 0);
    }

    #[test]
    fn routine_body_semicolons_do_not_end_the_statement() {
        let s = statements(&[
            "create function f() returns int language sql begin atomic",
            "  select case when true then 1 else 2 end;",
            "  select 2;",
            "end;",
            "select 3;",
        ]);
        assert_eq!(s.len(), 2, "{s:?}");
        assert!(s[0].ends_with("\nend;"));
        assert_eq!(s[1], "select 3;");
        assert_eq!(
            statements(&["CREATE OR REPLACE PROCEDURE p() BEGIN ATOMIC select 1; END; select 2;"]),
            ["CREATE OR REPLACE PROCEDURE p() BEGIN ATOMIC select 1; END;", "select 2;"]
        );
        assert_eq!(statements(&["begin; select 1; end;"]).len(), 3);
        let (seen, scan) = scan_all(&["select (1;"]);
        assert!(seen.statements.is_empty());
        assert_eq!(scan.prompt2_char(), '(');
    }

    #[test]
    fn prompt_chars() {
        for (text, want) in [("select 'abc", '\''), ("select (1 +", '('), ("select 1 +", '-'), ("select /*", '*')] {
            assert_eq!(scan_all(&[text]).1.prompt2_char(), want);
        }
    }

    // One pass, however long the line: a dump's INSERT may be megabytes.
    #[test]
    fn a_long_line_is_scanned_in_one_pass() {
        let long = format!("insert into t values {};", "('a', 1), ".repeat(200_000));
        let start = std::time::Instant::now();
        assert_eq!(statements(&[&long]).len(), 1);
        assert!(start.elapsed().as_secs() < 20);
    }
}
