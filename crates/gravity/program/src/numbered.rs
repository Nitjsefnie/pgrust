use crate::{OwnerDesc, MAX_REPS, REP_NONE};
use gravity_abi::breaker::{RecordLayout, SlotKind, ORDER_NONE};

/// A table of numbered groups (kernels table/names.rs).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct GroupNames {
    /// The parameter holding its address.
    pub word: u16,
    pub stride: u16,
    /// The first representative's slot in the accumulator.
    pub first: u8,
}

impl GroupNames {
    pub const NUMBER_SHIFT: u32 = 40;
    pub const NULL_BIT: u8 = 61;
}

impl OwnerDesc {
    pub fn numbered(
        layout: RecordLayout,
        acc: RecordLayout,
        groups: u32,
        names: GroupNames,
    ) -> OwnerDesc {
        let reps = (names.stride as usize).checked_sub(1 + acc.nkeys());
        assert!(
            reps.is_some_and(|n| names.first as usize + n <= acc.nslots()),
            "an entry is a tag, the accumulator's keys and its representatives"
        );
        let words = layout.nkeys() as u8;
        let bare = RecordLayout::new_nn(&[], &[SlotKind::Count; 2]);
        let none = [(REP_NONE, 0); MAX_REPS];
        let d = OwnerDesc::distinct(layout, bare, words, groups, ORDER_NONE, 0, none);
        OwnerDesc {
            acc,
            names: Some(names),
            ..d
        }
        .null_arg(0, GroupNames::NULL_BIT)
    }
}
