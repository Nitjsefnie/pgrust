//! A sort's put runs held in memory (`SpillTable::hold_runs`): what they read back, when they go to a file instead, and
//! the pool's bytes they take.
use std::sync::atomic::{AtomicU8, Ordering::Relaxed};
use std::sync::{Arc, Mutex};

use gravity_abi::breaker::{Breaker, BreakerKind, Budget, SortRun, Spill, SORTRUN_HDR, TABLE_SORT};
use gravity_abi::program::{partial, spill, SPILL_RUNS, SPILL_RUN_PUT, SPILL_RUN_ROWS};
use gravity_abi::spill::MAX_RUNS;
use gravity_abi::status::{DONE, ERROR};
use gravity_abi::Ctx;
use gravity_driver::{install_spill_factory, Call, Entry, Grant, SpillTable, Step, POOL};
use gravity_driver_rig::*;
use gravity_program::protos::{Proto, ProtoKind, V4Descs};
use gravity_program::{Code, End, Layout, OutCol, Pipeline, Program, Reason, SiteDesc, WritePlan};

static LOCK: Mutex<()> = Mutex::new(());

/// Rows of three words, small numbers but for the first run's.
fn words(run: u64, rows: u64) -> Vec<u64> {
    let wide = if run == 0 { 0x9E37_79B9_7F4A_7C15 } else { 1 };
    let row = |i: u64| {
        let mid = run.wrapping_add((i + 1).wrapping_mul(wide - 1));
        [i.wrapping_mul(wide), mid, (i % 7).wrapping_mul(wide)]
    };
    (0..rows).flat_map(row).collect()
}

fn put(t: &mut SpillTable, owner: usize, words: &[u64]) {
    let mut buf = vec![0u64; SORTRUN_HDR / 8 + words.len() + 8];
    unsafe {
        let run = &mut *(buf.as_mut_ptr() as *mut SortRun);
        let rows = words.len() as u32 / 3;
        (run.cap, run.row_bytes, run.kind) = (rows.max(1), 24, TABLE_SORT);
        run.clear();
        for row in words.chunks(3) {
            core::ptr::copy_nonoverlapping(row.as_ptr(), run.push() as *mut u64, 3);
        }
        t.run_put(0, owner, buf.as_mut_ptr() as *mut u8).unwrap();
    }
}

fn read(t: &mut SpillTable, token: u32) -> Vec<u64> {
    let (mut out, mut buf) = (Vec::new(), [0u8; 5000]);
    if let Some(mut r) = t.run_open(0, token).unwrap() {
        loop {
            match r.read(&mut buf).unwrap() {
                0 => break,
                n => out.extend_from_slice(&buf[..n]),
            }
        }
    }
    let word = |c: &[u8]| u64::from_le_bytes(c.try_into().unwrap());
    out.chunks(8).map(word).collect()
}

fn table(cap: u64) -> SpillTable {
    install_spill_factory(&MEM_SPILL);
    let mut t = SpillTable::with_slots(1);
    t.begin_life(0);
    t.hold_runs(0, cap);
    t
}

#[test]
fn runs_are_held_while_there_is_room_and_read_back_from_either() {
    let _l = LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let before = POOL.held();
    let mut t = table(3 << 20);
    let runs: Vec<Vec<u64>> = (0..8).map(|r| words(r, 40_000)).collect();
    let mut held = Vec::new();
    for (i, r) in runs.iter().enumerate() {
        put(&mut t, i % 2, r);
        held.push(t.held_bytes(0));
    }
    // 938 KiB a run: the first does not pack, the others to some 100 KiB
    assert!(
        held[0] > 900 << 10 && held[1] - held[0] < 200 << 10,
        "{held:?}"
    );
    assert_eq!(POOL.held() - before, held[7]);
    assert!(held[7] <= 3 << 20);
    assert!(
        t.stream(0).spilled() && t.spilled_bytes() == 0,
        "put, not on disk"
    );
    let mut full = runs[1].clone();
    full.extend_from_slice(&words(9, 80_000));
    put(&mut t, 1, &full);
    assert_eq!(t.held_bytes(0), held[7], "past the cap: a file");
    let filed = t.spilled_bytes();
    assert!(filed > 0);
    let order: Vec<&Vec<u64>> = [0, 2, 4, 6, 1, 3, 5, 7]
        .iter()
        .map(|&r| &runs[r])
        .chain([&full])
        .collect();
    for (token, want) in order.iter().enumerate() {
        assert_eq!(&read(&mut t, token as u32), *want, "run {token}");
    }
    t.end_life(0);
    assert_eq!((POOL.held(), t.held_bytes(0)), (before, 0));
    assert_eq!(t.spilled_bytes(), filed);
}

#[test]
fn without_the_pools_room_a_run_goes_to_its_file() {
    let _l = LOCK.lock().unwrap_or_else(|p| p.into_inner());
    gravity_driver::REGIONS.trim();
    gravity_driver::DEPOT.trim();
    POOL.arm(256 << 20);
    let mut t = table(8 << 20);
    let fill = POOL.keep(POOL.capacity() - POOL.held() - POOL.reserve() - (1 << 20));
    let runs = [words(1, 20_000), words(2, 80_000), words(3, 20_000)];
    let mut held = Vec::new();
    for r in &runs {
        put(&mut t, 0, r);
        held.push(t.held_bytes(0));
    }
    assert!(
        held[0] > 0 && held[1] == held[0] && held[2] > held[1],
        "{held:?}"
    );
    drop(fill);
    for (i, r) in runs.iter().enumerate() {
        assert_eq!(&read(&mut t, i as u32), r);
    }
    drop(t);
    POOL.arm(0);
}

