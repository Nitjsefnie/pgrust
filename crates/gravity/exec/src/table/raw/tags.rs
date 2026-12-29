use gravity_program::{OwnerDesc, ACC_PAIRS, NULL_ARG_NONE};

/// Which count a new pair goes to (`OwnerDesc::tags`).
#[derive(Clone, Copy)]
pub(super) struct Tags {
    first: usize,
    shift: u32,
}

impl Tags {
    pub(super) fn word(d: &OwnerDesc) -> u64 {
        if d.tags.0 == NULL_ARG_NONE {
            0
        } else {
            (d.tags.0 as u64 + 1) | (d.tags.1 as u64) << 32
        }
    }

    pub(super) fn read(w: u64) -> Option<Tags> {
        (w != 0).then(|| Tags {
            first: w as u32 as usize - 1,
            shift: (w >> 32) as u32,
        })
    }

    #[inline(always)]
    pub(super) fn of(self, w: u64) -> usize {
        (w >> self.shift) as usize
    }

    #[inline(always)]
    pub(super) fn slot(self, w: u64) -> usize {
        match self.of(w) {
            0 => ACC_PAIRS as usize,
            t => self.first + t - 1,
        }
    }
}
