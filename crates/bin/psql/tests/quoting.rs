//! :'name' and :"name" are one literal and one identifier, whatever the
//! variable holds and whatever standard_conforming_strings says.

mod fake_server;
use fake_server::Server;
use std::os::unix::ffi::OsStrExt;

/// The query `script` makes with the variable v set to `value`.
fn query(encoding: &'static str, value: &[u8], script: &str) -> (Vec<u8>, String) {
    let server = Server::start(encoding, |_| Vec::new());
    let assignment = [b"v=", value].concat();
    let path = std::env::temp_dir().join(format!("psql_quoting_{}_{}", std::process::id(), server.port));
    std::fs::write(&path, script).unwrap();
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_psql"))
        .args(["-h", "127.0.0.1", "-p", &server.port.to_string(), "-U", "u", "-q", "-f"])
        .arg(&path)
        .arg("-v")
        .arg(std::ffi::OsStr::from_bytes(&assignment))
        .output()
        .unwrap();
    std::fs::remove_file(&path).unwrap();
    let mut sent = server.seen(b'Q').concat();
    sent.pop();
    (sent, String::from_utf8_lossy(&out.stderr).into_owned())
}

fn sent(value: &str, script: &str) -> String {
    let (text, err) = query("UTF8", value.as_bytes(), script);
    assert_eq!(err, "");
    String::from_utf8(text).unwrap()
}

#[test]
fn a_literal_doubles_quotes_and_backslashes() {
    assert_eq!(sent("it's", "select :'v';"), "select 'it''s';");
    assert_eq!(sent(r"\", "select :'v';"), r"select  E'\\';");
    assert_eq!(sent(r"\' or true --", "select 1 where 'x' = :'v';"), r"select 1 where 'x' =  E'\\'' or true --';");
    // The blank keeps the E off a word before it.
    assert_eq!(sent(r"a\b", "select date:'v';"), r"select date E'a\\b';");
}

#[test]
fn an_identifier_doubles_its_quotes_alone() {
    assert_eq!(sent(r#"a"b\c'"#, "select :\"v\";"), r#"select "a""b\c'";"#);
}

#[test]
fn a_backslash_command_s_argument_is_quoted_the_same_way() {
    assert_eq!(sent(r"\' x", "\\set q select:'v'as:\"v\"\n:q;\n"), r#"select E'\\'' x'as"\' x";"#);
}

// Text the client encoding does not allow could take the closing quote with it.
#[test]
fn text_the_encoding_does_not_allow_is_not_put_in() {
    let (text, err) = query("UTF8", b"\xc3", "select :'v';");
    assert_eq!(String::from_utf8_lossy(&text), "select :'v';");
    assert!(err.contains("incomplete multibyte character"), "{err}");
    let (text, err) = query("UTF8", b"\xc3' x", "select :\"v\";");
    assert_eq!(String::from_utf8_lossy(&text), "select :\"v\";");
    assert!(err.contains("invalid multibyte character"), "{err}");
    let (text, err) = query("LATIN1", b"\xc3'", "select :'v';");
    assert_eq!((text, err), (b"select '\xc3''';".to_vec(), String::new()));
    // SJIS 0x83 0x5c is one character.
    let (text, _) = query("SJIS", b"\x83\x5c'", "select :'v';");
    assert_eq!(text, b"select '\x83\x5c''';");
}

// \d's pattern is a regular expression in a literal.
#[test]
fn a_name_pattern_is_one_literal() {
    let text = sent("x", "\\dt \"a\\b'.c$\"\n");
    let want = r" E'^(a\\\\b''\\.c\\$)$' COLLATE pg_catalog.default";
    assert!(text.contains(want), "{text}");
}

// Of a character cut short by the text's end no more is read than is there.
#[test]
fn a_character_cut_short_is_no_end_of_psql() {
    for encoding in ["GB18030", "SJIS", "BIG5"] {
        let server = Server::start(encoding, |q| match q {
            b"select 1;" => fake_server::one_value(b"a", b"ab\x81"),
            _ => Vec::new(),
        });
        let out = server.psql(&["-U", "u"], b"select 1;\nselect 'ab\x81\n';\n");
        let shown = String::from_utf8_lossy(&out.stdout);
        assert!(shown.starts_with(" a  \n----\n ab\n(1 row)"), "{encoding}: {out:?}");
        assert_eq!(server.seen(b'Q').last().unwrap(), b"select 'ab\x81\n';\0", "{encoding}: {out:?}");
        assert!(out.status.success());
    }
}
