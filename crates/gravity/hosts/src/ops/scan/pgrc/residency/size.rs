//! The part cache's budget as the server's settings give it.
use super::SERVER_BYTES;
use std::sync::atomic::Ordering;

/// The budget without a setting: `cost::part_cache_cap` over RAM and the pool as armed now, at most a quarter of
/// shared_buffers.
pub fn part_cache_auto() -> u64 {
    let cap =
        crate::dict::text_hosts::reuse::store_bytes(gravity_program::cost::part_cache_cap) as u64;
    mempolicy::cache::part_cache_derived(cap, crate::inputs::shared_buffers_bytes())
}

/// The server's explicit part cache budget in bytes (`SERVER_BYTES`), None when derived.
pub fn part_cache_server_bytes() -> Option<u64> {
    match SERVER_BYTES.load(Ordering::Relaxed) {
        u64::MAX => None,
        b => Some(b),
    }
}
