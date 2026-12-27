//! libpq's pqBuildErrorMessage3 + reportErrorPosition (fe-protocol3.c:1031/1202):
//! the text PQerrorMessage / the default notice processor produce for an
//! ErrorResponse / NoticeResponse, LINE/caret display included. Message and
//! query are bytes in the client encoding, and stay so.

/// PGVerbosity.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Verbosity {
    Terse,
    #[default]
    Default,
    Verbose,
    Sqlstate,
}

/// PGContextVisibility.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ShowContext {
    Never,
    #[default]
    Errors,
    Always,
}

const DISPLAY_SIZE: i32 = 60;
const MIN_RIGHT_CUT: i32 = 10;

// A field of an ErrorResponse / NoticeResponse body (pqGetErrorNotice3).
fn field(body: &[u8], code: u8) -> &[u8] {
    let mut rest = body;
    let mut found: &[u8] = b"";
    while let Some((&c, tail)) = rest.split_first().filter(|(&c, _)| c != 0) {
        let end = tail.iter().position(|&b| b == 0).unwrap_or(tail.len());
        if c == code {
            found = &tail[..end];
        }
        rest = tail.get(end + 1..).unwrap_or(b"");
    }
    found
}

/// "SEVERITY:  primary\n[LINE n: ...\n     ^\n][DETAIL:  ...\n][HINT:  ...\n]
/// [QUERY:  ...\n][CONTEXT:  ...\n]", as much of it as `show` asks for.
/// `query` = the command in flight (cmd_queue_head's query text), consulted
/// only when the server reports a position.
pub fn build_message(
    body: &[u8],
    query: Option<&[u8]>,
    encoding: i32,
    is_error: bool,
    show: (Verbosity, ShowContext),
) -> Vec<u8> {
    let (mut verbosity, context) = show;
    let mut msg = match field(body, b'S') {
        b"" => b"ERROR".to_vec(),
        severity => severity.to_vec(),
    };
    msg.extend_from_slice(b":  ");
    let sqlstate = field(body, b'C');
    match verbosity {
        Verbosity::Sqlstate if sqlstate.is_empty() => verbosity = Verbosity::Terse,
        Verbosity::Sqlstate => return [&msg[..], sqlstate, b"\n"].concat(),
        Verbosity::Verbose if !sqlstate.is_empty() => msg.extend_from_slice(&[sqlstate, b": "].concat()),
        _ => {}
    }
    let terse = verbosity == Verbosity::Terse;
    msg.extend_from_slice(field(body, b'M'));

    let internal_query = field(body, b'q');
    let (position, text) = match field(body, b'P') {
        b"" => (field(body, b'p'), Some(internal_query).filter(|q| !q.is_empty())),
        position => (position, query),
    };
    let mut cursor = None;
    if !position.is_empty() {
        match text.filter(|_| !terse) {
            Some(q) => cursor = Some((q, atoi(&String::from_utf8_lossy(position)))),
            None => {
                msg.extend_from_slice(b" at character ");
                msg.extend_from_slice(position);
            }
        }
    }
    msg.push(b'\n');
    if terse {
        return msg;
    }
    if let Some((q, loc)) = cursor {
        report_error_position(&mut msg, q, loc, encoding);
    }
    let mut add = |label: &str, value: &[u8]| {
        if !value.is_empty() {
            msg.extend_from_slice(&[label.as_bytes(), b":  ", value, b"\n"].concat());
        }
    };
    add("DETAIL", field(body, b'D'));
    add("HINT", field(body, b'H'));
    add("QUERY", internal_query);
    if context == ShowContext::Always || context == ShowContext::Errors && is_error {
        add("CONTEXT", field(body, b'W'));
    }
    if verbosity == Verbosity::Verbose {
        for (label, code) in
            [("SCHEMA NAME", b's'), ("TABLE NAME", b't'), ("COLUMN NAME", b'c'), ("DATATYPE NAME", b'd'), ("CONSTRAINT NAME", b'n')]
        {
            add(label, field(body, code));
        }
        let (function, file, line) = (field(body, b'R'), field(body, b'F'), field(body, b'L'));
        let mut location = Vec::new();
        if !function.is_empty() {
            location.extend_from_slice(&[function, b", "].concat());
        }
        if !file.is_empty() && !line.is_empty() {
            location.extend_from_slice(&[file, b":", line].concat());
        }
        add("LOCATION", &location);
    }
    msg
}

// atoi(3): leading whitespace, optional sign, digits; 0 when nothing parses.
fn atoi(s: &str) -> i32 {
    let t = s.trim_start_matches(|c: char| c.is_ascii() && pg_string::isspace_c_locale(c as u8));
    let (neg, digits) = match t.strip_prefix('-') {
        Some(r) => (true, r),
        None => (false, t.strip_prefix('+').unwrap_or(t)),
    };
    let end = digits.bytes().position(|b| !b.is_ascii_digit()).unwrap_or(digits.len());
    let v: i64 = digits[..end].parse().unwrap_or(0);
    let v = v.clamp(i32::MIN as i64, i32::MAX as i64) as i32;
    if neg {
        v.wrapping_neg()
    } else {
        v
    }
}

