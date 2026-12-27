//! Result rendering in psql's formats (print.c): aligned (default, border 1,
//! linestyle ascii), unaligned, and the expanded (\x) variants. Widths are
//! display widths (PQdsplen semantics) computed via the ported wchar crate.
//! All text is bytes in the client encoding and leaves as such.

use std::io::{IsTerminal, Write};

use crate::cancel;

pub const FORMAT_ALIGNED: u8 = 0;
pub const FORMAT_UNALIGNED: u8 = 1;

#[derive(Clone)]
pub struct PrintOptions {
    pub format: u8,
    pub expanded: bool,
    /// \x auto: expanded where the table is wider than the terminal.
    pub auto: bool,
    pub tuples_only: bool,
    pub null_string: Vec<u8>,
    pub fieldsep: Vec<u8>,
    pub recordsep: Vec<u8>,
    /// pset.encoding: the client encoding text is measured in.
    pub encoding: i32,
}

impl Default for PrintOptions {
    fn default() -> Self {
        PrintOptions {
            format: FORMAT_ALIGNED,
            expanded: false,
            auto: false,
            tuples_only: false,
            null_string: Vec::new(),
            fieldsep: "|".into(),
            recordsep: "\n".into(),
            encoding: wchar::PG_UTF8,
        }
    }
}

pub struct Table {
    pub title: Option<Vec<u8>>,
    pub headers: Vec<Vec<u8>>,
    /// 'l' or 'r' per column.
    pub aligns: Vec<char>,
    /// None = NULL.
    pub cells: Vec<Vec<Option<Vec<u8>>>>,
    /// Extra footer lines (e.g. \d index lists). When None and not
    /// tuples-only, the default "(N rows)" footer is printed.
    pub footers: Option<Vec<Vec<u8>>>,
}

/// PQdsplen, but a control character is one in every encoding: wchar.c gives MULE_INTERNAL's the width of a letter, and
/// so sent them to the terminal. Later releases, which have no MULE_INTERNAL, do as here.
fn char_width(encoding: i32, s: &[u8]) -> i32 {
    if s[0] < 0x20 || s[0] == 0x7f {
        return -i32::from(s[0] != 0);
    }
    wchar::pg_encoding_dsplen(encoding, s)
}

/// pg_wcswidth: the display width of one line.
fn dsplen(s: &[u8], encoding: i32) -> usize {
    let mut rest = s;
    let mut w = 0;
    while !rest.is_empty() {
        let len = wchar::pg_encoding_mblen(encoding, rest).max(1) as usize;
        if len > rest.len() {
            break; // invalid string
        }
        w += char_width(encoding, rest).max(0) as usize;
        rest = &rest[len..];
    }
    w
}

fn writeln_all(out: &mut dyn Write, parts: &[&[u8]]) -> std::io::Result<()> {
    for p in parts {
        out.write_all(p)?;
    }
    out.write_all(b"\n")
}

/// Split a cell into display lines (psql treats \n as line break).
fn cell_lines(s: &[u8]) -> Vec<&[u8]> {
    s.split(|&b| b == b'\n').collect()
}

/// pg_wcssize's width: that of the widest line.
fn cell_width(s: &[u8], encoding: i32) -> usize {
    cell_lines(s).into_iter().map(|l| dsplen(l, encoding)).max().unwrap_or(0)
}

fn pad(line: &mut Vec<u8>, n: usize) {
    line.resize(line.len() + n, b' ');
}