#[test]
fn a_file_past_the_first_of_a_chain_opens_after_held_runs() {
    let _l = LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let mut t = table(1 << 30);
    for i in 0..MAX_RUNS as u64 + 2 {
        if i == MAX_RUNS as u64 + 1 {
            t.hold_runs(0, 0);
        }
        put(&mut t, 0, &words(i, 2));
    }
    for i in [1, MAX_RUNS - 1, MAX_RUNS, MAX_RUNS + 1] {
        assert_eq!(read(&mut t, i), words(i as u64, 2));
    }
}

const MIB: u64 = 1 << 20;
/// What the emit's kernel saw: the runs, their rows, the files open.
static SEEN: Mutex<(i64, i64, i64)> = Mutex::new((0, 0, 0));

/// A worker's claim: one run of 1,000 rows laid in its region and put.
unsafe extern "C-unwind" fn k_put(ctx: *mut Ctx) -> i64 {
    let run = &mut *(partial(ctx) as *mut SortRun);
    (run.cap, run.row_bytes, run.kind) = (1000, 24, TABLE_SORT);
    run.clear();
    for i in 0..1000 {
        *(run.push() as *mut [u64; 3]) = [i, i % 7, 3];
    }
    match spill(ctx, SPILL_RUN_PUT, 0) {
        n if n < 0 => ERROR,
        _ => DONE,
    }
}

unsafe extern "C-unwind" fn k_seen(ctx: *mut Ctx) -> i64 {
    let count = |op| spill(ctx, op, 0);
    *SEEN.lock().unwrap() = (
        count(SPILL_RUNS),
        count(SPILL_RUN_ROWS),
        SPILL_FILES_LIVE.load(Relaxed),
    );
    DONE
}

struct NoMerge;
impl gravity_driver::Merge for NoMerge {
    fn merge_into(
        &self,
        _: &mut gravity_driver::State<'_>,
        _: gravity_driver::Partial<'_>,
    ) -> gravity_driver::Result<()> {
        Ok(())
    }
}

/// A sort of few fixed rows, wide: its workers' runs are held, and a revoke writes them to files before they are read.
#[test]
fn a_sections_runs_are_held_and_a_revoke_writes_them_out() {
    let _l = LOCK.lock().unwrap_or_else(|p| p.into_inner());
    install_spill_factory(&MEM_SPILL);
    static BYTE: AtomicU8 = AtomicU8::new(0);
    mcx::governor::register(57, 0);
    mcx::revoke::register_byte(&BYTE);
    let st = gravity_program::Arena::new(1 << 12);
    let layout = Layout {
        nsites: 1,
        out_natts: 1,
        out_rows: 4,
        scratch_bytes: 0,
        exec_bytes: 0,
    };
    let sort = Breaker {
        kind: BreakerKind::Sort,
        slot: 0,
        bytes: 0,
        budget: Budget::Share,
        spill: Spill::Runs,
    };
    let mut rows = Pipeline::eligible(0, End::Breaker(sort), 4000);
    rows.store_row_bytes = 24;
    let pipes = [
        (rows, Code::hand(k_put)),
        (
            Pipeline::serial(-1, End::Sink, Reason::NoDrivingSite),
            Code::hand(k_seen),
        ),
    ];
    let sites = [SiteDesc::range_source(st.handle(), 2001, &[1, 2])];
    let mut program = Program::with_pipelines(
        layout,
        &sites,
        &[OutCol::new("n", 20, -1, 8, true)],
        WritePlan::SELECT,
        pipes,
    );
    program.set_v4(&V4Descs::new(vec![Proto::new(ProtoKind::SortMerge, 0)
        .slot(0)
        .peer(2)]));
    let program = Arc::new(program);
    let grant = Grant::of(1024 * MIB)
        .with_floors(64 * MIB, 64 * MIB)
        .with_ceilings(64 * MIB, 64 * MIB);
    for revoked in [false, true] {
        mcx::governor::statement_start(0, true);
        let (mut derive, mut entry) = (FakeDerive::ranges(RangeTable::new(4, 1000)), Entry::new(4));
        let (flag, mut sink) = (AtomicU8::new(0), LegSink::new());
        let mut b = binding(&[0], &[0], &mut sink, &flag);
        let lease = lease(Grant {
            one_sort: true,
            ..grant
        });
        let mut exec = entry
            .start(None, &program, &mut derive, &mut b, lease)
            .unwrap();
        let open = entry
            .open_section(&mut exec, &b, &mut derive, 0, 4)
            .unwrap();
        for o in 0..4 {
            open.run_claim(o, gravity_abi::MorselRange::new(o as u64, o as u64 + 1))
                .unwrap();
        }
        entry.close_section(open, &mut b, &NoMerge, true).unwrap();
        let runs = exec.node().spill_runs();
        assert!(runs.held_bytes(0) > 0 && runs.spilled_bytes() == 0);
        // the workers' regions go, the runs stay
        assert!(exec.node_mut().drop_shares() > 0);
        assert_eq!(exec.node_mut().drop_shares(), 0);
        if revoked {
            mcx::revoke::request_self();
        }
        assert_eq!(
            entry.run(&mut exec, &mut b, Call::batch(4)).unwrap(),
            Step::Done
        );
        let files = if revoked { 4 } else { 0 };
        assert_eq!(
            *SEEN.lock().unwrap(),
            (4, 4000, files),
            "revoked: {revoked}"
        );
        entry.end(exec, true);
        mcx::governor::statement_end();
    }
}
