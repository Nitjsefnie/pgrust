//! Op 14 in a pull: a WITH query's plan is pulled from inside the call of the build that reads it. An error of its feeder
//! is held (`Entry::defer_fed`) only for a build the pull runs itself; the reading build's is the pull's error, raised in the
//! build's call. Held for the build that was running, the pull went on over the slots the hold had freed. And a build
//! a hold passed is not run after it, in a pull or a run ahead.
//! Pipelines: 0 the feeder (a range count, slot 0), 1 a build it feeds (slot 1), 2 the pulled plan (slot 2), 3 the build
//! that pulls it (slot 3), 4 the sink.
use gravity_driver_rig as common;

use std::sync::atomic::Ordering::Relaxed;
use std::sync::atomic::{AtomicU32, AtomicU8};
use std::sync::Arc;

use common::*;
use gravity_abi::breaker::{Breaker, BreakerKind};
use gravity_abi::status::DONE;
use gravity_abi::Ctx;
use gravity_driver::{Binding, Call, Entry, Error, Exec, Grant, Merge, Pulled, Result, State, Step};
use gravity_program::{Arena, Code, End, Generation, Handle, Layout, OutCol, Pipeline, PlanKey, Program, Reason, SiteDesc, WritePlan};

const KEY: PlanKey = PlanKey { handle: Handle(43), generation: Generation(1) };
const THR: [u64; 1] = [7];

struct Plain;

impl Merge for Plain {}

/// JOIN's outer-first build as `defer_fed` finds it.
struct Defers;

impl Merge for Defers {
    fn defer_error(&self, _leader: &mut State<'_>) -> Result<bool> {
        Ok(true)
    }
    fn defers(&self) -> bool {
        true
    }
}

/// The calls of pipelines 1 and 2.
static BUILDS: AtomicU32 = AtomicU32::new(0);
static PLANS: AtomicU32 = AtomicU32::new(0);

unsafe extern "C-unwind" fn k_build(_ctx: *mut Ctx) -> i64 {
    BUILDS.fetch_add(1, Relaxed);
    DONE
}

unsafe extern "C-unwind" fn k_plan(_ctx: *mut Ctx) -> i64 {
    PLANS.fetch_add(1, Relaxed);
    DONE
}

fn program() -> Program {
    let st = Arena::new(1 << 14);
    let sites = [SiteDesc::range_source(st.handle(), 2001, &[1, 2])];
    let agg = |slot| End::Breaker(Breaker::sized(BreakerKind::PlainAgg, COUNT_SUM_BYTES).in_slot(slot));
    let after = |slot: u8| Pipeline::serial(-1, agg(slot), Reason::NoDrivingSite).consuming_one(slot - 1);
    let pipes = [
        (Pipeline::serial(0, agg(0), Reason::Host), Code::hand(k_range_count)),
        (after(1), Code::hand(k_build)),
        (after(2), Code::hand(k_plan)),
        (after(3), Code::hand(k_noop)),
        (Pipeline::serial(-1, End::Sink, Reason::NoDrivingSite).consuming(&[3]), Code::hand(k_noop)),
    ];
    let cols: [OutCol; 1] = [OutCol::new("c0", 20, -1, 8, true)];
    Program::with_pipelines(Layout { nsites: 1, out_natts: 1, out_rows: 4, scratch_bytes: 0, exec_bytes: 0 }, &sites, &cols, WritePlan::SELECT, pipes)
}

type Run<'a> = &'a mut dyn FnMut(&mut Entry, &mut Exec, &mut Binding<'_>, usize) -> Result<()>;

/// The feeder fails under `f`, with pipeline `deferring`'s merge the one that defers; what `f` returned, the error held after
/// it, and the calls of pipelines 1 and 2.
fn failing<R>(deferring: usize, pulled: bool, f: impl FnOnce(&mut Entry, &mut Exec, &mut Binding<'_>, Run<'_>) -> R) -> (R, Option<Error>, [u32; 2]) {
    static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _one = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let program = Arc::new(program());
    let table = RangeTable::new(24, 10);
    table.fail_block.store(5, Relaxed);
    let mut derive = FakeDerive::ranges(table.clone());
    let mut entry = Entry::new(2);
    let flag = AtomicU8::new(0);
    let mut sink = LegSink::new();
    let mut b = binding(&THR, &[0], &mut sink, &flag);
    let mut exec = entry.start(Some(KEY), &program, &mut derive, &mut b, lease(Grant::of(8 << 20))).unwrap();
    entry.skip_deferred(&mut exec);
    entry.skip_deferred(&mut exec);
    if pulled {
        entry.skip_pulled(&mut exec, &[3]).unwrap();
    }
    let merge = move |p: usize| -> &'static dyn Merge { if p == deferring { &Defers } else { &Plain } };
    let mut run = |e: &mut Entry, x: &mut Exec, b: &mut Binding<'_>, p: usize| match e.run_pipeline(x, b, Call::batch(4)) {
        Ok(Step::Done) => Ok(()),
        Ok(s) => panic!("member {p} stopped with {s:?}"),
        Err(err) => e.defer_failed(x, b, merge(p), p, err).or_else(|err| e.defer_fed(x, b, &merge, p, err)),
    };
    BUILDS.store(0, Relaxed);
    PLANS.store(0, Relaxed);
    let q = exec.next_pipeline();
    let r = f(&mut entry, &mut exec, &mut b, &mut run);
    assert_eq!(exec.next_pipeline(), q, "the reader is the next pipeline again");
    let held = exec.held_error();
    entry.end(exec, false);
    (r, held, [BUILDS.load(Relaxed), PLANS.load(Relaxed)])
}

#[test]
fn an_error_is_not_held_for_the_build_the_pull_runs_in() {
    let (r, held, calls) = failing(3, true, |e, x, b, run| e.pull_nested(x, b, &[0, 1, 2], run));
    assert_eq!(r, Err(Error::host("range read failed")), "the pull's error, its reader's call to raise");
    assert_eq!((held, calls), (None, [0, 0]), "nothing held, and nothing runs after it");
}

#[test]
fn a_pull_steps_past_the_build_a_hold_passed() {
    let (r, held, calls) = failing(1, true, |e, x, b, run| e.pull_nested(x, b, &[0, 1, 2], run));
    assert_eq!(r, Ok(Pulled::Done));
    assert_eq!((held, calls), (Some(Error::host("range read failed")), [0, 1]), "held for the build, which does not run; the plan does");
}

#[test]
fn a_run_ahead_steps_past_the_build_a_hold_passed_and_holds_for_none_past_it() {
    let (r, held, calls) = failing(1, false, |e, x, b, run| e.run_ahead(x, b, &[0, 1], run));
    assert_eq!((r, held, calls), (Ok(()), Some(Error::host("range read failed")), [0, 0]));
    let (r, held, calls) = failing(3, false, |e, x, b, run| e.run_ahead(x, b, &[0, 1], run));
    assert_eq!((r, held, calls), (Err(Error::host("range read failed")), None, [0, 0]));
}
