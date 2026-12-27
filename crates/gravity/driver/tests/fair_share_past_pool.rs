//! A statement whose login role holds less than its fair share of the grant pool does not wait for another role's holders:
//! after a short wait it runs at its floor past the pool, within a bound and under the memory governor's bar
//! (`Admitted::Fair`). What the holders do (idle cursors, a client that does not read, a sleep, a lock wait) is not asked.
//! The pool, the governor and the roles are process-wide: the tests run under one lock.

use std::rc::Rc;
use std::sync::atomic::AtomicU8;
use std::sync::{mpsc, Arc, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use gravity_driver::mem::grant::asks_as;
use gravity_driver::{footprint, AdmitRefused, Admitted, Entry, Grant, Reservation, GRANT_FLOOR, POOL, REGIONS};
use gravity_driver_rig::*;

const MIB: u64 = 1 << 20;
const CAP: u64 = 512 * MIB;
/// A small sort's ask: under the grant floor, so it cannot halve.
const SORT: u64 = 40 * MIB;
const LONG: Duration = Duration::from_secs(20);
const SHORT: Duration = Duration::from_millis(1200);
const PROMPT: Duration = Duration::from_secs(8);
const HOLDER: u32 = 16384;
const VICTIM: u32 = 16385;
const THIRD: u32 = 10;

static LOCK: Mutex<()> = Mutex::new(());

fn armed(buffer: u64) -> MutexGuard<'static, ()> {
    let g = LOCK.lock().unwrap_or_else(|p| p.into_inner());
    POOL.gate(0);
    REGIONS.trim();
    assert_eq!(POOL.held(), 0, "a previous test left bytes held");
    POOL.arm(CAP);
    POOL.set_buffer(buffer);
    g
}

fn disarm() {
    assert_eq!((POOL.held(), POOL.small_held()), (0, 0));
    mcx::governor::publish(0, 0, mcx::global_footprint::bytes());
    mcx::ladder::publish_cancel_line(0);
    POOL.set_buffer(0);
    POOL.arm(0);
}

fn ask(bytes: u64, wait: Duration) -> Result<Reservation, AdmitRefused> {
    POOL.admit_need_until(Grant::of(bytes), &|g| g.bytes, wait, &|| false)
}

/// A session of `role` on backend `procno` that runs `f` on its own thread.
fn session<T: Send + 'static>(role: u32, procno: u32, f: impl FnOnce() -> T + Send + 'static) -> JoinHandle<T> {
    std::thread::spawn(move || {
        memledger::bind_backend(procno, 90_000 + procno);
        asks_as(role);
        let out = f();
        memledger::unbind_backend();
        out
    })
}

/// A session of `role` holding `bytes` (its portal suspended with `idle`) until the sender is dropped.
fn holder(role: u32, procno: u32, bytes: u64, idle: bool) -> (mpsc::Sender<()>, JoinHandle<()>) {
    let (seated, on) = mpsc::channel();
    let (end, until) = mpsc::channel::<()>();
    let h = session(role, procno, move || {
        let r = POOL.admit_need(Grant::of(bytes), &|g| g.bytes, Duration::from_millis(50)).expect("the holder is seated");
        // all of it drawn: a suspended portal lends nothing back
        let drawn = REGIONS.take(bytes as usize, Some(&r)).expect("the holder's rows");
        if idle {
            r.park_slot();
        }
        seated.send(()).unwrap();
        let _ = until.recv();
        REGIONS.put(drawn);
        drop(r);
        REGIONS.trim();
    });
    on.recv().expect("the holder is seated");
    (end, h)
}

fn end(h: (mpsc::Sender<()>, JoinHandle<()>)) {
    drop(h.0);
    h.1.join().unwrap();
}

