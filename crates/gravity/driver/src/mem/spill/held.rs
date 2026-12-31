//! A sort's put runs kept in memory while there is room, their bytes as a temporary file's would be.
use core::sync::atomic::{AtomicU64, Ordering::Relaxed};

use memledger::{ChargedVec, Kind, Owner};
use pgsync::Mutex;

use super::{Chain, MemFile, MemReader, RunReader, SpillFile, SpillTable, Stream, MAX_RUNS};
use crate::mem::grant::{give_back, POOL};
use crate::{Error, Result};

/// Pool bytes, on their statement's governor count too.
struct Room(u64, Mutex<mcx::governor::Charge>);

impl Room {
    fn take(n: u64) -> Option<Room> {
        POOL.take_trimming(n).then(|| {
            let gov = mcx::governor::Charge::new("gravity runs held", n as usize);
            Room(n, Mutex::new(gov))
        })
    }

    fn cut(&mut self, to: u64) {
        let over = self.0.saturating_sub(to);
        self.0 -= over;
        let gov = self.1.get_mut().unwrap_or_else(|e| e.into_inner());
        gov.shrink(over as usize);
        give_back(over, false);
    }
}

impl Drop for Room {
    fn drop(&mut self) {
        self.cut(0);
    }
}

/// One run, its only part 0. The bytes go before their room.
pub(super) struct HeldRun {
    bytes: MemFile,
    room: Room,
}

impl SpillFile for HeldRun {
    fn write_epoch(&mut self, parts: &[(u32, &[u8])]) -> Result<()> {
        // a chunk of the epoch's own size: none grows by copying
        self.bytes.reserve(parts.iter().map(|p| p.1.len()).sum())?;
        self.bytes.write_epoch(parts)
    }

    fn read_part(&self, part: u32, sink: &mut dyn FnMut(&[u8]) -> Result<()>) -> Result<()> {
        self.bytes.read_part(part, sink)
    }

    fn open_part(&self, part: u32) -> Result<Option<Box<dyn RunReader>>> {
        self.bytes.reader(part, 0)
    }

    fn open_part_at(&self, part: u32, offset: u64) -> Result<Option<Box<dyn RunReader>>> {
        self.bytes.reader(part, offset as usize)
    }

    fn spilled_bytes(&self) -> u64 {
        self.bytes.spilled_bytes()
    }

    fn in_memory(&self) -> bool {
        true
    }
}

impl MemFile {
    /// A reader over the partition's extents in place from byte `skip` on, `None` past its last.
    pub(super) fn reader(&self, part: u32, mut skip: usize) -> Result<Option<Box<dyn RunReader>>> {
        let list = self.parts.get(part as usize).map_or(&[][..], |l| l);
        let mut extents = ChargedVec::new(self.owner, Kind::Spill); // alloc: Exec charged self.owner
        extents
            .try_reserve(list.len())
            .map_err(|_| Error::host("gravity: a hand-off reader's extents"))?;
        extents.with_vec(|v| {
            for &(c, off, len) in list {
                let k = skip.min(len);
                skip -= k;
                if k < len {
                    let chunk = self.chunks[c as usize].share();
                    v.push((chunk, off + k, len - k)); // alloc: Exec charged self.owner
                }
            }
        });
        let some = !extents.is_empty();
        let (at, pos) = (0, 0);
        let reader = MemReader { extents, at, pos };
        Ok(some.then(|| Box::new(reader) as Box<dyn RunReader>)) // alloc: Exec
    }
}

/// What a stream's runs may hold in memory, and hold: owners put at once.
#[derive(Default)]
pub(super) struct Hold {
    cap: u64,
    held: AtomicU64,
}

impl Hold {
    /// Room for a run of `raw` bytes, coded; `None`: it goes to its file.
    pub(super) fn run(&self, raw: usize, owner: Option<Owner>) -> Option<HeldRun> {
        if self.cap == 0 {
            return None;
        }
        // a block that does not pack is stored behind its header
        let most = raw as u64 + raw as u64 / 64 + 64;
        if self.held.fetch_add(most, Relaxed) + most <= self.cap {
            if let Some(room) = Room::take(most) {
                let bytes = MemFile::new(1, owner);
                return Some(HeldRun { bytes, room });
            }
        }
        self.held.fetch_sub(most, Relaxed);
        None
    }

    pub(super) fn join(&mut self, other: Hold) {
        self.cap = self.cap.max(other.cap);
        *self.held.get_mut() += other.held.into_inner();
    }

    /// The written run's room cut to its bytes.
    pub(super) fn settle(&self, run: &mut HeldRun) {
        let most = run.room.0;
        run.room.cut(run.bytes.bytes);
        self.held.fetch_sub(most - run.room.0, Relaxed);
    }
}

impl Chain {
    /// Run `i`'s coded bytes from `off` to the end of their extent, in memory.
    pub(super) fn held_from(&self, i: u32, mut off: u64) -> Option<&[u8]> {
        let k = self.held.binary_search_by_key(&i, |h| h.0).ok()?;
        for b in self.held[k].1.bytes.slices(0) {
            match b.get(off as usize..) {
                Some(rest) if !rest.is_empty() => return Some(rest),
                _ => off -= b.len() as u64,
            }
        }
        None
    }
}

impl Stream {
    pub(super) fn post(&self, bytes: u64) {
        if let Some(o) = self.owner {
            self.posted.fetch_add(bytes as i64, Relaxed);
            memledger::charge::spilled(o, bytes as i64);
        }
    }
}

impl SpillTable {
    /// `slot`'s runs put from now on may hold `cap` bytes in memory together.
    pub fn hold_runs(&mut self, slot: u8, cap: u64) {
        if let Some(s) = self.streams.get_mut(slot as usize) {
            s.hold.cap = cap;
        }
    }

    /// The bytes of `slot`'s runs in memory.
    pub fn held_bytes(&self, slot: u8) -> u64 {
        let s = self.streams.get(slot as usize);
        s.map_or(0, |s| s.hold.held.load(Relaxed))
    }

    /// The file of owner `index`'s run `run`, opened with those of the chain before it.
    pub(super) fn open_run_file(&mut self, slot: u8, index: usize, run: u32) -> Result<()> {
        let chain = (run / MAX_RUNS) as usize;
        for c in self.streams[slot as usize].runs[index].files.len()..=chain {
            let key = self.file_key(slot, c as u64);
            let f = self.open_file(slot, "run", key, index, MAX_RUNS)?;
            self.streams[slot as usize].runs[index].files.push(f); // alloc: Exec
        }
        Ok(())
    }

    /// `slot`'s runs in memory written to their files, and every later one; the bytes given back. No reader is open.
    pub(crate) fn unhold_runs(&mut self, slot: u8) -> Result<u64> {
        let given = self.held_bytes(slot);
        let mut step = cancelpoll::step("spill: held runs written to their files");
        for index in 0..self.streams[slot as usize].runs.len() {
            let held = core::mem::take(&mut self.streams[slot as usize].runs[index].held);
            for (run, h) in held {
                self.open_run_file(slot, index, run)?;
                let s = &mut self.streams[slot as usize];
                let (f, part) = s.runs[index].at_mut(run).expect("a run's chained file");
                for b in h.bytes.slices(0) {
                    step.tick()?;
                    f.write_epoch(&[(part, b)])?;
                }
                s.post(h.bytes.bytes);
            }
        }
        self.streams[slot as usize].hold = Hold::default();
        Ok(given)
    }
}