/// Neutralize control characters in a server-controlled string exactly as
/// upstream psql's `pg_wcsformat` (fe_utils/mbprint.c) does, so that
/// server-controlled bytes cannot inject terminal escape sequences. This is
/// the single shared control-char neutralization applied to every string that
/// upstream feeds through `pg_wcsformat` — the headers and cells of the
/// aligned and expanded (vertical) render paths, including wrapped/multi-line
/// cells (title and footers are emitted raw here, matching upstream, which
/// does not run them through `pg_wcsformat`).
///
/// Newlines are preserved as real line breaks (the render paths split on
/// '\n'); every other control byte is rendered as inert text:
///   - '\r'                    -> "\r"
///   - tab                     -> spaces to the next multiple of 8
///   - single-byte control/DEL -> "\xNN" (uppercase hex)
///   - non-ASCII (UTF-8) control char -> "\uXXXX"
/// All other characters are copied verbatim, up to one cut short.
fn wcsformat(s: &[u8], encoding: i32) -> Vec<u8> {
    let mut out = Vec::with_capacity(s.len());
    let mut linewidth = 0usize;
    let mut rest = s;
    while let Some(&c) = rest.first() {
        let chlen = wchar::pg_encoding_mblen(encoding, rest).max(1) as usize;
        if chlen > rest.len() {
            break;
        }
        let w = char_width(encoding, rest);
        if chlen == 1 {
            if c == b'\n' {
                // Newline: real line break, reset the running line width.
                out.push(b'\n');
                linewidth = 0;
            } else if c == b'\r' {
                out.extend_from_slice(b"\\r");
                linewidth += 2;
            } else if c == b'\t' {
                // Expand to the next 8-column tab stop.
                let n = 8 - linewidth % 8;
                pad(&mut out, n);
                linewidth += n;
            } else if w < 0 {
                // Other single-byte control char (incl. DEL): \xNN.
                out.extend_from_slice(format!("\\x{c:02X}").as_bytes());
                linewidth += 4;
            } else {
                out.push(c);
                linewidth += w as usize;
            }
        } else if w < 0 {
            // Non-ASCII control char, which only UTF-8 reports.
            out.extend_from_slice(format!("\\u{:04X}", wchar::utf8_to_unicode(rest)).as_bytes());
            linewidth += 6;
        } else {
            out.extend_from_slice(&rest[..chlen]);
            linewidth += w as usize;
        }
        rest = &rest[chlen..];
    }
    out
}

/// utf_charcheck (mbprint.c): the length of the character `s` begins with, None for bytes that make none and for
/// surrogates and noncharacters. A byte past the end reads as C's terminating NUL.
fn utf_charcheck(s: &[u8]) -> Option<usize> {
    let c = |i: usize| s.get(i).copied().unwrap_or(0) as u32;
    let follows = |i| c(i) & 0xc0 == 0x80;
    let n = match c(0) {
        0..0x80 => 1,
        0xc2..0xe0 if follows(1) => 2,
        0xe0..0xf0 if follows(1) && follows(2) && (c(0) != 0xe0 || c(1) & 0x20 != 0) => {
            let (z, yx) = (c(0) & 0x0f, (c(1) & 0x3f) << 6 | c(0) & 0x3f);
            let gap = yx & 0xffe == 0xffe || yx & 0xf80 == 0xd80 && (0x30..=0x4f).contains(&(yx & 0x7f));
            if z == 0x0f && gap || z == 0x0d && yx & 0xb00 == 0x800 {
                return None;
            }
            3
        }
        0xf0..0xf8 if follows(1) && follows(2) && follows(3) && (1..=0x10).contains(&((c(0) & 7) << 2 | (c(1) & 0x30) >> 4)) => {
            if c(1) & 0x0f == 0x0f && c(2) & 0x3f == 0x3f && c(3) & 0x3e == 0x3e {
                return None;
            }
            4
        }
        _ => return None,
    };
    Some(n)
}

/// mbvalidate (mbprint.c), which printTableAddHeader and printTableAddCell call: the bytes that make no character of a
/// UTF-8 text are left out, so none of them takes the control character behind it for a part of itself.
fn mbvalidate(s: &mut Vec<u8>, encoding: i32) {
    if encoding != wchar::PG_UTF8 || s.is_ascii() {
        return;
    }
    let (mut at, mut kept) = (0, 0);
    while at < s.len() {
        match utf_charcheck(&s[at..]) {
            Some(n) => {
                s.copy_within(at..at + n, kept);
                (at, kept) = (at + n, kept + n);
            }
            None => at += 1,
        }
    }
    s.truncate(kept);
}