fn report_error_position(msg: &mut Vec<u8>, query: &[u8], loc: i32, encoding: i32) {
    let mut loc = loc - 1;
    if loc < 0 {
        return;
    }
    let mb_encoding = wchar::pg_encoding_max_length(encoding) != 1;
    let mut wquery = query.to_vec();

    // qidx, scridx: the byte offset and the screen column of each character.
    let mut qidx: Vec<usize> = Vec::new();
    let mut scridx: Vec<i32> = Vec::new();
    let mut qoffset = 0usize;
    let mut scroffset: i32 = 0;
    let mut loc_line: i32 = 1;
    let mut ibeg: usize = 0;
    let mut iend: i32 = -1;
    let mut cno: usize = 0;
    while qoffset < wquery.len() {
        let ch = wquery[qoffset];
        qidx.push(qoffset);
        scridx.push(scroffset);
        if ch == b'\t' {
            wquery[qoffset] = b' ';
        } else if ch == b'\r' || ch == b'\n' {
            if (cno as i32) < loc {
                if ch == b'\r' || cno == 0 || wquery[qidx[cno - 1]] != b'\r' {
                    loc_line += 1;
                }
                ibeg = cno + 1;
            } else {
                iend = cno as i32;
                break;
            }
        }
        if mb_encoding {
            let rest = &wquery[qoffset..];
            let len = wchar::pg_encoding_mblen(encoding, rest).max(1) as usize;
            // The query's end may cut its last character short.
            scroffset += if len <= rest.len() { wchar::pg_encoding_dsplen(encoding, rest).max(1) } else { 1 };
            qoffset += len.min(rest.len());
        } else {
            scroffset += 1;
            qoffset += 1;
        }
        cno += 1;
    }
    if iend < 0 {
        iend = cno as i32;
        qidx.push(qoffset);
        scridx.push(scroffset);
    }
    let iend = iend as usize;

    if loc as usize > cno {
        return;
    }
    if loc as usize >= scridx.len() {
        loc = (scridx.len() - 1) as i32;
    }
    let locu = loc as usize;

    let mut beg_trunc = false;
    let mut end_trunc = false;
    let mut ibeg = ibeg;
    let mut iend = iend;
    if scridx[iend] - scridx[ibeg] > DISPLAY_SIZE {
        if scridx[ibeg] + DISPLAY_SIZE >= scridx[locu] + MIN_RIGHT_CUT {
            while scridx[iend] - scridx[ibeg] > DISPLAY_SIZE {
                iend -= 1;
            }
            end_trunc = true;
        } else {
            while scridx[locu] + MIN_RIGHT_CUT < scridx[iend] {
                iend -= 1;
                end_trunc = true;
            }
            while scridx[iend] - scridx[ibeg] > DISPLAY_SIZE {
                ibeg += 1;
                beg_trunc = true;
            }
        }
    }

    let dots = |cut: bool| if cut { "..." } else { "" };
    let prefix = format!("LINE {loc_line}: {}", dots(beg_trunc));
    msg.extend_from_slice(prefix.as_bytes());
    msg.extend_from_slice(&wquery[qidx[ibeg]..qidx[iend]]);
    msg.extend_from_slice(dots(end_trunc).as_bytes());
    msg.push(b'\n');
    let caret_col = prefix.len() as i32 + scridx[locu] - scridx[ibeg];
    msg.resize(msg.len() + caret_col as usize, b' ');
    msg.extend_from_slice(b"^\n");
}

#[cfg(test)]
mod tests {
    use super::*;

    fn body(fields: &[(u8, &[u8])]) -> Vec<u8> {
        let mut b = Vec::new();
        for (code, value) in fields {
            b.push(*code);
            b.extend_from_slice(value);
            b.push(0);
        }
        b.push(0);
        b
    }

    fn text(fields: &[(u8, &[u8])], query: Option<&str>, is_error: bool) -> String {
        let raw = build_message(&body(fields), query.map(str::as_bytes), wchar::PG_UTF8, is_error, Default::default());
        String::from_utf8(raw).unwrap()
    }

    // The server names the encoding, and its text need not keep to it.
    #[test]
    fn a_query_may_end_inside_a_character_of_any_encoding() {
        for encoding in 0..wchar::_PG_LAST_ENCODING_ {
            for last in 0x80..=0xff {
                let query = [b'a', b'b', last];
                let raw =
                    build_message(&body(&[(b'M', b"x"), (b'p', b"3"), (b'q', &query)]), None, encoding, true, Default::default());
                let want = [b"ERROR:  x\nLINE 1: ", &query[..], b"\n          ^\nQUERY:  ", &query, b"\n"].concat();
                assert_eq!(raw, want, "encoding {encoding}, byte {last:#x}");
            }
        }
    }

