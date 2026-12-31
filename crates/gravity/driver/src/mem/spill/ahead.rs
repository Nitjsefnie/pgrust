//! A sort's put runs behind one reader, merged by the pool's threads: the runs' fences cut the rows into parts in the
//! merge's own order (key, run, row), so equal keys make no part larger.
use core::cmp::Ordering;
use core::sync::atomic::{AtomicBool, Ordering::Relaxed};

use gravity_abi::ahead::{Rows, RunsAhead};
use memledger::{ChargedVec, Kind, Owner};
use pgsync::Mutex;

use super::{RunReader, SpillTable, END_FAN_OUT};
use crate::mem::fence::{Fences, FENCE};
use crate::mem::runcodec::record_len;
use crate::node::Inner;
use crate::{Error, Result};

mod window;
use window::{Lain, Left};

const PART: u64 = 1 << 20;
/// Each part reads a fence too much of a run.
const MAX_RUNS: u32 = 128;
const MAX_FENCES: usize = 1 << 18;

/// A worker's room for a part's rows before it merges them: the part and an eighth, since the parts are cut at fences.
const ROOM: usize = (PART + PART / 8) as usize / 8;

struct Part {
    src: ChargedVec<u64>,
    out: ChargedVec<u64>,
    err: Option<Error>,
}

struct Plan {
    table: *const SpillTable,
    slot: u8,
    nruns: u32,
    order: RunsAhead,
    /// The table's copy: the kernel's frame is gone at a cursor's next call.
    tbl: ChargedVec<u32>,
    /// Each later part's first row, `(run, fence)`.
    firsts: ChargedVec<(u32, u32)>,
}

struct Ahead {
    plan: Plan,
    window: Vec<Mutex<Part>>,
    next: usize,
    /// The part read now.
    at: usize,
    pos: usize,
}

// SAFETY: the table outlives its readers, its runs are frozen; the order runs on any thread.
unsafe impl Send for Plan {}
unsafe impl Sync for Plan {}

/// Only the leader may wait for the pool.
/// # Safety
/// `arg`: a `RunsAhead`'s address.
pub(crate) unsafe fn open(n: &mut Inner, arg: u64) -> Result<i64> {
    let order = *(arg as usize as *const RunsAhead);
    let slot = n.stream_of(order.stream)?;
    if n.spill_index != 0 {
        return Ok(0);
    }
    let Some(r) = runs_ahead(&*n.spill, slot, order)? else {
        return Ok(0);
    };
    fires::fire("sort.runs_ahead");
    Ok(n.hold_reader(Some(r)) + 1)
}

/// `None` where the runs are read one by one.
/// # Safety
/// `table` outlives the reader and takes no run meanwhile; `order` is of its rows.
pub unsafe fn runs_ahead(
    table: &SpillTable,
    slot: u8,
    order: RunsAhead,
) -> Result<Option<Box<dyn RunReader>>> {
    Ok(plan(table, slot, order)?.map(|r| Box::new(r) as Box<dyn RunReader>)) // alloc: Exec
}

fn charged<T>(o: Option<Owner>) -> ChargedVec<T> {
    ChargedVec::new(o, Kind::Sort) // alloc: Exec charged o
}

fn plan(table: &SpillTable, slot: u8, order: RunsAhead) -> Result<Option<Ahead>> {
    let s = table.stream(slot);
    let (nruns, width) = (s.total_runs(), s.nruns.iter().filter(|&&n| n != 0).count());
    if width < 2 || nruns > MAX_RUNS || END_FAN_OUT.get().is_none() {
        return Ok(None);
    }
    let (mut raw, mut samples) = (0, 0);
    for r in 0..nruns {
        let Some(f) = table.run_fences(slot, r).filter(|f| !f.is_empty()) else {
            return Ok(None);
        };
        // long records: intervals not small beside a part
        if f.raw / f.len() as u64 > 4 * FENCE as u64 {
            return Ok(None);
        }
        (raw, samples) = (raw + f.raw, samples + f.len());
    }
    if raw < 2 * PART {
        return Ok(None);
    }
    let mut plan = Plan {
        table,
        slot,
        nruns,
        order,
        tbl: charged(s.owner),
        firsts: charged(s.owner),
    };
    // SAFETY: the caller's table.
    let tbl = unsafe { core::slice::from_raw_parts(order.tbl, order.words) };
    plan.tbl.with_vec(|v| v.extend_from_slice(tbl)); // alloc: Exec charged s.owner
    let step = samples.div_ceil(MAX_FENCES);
    let mut all: ChargedVec<(u32, u32)> = charged(s.owner);
    for r in 0..nruns {
        let sampled = (0..plan.fences(r).len() as u32).step_by(step);
        all.with_vec(|v| v.extend(sampled.map(|f| (r, f)))); // alloc: Exec charged s.owner
    }
    all.with_vec(|v| {
        v.sort_unstable_by(|&a, &b| {
            plan.cmp(
                plan.fences(a.0).rec(a.1 as usize),
                a.0,
                plan.fences(a.0).row(a.1 as usize),
                b,
            )
        })
    });
    let each = (all.len() as u64 * PART).div_ceil(raw).max(1) as usize;
    let firsts = all.iter().step_by(each).skip(1);
    plan.firsts.with_vec(|v| v.extend(firsts)); // alloc: Exec charged s.owner
    let part = |o: Option<Owner>| {
        Mutex::new(Part {
            src: charged(o),
            out: charged(o),
            err: None,
        })
    };
    let window = (0..width).map(|_| part(s.owner)).collect(); // alloc: Exec
    Ok(Some(Ahead {
        plan,
        window,
        next: 0,
        at: width,
        pos: 0,
    }))
}