#[test]
fn another_role_runs_at_its_floor_past_a_pool_one_role_holds() {
    let _g = armed(0);
    let h = holder(HOLDER, 11, CAP, false);
    let (how, granted, took, again) = session(VICTIM, 21, || {
        let t0 = Instant::now();
        let a = ask(SORT, LONG).expect("the victim's sort is served");
        assert_eq!(POOL.held(), CAP + SORT, "held past the pool");
        let (how, granted, took) = (a.how, a.grant.bytes, t0.elapsed());
        drop(a);
        asks_as(VICTIM);
        let t0 = Instant::now();
        assert_eq!(ask(SORT, LONG).expect("its next one too").how, Admitted::Fair);
        (how, granted, took, t0.elapsed())
    })
    .join()
    .unwrap();
    assert_eq!((how, granted), (Admitted::Fair, SORT), "after {took:?}");
    assert!(took >= Duration::from_millis(400) && took < PROMPT, "a short wait first, then served: {took:?}");
    assert!(again < Duration::from_millis(300), "the session's next statement does not wait again: {again:?}");
    // an ask past the grant floor runs at the floor
    let (how, granted, took) = session(VICTIM, 12, || {
        let t0 = Instant::now();
        let a = ask(4 * GRANT_FLOOR, LONG).expect("the victim's grouping is served");
        (a.how, a.grant.bytes, t0.elapsed())
    })
    .join()
    .unwrap();
    assert_eq!((how, granted), (Admitted::Fair, GRANT_FLOOR), "after {took:?}");
    assert!(took < PROMPT, "{took:?}");
    assert_eq!(POOL.held(), CAP, "given back");
    end(h);
    disarm();
}

/// One application role is the usual case: its idle cursor gives nothing back until its client acts, so another session of
/// the role does not wait for it. A running statement of the role is waited for, and so is the cursor once it runs again.
#[test]
fn a_roles_own_idle_cursor_does_not_keep_its_other_sessions_waiting() {
    let _g = armed(0);
    let h = holder(HOLDER, 11, CAP, true);
    let (how, took) = session(HOLDER, 12, || {
        let t0 = Instant::now();
        (ask(SORT, LONG).expect("served").how, t0.elapsed())
    })
    .join()
    .unwrap();
    assert_eq!(how, Admitted::Fair, "after {took:?}");
    assert!(took < PROMPT, "{took:?}");
    end(h);
    let h = holder(HOLDER, 11, CAP, false);
    assert!(session(HOLDER, 12, || ask(SORT, SHORT).is_err()).join().unwrap(), "a running statement's bytes are its role's");
    end(h);
    disarm();
}

#[test]
fn a_small_statement_of_another_role_runs_past_a_full_buffer_and_pool() {
    let _g = armed(32 * MIB);
    let h = holder(HOLDER, 11, CAP - 32 * MIB, false);
    let (seated, on) = mpsc::channel();
    let (stop, until) = mpsc::channel::<()>();
    let small = session(HOLDER, 13, move || {
        let a = POOL.admit_small_until(Grant::of(MIB), &|_| 32 * MIB, Duration::ZERO, &|| false).expect("a buffer").expect("seated");
        seated.send(()).unwrap();
        let _ = until.recv();
        drop(a);
    });
    on.recv().unwrap();
    let small_ask = |wait| POOL.admit_small_until(Grant::of(MIB), &|_| 4 * MIB, wait, &|| false).expect("a buffer").map(|a| (a.how, a.small));
    let t0 = Instant::now();
    let (how, in_buffer) = session(VICTIM, 12, move || small_ask(LONG)).join().unwrap().expect("the victim's small statement is served");
    assert_eq!((how, in_buffer), (Admitted::Fair, false));
    assert!(t0.elapsed() < PROMPT, "{:?}", t0.elapsed());
    assert!(session(HOLDER, 14, move || small_ask(SHORT)).join().unwrap().is_err(), "the holding role's own waits");
    drop(stop);
    small.join().unwrap();
    end(h);
    disarm();
}

#[test]
fn a_role_alone_and_a_role_past_its_share_queue_as_before() {
    let _g = armed(0);
    let a = holder(HOLDER, 11, CAP / 2, false);
    let b = holder(HOLDER, 12, CAP / 2 - SORT, false);
    // alone: room for one sort and none for a second one, whoever of the role asks
    let c = holder(HOLDER, 13, SORT, false);
    assert!(session(HOLDER, 14, || ask(SORT, SHORT).is_err()).join().unwrap(), "no other role holds or asks: the pool's queue");
    end(c);
    // beside another role that holds a sort it is past its half
    let v = holder(VICTIM, 15, SORT, false);
    assert!(session(HOLDER, 14, || ask(SORT, SHORT).is_err()).join().unwrap(), "past its share: the pool's queue");
    // room comes back: seated whole, inside the pool
    let waiting = session(HOLDER, 14, || ask(4 * GRANT_FLOOR, LONG).map(|a| (a.how, a.grant.bytes)));
    std::thread::sleep(Duration::from_millis(300));
    end(a);
    assert_eq!(waiting.join().unwrap().expect("seated"), (Admitted::Whole, 4 * GRANT_FLOOR));
    end(b);
    end(v);
    disarm();
}

