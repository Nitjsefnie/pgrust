//! A slot whose last pipeline in program order runs on demand (an InitPlan's, stepped past there) is not freed after it, and
//! the slot's number is a later producer's: that producer opens a region of its own, never the old one, and the on-demand
//! pipeline's end, which comes later, leaves the new one alone.
//! Pipelines: 0 (slot 0), 1 reads it (slot 1), 2 on demand, 3 (slot 0 again, alone in an arms run or in none), 4 reads both.
use gravity_driver_rig as common;

use std::sync::atomic::AtomicU8;
use std::sync::Arc;

use common::*;
use gravity_abi::breaker::{Breaker, BreakerKind};
use gravity_abi::status::DONE;
use gravity_abi::Ctx;
use gravity_driver::{Binding, Call, Entry, Exec, Grant, Step};
use gravity_program::protos::{Proto, ProtoKind, V4Descs};
use gravity_program::{Arena, Code, End, Generation, Handle, Layout, OutCol, Pipeline, PlanKey, Program, Reason, SiteDesc, WritePlan};

const KEY: PlanKey = PlanKey { handle: Handle(41), generation: Generation(1) };
const ROWS: i64 = 3;

/// `ROWS` more rows counted in this pipeline's slot.
unsafe extern "C-unwind" fn k_count(ctx: *mut Ctx) -> i64 {
    count_sum(gravity_abi::program::partial(ctx)).add_count(0, ROWS);
    DONE
}

/// Fails unless the slot it reads holds one producer's rows.
unsafe extern "C-unwind" fn k_read(ctx: *mut Ctx) -> i64 {
    assert_eq!(count_sum(consumed(ctx, 0)).count(0), ROWS, "one producer's rows");
    DONE
}

fn program(arms: bool, late_reads: bool) -> Program {
    let st = Arena::new(1 << 14);
    let sites = [SiteDesc::range_source(st.handle(), 2001, &[1, 2])];
    let agg = |slot: u8| End::Breaker(Breaker::sized(BreakerKind::PlainAgg, COUNT_SUM_BYTES).in_slot(slot));
    let none = |end: End| Pipeline::serial(-1, end, Reason::NoDrivingSite);
    let mut first = none(agg(0));
    first.live_through = 4; // as the lowering has it of what a rerun set's members read
    let late = if late_reads { none(End::Sink).consuming(&[0]) } else { none(End::Sink) };
    let pipes = [(first, Code::hand(k_count)), (none(agg(1)).consuming(&[0]), Code::hand(k_noop)), (late, Code::hand(k_noop)), (none(agg(0)), Code::hand(k_count)), (none(End::Sink).consuming(&[0, 1]), Code::hand(k_read))];
    let cols: [OutCol; 1] = [OutCol::new("c0", 20, -1, 8, true)];
    let mut p = Program::with_pipelines(Layout { nsites: 1, out_natts: 1, out_rows: 4, scratch_bytes: 0, exec_bytes: 0 }, &sites, &cols, WritePlan::SELECT, pipes);
    let mut protos = vec![Proto::new(ProtoKind::Init, 2)]; // alloc: Cold
    if arms {
        protos.push(Proto::new(ProtoKind::Arms, 3).slot(0).arg(1)); // alloc: Cold
    }
    p.set_v4(&V4Descs::new(protos));
    p
}

fn run_whole(e: &mut Entry, x: &mut Exec, b: &mut Binding<'_>, _p: usize) -> gravity_driver::Result<()> {
    e.run_pipeline(x, b, Call::batch(4)).map(|s| assert_eq!(s, Step::Done))
}

