//! What the filed programs may hold, as shares of the memory the server may use: the process-wide tier's budget, and the
//! one all backends' own caches (the program cache, both memos, the level tier, the front memo) hold together beside it.
//! A program counts once, by all it holds, from its first filing to its last drop (`gravity_program::cache::Held`), so what
//! is held and not in the tier is the backends' own.

use core::cell::Cell;
use core::sync::atomic::{AtomicU64, Ordering::Relaxed};

use gravity_driver::mem::budget::memory_limit;
use gravity_program::cache::held_bytes;
use gravity_program::cost::runtime::{PROGRAM_TIER_DIV, PROGRAM_TIER_MAX, SESSION_PROGRAMS_DIV, SESSION_PROGRAMS_FLOOR_DIV};
use gravity_program::Program;

use super::{shared_cache, Filed, GraphTpl, RecipeSet};

/// Times the memory watchdog asked every backend's caches back (`trim`).
static ASKED: AtomicU64 = AtomicU64::new(0);

leader_tls::leader_tls! {
    thread_local! {
        /// The bytes this backend filed since it last let its caches go, and `ASKED` then.
        static FILED: Cell<usize> = const { Cell::new(0) };
        static SEEN: Cell<u64> = const { Cell::new(0) };
    }
}

pub(super) fn tier_budget() -> usize {
    (memory_limit() / PROGRAM_TIER_DIV).min(PROGRAM_TIER_MAX) as usize
}

/// A filing's program and recipes on the count, and this backend's caches let go when the backends together are over
/// their budget (this one past its floor) or the watchdog asked: at each level's next statement, as a plan cache reset
/// does, the shapes still wanted found again in the tier.
pub(super) fn note(h: &Filed) {
    let (program, recipes) = (h.0.held(), &h.2.held);
    if program.bytes() == 0 {
        program.hold(program_bytes(&h.0, &h.1));
    }
    if recipes.bytes() == 0 {
        recipes.hold(recipe_bytes(&h.2) + h.3.as_deref().map_or(0, gravity_lowerv4::hir::owner_bytes));
    }
    FILED.set(FILED.get() + program.bytes() + recipes.bytes());
    let limit = memory_limit();
    let over = held_bytes().saturating_sub(shared_cache().used()) as u64 > limit / SESSION_PROGRAMS_DIV;
    let asked = ASKED.load(Relaxed);
    if SEEN.replace(asked) != asked || over && FILED.get() as u64 > limit / SESSION_PROGRAMS_FLOOR_DIV {
        FILED.set(0);
        super::reentry::flush_later();
        crate::inputs::front::clear();
    }
}

fn program_bytes(p: &Program, t: &GraphTpl) -> usize {
    use gravity_lowerv4::hir::{owner_bytes, template_bytes};
    let alone = |p: &Program| p.held_bytes() + p.owner.as_deref().map_or(0, owner_bytes) + p.hosted.as_deref().map_or(0, template_bytes);
    let beside = t.inits.iter().map(|i| (&i.program, &i.recipes)).chain(t.arms.iter().map(|a| (&a.program, &a.recipes)));
    alone(p) + t.held_bytes() + beside.map(|(p, r)| alone(p) + recipe_bytes(r)).sum::<usize>()
}

fn recipe_bytes(r: &RecipeSet) -> usize {
    r.root.borrow().allocated() + super::SHARED_BLOCK as usize
}

/// The tier's and the compiled-code cache's bytes (the memory budget's program cache row).
pub fn bytes() -> u64 {
    (shared_cache().used() + gravity_backend::cache::stats().bytes) as u64
}

/// The memory watchdog's reclaim down to `to` of `bytes`: the tier's least recently used programs, then compiled modules
/// nothing runs; every backend lets its own caches go at its next filing. The bytes freed now.
pub fn trim(to: u64) -> u64 {
    ASKED.fetch_add(1, Relaxed);
    let want = bytes().saturating_sub(to) as usize;
    let held = held_bytes();
    let gone = shared_cache().trim(want);
    let freed = held.saturating_sub(held_bytes());
    let code = gravity_backend::cache::stats().bytes;
    (freed + gravity_backend::cache::trim_to(code.saturating_sub(want.saturating_sub(gone)))) as u64
}
