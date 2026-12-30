//! M7-SPILL's staging buffers: one owner's bytes per partition of its stored file, gathered into epochs.
use super::SpillTable;
use crate::Result;

/// The bytes a partition's stage holds at most. An owner has a stage for each partition of the build and of the probe, 128
/// at 64 partitions, so this many bytes each stand beside the join's budget.
pub const STAGE: usize = 16 << 10;

/// One owner's stage buffers with their capacity's claim, declared first: its drop moves the buffers' bytes to this
/// thread's account, where their frees land next.
#[derive(Default)]
pub(super) struct Stage {
    claim: StageClaim,
    bufs: Vec<Vec<u8>>,
}

impl Stage {
    /// Emptied at the stream's `clear`: the claim given back first, then the buffers freed.
    pub(super) fn clear(&mut self) {
        *self = Stage::default();
    }

    /// `bytes`, which fit the stage at `at`, added to it: its capacity doubles, but never past `STAGE`.
    fn push(&mut self, owner: Option<memledger::Owner>, at: usize, bytes: &[u8]) {
        if self.bufs.len() <= at {
            self.bufs.resize_with(at + 1, Vec::new); // alloc: Exec
        }
        let b = &mut self.bufs[at];
        let (had, need) = (b.capacity(), b.len() + bytes.len());
        if need > had {
            b.reserve_exact(need.max(2 * had).min(STAGE) - b.len()); // alloc: Exec charged owner
            self.claim.moved(owner, had, b.capacity());
        }
        b.extend_from_slice(bytes); // alloc: Exec charged owner
    }
}

/// Stage buffers' capacity, charged to the slot's owner through door 1; moved only on the thread that grows or frees them.
#[derive(Default)]
struct StageClaim(Option<memledger::Charge>);

impl StageClaim {
    /// The stage's capacity grew `from` -> `to` bytes on this thread, committed to `owner` (no owner: none).
    fn moved(&mut self, owner: Option<memledger::Owner>, from: usize, to: usize) {
        if self.0.is_none() {
            let Some(o) = owner else { return };
            self.0 = Some(memledger::Charge::open(
                o,
                memledger::Release::Statement,
                memledger::Kind::Spill,
                memledger::charge::Door::Heap,
                0,
            ));
        }
        if let Some(c) = self.0.as_mut() {
            c.commit((to - from) as u64);
        }
    }
}

impl SpillTable {
    /// M7-SPILL (V4R-359): `bytes` (whole records or rows) staged for partition `part` of owner `index`'s stored file of
    /// `slot` (`file_stored` at `bits`: parts `1 << bits ..` hold a kind-7 build's kept probe rows). A put that would take
    /// the stage past `STAGE` writes the staged bytes as their own epoch first; one longer than `STAGE` goes out as it is.
    pub fn stage_put(
        &mut self,
        slot: u8,
        index: usize,
        bits: u8,
        part: u32,
        bytes: &[u8],
    ) -> Result<()> {
        let s = &mut self.streams[slot as usize];
        if s.stage.len() <= index {
            s.provision(index + 1);
        }
        let at = part as usize;
        let staged = s.stage[index].bufs.get(at).map_or(0, Vec::len);
        if staged != 0 && staged + bytes.len() > STAGE {
            let mut buf = core::mem::take(&mut s.stage[index].bufs[at]);
            let r = self.stage_epoch(slot, index, bits, &[(part, &buf)]);
            buf.clear();
            self.streams[slot as usize].stage[index].bufs[at] = buf;
            r?;
        }
        if bytes.len() > STAGE {
            return self.stage_epoch(slot, index, bits, &[(part, bytes)]);
        }
        let s = &mut self.streams[slot as usize];
        s.stage[index].push(s.owner, at, bytes);
        Ok(())
    }

    /// M7-SPILL: owner `index`'s staged bytes of `slot` written as one epoch (nothing staged: nothing written) and its
    /// buffers given back: a build's would otherwise stand beside its probe's.
    pub fn stage_flush(&mut self, slot: u8, index: usize, bits: u8) -> Result<()> {
        let Some(st) = self.streams[slot as usize].stage.get_mut(index) else {
            return Ok(());
        };
        let staged = core::mem::take(st);
        // an epoch's parts go in ascending order (the spill set's write rule): the stages' own order
        let parts: Vec<(u32, &[u8])> = staged
            .bufs
            .iter()
            .enumerate()
            .filter(|e| !e.1.is_empty())
            .map(|(p, b)| (p as u32, b.as_slice()))
            .collect(); // alloc: Exec
        if parts.is_empty() {
            return Ok(());
        }
        self.stage_epoch(slot, index, bits, &parts)
    }

    fn stage_epoch(
        &mut self,
        slot: u8,
        index: usize,
        bits: u8,
        parts: &[(u32, &[u8])],
    ) -> Result<()> {
        // D3968: the step names a put's wait to the probe (the stored io lock, the file's first open, the epoch's write: one
        // call each) and ticks before it
        let mut step =
            cancelpoll::step("spill stage: the stored file's lock, open and epoch write");
        step.tick()?;
        self.file_locked(slot, index, bits, true, Some(&mut step))
            .and_then(|(_io, f)| f.write_epoch(parts))
    }

    /// M7-SPILL: whether owner `index` holds staged bytes of `slot` (a read before its flush would miss them).
    pub fn staged(&self, slot: u8, index: usize) -> bool {
        self.streams[slot as usize]
            .stage
            .get(index)
            .is_some_and(|st| st.bufs.iter().any(|b| !b.is_empty()))
    }
}
