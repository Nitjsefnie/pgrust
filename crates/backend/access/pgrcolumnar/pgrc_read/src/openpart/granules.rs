//! One granule of an extent as an image of its own in the part cache.

use pgrc_format::part::ExtentRecord;

use super::{in_cache_held, lock, OpenPart, SegBuf};
use crate::partcache::{load_gate, Load};
use crate::{ReadResult, Residency};

/// Granule `gie` of `rec`: an offset in the extent, where no section starts.
fn key(rec: &ExtentRecord, gie: u32) -> (u64, u64) {
    (rec.file_off + 1 + gie as u64, rec.len)
}

impl OpenPart {
    /// Whether the cache holds the whole of `rec`.
    pub(crate) fn holds_extent(&self, rec: &ExtentRecord) -> bool {
        let (key, st) = ((rec.file_off, rec.len), lock(&self.state));
        st.segs.contains_key(&key) || st.unwrapped.contains_key(&key)
    }

    pub(crate) fn granule_image(&self, rec: &ExtentRecord, gie: u32) -> Option<SegBuf> {
        let key = key(rec, gie);
        memledger::value::lookup(
            memledger::Consumer::PartCache,
            self.value_key() ^ key.0.rotate_left(32),
            key.1,
        );
        let hit = lock(&self.state)
            .unwrapped
            .get(&key)
            .map(|b| b.served(Residency::Shared));
        if hit.is_some() {
            Self::served();
        }
        hit
    }

    /// Caches what `cut` makes of granule `gie`, if anything.
    pub(crate) fn keep_granule(
        &self,
        rec: &ExtentRecord,
        gie: u32,
        cut: impl FnOnce() -> ReadResult<Option<Vec<u8>>>,
    ) -> ReadResult<Option<SegBuf>> {
        let key = key(rec, gie);
        let (image, taken) = in_cache_held(cut);
        let Some(image) = image? else { return Ok(None) };
        load_gate(image.len() as u64, Load::Demand);
        let buf = SegBuf::adopt_held(image, taken)?;
        let mut st = lock(&self.state);
        if let Some(b) = st.unwrapped.get(&key) {
            return Ok(Some(b.served(Residency::Shared)));
        }
        {
            let _pc = self.homed();
            st.unwrapped.insert(key, buf.clone());
        }
        self.charge_seg(key.0, buf.len() as u64, &buf);
        Ok(Some(buf))
    }
}