    #[test]
    fn caret_basic() {
        let m = text(
            &[(b'S', b"ERROR"), (b'M', b"relation \"nosuch\" does not exist"), (b'P', b"15")],
            Some("select * from nosuch;"),
            true,
        );
        assert_eq!(
            m,
            "ERROR:  relation \"nosuch\" does not exist\nLINE 1: select * from nosuch;\n                      ^\n"
        );
    }

    #[test]
    fn caret_second_line_and_no_query() {
        let f: &[(u8, &[u8])] = &[(b'S', b"ERROR"), (b'M', b"x"), (b'P', b"10")];
        let m = text(f, Some("select\n1 bogus;"), true);
        assert!(m.ends_with("LINE 2: 1 bogus;\n          ^\n"), "{m}");
        assert_eq!(text(f, None, true), "ERROR:  x at character 10\n");
    }

    // The bytes of the message and of the query pass through, and the cursor
    // stands under the character in the encoding the connection uses.
    #[test]
    fn text_in_another_encoding_keeps_its_bytes() {
        let f = body(&[(b'S', b"ERREUR"), (b'M', b"caf\xe9"), (b'P', b"13")]);
        let q: &[u8] = b"select '\xe9\xe9' x";
        assert_eq!(
            build_message(&f, Some(q), wchar::PG_LATIN1, true, Default::default()),
            b"ERREUR:  caf\xe9\nLINE 1: select '\xe9\xe9' x\n                    ^\n"
        );
        let f = body(&[(b'S', b"ERROR"), (b'M', b"m"), (b'P', b"12")]);
        let q: &[u8] = b"select '\x83\x5c' x";
        assert_eq!(
            build_message(&f, Some(q), wchar::PG_SJIS, true, Default::default()),
            b"ERROR:  m\nLINE 1: select '\x83\x5c' x\n                    ^\n"
        );
        // A character cut off by the query's end.
        assert!(!build_message(&f, Some(b"select 1234\xe3"), wchar::PG_UTF8, true, Default::default()).is_empty());
        // Fields without their NUL.
        assert_eq!(build_message(b"Mboom", None, wchar::PG_UTF8, true, Default::default()), b"ERROR:  boom\n");
    }

    #[test]
    fn notice_hides_context_and_internal_query_is_reported() {
        let f: &[(u8, &[u8])] = &[
            (b'S', b"NOTICE"),
            (b'M', b"n"),
            (b'W', b"PL/pgSQL function f() line 1"),
            (b'D', b"d"),
            (b'H', b"h"),
        ];
        assert_eq!(text(f, Some("select f()"), false), "NOTICE:  n\nDETAIL:  d\nHINT:  h\n");
        assert_eq!(
            text(f, Some("select f()"), true),
            "NOTICE:  n\nDETAIL:  d\nHINT:  h\nCONTEXT:  PL/pgSQL function f() line 1\n"
        );
        let f: &[(u8, &[u8])] = &[
            (b'S', b"ERROR"),
            (b'M', b"column \"zz\" does not exist"),
            (b'p', b"8"),
            (b'q', b"SELECT zz"),
        ];
        assert_eq!(
            text(f, Some("select f()"), true),
            "ERROR:  column \"zz\" does not exist\nLINE 1: SELECT zz\n               ^\nQUERY:  SELECT zz\n"
        );
    }

    // As PQsetErrorVerbosity and PQsetErrorContextVisibility have it.
    #[test]
    fn a_message_holds_what_was_asked_for() {
        let f = body(&[
            (b'S', b"ERROR"), (b'C', b"23514"), (b'M', b"m"), (b'P', b"8"), (b'D', b"secret"), (b'W', b"ctx"),
            (b's', b"public"), (b't', b"pay"), (b'n', b"pay_check"), (b'F', b"execMain.c"), (b'L', b"12"), (b'R', b"f"),
        ]);
        let shown = |f: &[u8], is_error, v, c| String::from_utf8(build_message(f, Some(b"select x"), wchar::PG_UTF8, is_error, (v, c))).unwrap();
        use {ShowContext as C, Verbosity as V};
        assert_eq!(shown(&f, true, V::Sqlstate, C::Errors), "ERROR:  23514\n");
        assert_eq!(shown(&f, true, V::Terse, C::Always), "ERROR:  m at character 8\n");
        let line = "LINE 1: select x\n               ^\nDETAIL:  secret\n";
        assert_eq!(shown(&f, true, V::Default, C::Never), format!("ERROR:  m\n{line}"));
        assert_eq!(shown(&f, false, V::Default, C::Always), format!("ERROR:  m\n{line}CONTEXT:  ctx\n"));
        assert_eq!(
            shown(&f, true, V::Verbose, C::Never),
            format!("ERROR:  23514: m\n{line}SCHEMA NAME:  public\nTABLE NAME:  pay\nCONSTRAINT NAME:  pay_check\nLOCATION:  f, execMain.c:12\n")
        );
        let f = body(&[(b'S', b"ERROR"), (b'M', b"m"), (b'D', b"d")]);
        assert_eq!(shown(&f, true, V::Sqlstate, C::Errors), "ERROR:  m\n");
    }
}