/// The text as C has it, up to the first NUL.
pub fn c_string(s: &[u8]) -> &[u8] {
    s.split(|&b| b == 0).next().unwrap_or_default()
}

/// printTable over `t`, whose headers and cells are validated here first.
pub fn print_table(t: &mut Table, opt: &PrintOptions, out: &mut dyn Write) -> std::io::Result<()> {
    for s in t.headers.iter_mut().chain(t.cells.iter_mut().flatten().flatten()) {
        s.truncate(c_string(s).len());
        mbvalidate(s, opt.encoding);
    }
    if opt.format == FORMAT_UNALIGNED {
        if opt.expanded {
            print_unaligned_vertical(t, opt, out)
        } else {
            print_unaligned_text(t, opt, out)
        }
    } else if opt.expanded {
        print_aligned_vertical(t, opt, out)
    } else {
        print_aligned_text(t, opt, out)
    }
}

/// The terminal's width as print_aligned_text asks for it; None where standard
/// output is none.
fn terminal_columns() -> Option<usize> {
    if !std::io::stdout().is_terminal() {
        return None;
    }
    if let Some(n) = std::env::var("COLUMNS").ok().and_then(|c| c.parse().ok()).filter(|n| *n > 0) {
        return Some(n);
    }
    #[cfg(unix)]
    {
        // SAFETY: all zeros is a winsize, which the call writes to.
        let mut size: libc::winsize = unsafe { std::mem::zeroed() };
        // SAFETY: as above.
        if unsafe { libc::ioctl(1, libc::TIOCGWINSZ, &mut size) } == 0 && size.ws_col > 0 {
            return Some(size.ws_col.into());
        }
    }
    None
}

fn default_footer(nrows: usize) -> String {
    if nrows == 1 {
        "(1 row)".to_string()
    } else {
        format!("({nrows} rows)")
    }
}

