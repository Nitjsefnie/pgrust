use super::*;
use gravity_abi::breaker::SORTRUN_HDR;

const RB: usize = 16;

/// A run of `n` rows of `RB` bytes: word 0 the row's id, a var slot at byte 8 (`[size, offset from the slot]`) whose
/// 8-byte copy (the id x 3) lies past the rows, row `i`'s at `i x 8`.
unsafe fn run_of(n: usize) -> Vec<u64> {
    let mut buf = vec![0u64; (SORTRUN_HDR + n * RB + n * 8) / 8 + 1]; // alloc: Cold
    let run = buf.as_mut_ptr() as *mut SortRun;
    *run = SortRun {
        cap: n as u32,
        len: n as u32,
        row_bytes: RB as u32,
        pad: [0; 3],
        kind: 0,
    };
    let base = buf.as_mut_ptr() as *mut u8;
    for i in 0..n {
        let row = base.add(SORTRUN_HDR + i * RB);
        (row as *mut u64).write_unaligned(i as u64);
        let copy = SORTRUN_HDR + n * RB + i * 8;
        (base.add(copy) as *mut u64).write_unaligned(3 * i as u64);
        (row.add(8) as *mut u32).write_unaligned(8);
        (row.add(12) as *mut u32).write_unaligned((copy - (SORTRUN_HDR + i * RB + 8)) as u32);
    }
    buf
}

/// The copy the permutation replaced (rows gathered into a buffer in `idx`'s order, slots moved by `(i - j) x RB`).
unsafe fn by_copy(run: *mut SortRun, idx: &[usize]) {
    let base = (*run).row(0) as *mut u8;
    let mut tmp = Vec::with_capacity(idx.len() * RB);
    for (j, &i) in idx.iter().enumerate() {
        let at = tmp.len();
        tmp.extend_from_slice(core::slice::from_raw_parts(base.add(i * RB), RB));
        let off = (tmp.as_ptr().add(at + 12) as *const u32).read_unaligned() as i64
            + (i as i64 - j as i64) * RB as i64;
        (tmp.as_mut_ptr().add(at + 12) as *mut u32).write_unaligned(off as u32);
    }
    core::ptr::copy_nonoverlapping(tmp.as_ptr(), base, tmp.len());
}

fn shuffled(n: usize, seed: u64) -> Vec<usize> {
    let mut v: Vec<usize> = (0..n).collect();
    let mut x = seed;
    for i in (1..n).rev() {
        x = x
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        v.swap(i, (x >> 33) as usize % (i + 1));
    }
    v
}

fn shape(slots: &[u32; 2]) -> VarShape {
    VarShape {
        nvar: 1,
        rec_off: 0,
        slots: slots.as_ptr(),
        keys: core::ptr::null(),
        pad: (0, 0),
    }
}

#[test]
fn the_permutation_in_place_lays_the_bytes_the_copy_laid() {
    let slots = [0u32, 8];
    for (n, seed) in [(1, 1), (2, 7), (17, 3), (1000, 11), (70_000, 5)] {
        for idx in [shuffled(n, seed), (0..n).rev().collect(), (0..n).collect()] {
            unsafe {
                let (mut a, mut b) = (run_of(n), run_of(n));
                let ra = a.as_mut_ptr() as *mut SortRun;
                assert!(!permute_in_place(
                    core::ptr::null_mut(),
                    ra,
                    &|j| idx[j],
                    Some(shape(&slots)),
                    &|| false
                ));
                by_copy(b.as_mut_ptr() as *mut SortRun, &idx);
                assert!(a == b, "n {n}: the same bytes as the copy's");
                let base = (*ra).row(0);
                for (j, &id) in idx.iter().enumerate() {
                    let row = base.add(j * RB);
                    let copy = row.add(8 + (row.add(12) as *const u32).read_unaligned() as usize);
                    assert_eq!(
                        (
                            (row as *const u64).read_unaligned(),
                            (copy as *const u64).read_unaligned()
                        ),
                        (id as u64, 3 * id as u64)
                    );
                }
            }
        }
    }
}

