use super::*;
use gravity_program::Generation;

fn key(handle: u64) -> PlanKey {
    PlanKey {
        handle: Handle(handle),
        generation: Generation(7),
    }
}

#[test]
fn a_shape_is_asked_again_after_its_span_and_when_its_reads_move() {
    let why = |what: &str| crate::admit::Refused {
        stage: "lower",
        what: what.to_string(), // alloc: Cold
    };
    let r: u32 = 0xFFFF_E3C6;
    let _ = gravity_deps::recording(|| gravity_deps::note_rel(r)); // this thread's view is there
    let mut b = Backend::new_for_test();
    let keep = |b: &mut Backend, front| {
        b.refused.front = Some((
            front,
            gravity_deps::recording(|| gravity_deps::note_rel(r)).1,
        ));
        b.keep_shape(why("a"));
    };
    let uses = |b: &mut Backend, front| {
        (0..1000)
            .take_while(|_| b.shape_refused(front).is_some())
            .count()
    };
    assert_eq!(uses(&mut b, 1), 0);
    b.keep_shape(why("a"));
    assert_eq!(uses(&mut b, 1), 0, "a refusal without a front key");
    keep(&mut b, 1);
    assert_eq!(
        b.shape_refused(1).map(|w| w.to_string()).as_deref(), // alloc: Cold
        Some("graph: lower: a")
    );
    assert_eq!(uses(&mut b, 2), 0, "another shape");
    assert_eq!(uses(&mut b, 1), 31);
    keep(&mut b, 1);
    assert_eq!(uses(&mut b, 1), 64, "the same answer holds twice as long");
    for front in 10..=10 + MOST as u128 {
        keep(&mut b, front);
    }
    assert_eq!(
        (uses(&mut b, 10), uses(&mut b, 11)),
        (0, 32),
        "the oldest is given up"
    );
    let (_, replayed) = gravity_deps::recording(|| b.shape_refused(12));
    assert!(
        !replayed.is_empty(),
        "the asker reads what the refusal read"
    );
    l2cache::invalidate_key(l2cache::Domain::Rel(r), l2cache::rel_key(r, 0));
    assert_eq!(uses(&mut b, 12), 0, "the relation changed");
}

#[test]
fn a_shape_one_session_saw_refused_is_refused_in_the_next_one() {
    let (r, front): (u32, u128) = (0xFFFF_E3C9, 0xE3C9 << 64);
    let keep = move |b: &mut Backend| {
        b.refused.front = Some((
            front,
            gravity_deps::recording(|| gravity_deps::note_rel(r)).1,
        ));
        b.keep_shape(crate::admit::Refused {
            stage: "lower",
            what: "a".to_string(), // alloc: Cold
        });
    };
    let new_session = move || {
        let t = std::thread::spawn(move || {
            let _ = gravity_deps::recording(|| gravity_deps::note_rel(r)); // this thread's view is there
            let mut b = Backend::new_for_test();
            let own = b.shape_refused(front).is_some();
            let met = b.shape_refused_elsewhere(front).map(|w| w.to_string()); // alloc: Cold
            let uses = (0..1000)
                .take_while(|_| b.shape_refused(front).is_some())
                .count();
            assert!(b.shape_refused_elsewhere(front).is_none(), "its own now");
            (own, met, uses)
        });
        t.join().unwrap()
    };
    let none = (false, None, 0);
    let some = |uses| (false, Some("graph: lower: a".to_string()), uses); // alloc: Cold
    let _ = gravity_deps::recording(|| gravity_deps::note_rel(r));
    assert_eq!(new_session(), none);
    keep(&mut Backend::new_for_test());
    for _ in 0..SPAN {
        assert_eq!(new_session(), some(32));
    }
    assert_eq!(new_session(), none, "asked again after its span");
    keep(&mut Backend::new_for_test());
    assert_eq!(
        new_session(),
        some(64),
        "the same answer holds twice as long"
    );
    l2cache::invalidate_key(l2cache::Domain::Rel(r), l2cache::rel_key(r, 0));
    assert_eq!(new_session(), none, "the relation changed");
}

#[test]
fn a_shape_refused_twice_is_kept_for_the_runs_that_refused_it() {
    let (r, again): (u32, u32) = (0xFFFF_E3C7, 0xFFFF_E3C8);
    let read = |r: u32| gravity_deps::recording(|| gravity_deps::note_rel(r)).1;
    let _ = (read(r), read(again)); // this thread's view is there
    let mut b = Backend::new_for_test();
    b.begin_admission(true);
    b.refused.refused_front(Some(1), read(r));
    b.refused.refused_front(None, read(again));
    b.keep_shape(crate::admit::Refused {
        stage: "lower",
        what: String::new(), // alloc: Cold
    });
    assert!(b.shape_refused(1).is_some());
    b.begin_admission(false);
    assert!(b.shape_refused(1).is_none(), "the whole run may fit");
    b.begin_admission(true);
    assert!(b.shape_refused(1).is_some());
    l2cache::invalidate_key(l2cache::Domain::Rel(again), l2cache::rel_key(again, 0));
    assert!(
        b.shape_refused(1).is_none(),
        "what the second run read changed"
    );
}

/// Another session's commit this thread has not taken in: a refusal read behind it holds until the thread's views move.
#[test]
fn a_refusal_read_behind_another_sessions_commit_holds_until_it_is_taken_in() {
    let r: u32 = 0xFFFF_E3C5;
    let read = || gravity_deps::recording(|| gravity_deps::note_rel(r)).1;
    let _ = read(); // this thread's view is there before the commit
    std::thread::spawn(move || {
        l2cache::invalidate_key(l2cache::Domain::Rel(r), l2cache::rel_key(r, 0))
    })
    .join()
    .unwrap();
    assert!(read().lagged());
    let mut b = Backend::new_for_test();
    let mut refused = |began: u64| {
        b.remember_refusal(key(5));
        b.note_refused_reads(&read(), began);
        b.follow_refusals();
        b.lookup(key(5))
    };
    assert_eq!(
        refused(l2cache::view_moves().wrapping_sub(1)),
        None,
        "the views moved while it was made"
    );
    assert_eq!(refused(l2cache::view_moves()), Some(Verdict::Refused));
    assert!(l2cache::sync_view(l2cache::Domain::Rel(r)));
    b.follow_refusals();
    assert_eq!(b.lookup(key(5)), None, "the commit is taken in");
}
