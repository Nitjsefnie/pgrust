//! \restrict KEY shuts out every backslash command until \unrestrict KEY: a
//! dump's text cannot make psql do more than send SQL.

mod fake_server;
use fake_server::Server;

const REFUSED: &str = "backslash commands are restricted; only \\unrestrict is allowed\n";

/// What psql says on stderr and stdout, and the queries it sends.
fn run(args: &[&str], script: &str) -> (String, String, Vec<String>) {
    let server = Server::start("UTF8", |_| Vec::new());
    let out = server.psql(&[&["-q"], args].concat(), script.as_bytes());
    let text = |b: &[u8]| String::from_utf8_lossy(b).into_owned();
    (text(&out.stderr), text(&out.stdout), server.queries())
}

fn errors(script: &str) -> String {
    run(&[], script).0
}

#[test]
fn only_unrestrict_with_the_key_ends_it() {
    let script = "\\restrict k1\n\\echo no\n\\unrestrict k2\n\\echo no \\unrestrict k1\n\\set x y\nselect 1;\n\
                  \\unrestrict k1\n\\echo yes\n";
    let (err, out, queries) = run(&[], script);
    assert_eq!(err, format!("{REFUSED}\\unrestrict: wrong key\n{REFUSED}{REFUSED}"));
    assert_eq!(out, "yes\n");
    assert_eq!(queries, ["select 1;"]);
}

#[test]
fn a_semicolon_or_blanks_behind_the_key_are_no_part_of_it() {
    assert_eq!(errors("\\restrict k1;\n\\unrestrict  k1 ; \r\n\\echo\n"), "");
}

// In restricted mode nothing of the line is expanded or run.
#[test]
fn the_key_given_back_is_taken_as_it_stands() {
    let script = "\\set k key\n\\restrict key\n\\unrestrict :k\n\\unrestrict 'key'\n\\unrestrict key \\echo no\n\\unrestrict key\n";
    assert_eq!(errors(script), "\\unrestrict: wrong key\n".repeat(3));
    // \restrict's own is an argument like any other.
    assert_eq!(errors("\\set k key\n\\restrict :k\n\\unrestrict key\n\\echo\n"), "");
}

#[test]
fn misuse_is_reported() {
    assert_eq!(errors("\\restrict\n\\restrict ''\n\\unrestrict\n\\unrestrict x\n"), "\
\\restrict: missing required argument
\\restrict: missing required argument
\\unrestrict: missing required argument
\\unrestrict: not currently in restricted mode
");
    assert_eq!(errors("\\restrict k\n\\restrict k\n\\unrestrict\n"), format!("{REFUSED}\\unrestrict: missing required argument\n"));
}

#[test]
fn it_holds_across_files_and_orders() {
    let path = std::env::temp_dir().join(format!("psql_restrict_{}", std::process::id()));
    let file = path.to_str().unwrap();
    std::fs::write(&path, "\\restrict k\n\\echo no\nselect 1;\n").unwrap();
    // A file read by \i leaves the mode on for the script around it.
    let (err, out, _) = run(&[], &format!("\\i {file}\n\\echo no\n\\unrestrict k\n\\echo yes\n"));
    assert_eq!(err, format!("psql:{file}:2: error: {REFUSED}{REFUSED}"));
    assert_eq!(out, "yes\n");
    let (err, out, _) = run(&["-f", file, "-c", "\\echo no", "-f", "-"], "\\echo no\n\\unrestrict k\n\\echo yes\n");
    assert_eq!(err, format!("psql:{file}:2: error: {REFUSED}{REFUSED}psql:<stdin>:1: error: {REFUSED}"));
    assert_eq!(out, "yes\n");
    std::fs::remove_file(&path).unwrap();
    // ON_ERROR_STOP ends the script at the refused command.
    let server = Server::start("UTF8", |_| Vec::new());
    let out = server.psql(&["-v", "ON_ERROR_STOP=1"], b"\\restrict k\n\\echo no\nselect 1;\n");
    assert_eq!(out.status.code(), Some(3));
    assert!(server.queries().is_empty());
}