fn run(arms: bool, late_reads: bool) -> gravity_driver::Result<()> {
    let program = Arc::new(program(arms, late_reads));
    let mut derive = FakeDerive::ranges(RangeTable::new(24, 10));
    let mut entry = Entry::new(2);
    let flag = AtomicU8::new(0);
    let mut sink = LegSink::new();
    let mut b = binding(&[7], &[0], &mut sink, &flag);
    let mut exec = entry.start(Some(KEY), &program, &mut derive, &mut b, lease(Grant::of(8 << 20))).unwrap();
    run_whole(&mut entry, &mut exec, &mut b, 0)?;
    run_whole(&mut entry, &mut exec, &mut b, 1)?;
    entry.skip_deferred(&mut exec);
    let r = run_whole(&mut entry, &mut exec, &mut b, 3).and_then(|()| {
        entry.run_nested(&mut exec, &mut b, &[2], &mut run_whole)?;
        run_whole(&mut entry, &mut exec, &mut b, 4)
    });
    let ok = r.is_ok();
    entry.end(exec, ok);
    r
}

#[test]
fn a_number_opened_again_past_an_on_demand_pipeline_is_the_later_producers_own() {
    run(false, false).expect("the first life was over");
}

#[test]
fn an_arm_never_folds_into_another_producers_region() {
    run(true, false).expect("the first life was over");
}

#[test]
fn a_slot_an_on_demand_pipeline_has_yet_to_read_is_never_opened_again() {
    for arms in [false, true] {
        let e = run(arms, true).expect_err("pipeline 2 reads the first life still");
        assert!(format!("{e:?}").contains("produced again"), "{e:?}");
    }
}

/// A settled union's feeds (0 and 1) in a set that runs again for its owner (3): both open the union's one slot, which stays
/// open between them, at every run. Two pipelines that feed no union together may not.
#[test]
fn a_unions_feeds_share_their_slot_in_a_set_that_runs_again() {
    let run = |union: bool| -> gravity_driver::Result<()> {
        let st = Arena::new(1 << 14);
        let sites = [SiteDesc::range_source(st.handle(), 2001, &[1, 2])];
        let agg = |slot: u8| End::Breaker(Breaker::sized(BreakerKind::PlainAgg, COUNT_SUM_BYTES).in_slot(slot));
        let none = |end: End| Pipeline::serial(-1, end, Reason::NoDrivingSite);
        let pipes = [(none(agg(0)), Code::hand(k_noop)), (none(agg(0)), Code::hand(k_noop)), (none(agg(1)).consuming(&[0]), Code::hand(k_noop)), (none(End::Sink).consuming(&[1]), Code::hand(k_noop))];
        let cols: [OutCol; 1] = [OutCol::new("c0", 20, -1, 8, true)];
        let p = Program::with_pipelines(Layout { nsites: 1, out_natts: 1, out_rows: 4, scratch_bytes: 0, exec_bytes: 0 }, &sites, &cols, WritePlan::SELECT, pipes);
        let mut p = rerun_set(p, &[0, 1, 2]);
        if union {
            let mut d = p.v4.as_deref().expect("the set's protos").thaw();
            d.protos.push(Proto::new(ProtoKind::Feeds, 1).peer(0)); // alloc: Cold
            p.set_v4(&d);
        }
        let program = Arc::new(p);
        let mut derive = FakeDerive::ranges(RangeTable::new(24, 10));
        let mut entry = Entry::new(2);
        let flag = AtomicU8::new(0);
        let mut sink = LegSink::new();
        let mut b = binding(&[7], &[0], &mut sink, &flag);
        let mut exec = entry.start(Some(KEY), &program, &mut derive, &mut b, lease(Grant::of(8 << 20))).unwrap();
        (0..3).try_for_each(|_| entry.skip_rerun(&mut exec, 3)).unwrap();
        let r = (0..3).try_for_each(|_| entry.rerun_nested(&mut exec, &mut b, &[0, 1, 2], &mut run_whole)).and_then(|()| run_whole(&mut entry, &mut exec, &mut b, 3));
        let ok = r.is_ok();
        entry.end(exec, ok);
        r
    };
    run(true).expect("one union's feeds");
    assert!(format!("{:?}", run(false).expect_err("two producers of one slot")).contains("produced again"));
}