#[test]
fn what_runs_past_the_pool_is_bounded_and_every_role_has_one() {
    let _g = armed(0);
    let h = holder(HOLDER, 11, CAP, false);
    let (seated, on) = mpsc::channel();
    let (stop, until) = mpsc::channel::<()>();
    let first = session(VICTIM, 12, move || {
        let a = ask(SORT, LONG).expect("the first is served");
        seated.send(a.how).unwrap();
        let _ = until.recv();
    });
    assert_eq!(on.recv().unwrap(), Admitted::Fair);
    // an eighth of 512 MiB seats one sort of 40 MiB past the pool, not two
    assert!(session(VICTIM, 13, || ask(SORT, SHORT).is_err()).join().unwrap(), "the bound past the pool");
    assert_eq!(session(THIRD, 14, || ask(SORT, LONG).map(|a| a.how)).join().unwrap(), Ok(Admitted::Fair), "a role with nothing past the pool has one");
    let second = session(VICTIM, 13, || ask(SORT, LONG).map(|a| a.how));
    std::thread::sleep(Duration::from_millis(100));
    drop(stop);
    first.join().unwrap();
    assert_eq!(second.join().unwrap(), Ok(Admitted::Fair), "its place comes back at its end");
    end(h);
    disarm();
}

#[test]
fn the_governors_bar_and_the_cancel_line_hold_for_it() {
    let _g = armed(0);
    let h = holder(HOLDER, 11, CAP, false);
    let resident = CAP as usize + (100 << 20);
    mcx::governor::publish(resident + SORT as usize - 1, resident, mcx::global_footprint::bytes());
    assert!(session(VICTIM, 12, || ask(SORT, SHORT).is_err()).join().unwrap(), "past the bar");
    mcx::governor::publish(0, 0, mcx::global_footprint::bytes());
    mcx::governor::publish_gate(resident, mcx::global_footprint::bytes());
    mcx::ladder::publish_cancel_line(resident as u64 + SORT - 1);
    assert!(session(VICTIM, 12, || ask(SORT, SHORT).is_err()).join().unwrap(), "past the cancel line");
    mcx::ladder::publish_cancel_line(resident as u64 + 2 * SORT);
    assert_eq!(session(VICTIM, 12, || ask(SORT, LONG).map(|a| a.how)).join().unwrap(), Ok(Admitted::Fair), "under both");
    end(h);
    disarm();
}

/// What a grouping of `role` seated in a pool of four times its need draws past its grant once `HOLDER`'s statement, an
/// `idle` cursor or a running one, holds the rest: whether
/// `past(its reservation)` and then two MiB more were served, and how long both took.
fn drawn_past(role: u32, idle: bool, past: impl FnOnce(u64) -> u64 + Send + 'static) -> (bool, bool, Duration) {
    session(role, 22, move || {
        let program = Arc::new(p_group_share(4));
        let want = Grant::of(SORT);
        let need = footprint(want, &program, 1);
        POOL.arm(4 * need);
        let r = Rc::new(POOL.admit_need(want, &|g| footprint(g, &program, 1), LONG).expect("seated"));
        assert_eq!(r.how, Admitted::Whole);
        r.set_pool_fraction(gravity_driver::POOL_FRACTION_WHOLE);
        let h = holder(HOLDER, 11, POOL.capacity() - POOL.held(), idle);
        let (mut derive, mut entry, flag, mut sink) = (FakeDerive::ranges(RangeTable::new(24, 10)), Entry::new(2), AtomicU8::new(0), LegSink::new());
        let mut b = binding(&[8], &[0], &mut sink, &flag);
        let exec = entry.start(None, &program, &mut derive, &mut b, r.clone()).unwrap();
        let ctx = exec.node().ctx();
        let grow = |bytes: u64| unsafe { gravity_abi::program::arena_grow(ctx, bytes) } != 0;
        assert!(grow(r.left() - MIB), "a chunk inside the grant");
        let t0 = Instant::now();
        let out = (grow(past(need)), grow(2 * MIB), t0.elapsed());
        entry.end(exec, false);
        drop(r);
        drop(entry);
        REGIONS.trim();
        gravity_driver::DEPOT.trim();
        end(h);
        out
    })
    .join()
    .unwrap()
}

