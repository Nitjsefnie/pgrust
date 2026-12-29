use super::{KeyHash, KeyKind, Rec, RecordLayout};

impl RecordLayout {
    /// No slots: key word `live` is never 0 and has no `MOVING` bit.
    pub const fn keyed(keys: &[KeyKind], live: usize) -> RecordLayout {
        assert!(live < keys.len(), "record shape: the live word is a key");
        let mut l = RecordLayout::with_sentinel(keys, &[], false, None);
        l.slot_off[0] = 0;
        l.nslots = 0;
        l.flags = 0;
        l.sentinel_off = 8 * live as u8;
        l.size = 8 * keys.len() as u8;
        l
    }
}

impl Rec<'_> {
    /// A key may hold the mark.
    pub(super) fn settled_hash(&self) -> KeyHash {
        self.settle();
        let h = self.hash();
        self.set_moving();
        h
    }
}
