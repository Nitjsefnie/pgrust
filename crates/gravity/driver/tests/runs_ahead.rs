//! A sort's put runs read as one, their parts merged by several threads (`runs_ahead`): every row once, in the order of
//! key, run and row, whatever the cut between two parts falls on.
use core::cmp::Ordering;
use core::sync::atomic::{AtomicUsize, Ordering::Relaxed};

use gravity_abi::ahead::{More, Rows, RunsAhead};
use gravity_abi::breaker::{SortRun, SORTRUN_HDR, TABLE_SORT};
use gravity_driver::{
    install_spill_factory, runs_ahead, Error, RunReader, SpillTable, END_FAN_OUT,
};
use gravity_driver_rig::*;

const ROW: usize = 16;

/// Rows of 16 bytes: the key, then the row's place (`run << 32 | row`).
unsafe fn cmp(tbl: *const u32, a: *const u8, b: *const u8) -> Ordering {
    assert_eq!(*tbl, ROW as u32);
    (*(a as *const u64)).cmp(&*(b as *const u64))
}

/// The most bytes one part merged.
static PART: AtomicUsize = AtomicUsize::new(0);

unsafe fn merge(tbl: *const u32, srcs: &mut [Rows], first: *mut u8, more: &mut More<'_>) -> bool {
    let mut out = first;
    while let Some(i) = (0..srcs.len())
        .filter(|&i| srcs[i].0 < srcs[i].1)
        .min_by(|&a, &b| cmp(tbl, srcs[a].0, srcs[b].0).then(a.cmp(&b)))
    {
        core::ptr::copy_nonoverlapping(srcs[i].0, out, ROW);
        (srcs[i].0, out) = (srcs[i].0.add(ROW), out.add(ROW));
        if srcs[i].0 == srcs[i].1 {
            srcs[i] = more(i).unwrap_or(srcs[i]);
        }
    }
    PART.fetch_max(out.offset_from(first) as usize, Relaxed);
    true
}