impl Plan {
    fn table(&self) -> &SpillTable {
        // SAFETY: as `Send`'s.
        unsafe { &*self.table }
    }

    fn fences(&self, run: u32) -> &Fences {
        self.table()
            .run_fences(self.slot, run)
            .expect("a run of the plan has fences")
    }

    fn parts(&self) -> usize {
        self.firsts.len() + 1
    }

    fn cmp(&self, rec: &[u8], run: u32, row: u64, at: (u32, u32)) -> Ordering {
        let f = self.fences(at.0);
        // SAFETY: two whole 8-aligned records.
        let keys = unsafe {
            (self.order.cmp)(
                self.tbl.as_ptr(),
                rec.as_ptr(),
                f.rec(at.1 as usize).as_ptr(),
            )
        };
        keys.then((run, row).cmp(&(at.0, f.row(at.1 as usize))))
    }

    /// The first fence not before `at`.
    fn fence_from(&self, run: u32, at: (u32, u32)) -> usize {
        let f = self.fences(run);
        let (mut lo, mut hi) = (0, f.len());
        while lo < hi {
            let mid = (lo + hi) / 2;
            if self.cmp(f.rec(mid), run, f.row(mid), at).is_lt() {
                lo = mid + 1
            } else {
                hi = mid
            }
        }
        lo
    }

