//! The owner phase's regions cut from the leader's.
use super::{owner_share_bytes, Open, EMPTY, SLOTS};
use crate::mem::grant::{owner_cut, Share};
use crate::sink::{Merge, Partial};

const TAIL_GIVES_MIN: usize = 1 << 20;

impl Open<'_> {
    /// The leader region made ready for `width` owners: grown to what the partials' records take, then cut.
    pub fn owners_in_place(&mut self, merge: &dyn Merge) {
        self.give_tails();
        self.grow_for_owners(merge);
        self.owners_near(merge);
    }

    /// What the partials' pools hold free goes back before the region grows.
    fn give_tails(&self) {
        let mut partials: [Partial<'_>; SLOTS] = [EMPTY; SLOTS];
        let n = self.partials(&mut partials[..self.width.min(SLOTS as u16) as usize]);
        // bounded("small-fixed: one partial per worker slot")
        for t in partials[..n]
            .iter()
            .filter_map(|p| gravity_abi::breaker::T1::of(p.bytes))
        {
            let (at, bytes) = t.free_tail();
            if bytes >= TAIL_GIVES_MIN {
                crate::mem::region::give_pages_inside(at, bytes);
            }
        }
    }

    /// Few records' owners lie side by side in the region's first bytes, which are on base pages (`PoolRegionBase`): each
    /// touches the ends of its part, and behind those bytes every end is a huge page. An owner that could not take every
    /// record there keeps the even cut, and so do two rounds, whose buffers a smaller part would write to files.
    fn owners_near(&mut self, merge: &dyn Merge) {
        if merge.owned_rounds() != 1 || !self.owners_base.get().is_null() {
            return;
        }
        let mut partials: [Partial<'_>; SLOTS] = [EMPTY; SLOTS];
        let n = self.partials(&mut partials[..self.width.min(SLOTS as u16) as usize]);
        let Some(pbits) = self
            .spill_bits()
            .or_else(|| merge.partition_bits(&partials[..n]))
        else {
            return;
        };
        let (held, rec) = self.held_records(&partials[..n], pbits);
        let fits = |b: usize| {
            merge
                .owned_partitions(&partials[..n], held as u64, b as u32)
                .is_some()
        };
        let all = held.saturating_mul(self.width as usize);
        if let Some(need) = owner_share_bytes(all, rec, self.width, pbits, false, fits) {
            let base = mempolicy::consts::get(mempolicy::consts::K::PoolRegionBase);
            self.owner
                .set(near_cut(self.owner.get(), need, self.width, base));
        }
    }

    /// A leader region that started small (`grant::starts_small`) commits in place, before the owner phase
    /// cuts its owners from it, what `width` owners sized from the partials' counted records take (`owner_share_bytes`, as
    /// `own_past_grant` sizes them), at most its reservation; the owner cut follows what it then holds. Nothing changes for
    /// a region that is no laid reservation, already holds them, or whose draw is refused (the owner phase as before), nor
    /// for one whose whole reservation is short of them: `own_past_grant` pins their regions, and these bytes would lie idle.
    fn grow_for_owners(&mut self, merge: &dyn Merge) {
        let Some(slot) = self.produced_slot() else {
            return;
        };
        let (_, len) = self.leader.get();
        let top = self.exec.node().leader_reserve(slot);
        let want = {
            let mut partials: [Partial<'_>; SLOTS] = [EMPTY; SLOTS];
            let n = self.partials(&mut partials[..self.width.min(SLOTS as u16) as usize]);
            let Some(pbits) = self
                .spill_bits()
                .or_else(|| merge.partition_bits(&partials[..n]))
            else {
                return;
            };
            let (held, rec) = self.held_records(&partials[..n], pbits);
            let two_round = merge.owned_rounds() == 2;
            let fits = |b: usize| {
                merge
                    .owned_partitions(&partials[..n], held as u64, b as u32)
                    .is_some()
            };
            let Some(bytes) = owner_share_bytes(held, rec, self.width, pbits, two_round, fits)
            else {
                return;
            };
            let want = bytes
                .saturating_mul(self.width as usize)
                .saturating_add(gravity_abi::breaker::OWNED_HDR + 4096);
            let cut = crate::mem::grant::owner_cut(
                crate::mem::grant::Share {
                    bytes: want.min(top) as u32,
                },
                self.width,
            )
            .bytes;
            if !fits(cut as usize) {
                return;
            }
            want
        };
        if want <= len {
            return;
        }
        let (ptr, bytes) = self.exec.node_mut().grow_leader_in_place(slot, want as u64);
        if bytes > len {
            self.leader.set((ptr, bytes));
            self.owner.set(
                crate::mem::grant::owner_cut(
                    crate::mem::grant::Share {
                        bytes: bytes as u32,
                    },
                    self.width,
                )
                .bytes,
            );
        }
    }
}

/// An owner's part of `cut` bytes, or of the region's first `base` bytes where `need` fits that.
fn near_cut(cut: u32, need: usize, width: u16, base: u64) -> u32 {
    let bytes = base.min(u32::MAX as u64) as u32;
    let near = owner_cut(Share { bytes }, width).bytes;
    if need <= near as usize {
        cut.min(near)
    } else {
        cut
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn few_records_owners_stay_in_the_regions_first_bytes() {
        const MIB: u32 = 1 << 20;
        let cut = |cut, need: u32| near_cut(cut, need as usize, 4, 128 << 20);
        let near = cut(160 * MIB, MIB);
        assert!(near > 31 * MIB && 4 * near + 64 <= 128 * MIB, "{near}");
        assert_eq!(
            cut(160 * MIB, 33 * MIB),
            160 * MIB,
            "records that take more"
        );
        assert_eq!(cut(2 * MIB, MIB), 2 * MIB, "a smaller cut");
        assert_eq!(near_cut(160 * MIB, 1, 4, 0), 160 * MIB, "no base pages");
    }
}
