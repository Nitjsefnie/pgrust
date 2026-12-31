const ROLE: &str = "PGRUST_TEST_CRASH_WHILE_STOPPING";

#[test]
fn no_generation_follows_a_crash_after_a_stop() {
    for (stop, ends) in [(true, "exit status: 1"), (false, "exit status: 7")] {
        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "server", "--nocapture", "--ignored"])
            .env(ROLE, if stop { "stop" } else { "crash" })
            .output()
            .unwrap();
        let said = String::from_utf8_lossy(&out.stderr);
        assert_eq!(
            out.status.to_string(),
            ends,
            "stop asked for: {stop}: {said}"
        );
        assert_eq!(
            said.contains("abnormal database system shutdown"),
            stop,
            "{said}"
        );
    }
}

/// Its first generation dies of a signal, a second exits with 7.
#[test]
#[ignore = "run by no_generation_follows_a_crash_after_a_stop"]
fn server() {
    let Ok(role) = std::env::var(ROLE) else {
        return;
    };
    postmaster::supervisor::supervise(&["postgres".to_string()]).unwrap();
    if postmaster::supervisor::is_crash_restart() {
        std::process::exit(7);
    }
    postmaster::supervisor::notify(b'R');
    // SAFETY: plain system calls.
    unsafe {
        if role == "stop" {
            libc::kill(libc::getppid(), libc::SIGTERM);
            libc::sleep(20);
        }
        libc::kill(libc::getpid(), libc::SIGKILL);
        libc::pause();
    }
}
