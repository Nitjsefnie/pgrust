//! RE2's first lock fills no table for abseil's deadlock detector (1 MiB).
#![cfg(target_os = "linux")]

/// This process's anonymous KiB.
fn anon() -> usize {
    let s = std::fs::read_to_string("/proc/self/status").unwrap();
    let l = s.lines().find(|l| l.starts_with("RssAnon")).unwrap();
    l.split_whitespace().nth(1).unwrap().parse().unwrap()
}

#[test]
fn a_first_match_takes_no_lock_graph() {
    if !regexp_alt::re2_available() {
        return;
    }
    regexp_alt::set_regex_engine(regexp_alt::REGEX_ENGINE_RE2);
    let before = anon();
    let subject = b"xx aab42";
    let re = regexp_alt::dispatch(b"(a+)b[0-9]{2}", regex_spencer::REG_ADVANCED, subject)
        .unwrap()
        .unwrap();
    assert!(re.is_match(subject, 0));
    let took = anon().saturating_sub(before);
    assert!(took < 700, "the first match took {took} KiB");
}