type Merge = unsafe fn(*const u32, &mut [Rows], *mut u8, &mut More<'_>) -> bool;

unsafe fn refuses(_: *const u32, _: &mut [Rows], _: *mut u8, _: &mut More<'_>) -> bool {
    false
}

fn fan(_: usize, n: usize, job: &(dyn Fn(usize) + Sync)) -> bool {
    std::thread::scope(|s| (0..n).for_each(|i| drop(s.spawn(move || job(i)))));
    true
}

/// `runs[r]` the keys of run r in order, put by worker `r % workers + 1`; `hold` bytes of them in memory.
fn table_held(runs: &[Vec<u64>], workers: usize, hold: u64) -> SpillTable {
    table_times(runs, workers, hold, 1)
}

/// `table_held`, each row's place times `odd`.
fn table_times(runs: &[Vec<u64>], workers: usize, hold: u64, odd: u64) -> SpillTable {
    install_spill_factory(&MEM_SPILL);
    let _ = END_FAN_OUT.set(fan);
    let mut t = SpillTable::with_slots(1);
    t.begin_life(0);
    t.hold_runs(0, hold);
    let by_worker = (0..workers).flat_map(|w| (0..runs.len()).filter(move |r| r % workers == w));
    for (token, r) in by_worker.enumerate() {
        let mut buf = vec![0u64; (SORTRUN_HDR + runs[r].len() * ROW + 64) / 8];
        unsafe {
            let run = &mut *(buf.as_mut_ptr() as *mut SortRun);
            (run.cap, run.row_bytes, run.kind) = (runs[r].len() as u32, ROW as u32, TABLE_SORT);
            run.clear();
            for (i, &k) in runs[r].iter().enumerate() {
                let row = run.push() as *mut u64;
                let place = (token as u64) << 32 | i as u64;
                (*row, *row.add(1)) = (k, place.wrapping_mul(odd));
            }
            t.run_put(0, r % workers + 1, buf.as_mut_ptr() as *mut u8)
                .unwrap();
        }
    }
    t
}

fn table(runs: &[Vec<u64>], workers: usize) -> SpillTable {
    table_held(runs, workers, 0)
}

fn open(t: &SpillTable, merge: Merge) -> Option<Box<dyn RunReader>> {
    let tbl = Box::new([ROW as u32]); // gone before the first read, as a kernel's frame between two fetches
    unsafe {
        runs_ahead(
            t,
            0,
            RunsAhead {
                stream: 0,
                tbl: tbl.as_ptr(),
                words: 1,
                cmp,
                merge,
            },
        )
        .unwrap()
    }
}

fn drain(r: &mut dyn RunReader) -> Vec<(u64, u64)> {
    let (mut all, mut buf) = (Vec::new(), [0u8; 4096 - 8]);
    loop {
        match r.read(&mut buf).unwrap() {
            0 => break,
            n => all.extend_from_slice(&buf[..n]),
        }
    }
    let w = |c: &[u8]| u64::from_ne_bytes(c.try_into().unwrap());
    all.chunks(ROW).map(|c| (w(&c[..8]), w(&c[8..]))).collect()
}

/// 7 runs of 40,000 rows (some 4 MiB) whose keys are below `keys`.
fn runs(keys: u64) -> Vec<Vec<u64>> {
    let mut x = 1u64;
    let mut run = |_| {
        let mut v: Vec<u64> = (0..40_000)
            .map(|_| {
                x = x
                    .wrapping_mul(6364136223846793005)
                    .wrapping_add(1442695040888963407);
                (x >> 33) % keys
            })
            .collect();
        v.sort_unstable();
        v
    };
    (0..7).map(&mut run).collect()
}

#[test]
fn every_row_comes_once_in_the_order_of_key_run_and_row() {
    let kinds = [1, 2, 5, 1000, u32::MAX as u64];
    // 625 KiB a run: some in memory, some in a file
    for (keys, hold) in kinds
        .iter()
        .flat_map(|&k| [(k, 0), (k, 1 << 20), (k, 1 << 30)])
    {
        let t = table_held(&runs(keys), 3, hold);
        assert_eq!(t.held_bytes(0) > 0, hold > 0);
        let got = drain(&mut *open(&t, merge).expect("parts"));
        assert_eq!(got.len(), 280_000, "{keys} keys");
        assert!(
            got.windows(2).all(|w| w[0] < w[1]),
            "{keys} keys: a row out of its place"
        );
        assert!(
            PART.load(Relaxed) < 2 << 20,
            "{keys} keys: equal keys in one part"
        );
    }
}

/// Rows of two random words do not pack: their blocks lie as they are.
#[test]
fn runs_that_do_not_pack_are_merged_from_memory_too() {
    const ODD: u64 = 0x9E37_79B9_7F4A_7C15;
    let back = (0..6).fold(1u64, |b, _| {
        b.wrapping_mul(2u64.wrapping_sub(ODD.wrapping_mul(b)))
    });
    let mut wide = runs(u32::MAX as u64);
    wide.iter_mut()
        .flatten()
        .for_each(|k| *k = *k << 33 | k.wrapping_mul(ODD) >> 31);
    let t = table_times(&wide, 3, 1 << 30, ODD);
    assert!(t.held_bytes(0) > 280_000 * ROW as u64, "stored");
    let mut got = drain(&mut *open(&t, merge).expect("parts"));
    got.iter_mut().for_each(|r| r.1 = r.1.wrapping_mul(back));
    assert_eq!(got.len(), 280_000);
    assert!(
        got.windows(2).all(|w| w[0] < w[1]),
        "a row out of its place"
    );
}

#[test]
fn a_failed_compare_and_a_cancel_end_the_read() {
    let t = table(&runs(1000), 3);
    let mut buf = [0u8; 4096];
    let e = open(&t, refuses).expect("parts").read(&mut buf);
    assert!(
        matches!(&e, Err(e) if format!("{e:?}").contains("compare failed")),
        "{e:?}"
    );
    let abort = core::sync::atomic::AtomicU8::new(cancelpoll::ABORT_BIT);
    let mut r = open(&t, merge).expect("parts");
    let got = cancelpoll::scoped(&abort, || r.read(&mut buf));
    assert!(matches!(got, Err(Error::Cancelled)), "{got:?}");
}

#[test]
fn few_rows_and_one_workers_runs_are_read_one_by_one() {
    assert!(open(&table(&[vec![1; 100], vec![1; 100]], 2), merge).is_none());
    assert!(open(&table(&runs(1000), 1), merge).is_none(), "one worker");
}

/// What three workers hold to merge 70 runs of 64 KiB, `hold` bytes of the runs in memory.
fn held_to_merge(hold: u64) -> i64 {
    const PROC: u32 = 4072;
    std::thread::spawn(move || {
        memledger::bind_backend(PROC, 9000 + PROC);
        memledger::statement_begin();
        let stmt = memledger::charge::context().0;
        let o = memledger::charge::op_begin(stmt, memledger::Kind::Sort as u32, 0);
        let runs: Vec<Vec<u64>> = (0..70u64)
            .map(|r| (0..4096).map(|i| i * 70 + r).collect())
            .collect();
        let mut t = table_held(&runs, 3, hold);
        t.set_owner(0, Some(o));
        let before = memledger::charge::usage(o).held;
        let mut r = open(&t, merge).expect("parts");
        let mut buf = [0u8; 4096];
        r.read(&mut buf).unwrap();
        let held = memledger::charge::usage(o).held - before;
        drop(r);
        drop(t);
        memledger::charge::op_end(o);
        let _ = memledger::statement_end();
        memledger::unbind_backend();
        held
    })
    .join()
    .unwrap()
}

/// A worker holds the rows of its own part alone, not those up to the fences around it in every run.
#[test]
fn a_part_takes_no_room_for_its_neighbours_rows() {
    let held = held_to_merge(0);
    // three workers, each a part and its merged copy
    let most = 3 * (2 << 20) * 5 / 4;
    assert!(held > 3 << 20 && held <= most, "{held} of {most}");
}

/// The rows of runs in memory are unpacked as they are merged, a window of each run at a time.
#[test]
fn runs_in_memory_are_merged_without_a_copy_of_a_part() {
    let held = held_to_merge(1 << 30);
    let most = 3 * (1 << 20) * 5 / 4;
    assert!(held > 2 << 20 && held <= most, "{held} of {most}");
}
