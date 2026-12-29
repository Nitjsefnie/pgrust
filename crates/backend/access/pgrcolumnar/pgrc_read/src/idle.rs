//! The part cache's idle release.
use std::collections::BTreeMap;
use std::sync::Arc;

use crate::openpart::OpenPart;
use crate::registry::{evictable, PartKey, PartRegistry};

/// Per part: its last use stamp, unused since second.
pub type Seen = BTreeMap<PartKey, (u64, u32)>;

impl PartRegistry {
    /// Evicts parts unused for `idle` seconds at second `now`; bytes freed.
    pub fn trim_idle(&self, seen: &mut Seen, now: u32, idle: u32) -> u64 {
        let before = std::mem::take(seen);
        let mut cold: Vec<(u64, PartKey, Arc<OpenPart>)> = Vec::new();
        for p in self.cache_parts() {
            if p.cache_bytes() == 0 {
                continue;
            }
            let (id, used) = (p.ident(), p.cache_used());
            let key = (id.dev, id.ino, id.len);
            let since = match before.get(&key) {
                Some(&(stamp, since)) if stamp == used && evictable(&p, true) => since,
                _ => now,
            };
            let due = now.saturating_sub(since) >= idle;
            // shared: again after `idle`
            seen.insert(key, (used, if due { now } else { since }));
            if due {
                cold.push((used, key, p));
            }
        }
        if cold.is_empty() {
            return 0;
        }
        let mut step = cancelpoll::step("pgrc_read PartRegistry::trim_idle: a part's contents");
        let (mut n, mut freed, mut dict) = (0, 0, 0);
        let mut evict = || {
            let mut have = u64::MAX;
            let (n, freed, dict) = (&mut n, &mut freed, &mut dict);
            Self::evict_unused(&mut step, &cold, 0, true, &mut have, n, freed, dict)
        };
        if evict() > 0 && crate::partcache::run_evicted_hook() {
            evict();
        }
        freed
    }
}