#[test]
fn a_draw_past_the_grant_is_served_past_the_pool_within_the_roles_share() {
    let _g = armed(0);
    // up to half the pool beside the one other role, less a little; two MiB more are served with it
    let (first, second, took) = drawn_past(VICTIM, true, |need| need - 4 * MIB);
    assert!(first && second && took < PROMPT, "{first} {second} {took:?}");
    assert!(!drawn_past(VICTIM, true, |need| need + MIB).0, "past its share: refused, as before");
    assert!(!drawn_past(HOLDER, false, |_| 2 * MIB).0, "beside the role's own running statement: refused, as before");
    assert!(drawn_past(HOLDER, true, |_| 2 * MIB).0, "beside the role's own idle cursor: served");
    disarm();
}

#[test]
fn what_runs_past_the_pool_does_not_hold_up_a_statement_that_needs_the_pool_alone() {
    let _g = armed(0);
    let h = holder(HOLDER, 11, CAP, false);
    let (seated, on) = mpsc::channel();
    let (stop, until) = mpsc::channel::<()>();
    let past = session(VICTIM, 12, move || {
        let a = ask(SORT, LONG).expect("served");
        seated.send(a.how).unwrap();
        let _ = until.recv();
    });
    assert_eq!(on.recv().unwrap(), Admitted::Fair);
    end(h);
    let alone = session(THIRD, 14, || POOL.admit_need_until(Grant::of(SORT), &|_| CAP + SORT, SHORT, &|| false).map(|a| a.how));
    assert_eq!(alone.join().unwrap(), Ok(Admitted::Solo));
    drop(stop);
    past.join().unwrap();
    disarm();
}

#[test]
fn a_gate_full_of_another_roles_statements_lets_one_of_a_role_that_holds_nothing_pass() {
    let _g = armed(0);
    POOL.gate(1);
    let h = holder(HOLDER, 11, SORT, false);
    let timed = |wait| {
        let t0 = Instant::now();
        let a = ask(SORT, wait).expect("room in the pool");
        (a.how, t0.elapsed())
    };
    let (how, took) = session(VICTIM, 23, move || timed(LONG)).join().unwrap();
    assert_eq!(how, Admitted::Whole);
    assert!(took >= Duration::from_millis(400) && took < PROMPT, "{took:?}");
    let own = session(HOLDER, 14, move || timed(SHORT)).join().unwrap().1;
    assert!(own >= SHORT, "the holding role's own waits its whole wait for a slot: {own:?}");
    end(h);
    POOL.gate(0);
    disarm();
}

#[test]
fn interrupts_that_raise_nothing_do_not_start_its_wait_again() {
    let _g = armed(0);
    let h = holder(HOLDER, 11, CAP, false);
    let (how, took) = session(VICTIM, 12, || {
        let t0 = Instant::now();
        // the executor's loop: an interrupted wait that raised nothing asks again
        loop {
            let began = Instant::now();
            match POOL.admit_need_until(Grant::of(SORT), &|g| g.bytes, LONG, &|| began.elapsed() > Duration::from_millis(100)) {
                Err(r) if r.interrupted && t0.elapsed() < PROMPT => {}
                r => return (r.map(|a| a.how), t0.elapsed()),
            }
        }
    })
    .join()
    .unwrap();
    assert_eq!(how, Ok(Admitted::Fair), "after {took:?}");
    end(h);
    disarm();
}

#[test]
fn a_nested_statement_beside_idle_cursors_runs_past_the_pool() {
    let _g = armed(0);
    let h = holder(HOLDER, 11, CAP - SORT, true);
    let r = session(VICTIM, 12, || {
        let caller = ask(SORT, LONG).expect("the caller fits");
        asks_as(VICTIM);
        let fits = ask(SORT, LONG).map(|a| a.how);
        // one that never fits whole beside its caller, with no holder that could give room back: refused at once before
        asks_as(VICTIM);
        let wide = ask(CAP - SORT / 2, LONG).map(|a| (a.how, a.grant.bytes < 2 * GRANT_FLOOR));
        drop(caller);
        (fits, wide)
    });
    assert_eq!(r.join().unwrap(), (Ok(Admitted::Fair), Ok((Admitted::Fair, true))));
    end(h);
    disarm();
}