#[test]
fn a_cancel_mid_cycle_leaves_every_row_once_with_its_copy() {
    let (slots, n) = ([0u32, 8], 3 * POLL_BATCH + 5);
    let idx = shuffled(n, 9);
    unsafe {
        let mut a = run_of(n);
        let ra = a.as_mut_ptr() as *mut SortRun;
        assert!(
            permute_in_place(
                core::ptr::null_mut(),
                ra,
                &|j| idx[j],
                Some(shape(&slots)),
                &|| true
            ),
            "stopped at the first poll"
        );
        let base = (*ra).row(0);
        let mut seen = vec![false; n]; // alloc: Cold
        for j in 0..n {
            let row = base.add(j * RB);
            let id = (row as *const u64).read_unaligned() as usize;
            let copy = row.add(8 + (row.add(12) as *const u32).read_unaligned() as usize);
            assert_eq!(
                (copy as *const u64).read_unaligned(),
                3 * id as u64,
                "row {j}'s slot points at its own copy"
            );
            assert!(!seen[id], "row {id} once");
            seen[id] = true;
        }
    }
}

/// The fake spill host behind a ctx: `SPILL_WORK_TRY` answered by `MODE` (a block of the grant, no room, the floor),
/// the ops it saw and the blocks it lent.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Mode {
    Room,
    NoRoom,
    Floor,
}

struct Host {
    mode: Mode,
    ops: Vec<(u32, u64)>,
    lent: Vec<(usize, Vec<u64>)>,
}

/// Held by a test for as long as it uses `HOST`.
static ONE_HOST: std::sync::Mutex<()> = std::sync::Mutex::new(());
static HOST: std::sync::Mutex<Host> = std::sync::Mutex::new(Host {
    mode: Mode::Room,
    ops: Vec::new(),  // alloc: Cold
    lent: Vec::new(), // alloc: Cold
}); // alloc: Cold

unsafe extern "C" fn spill(_ctx: *mut Ctx, op: u32, arg: u64) -> i64 {
    if op == gravity_abi::program::SPILL_ARENA_CHUNK {
        return 0; // a kernel scratch's owner ask (0 bytes, `OpArena::own_owner_kind` / `slot_owner`): no slot owner, uncharged
    }
    let mut h = HOST.lock().unwrap();
    h.ops.push((op, arg));
    match op {
        gravity_abi::program::SPILL_WORK_TRY => match h.mode {
            Mode::NoRoom => 0,
            Mode::Floor => 1,
            Mode::Room => {
                let mut b = vec![0xA5A5_A5A5_A5A5_A5A5u64; (arg as usize).div_ceil(8)]; // alloc: Cold
                let p = b.as_mut_ptr() as usize;
                h.lent.push((p, b));
                p as i64
            }
        },
        gravity_abi::program::SPILL_WORK_GIVE => {
            let i = h
                .lent
                .iter()
                .position(|(p, _)| *p == arg as usize)
                .expect("a give of a lent block");
            h.lent.swap_remove(i);
            0
        }
        _ => panic!("op {op}"),
    }
}

/// D4373 (C): the copy's draw from the grant refused (no room now), the rows are permuted in place, not refused; with
/// room the copy is a block of the grant, given back; under the floor (and with no spill host) the allocator's copy.
/// Every road lays the bytes the trunk's copy laid, and no road asks for more than the copy's bytes or raises.
#[test]
fn the_copys_refused_draw_permutes_in_place_with_the_same_bytes() {
    let slots = [0u32, 8];
    let n = 3 * POLL_BATCH + 17;
    let idx = shuffled(n, 13);
    let mut block = gravity_abi::ProgramBlock {
        spill: gravity_abi::word(Some(
            spill as unsafe extern "C" fn(*mut Ctx, u32, u64) -> i64,
        )),
        ..gravity_abi::ProgramBlock::NONE
    };
    let _alone = ONE_HOST.lock().unwrap_or_else(|p| p.into_inner());
    for mode in [
        Some(Mode::Room),
        Some(Mode::NoRoom),
        Some(Mode::Floor),
        None,
    ] {
        unsafe {
            // SAFETY: a ctx is plain words; zero is its closed state, its program block the fake host's when a mode is given
            let mut ctx: Ctx = core::mem::zeroed();
            {
                let mut h = HOST.lock().unwrap();
                h.ops.clear();
                if let Some(m) = mode {
                    h.mode = m;
                }
            }
            if mode.is_some() {
                ctx.program = gravity_abi::word(&mut block as *mut gravity_abi::ProgramBlock);
            }
            let c: *mut Ctx = if mode.is_some() {
                &mut ctx
            } else {
                core::ptr::null_mut()
            };
            let (mut a, mut b) = (run_of(n), run_of(n));
            assert!(
                !permute_rows(
                    c,
                    a.as_mut_ptr() as *mut SortRun,
                    &|j| idx[j],
                    Some(shape(&slots)),
                    &|| false
                ),
                "{mode:?}: not stopped"
            );
            by_copy(b.as_mut_ptr() as *mut SortRun, &idx);
            assert!(a == b, "{mode:?}: the bytes the copy laid");
            let h = HOST.lock().unwrap();
            let tries: Vec<u64> = h
                .ops
                .iter()
                .filter(|o| o.0 == gravity_abi::program::SPILL_WORK_TRY)
                .map(|o| o.1)
                .collect();
            let gives = h
                .ops
                .iter()
                .filter(|o| o.0 == gravity_abi::program::SPILL_WORK_GIVE)
                .count();
            match mode {
                None => assert!(h.ops.is_empty(), "no spill host: the allocator's copy"),
                Some(m) => {
                    assert_eq!(
                        tries,
                        [(n * RB) as u64],
                        "{m:?}: one draw of the copy's bytes, from the grant's room only"
                    );
                    assert_eq!(
                        gives,
                        usize::from(m == Mode::Room),
                        "{m:?}: a lent block given back, nothing else"
                    );
                    assert!(h.lent.is_empty(), "{m:?}: no block held after");
                }
            }
        }
    }
}

