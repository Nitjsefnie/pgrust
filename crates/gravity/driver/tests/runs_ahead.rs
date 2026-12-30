//! A sort's put runs read as one, their parts merged by several threads (`runs_ahead`): every row once, in the order of
//! key, run and row, whatever the cut between two parts falls on.
use core::cmp::Ordering;
use core::sync::atomic::{AtomicUsize, Ordering::Relaxed};

use gravity_abi::ahead::RunsAhead;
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

unsafe fn merge(tbl: *const u32, srcs: &mut [(*const u8, *const u8)], mut out: *mut u8) -> bool {
    let bytes = srcs.iter().map(|s| s.1.offset_from(s.0) as usize).sum();
    PART.fetch_max(bytes, Relaxed);
    while let Some(i) = (0..srcs.len())
        .filter(|&i| srcs[i].0 < srcs[i].1)
        .min_by(|&a, &b| cmp(tbl, srcs[a].0, srcs[b].0).then(a.cmp(&b)))
    {
        core::ptr::copy_nonoverlapping(srcs[i].0, out, ROW);
        (srcs[i].0, out) = (srcs[i].0.add(ROW), out.add(ROW));
    }
    true
}

unsafe fn refuses(_: *const u32, _: &mut [(*const u8, *const u8)], _: *mut u8) -> bool {
    false
}

fn fan(_: usize, n: usize, job: &(dyn Fn(usize) + Sync)) -> bool {
    std::thread::scope(|s| (0..n).for_each(|i| drop(s.spawn(move || job(i)))));
    true
}

/// `runs[r]` the keys of run r in order, put by worker `r % workers + 1`; `hold` bytes of them in memory.
fn table_held(runs: &[Vec<u64>], workers: usize, hold: u64) -> SpillTable {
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
                (*row, *row.add(1)) = (k, (token as u64) << 32 | i as u64);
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

fn open(
    t: &SpillTable,
    merge: unsafe fn(*const u32, &mut [(*const u8, *const u8)], *mut u8) -> bool,
) -> Option<Box<dyn RunReader>> {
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

/// A worker holds the rows of its own part alone, not those up to the fences around it in every run.
#[test]
fn a_part_takes_no_room_for_its_neighbours_rows() {
    const PROC: u32 = 4072;
    let held = std::thread::spawn(|| {
        memledger::bind_backend(PROC, 9000 + PROC);
        memledger::statement_begin();
        let stmt = memledger::charge::context().0;
        let o = memledger::charge::op_begin(stmt, memledger::Kind::Sort as u32, 0);
        // 70 runs of 64 KiB
        let runs: Vec<Vec<u64>> = (0..70u64)
            .map(|r| (0..4096).map(|i| i * 70 + r).collect())
            .collect();
        let mut t = table(&runs, 3);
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
    .unwrap();
    // three workers, each a part and its merged copy
    let most = 3 * (2 << 20) * 5 / 4;
    assert!(held > 3 << 20 && held <= most, "{held} of {most}");
}
