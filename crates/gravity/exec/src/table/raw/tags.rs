use gravity_program::{OwnerDesc, ACC_PAIRS, NULL_ARG_NONE};

/// Which count a new pair goes to (`OwnerDesc::tags`).
#[derive(Clone, Copy)]
pub(super) struct Tags {
    first: usize,
    shift: u32,
}

/// Above it a packed word may carry its live bit.
const TAG_MASK: usize = 0xff;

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
        (w >> self.shift) as usize & TAG_MASK
    }

    #[inline(always)]
    pub(super) fn slot(self, w: u64) -> usize {
        match self.of(w) {
            0 => ACC_PAIRS as usize,
            t => self.first + t - 1,
        }
    }
}

/// A distinct form's NULL argument and argument folds, as the owner's words hold them.
pub(super) mod words {
    use crate::table::owner::{ARG_FOLD_SHIFT, GROUP_FLAGS_BIT, NULL_ARG_SHIFT};
    use gravity_program::{OwnerDesc, NULL_ARG_NONE};

    pub fn null_arg(d: &OwnerDesc) -> u64 {
        let (word, bit) = (d.null_arg.0 as u64, d.null_arg.1 as u64);
        if d.null_arg.0 == NULL_ARG_NONE {
            return 0;
        }
        let flags = (d.group_flags as u64) << GROUP_FLAGS_BIT;
        (word + 1) << NULL_ARG_SHIFT | bit << (NULL_ARG_SHIFT + 8) | flags
    }

    pub fn arg_fold(d: &OwnerDesc) -> u64 {
        let set = d.arg_fold.iter().enumerate();
        set.filter(|(_, s)| **s != NULL_ARG_NONE)
            .fold(0, |w, (i, s)| {
                w | (*s as u64 + 1) << (ARG_FOLD_SHIFT + 8 * i as u32)
            })
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_packed_word_with_its_live_bit_reads_its_tag() {
        let t = super::Tags {
            first: 4,
            shift: 32,
        };
        let word = |tag: u64| 1 << 62 | tag << 32 | 0xffff_ffff;
        assert_eq!((t.of(word(0)), t.of(word(3)), t.slot(word(3))), (0, 3, 6));
    }
}