fn print_aligned_text(t: &Table, opt: &PrintOptions, out: &mut dyn Write) -> std::io::Result<()> {
    let enc = opt.encoding;
    let ncols = t.headers.len();
    let nrows = t.cells.len();

    // Neutralize control chars in server-controlled headers exactly as
    // upstream pg_wcsformat does (terminal escape-injection defense), before
    // any width computation so widths reflect the displayed text.
    let headers: Vec<Vec<u8>> = t.headers.iter().map(|h| wcsformat(h, enc)).collect();

    // Column widths: max over header and all cell lines.
    let mut widths: Vec<usize> = headers.iter().map(|h| cell_width(h, enc)).collect();
    // Resolve cell text (NULL replacement) once, then neutralize control chars
    // the same way upstream pg_wcsformat does.
    let resolved: Vec<Vec<Vec<u8>>> = t
        .cells
        .iter()
        .map(|row| {
            row.iter()
                .map(|c| wcsformat(c.as_deref().unwrap_or(&opt.null_string), enc))
                .collect()
        })
        .collect();
    for row in &resolved {
        for (j, cell) in row.iter().enumerate() {
            widths[j] = widths[j].max(cell_width(cell, enc));
        }
    }

    let total_width: usize = if ncols > 0 {
        widths.iter().map(|w| w + 2).sum::<usize>() + ncols.saturating_sub(1)
    } else {
        0
    };
    if opt.auto && ncols > 1 && terminal_columns().is_some_and(|columns| columns < total_width) {
        return print_aligned_vertical(t, opt, out);
    }
    if let (false, Some(title)) = (opt.tuples_only, &t.title) {
        // Centered over the total table width.
        let lpad = total_width.saturating_sub(dsplen(title, enc)) / 2;
        writeln_all(out, &[&vec![b' '; lpad], title])?;
    }
    if !opt.tuples_only {
        if ncols > 0 {
            // Header: each line centered, extra space to the right; fully
            // padded, '+' in the trailing space where more lines follow.
            let split: Vec<Vec<&[u8]>> = headers.iter().map(|h| cell_lines(h)).collect();
            for ln in 0..split.iter().map(Vec::len).max().unwrap_or(1) {
                let mut line = Vec::new();
                for (j, lines) in split.iter().enumerate() {
                    if j > 0 {
                        line.push(b'|');
                    }
                    let h = lines.get(ln).copied().unwrap_or(b"");
                    let nb = widths[j] - dsplen(h, enc);
                    pad(&mut line, 1 + nb / 2);
                    line.extend_from_slice(h);
                    pad(&mut line, nb - nb / 2);
                    line.push(if ln + 1 < lines.len() { b'+' } else { b' ' });
                }
                writeln_all(out, &[&line])?;
            }
        }
        // Separator ("--" for a zero-column result, as psql prints).
        let mut sep = String::new();
        for (j, w) in widths.iter().enumerate() {
            if j > 0 {
                sep.push('+');
            }
            sep.push_str(&"-".repeat(w + 2));
        }
        if ncols == 0 {
            sep.push_str("--");
        }
        writeln!(out, "{sep}")?;
    }

    for row in &resolved {
        if cancel::pressed() {
            return Ok(());
        }
        if ncols == 0 {
            continue;
        }
        // Split every cell into lines; emit max-line-count physical lines.
        let split: Vec<Vec<&[u8]>> = row.iter().map(|c| cell_lines(c)).collect();
        let nlines = split.iter().map(|l| l.len()).max().unwrap_or(1);
        for ln in 0..nlines {
            let mut line = Vec::new();
            for j in 0..ncols {
                if j > 0 {
                    line.push(b'|');
                }
                let cell_line = split[j].get(ln).copied().unwrap_or(b"");
                // In-cell continuation marker: '+' when more lines follow in
                // THIS cell (it takes the trailing-space slot).
                let more = ln + 1 < split[j].len();
                let fill = widths[j].saturating_sub(dsplen(cell_line, enc));
                let last = j + 1 == ncols;
                line.push(b' ');
                if last && cell_line.is_empty() && !more {
                    // Trailing empty cell (NULL or exhausted continuation):
                    // psql emits nothing past the leading space.
                } else if t.aligns.get(j) == Some(&'r') {
                    pad(&mut line, fill);
                    line.extend_from_slice(cell_line);
                    if more {
                        line.push(b'+');
                    } else if !last {
                        line.push(b' ');
                    }
                } else {
                    line.extend_from_slice(cell_line);
                    if more {
                        pad(&mut line, fill);
                        line.push(b'+');
                    } else if !last {
                        pad(&mut line, fill + 1);
                    }
                }
            }
            writeln_all(out, &[&line])?;
        }
    }

    match &t.footers {
        _ if opt.tuples_only => {}
        Some(fs) => {
            for f in fs {
                writeln_all(out, &[f])?;
            }
        }
        None => writeln!(out, "{}", default_footer(nrows))?,
    }
    writeln!(out)?;
    Ok(())
}

/// print_aligned_vertical_line at border 1: a rule over both columns with
/// their divider, as far as "[ RECORD n ]" (none for 0) leaves them free.
fn record_line(record: usize, hwidth: usize, dwidth: usize) -> Vec<u8> {
    let mut line = if record == 0 { b"-".to_vec() } else { format!("-[ RECORD {record} ]").into_bytes() };
    let named = line.len();
    line.resize(named.max(hwidth + 3 + dwidth), b'-');
    if named <= hwidth + 1 {
        line[hwidth + 1] = b'+';
    }
    line
}

