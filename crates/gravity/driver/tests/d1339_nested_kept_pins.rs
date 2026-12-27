//! A set's kept member (`RunLife::FirstRun`: a hashed group under a nested loop, which PostgreSQL fills once and rewinds)
//! fills its table inside another set's run: an uncorrelated group joined inside a correlated subquery. Its pinned chunks
//! were filed as the outer set's pins, whose next run gave them back for reuse, so every later outer row read a table
//! overwritten by whatever took the chunks. A pin is given back with the pipeline that made it: at the next run that runs
//! that pipeline again. A pipeline no declared runner runs again (a lazy build, an InitPlan's) keeps its pins to the end.
//! Pipelines: 0 the kept member (set 1, slot 0), 1 one nobody runs again (slot 1), 2 the outer set's member (set 0, slot 2),
//! whose run pins, runs set 1 and pipeline 1 the first time, and reads what each of them pinned; 3 the owner (slot 2).
use gravity_driver_rig as common;

use std::sync::atomic::{AtomicBool, AtomicU64, AtomicU8, Ordering::Relaxed};
use std::sync::{Arc, Mutex};

use common::*;
use gravity_abi::breaker::{Breaker, BreakerKind};
use gravity_abi::ctx::{resume, RESUME_NONE};
use gravity_abi::status::{suspend, DONE};
use gravity_abi::Ctx;
use gravity_driver::{Binding, Call, Entry, Exec, Grant, Step};
use gravity_program::lifetime::{Lifetimes, RunLife, RunMember, Runner, NO_PROBE};
use gravity_program::{Arena, Code, End, Generation, Handle, Layout, OutCol, Pipeline, PlanKey, Program, Reason, SiteDesc, WritePlan};

const KEY: PlanKey = PlanKey { handle: Handle(44), generation: Generation(1) };
const THR: [u64; 1] = [7];
const PIN_BYTES: usize = 40 << 10;
const RUNS: u64 = 20;

/// `(pinned address, stamp)`: what pipelines 0 and 1 pinned, read at every outer run.
static KEPT: Mutex<Vec<(usize, u8)>> = Mutex::new(Vec::new());
/// Every chunk the outer set's member ever pinned.
static EVER: Mutex<Vec<usize>> = Mutex::new(Vec::new());
static RUN: AtomicU64 = AtomicU64::new(0);

unsafe fn stamped(ctx: *mut Ctx, stamp: u8) -> usize {
    let pin = (*(*ctx).program).pin.expect("the pin host");
    let p = pin(ctx, PIN_BYTES as u64);
    assert!(!p.is_null(), "a pin under the grant");
    core::ptr::write_bytes(p, stamp, PIN_BYTES);
    p as usize
}

unsafe extern "C-unwind" fn k_kept(ctx: *mut Ctx) -> i64 {
    let r = k_range_count(ctx);
    if r == DONE {
        let n = KEPT.lock().unwrap().len() as u8;
        let p = stamped(ctx, 0xA0 + n);
        KEPT.lock().unwrap().push((p, 0xA0 + n));
    }
    r
}

/// The outer set's member stands at its stop (a producer called again gets a cleared resume word).
static STOPPED: AtomicBool = AtomicBool::new(false);

/// The outer set's member: stops resumably before it pins, so the test runs set 1 and pipeline 1 inside its call.
unsafe extern "C-unwind" fn k_outer(ctx: *mut Ctx) -> i64 {
    if !STOPPED.fetch_xor(true, Relaxed) {
        (*ctx).resume = resume::word(resume::EMIT, 0);
        return suspend(false);
    }
    (*ctx).resume = RESUME_NONE;
    // more after the first run: they take every chunk given back, a kept one among them too
    for _ in 0..if RUN.load(Relaxed) == 1 { 3 } else { 5 } {
        let p = stamped(ctx, 0x10 + RUN.load(Relaxed) as u8);
        let mut e = EVER.lock().unwrap();
        if !e.contains(&p) {
            e.push(p);
        }
    }
    DONE
}

unsafe extern "C-unwind" fn k_owner(ctx: *mut Ctx) -> i64 {
    if RUN.load(Relaxed) < RUNS {
        (*ctx).resume = resume::word(resume::EMIT, 0);
        return suspend(false);
    }
    (*ctx).resume = RESUME_NONE;
    DONE
}