    fn merge(&self, p: usize, part: &mut Part) -> Result<()> {
        let (first, past) = (
            p.checked_sub(1).map(|i| self.firsts[i]),
            self.firsts.get(p).copied(),
        );
        let Part { src, out, .. } = part;
        let mut of: Vec<(usize, usize)> = Vec::with_capacity(self.nruns as usize); // alloc: Exec
                                                                                   // per range of `of` the rows a window there goes on with
        let mut lefts: Vec<Option<Left<'_>>> = Vec::with_capacity(self.nruns as usize); // alloc: Exec
        let mut len = 0;
        let mut rows: Vec<(usize, usize, u64)> = Vec::new(); // alloc: Exec
        src.with_vec(|v| v.clear());
        for run in 0..self.nruns {
            let f = self.fences(run);
            let lo = first.map_or(0, |at| self.fence_from(run, at).saturating_sub(1));
            let hi = past.map_or(f.len(), |at| self.fence_from(run, at));
            if hi == 0 {
                continue;
            }
            if let Some(lain) = Lain::of(self.table(), self.slot, run) {
                let before = |cut| move |rec: &[u8], row| self.cmp(rec, run, row, cut).is_lt();
                let from = first.map_or(Ok(0), |cut| lain.place(lo, before(cut)))?;
                let to = past.map_or(Ok(f.rows()), |cut| lain.place(hi - 1, before(cut)))?;
                if to > from {
                    let (at, room) = (src.len(), lain.window() / 8);
                    src.with_vec(|v| {
                        if v.capacity() < at + room {
                            v.reserve_exact((self.nruns - run) as usize * room);
                            // alloc: Exec charged s.owner
                        }
                        v.resize(at + room, 0); // alloc: Exec charged s.owner
                    });
                    of.push((at, at)); // alloc: Exec
                    len += (to - from) as usize * f.shape().head as usize / 8;
                    lefts.push(Some(lain.rows(lo, from, to)?)); // alloc: Exec
                }
                continue;
            }
            let base = f.raw_at(lo);
            let short = || Error::host("gravity: spill: a run ahead ends before its fences' rows");
            let recs = self.table().run_records(self.slot, run, Some(lo))?;
            let at = src.len();
            let bytes = f.raw_at(hi) - base;
            src.with_vec(|v| {
                let need = v.len() + bytes / 8;
                if need > v.capacity() {
                    let room = need.max(ROOM).next_multiple_of(ROOM / 9);
                    v.reserve_exact(room - v.len()); // alloc: Exec charged s.owner
                }
                recs.ok_or_else(short)?.append(bytes, v)
            })?;
            let words = &src[at..];
            // SAFETY: the words as bytes.
            let raw = unsafe {
                core::slice::from_raw_parts(words.as_ptr() as *const u8, words.len() * 8)
            };
            // fence `i`'s first row not before `cut`
            let mut place = |i: usize, cut: (u32, u32)| {
                let (mut off, end) = (f.raw_at(i) - base, f.raw_at(i + 1) - base);
                rows.clear();
                while off < end {
                    let n = record_len(f.shape(), &raw[off..end])
                        .filter(|n| (1..=end - off).contains(n));
                    rows.push((off, n.ok_or_else(short)?, f.row(i) + rows.len() as u64)); // alloc: Exec
                    off += rows[rows.len() - 1].1;
                }
                let k = rows.partition_point(|&(off, n, row)| {
                    self.cmp(&raw[off..off + n], run, row, cut).is_lt()
                });
                Ok::<_, Error>(rows.get(k).map_or(end, |r| r.0))
            };
            let from = first.map_or(Ok(0), |cut| place(lo, cut))?;
            let to = past.map_or(Ok(raw.len()), |cut| place(hi - 1, cut))?;
            // the rows of other parts between the cuts and their fences do not stay: with many runs they are a part's worth
            src.with_vec(|v| {
                v.truncate(at + to.max(from) / 8);
                v.drain(at..at + from / 8);
            });
            if to > from {
                of.push((at, src.len())); // alloc: Exec
                lefts.push(None); // alloc: Exec
                len += src.len() - at;
            }
        }
        let base = src.with_vec(|v| v.as_mut_ptr());
        let mut torn = None;
        // SAFETY: `of` lies in `src`, a window's room at its own range's start; the merge writes `len` words, the rows
        // of every source.
        unsafe {
            let mut more = |i: usize| {
                let left = lefts[i].as_mut()?;
                let rows = left.fill(base.add(of[i].0) as *mut u8);
                rows.unwrap_or_else(|e| {
                    torn = Some(e);
                    None
                })
            };
            let laid =
                |&(a, b): &(usize, usize)| (base.add(a) as *const u8, base.add(b) as *const u8);
            let mut srcs: Vec<Rows> = of.iter().map(laid).collect(); // alloc: Exec
            for (i, s) in srcs.iter_mut().enumerate() {
                *s = more(i).unwrap_or(*s);
            }
            let ok = out.with_vec(|v| {
                v.clear();
                v.reserve_exact(len); // alloc: Exec charged s.owner
                let to = v.as_mut_ptr() as *mut u8;
                let ok = (self.order.merge)(self.tbl.as_ptr(), &mut srcs, to, &mut more);
                v.set_len(if ok { len } else { 0 });
                ok
            });
            match torn {
                Some(e) => Err(e),
                None if ok => Ok(()),
                None => Err(Error::host("gravity: runs ahead: a merge compare failed")),
            }
        }
    }
}

impl Ahead {
    fn refill(&mut self) -> Result<()> {
        let (plan, window, next) = (&self.plan, &self.window, self.next);
        let n = window.len().min(plan.parts() - next);
        let done: Vec<AtomicBool> = (0..window.len()).map(|i| AtomicBool::new(i >= n)).collect(); // alloc: Exec
        let job = |i: usize| {
            let mut part = window[i].lock().unwrap_or_else(|e| e.into_inner());
            part.err = plan.merge(next + i, &mut part).err();
            done[i].store(true, Relaxed);
        };
        if let Some(fan) = END_FAN_OUT.get() {
            fan(n, n, &job);
        }
        cancelpoll::step("spill runs ahead: a window merged").tick()?;
        (0..n).filter(|&i| !done[i].load(Relaxed)).for_each(job);
        for part in self
            .window
            .iter_mut()
            .map(|m| m.get_mut().unwrap_or_else(|e| e.into_inner()))
            .enumerate()
        {
            if part.0 >= n {
                part.1.out.with_vec(|v| v.clear());
            } else if let Some(e) = part.1.err.take() {
                return Err(e);
            }
        }
        (self.next, self.at, self.pos) = (next + n, 0, 0);
        Ok(())
    }
}

impl RunReader for Ahead {
    fn read(&mut self, buf: &mut [u8]) -> Result<usize> {
        loop {
            let Some(part) = self.window.get_mut(self.at) else {
                if self.next == self.plan.parts() {
                    return Ok(0);
                }
                self.refill()?;
                continue;
            };
            let out = &part.get_mut().unwrap_or_else(|e| e.into_inner()).out;
            // SAFETY: the words as bytes.
            let bytes =
                unsafe { core::slice::from_raw_parts(out.as_ptr() as *const u8, out.len() * 8) };
            let n = buf.len().min(bytes.len() - self.pos);
            if n != 0 {
                buf[..n].copy_from_slice(&bytes[self.pos..self.pos + n]);
                self.pos += n;
                return Ok(n);
            }
            (self.at, self.pos) = (self.at + 1, 0);
        }
    }
}