fn print_aligned_vertical(
    t: &Table,
    opt: &PrintOptions,
    out: &mut dyn Write,
) -> std::io::Result<()> {
    let enc = opt.encoding;
    let ncols = t.headers.len();
    if let (false, Some(title)) = (opt.tuples_only, &t.title) {
        writeln_all(out, &[title])?;
    }
    if t.cells.is_empty() {
        if !opt.tuples_only {
            writeln!(out, "(0 rows)")?;
        }
        writeln!(out)?;
        return Ok(());
    }
    // Neutralize control chars in server-controlled headers and cells exactly
    // as upstream pg_wcsformat does (terminal escape-injection defense).
    let headers: Vec<Vec<u8>> = t.headers.iter().map(|h| wcsformat(h, enc)).collect();
    let hwidth = headers.iter().map(|h| cell_width(h, enc)).max().unwrap_or(0);
    let resolved: Vec<Vec<Vec<u8>>> = t
        .cells
        .iter()
        .map(|row| {
            row.iter()
                .map(|c| wcsformat(c.as_deref().unwrap_or(&opt.null_string), enc))
                .collect()
        })
        .collect();
    let mut dwidth = 0usize;
    for row in &resolved {
        for cell in row {
            dwidth = dwidth.max(cell_width(cell, enc));
        }
    }
    // upstream 07a6c262beee (18.6): psql: Fix expanded aligned output
    // (widen the data column to the "-[ RECORD n ]" line).
    let dmultiline = resolved.iter().flatten().any(|c| c.contains(&b'\n'));
    let swidth = 3 + usize::from(dmultiline);
    let rwidth = if opt.tuples_only { 0 } else { 12 + resolved.len().to_string().len() };
    dwidth = (hwidth + swidth + dwidth).max(rwidth) - hwidth - swidth;

    for (i, row) in resolved.iter().enumerate() {
        if cancel::pressed() {
            return Ok(());
        }
        if !opt.tuples_only {
            writeln_all(out, &[&record_line(i + 1, hwidth, dwidth)])?;
        } else if i > 0 {
            writeln_all(out, &[&record_line(0, hwidth, dwidth)])?;
        }
        for j in 0..ncols {
            let names = cell_lines(&headers[j]);
            let lines = cell_lines(&row[j]);
            for ln in 0..names.len().max(lines.len()) {
                let label = names.get(ln).copied().unwrap_or(b"");
                let mut outl = label.to_vec();
                pad(&mut outl, hwidth - dsplen(label, enc));
                outl.extend_from_slice(if ln + 1 < names.len() { b"+|" } else { b" |" });
                if let Some(l) = lines.get(ln) {
                    outl.push(b' ');
                    outl.extend_from_slice(l);
                    if ln + 1 < lines.len() {
                        // Value padded to the data width, wrap marker after.
                        pad(&mut outl, dwidth.saturating_sub(dsplen(l, enc)));
                        outl.push(b'+');
                    }
                }
                writeln_all(out, &[&outl])?;
            }
        }
    }
    if let (false, Some(fs)) = (opt.tuples_only, &t.footers) {
        for f in fs {
            writeln_all(out, &[f])?;
        }
    }
    writeln!(out)?;
    Ok(())
}

fn print_unaligned_text(t: &Table, opt: &PrintOptions, out: &mut dyn Write) -> std::io::Result<()> {
    if let (false, Some(title)) = (opt.tuples_only, &t.title) {
        writeln_all(out, &[title])?;
    }
    let mut record = |fields: &[&[u8]]| {
        out.write_all(&fields.join(&opt.fieldsep[..]))?;
        out.write_all(&opt.recordsep)
    };
    if !opt.tuples_only && !t.headers.is_empty() {
        record(&t.headers.iter().map(Vec::as_slice).collect::<Vec<_>>())?;
    }
    for row in &t.cells {
        if cancel::pressed() {
            return Ok(());
        }
        record(&row.iter().map(|c| c.as_ref().unwrap_or(&opt.null_string).as_slice()).collect::<Vec<_>>())?;
    }
    match &t.footers {
        _ if opt.tuples_only => {}
        Some(fs) => {
            for f in fs {
                record(&[f])?;
            }
        }
        None => record(&[default_footer(t.cells.len()).as_bytes()])?,
    }
    Ok(())
}