fn program() -> Program {
    let st = Arena::new(1 << 14);
    let sites = [SiteDesc::range_source(st.handle(), 2001, &[1, 2]), SiteDesc::range_source(st.handle(), 2001, &[1, 2])];
    let agg = |s| End::Breaker(Breaker::sized(BreakerKind::PlainAgg, COUNT_SUM_BYTES).in_slot(s));
    let pipes = [
        (Pipeline::serial(0, agg(0), Reason::Host), Code::hand(k_kept)),
        (Pipeline::serial(1, agg(1), Reason::Host), Code::hand(k_kept)),
        (Pipeline::serial(-1, agg(2), Reason::NoDrivingSite).consuming(&[0, 1]), Code::hand(k_outer)),
        (Pipeline::serial(-1, End::Sink, Reason::NoDrivingSite).consuming(&[2]), Code::hand(k_owner)),
    ];
    let cols = [OutCol::new("c0", 20, -1, 8, true)];
    let mut p = Program::with_pipelines(Layout { nsites: 2, out_natts: 1, out_rows: 4, scratch_bytes: 0, exec_bytes: 0 }, &sites, &cols, WritePlan::SELECT, pipes);
    let mut d = p.v4.as_deref().map(|d| d.thaw()).unwrap_or_default();
    let m = |pipeline, set, life| RunMember { pipeline, runner: Runner::Set(set), life, lazy_probe: NO_PROBE };
    d.lifetimes = Lifetimes::new(vec![m(0, 1, RunLife::FirstRun), m(2, 0, RunLife::EveryRun)]).expect("one runner per member"); // alloc: Cold
    p.set_v4(&d);
    p
}

fn run_whole(e: &mut Entry, x: &mut Exec, b: &mut Binding<'_>, p: usize) -> gravity_driver::Result<()> {
    match e.run_pipeline(x, b, Call::batch(4))? {
        Step::Done => Ok(()),
        s => panic!("member {p} stopped with {s:?}"),
    }
}

/// The outer member's run: opened and stopped, then (the first time) set 1 and pipeline 1 inside its call, then to its end.
fn run_outer(e: &mut Entry, x: &mut Exec, b: &mut Binding<'_>, _p: usize) -> gravity_driver::Result<()> {
    assert!(matches!(e.run_pipeline(x, b, Call::batch(4))?, Step::Suspended { .. }), "the outer member stops resumably");
    if RUN.load(Relaxed) == 1 {
        e.rerun_nested(x, b, &[0], &mut run_whole)?;
        e.run_nested(x, b, &[1], &mut run_whole)?;
    }
    assert_eq!(e.run_pipeline(x, b, Call::resume(4))?, Step::Done);
    Ok(())
}

#[test]
fn what_a_kept_member_pinned_inside_another_sets_run_outlives_that_sets_next_runs() {
    let program = Arc::new(program());
    let mut derive = FakeDerive::ranges(RangeTable::new(24, 10));
    let mut entry = Entry::new(2);
    let flag = AtomicU8::new(0);
    let mut sink = LegSink::new();
    let mut b = binding(&THR, &[0, 1], &mut sink, &flag);
    let mut exec = entry.start(Some(KEY), &program, &mut derive, &mut b, lease(Grant::of(64 << 20))).unwrap();
    for owner in [2, 2, 3] {
        entry.skip_rerun(&mut exec, owner).unwrap();
    }
    assert!(matches!(entry.run_pipeline(&mut exec, &mut b, Call::batch(4)).unwrap(), Step::Suspended { .. }), "the owner stops resumably");
    for run in 1..=RUNS {
        RUN.store(run, Relaxed);
        entry.rerun_nested(&mut exec, &mut b, &[2], &mut run_outer).unwrap();
        let kept = KEPT.lock().unwrap();
        assert_eq!(kept.len(), 2, "run {run}: filled once");
        for &(p, stamp) in kept.iter() {
            // SAFETY: a pin of the running statement.
            let s = unsafe { core::slice::from_raw_parts(p as *const u8, PIN_BYTES) };
            assert!(s.iter().all(|&x| x == stamp), "run {run}: the chunk stamped {stamp:#x} was given to another pin");
        }
    }
    assert_eq!(entry.run_pipeline(&mut exec, &mut b, Call::resume(4)).unwrap(), Step::Done);
    assert!(EVER.lock().unwrap().len() <= 10, "one run's pins held, never one per run: {} chunks over {RUNS} runs", EVER.lock().unwrap().len());
    entry.end(exec, true);
}