#[test]
fn a_run_within_the_cores_cache_asks_for_no_copy() {
    let slots = [0u32, 8];
    for (n, asks) in [
        (IN_PLACE.start() / RB - 1, 1),
        (IN_PLACE.start() / RB, 0),
        (IN_PLACE.end() / RB, 0),
        (IN_PLACE.end() / RB + 1, 1),
    ] {
        let idx = shuffled(n, 5);
        let mut block = gravity_abi::ProgramBlock {
            spill: gravity_abi::word(Some(
                spill as unsafe extern "C" fn(*mut Ctx, u32, u64) -> i64,
            )),
            ..gravity_abi::ProgramBlock::NONE
        };
        let _alone = ONE_HOST.lock().unwrap_or_else(|p| p.into_inner());
        unsafe {
            // SAFETY: a ctx is plain words; zero is its closed state, its program block the fake host's
            let mut ctx: Ctx = core::mem::zeroed();
            ctx.program = gravity_abi::word(&mut block as *mut gravity_abi::ProgramBlock);
            {
                let mut h = HOST.lock().unwrap();
                h.ops.clear();
                h.mode = Mode::Room;
            }
            let (mut a, mut b) = (run_of(n), run_of(n));
            assert!(!permute_rows(
                &mut ctx,
                a.as_mut_ptr() as *mut SortRun,
                &|j| idx[j],
                Some(shape(&slots)),
                &|| false
            ));
            by_copy(b.as_mut_ptr() as *mut SortRun, &idx);
            assert!(a == b, "{n} rows: the bytes the copy laid");
        }
        let tries = HOST
            .lock()
            .unwrap()
            .ops
            .iter()
            .filter(|o| o.0 == gravity_abi::program::SPILL_WORK_TRY)
            .count();
        assert_eq!(tries, asks, "{n} rows");
    }
}

/// The sort phase's permutation, timed (`D4373_BENCH=<inplace|copy>:<rows>:<fixed|var>`, run alone under `perf stat -e
/// instructions:u`): the in-place cycles against the copy (`permute_by_copy`), over a random order (a sort's index), 32-byte
/// fixed rows or 16-byte rows with a var slot. Prints the permutation's wall time.
#[test]
#[ignore]
fn bench_permute() {
    let Ok(spec) = std::env::var("D4373_BENCH") else {
        return;
    };
    let f: Vec<&str> = spec.split(':').collect();
    let (how, n, var) = (f[0], f[1].parse::<usize>().unwrap(), f[2] == "var");
    let slots = [0u32, 8];
    let idx = shuffled(n, 42);
    unsafe {
        let mut a = run_of(n);
        let run = a.as_mut_ptr() as *mut SortRun;
        if !var {
            // fixed rows: the same 16 bytes, read as a fixed row (no slot to move)
            (*run).row_bytes = RB as u32;
        }
        let t = std::time::Instant::now();
        let v = var.then(|| shape(&slots));
        match how {
            "inplace" => {
                permute_in_place(core::ptr::null_mut(), run, &|j| idx[j], v, &|| false);
            }
            _ => {
                let mut tmp: Vec<u8> = Vec::with_capacity(n * RB);
                permute_by_copy(run, &|j| idx[j], v, &|| false, tmp.as_mut_ptr());
            }
        }
        eprintln!(
            "D4373_BENCH {spec} {:.3} ms",
            t.elapsed().as_secs_f64() * 1e3
        );
        std::hint::black_box(&a);
    }
}