fn print_unaligned_vertical(
    t: &Table,
    opt: &PrintOptions,
    out: &mut dyn Write,
) -> std::io::Result<()> {
    if let (false, Some(title)) = (opt.tuples_only, &t.title) {
        writeln_all(out, &[title])?;
    }
    for (i, row) in t.cells.iter().enumerate() {
        if cancel::pressed() {
            return Ok(());
        }
        if i > 0 {
            out.write_all(&opt.recordsep)?;
        }
        for (name, c) in t.headers.iter().zip(row) {
            let v = c.as_ref().unwrap_or(&opt.null_string);
            out.write_all(&[name, &opt.fieldsep, v, &opt.recordsep].map(Vec::as_slice).concat())?;
        }
    }
    if let (false, Some(fs)) = (opt.tuples_only, &t.footers) {
        for f in fs {
            out.write_all(&[f, &opt.recordsep].map(Vec::as_slice).concat())?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn render(t: Table, opt: &PrintOptions) -> String {
        let mut out = Vec::new();
        print_table(&mut { t }, opt, &mut out).unwrap();
        String::from_utf8(out).unwrap()
    }

    fn one_cell(v: &str) -> Table {
        Table {
            title: None,
            headers: vec!["a".into()],
            aligns: vec!['l'],
            cells: vec![vec![Some(v.into())]],
            footers: None,
        }
    }

    // upstream 07a6c262beee (18.6): psql: Fix expanded aligned output
    #[test]
    fn expanded_narrow_multiline_cell_pads_to_record_header() {
        let opt = PrintOptions { expanded: true, ..PrintOptions::default() };
        assert_eq!(render(one_cell("x\ny"), &opt), "-[ RECORD 1 ]\na | x       +\n  | y\n\n");
        assert_eq!(render(one_cell("1"), &opt), "-[ RECORD 1 ]\na | 1\n\n");
        let topt = PrintOptions { expanded: true, tuples_only: true, ..PrintOptions::default() };
        assert_eq!(render(one_cell("x\ny"), &topt), "a | x+\n  | y\n\n");
    }

    #[test]
    fn expanded_record_line_divides_the_columns_and_has_any_length() {
        assert_eq!(record_line(1, 14, 3), b"-[ RECORD 1 ]--+----");
        assert_eq!(record_line(1, 12, 3), b"-[ RECORD 1 ]+----");
        assert_eq!(record_line(1, 11, 3), b"-[ RECORD 1 ]----");
        assert_eq!(record_line(0, 4, 1), b"-----+--");
        assert_eq!(record_line(0, 0, 1), b"-+--");
        let opt = PrintOptions { expanded: true, ..PrintOptions::default() };
        let wide = "x".repeat(70_000);
        assert_eq!(render(one_cell(&wide), &opt), format!("-[ RECORD 1 ]{}\na | {wide}\n\n", "-".repeat(70_004 - 13)));
    }

    #[test]
    fn no_encoding_shows_a_control_character() {
        for encoding in [wchar::PG_UTF8, wchar::PG_LATIN1, wchar::PG_MULE_INTERNAL, wchar::PG_SQL_ASCII] {
            let opt = PrintOptions { tuples_only: true, encoding, ..PrintOptions::default() };
            assert_eq!(render(one_cell("\x1b[8m"), &opt), " \\x1B[8m\n\n", "{encoding}");
        }
    }

    #[test]
    fn a_nul_ends_a_cell() {
        let opt = PrintOptions { tuples_only: true, ..PrintOptions::default() };
        assert_eq!(render(one_cell("a\0b"), &opt), " a\n\n");
    }

    #[test]
    fn expanded_record_header_digits_widen_data_column() {
        let opt = PrintOptions { expanded: true, ..PrintOptions::default() };
        // 12 records: "-[ RECORD 10 ]" is 14 wide, so dwidth = 14 - 1 - 4 = 9.
        let t = Table {
            title: None,
            headers: vec!["n".into(), "m".into()],
            aligns: vec!['r', 'l'],
            cells: (1..=12).map(|i| vec![Some(i.to_string().into()), Some("l1\nl2".into())]).collect(),
            footers: None,
        };
        let s = render(t, &opt);
        assert!(s.starts_with("-[ RECORD 1 ]\nn | 1\nm | l1       +\n  | l2\n-[ RECORD 2 ]\n"), "{s}");
        assert!(s.contains("-[ RECORD 10 ]\nn | 10\nm | l1       +\n  | l2\n"), "{s}");
    }

    // print.c: without title and footers, the columns as wide as with them.
    #[test]
    fn tuples_only_leaves_the_columns_their_widths() {
        let opt = PrintOptions { tuples_only: true, ..PrintOptions::default() };
        let table = |title: &str| Table {
            title: Some(title.into()),
            headers: vec!["name".into(), "n".into()],
            aligns: vec!['r', 'l'],
            cells: vec![vec![Some("a".into()), Some("b".into())]],
            footers: Some(vec!["foot".into()]),
        };
        assert_eq!(render(table("t"), &opt), "    a | b\n\n");
        assert_eq!(render(table("t"), &PrintOptions { format: FORMAT_UNALIGNED, ..opt.clone() }), "a|b\n");
        assert_eq!(render(table("t"), &PrintOptions { expanded: true, ..opt }), "name | a\nn    | b\n\n");
    }

    // mbvalidate (mbprint.c): only UTF-8 has a check, and it is made for every format.
    #[test]
    fn bytes_that_make_no_character_hide_no_control_byte() {
        let bytes = |v: &[u8]| Table { cells: vec![vec![Some(v.into())]], ..one_cell("") };
        let unaligned = PrintOptions { format: FORMAT_UNALIGNED, tuples_only: true, ..PrintOptions::default() };
        for (cell, shown) in [
            (&b"\xc3\x1b[2J"[..], &b"\x1b[2J"[..]),
            (b"\xf0\x9f\x1b\x07", b"\x1b\x07"),
            (b"\xff\xe9 \xc3", b" "),
            (b"\xed\xa0\x80\xc0\x9b\xe0\x80\x9b.", b"."),
            ("a\u{e9}\u{20ac}\u{1f600}".as_bytes(), "a\u{e9}\u{20ac}\u{1f600}".as_bytes()),
        ] {
            let mut out = Vec::new();
            print_table(&mut bytes(cell), &unaligned, &mut out).unwrap();
            assert_eq!(out, [shown, b"\n"].concat());
        }
        assert_eq!(render(bytes(b"\xc3\x1b]0;x\x07"), &PrintOptions::default()), "      a       \n--------------\n \\x1B]0;x\\x07\n(1 row)\n\n");
        let mut out = Vec::new();
        let latin1 = PrintOptions { encoding: wchar::PG_LATIN1, ..PrintOptions::default() };
        print_table(&mut bytes(b"caf\xe9"), &latin1, &mut out).unwrap();
        assert_eq!(out, b"  a   \n------\n caf\xe9\n(1 row)\n\n");
    }

    // A heading cannot pass for a footer or a prompt: its lines stay in its column.
    #[test]
    fn a_heading_of_several_lines() {
        let t = || Table { headers: vec!["a\n(0 rows)\n\nd=# ".into()], ..one_cell("1") };
        assert_eq!(
            render(t(), &PrintOptions::default()),
            "    a    +\n (0 rows)+\n         +\n   d=#    \n----------\n 1\n(1 row)\n\n"
        );
        let expanded = PrintOptions { expanded: true, ..PrintOptions::default() };
        assert_eq!(render(t(), &expanded), "-[ RECORD 1 ]\na       +| 1\n(0 rows)+|\n        +|\nd=#      |\n\n");
    }
}
