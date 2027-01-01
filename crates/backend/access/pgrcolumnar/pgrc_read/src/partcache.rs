//! The process-wide budget of the part cache's contents: the segment, unwrapped and staged images every `OpenPart`
//! keeps (`OpenPart::resident`) and the dictionary payload images (`BlockLazyPayload`, part or handle grain). The
//! catalog pins every part of every live generation for the server's life, so the registry's entry budget never evicts
//! anything.
//!
//! - **Counted**: every charge and debit lands in one process atomic ([`bytes`]). An image a holder still shares stays
//!   counted until the holder lets it go: the census is the bytes alive, never fewer.
//! - **Budget**: [`set_budget`] (the `pgrust.pgrc_part_cache_mb` option; `u64::MAX` = unbounded, the state before anything
//!   arms it).
//! - **Evicted by contents, never by entry**: `PartRegistry::trim_contents` drops, from the parts no statement uses
//!   ([`crate::openpart::PartUse`]), first the streams their last statement did not open, then whole parts' cache maps in
//!   [`stamp`] order. A later read re-faults CRC-checked as a first read does, and a holder's `SegBuf` /
//!   `Arc<BlockLazyPayload>` keeps its bytes valid. The evicted hook ([`set_evicted_hook`]) lets the owner of longer-lived
//!   dictionary handles drop them, so that the images are actually freed.

use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};

static BYTES: AtomicU64 = AtomicU64::new(0);
static BUDGET: AtomicU64 = AtomicU64::new(u64::MAX);
/// The first-use clock of the current epoch.
static CLOCK: AtomicU64 = AtomicU64::new(0);
/// The statement epoch, the high bits of a use [`stamp`].
static EPOCH: AtomicU64 = AtomicU64::new(1);
/// A stamp's low bits, the epoch's first-use clock inverted. The first 2^20 first uses of an epoch keep their order
/// (the later ones tie, ordered by part key); 2^44 epochs.
const SEQ_BITS: u32 = 20;
const SEQ_MASK: u64 = (1 << SEQ_BITS) - 1;
static TRIMS: AtomicU64 = AtomicU64::new(0);
static EVICTED_PARTS: AtomicU64 = AtomicU64::new(0);
static EVICTED_BYTES: AtomicU64 = AtomicU64::new(0);
static HOOK: AtomicUsize = AtomicUsize::new(0);
/// The bytes of images a part let go of while another holder kept them, still counted in [`bytes`] until that holder
/// drops them ([`owe`], [`repay`]).
static OWED: AtomicU64 = AtomicU64::new(0);
/// The images that became owed, counted, and that count when the evicted hook last ran: what was owed by then and not
/// freed is not the hook's to free, so only a later one is worth another run.
static OWES: AtomicU64 = AtomicU64::new(0);
static OWES_AT_HOOK: AtomicU64 = AtomicU64::new(0);
static FACES_HOOK: AtomicUsize = AtomicUsize::new(0);
/// A trim that could not reach its target (the parts in use hold more than it): the level the next trim waits for, so
/// a statement whose own working set is past the budget does not walk every part at each part it touches (0 = none).
static RETRY_AT: AtomicU64 = AtomicU64::new(0);

/// The memory broker's coarse clock in seconds, set every second while the broker runs (never 0 then); 0 = the broker
/// is off and nothing below records re-use.
static NOW_SEC: AtomicU32 = AtomicU32::new(0);
/// The broker second a content eviction last freed a part re-used inside [`REUSE_WINDOW_S`] (0 = never).
static REUSED_EVICT_SEC: AtomicU32 = AtomicU32::new(0);
/// 0 = unknown.
static STMT_TOKENS: AtomicU64 = AtomicU64::new(1);
pub use mempolicy::cache::REUSE_WINDOW_S;

/// 0 stops the re-use counters.
pub fn set_now_sec(s: u32) {
    NOW_SEC.store(s, Ordering::Relaxed);
}

#[inline]
pub fn now_sec() -> u32 {
    NOW_SEC.load(Ordering::Relaxed)
}

/// The broker second a re-used part's contents were last evicted (0 = never).
pub fn reused_evicted_at() -> u32 {
    REUSED_EVICT_SEC.load(Ordering::Relaxed)
}

pub(crate) fn note_reused_evict(now: u32) {
    REUSED_EVICT_SEC.store(now, Ordering::Relaxed);
}

/// A statement execution's re-use token (`OpenPart::use_part_in`): uses under one token are one statement, whatever
/// thread or epoch makes them.
pub fn next_stmt_token() -> u64 {
    STMT_TOKENS.fetch_add(1, Ordering::Relaxed)
}

/// Part-cache bytes resident in the process.
pub fn bytes() -> u64 {
    BYTES.load(Ordering::Relaxed)
}

/// `u64::MAX` = unbounded.
pub fn budget() -> u64 {
    BUDGET.load(Ordering::Relaxed)
}

pub fn set_budget(b: u64) {
    BUDGET.store(b, Ordering::Relaxed);
}

/// The cache is past its budget, past the level a failed trim set, and past its cushion while the floor holds it
/// ([`own_cushion`]). The floor's hook is asked only past the budget.
#[inline]
pub fn over_budget() -> bool {
    let have = bytes();
    mempolicy::cache::part_cache_over(have, budget(), RETRY_AT.load(Ordering::Relaxed)) && own_cushion().is_none_or(|c| have > c)
}

/// The level a trim brings the cache down to: a quarter under the budget, or one `TRIM_STEP` under while the memory
/// ladder sizes the cache.
pub fn trim_target() -> u64 {
    mempolicy::cache::part_cache_trim_target_by(budget(), TRIM_STEP.load(Ordering::Relaxed))
}

/// The level the cache's own trims (`PartRegistry::trim_if_over`) bring it down to
/// (`mempolicy::cache::part_cache_own_target`): with no step, [`trim_target`]; with one, the cushion while the floor
/// holds it, else at most one step under the bytes it holds, or with cache_hold_shed = 0 the step-under target. The
/// ladder's takes and the idle / pressure releases trim to their own levels.
pub fn own_trim_target() -> u64 {
    match TRIM_STEP.load(Ordering::Relaxed) {
        0 => trim_target(),
        step => mempolicy::cache::part_cache_own_target(budget(), bytes(), step, own_cushion(), shed_on()),
    }
}

/// The level an own trim of a cache holding `have` stops at, asked for `level`: with a step and cache_hold_shed on, at
/// most one step under `have`.
pub fn own_level(have: u64, level: u64) -> u64 {
    match TRIM_STEP.load(Ordering::Relaxed) {
        0 => level,
        step => mempolicy::cache::part_cache_own_level(have, level, step, shed_on()),
    }
}

fn shed_on() -> bool {
    mempolicy::consts::get(mempolicy::consts::K::CacheHoldShed) != 0
}

/// The step a trim stops under the budget (0 = a quarter), set at each statement start by the owner.
static TRIM_STEP: AtomicU64 = AtomicU64::new(0);

pub fn set_trim_step(step: u64) {
    TRIM_STEP.store(step, Ordering::Relaxed);
}

/// The owner's reader of the memory ladder's last sample: the bytes the cache's own trim cannot drop (in use, and the
/// images its part lists hold) and the hold's reach (the budget plus what a raise could give it then); unset, none.
static HOLD_HOOK: AtomicUsize = AtomicUsize::new(0);

pub fn set_hold_hook(f: fn() -> (u64, u64)) {
    HOLD_HOOK.store(f as usize, Ordering::Release);
}

fn hold() -> (u64, u64) {
    let p = HOLD_HOOK.load(Ordering::Acquire);
    if p == 0 {
        return (0, 0);
    }
    // SAFETY: only set_hold_hook stores here, always from a fn() -> (u64, u64).
    let f: fn() -> (u64, u64) = unsafe { core::mem::transmute::<usize, fn() -> (u64, u64)>(p) };
    f()
}

/// While the ladder sizes the cache with a step and the bytes its own trim cannot drop are at or past the budget, the
/// level its own trims keep it at: that floor plus one step, or the hold's reach past TOP, whichever is more. `None`:
/// the budget bounds them.
#[inline]
pub fn own_cushion() -> Option<u64> {
    match TRIM_STEP.load(Ordering::Relaxed) {
        0 => None,
        step => {
            let (floor, reach) = hold();
            mempolicy::cache::part_cache_own_cushion(budget(), floor, step, reach)
        }
    }
}

/// A demand load is a scan's read it needs now; an ahead load is issued before its need (the prefetch runs, a batch of
/// listed sections) and never waits.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Load {
    Demand,
    Ahead,
}

/// The owner's answer to a load past the budget: Gravity's runner wires the process registry's
/// `PartRegistry::load_room` and the wait for other statements' pins.
static LOAD_HOOK: AtomicUsize = AtomicUsize::new(0);
/// The loads that asked past the budget, the bytes their trims evicted, the waits, the waits' ms, and the loads that
/// went on past the budget (only pinned bytes were left).
static LOAD_GATES: AtomicU64 = AtomicU64::new(0);
static LOAD_TRIMMED: AtomicU64 = AtomicU64::new(0);
static LOAD_WAITS: AtomicU64 = AtomicU64::new(0);
static LOAD_WAIT_MS: AtomicU64 = AtomicU64::new(0);
static LOAD_OVER: AtomicU64 = AtomicU64::new(0);
/// The waits that ran their whole `bytes_wait_ms` with the pins still in place.
static LOAD_WAIT_TIMEOUTS: AtomicU64 = AtomicU64::new(0);
/// The statement epoch in which a load's wait for other statements' pins ran out (0 = none): no load waits again until
/// the next statement boundary, so a statement whose loads the pins keep out pays the wait once.
static LOAD_WAIT_SPENT: AtomicU64 = AtomicU64::new(0);

pub fn set_load_hook(f: fn(u64, Load)) {
    LOAD_HOOK.store(f as usize, Ordering::Release);
}

/// The ask a load makes before it brings `n` bytes into the cache, at the one place each load path retains an image
/// (never under a part's state lock). Past the budget the owner's hook makes room; then the load goes on, past the
/// budget when only pinned bytes are left: a running scan's read is never refused. `mempolicy`'s `load_gate` = 0 turns
/// it off.
#[inline]
pub fn load_gate(n: u64, kind: Load) {
    if mempolicy::cache::part_cache_load_fits(bytes(), n, budget()) {
        return;
    }
    load_past_budget(n, kind);
}

#[cold]
fn load_past_budget(n: u64, kind: Load) {
    if mempolicy::consts::get(mempolicy::consts::K::LoadGate) == 0 {
        return;
    }
    LOAD_GATES.fetch_add(1, Ordering::Relaxed);
    let p = LOAD_HOOK.load(Ordering::Acquire);
    if p != 0 {
        // SAFETY: only set_load_hook stores here, always from a fn(u64, Load).
        let f: fn(u64, Load) = unsafe { core::mem::transmute::<usize, fn(u64, Load)>(p) };
        f(n, kind);
    }
    if !mempolicy::cache::part_cache_load_fits(bytes(), n, budget()) {
        LOAD_OVER.fetch_add(1, Ordering::Relaxed);
    }
}

/// A trim for a load is due at `level` (the bytes after the load): not while a failed trim's retry level stands above
/// it, so a statement whose own parts fill the cache does not walk every part at each load.
pub(crate) fn load_trim_due(level: u64) -> bool {
    let at = RETRY_AT.load(Ordering::Relaxed);
    at == 0 || level >= at
}

pub(crate) fn note_load_trim(freed: u64) {
    LOAD_TRIMMED.fetch_add(freed, Ordering::Relaxed);
}

/// A load's wait for other statements' pins ended after `ms`; `ran_out` = with the pins still in place.
pub fn note_load_wait(ms: u64, ran_out: bool) {
    LOAD_WAITS.fetch_add(1, Ordering::Relaxed);
    LOAD_WAIT_MS.fetch_add(ms, Ordering::Relaxed);
    if ran_out {
        LOAD_WAIT_TIMEOUTS.fetch_add(1, Ordering::Relaxed);
        LOAD_WAIT_SPENT.store(epoch(), Ordering::Relaxed);
    }
}

pub fn load_wait_timeouts() -> u64 {
    LOAD_WAIT_TIMEOUTS.load(Ordering::Relaxed)
}

/// The loads past the budget the floor held (trimmed to its cushion only, no wait).
static LOAD_HELD: AtomicU64 = AtomicU64::new(0);

pub(crate) fn note_load_held() {
    LOAD_HELD.fetch_add(1, Ordering::Relaxed);
}

pub fn load_held() -> u64 {
    LOAD_HELD.load(Ordering::Relaxed)
}

pub fn load_wait_spent() -> bool {
    LOAD_WAIT_SPENT.load(Ordering::Relaxed) == epoch()
}

/// (loads that asked past the budget, bytes their trims evicted, waits, waits' ms, loads that went on past the
/// budget).
pub fn load_counters() -> (u64, u64, u64, u64, u64) {
    (
        LOAD_GATES.load(Ordering::Relaxed),
        LOAD_TRIMMED.load(Ordering::Relaxed),
        LOAD_WAITS.load(Ordering::Relaxed),
        LOAD_WAIT_MS.load(Ordering::Relaxed),
        LOAD_OVER.load(Ordering::Relaxed),
    )
}

/// A trim that failed may succeed now (the finished statements' parts are unused), and the parts used from here on
/// stamp a newer epoch than every part used before.
pub fn statement_boundary() {
    RETRY_AT.store(0, Ordering::Relaxed);
    EPOCH.fetch_add(1, Ordering::Relaxed);
    CLOCK.store(0, Ordering::Relaxed);
}

static DROPPED_PARTS: AtomicU64 = AtomicU64::new(0);
static DROPPED_BYTES: AtomicU64 = AtomicU64::new(0);

/// `parts`' files left their relation (DROP, TRUNCATE or a rewrite's old storage, a generation the catalog retired). A
/// holder outside the registry (a part list, a parked source's kept cursor) would keep each part's contents, which the
/// budget's trim never reaches, since it walks only the registry and the catalog. Each part's contents and faces go at
/// once unless a running statement uses it; such a part gives them back when its last running use ends. The faces
/// hook's owner drops its stale holds. Returns the bytes freed now.
pub fn drop_parts<'a>(parts: impl IntoIterator<Item = &'a std::sync::Arc<crate::OpenPart>>) -> u64 {
    let (mut n, mut freed, mut faces) = (0u64, 0u64, 0u64);
    // bounded("other: the parts of the relations a DROP, TRUNCATE, rewrite or retire just took out of the catalog, each once")
    for p in parts {
        if !p.mark_dropped() {
            continue;
        }
        n += 1;
        let (b, f) = p.evict_dropped();
        freed += b;
        faces += f;
    }
    note_dropped(n, freed);
    if faces > 0 {
        run_faces_hook();
    }
    freed
}

/// `bytes` given back by the drops of `parts` parts or by their last running uses' ends.
pub(crate) fn note_dropped(parts: u64, bytes: u64) {
    DROPPED_PARTS.fetch_add(parts, Ordering::Relaxed);
    DROPPED_BYTES.fetch_add(bytes, Ordering::Relaxed);
}

/// `(parts dropped, bytes their drops gave back)`.
pub fn dropped_counters() -> (u64, u64) {
    (DROPPED_PARTS.load(Ordering::Relaxed), DROPPED_BYTES.load(Ordering::Relaxed))
}

/// `n` cached bytes became evictable while their part stays in use (a scan read past them): they bring a failed trim's
/// retry level down, since it waits for evictable bytes as for new ones.
pub(crate) fn note_passed(n: u64) {
    if RETRY_AT.load(Ordering::Relaxed) != 0 {
        let _ = RETRY_AT.fetch_update(Ordering::Relaxed, Ordering::Relaxed, |r| (r != 0).then(|| r.saturating_sub(n).max(1)));
    }
    if over_budget() {
        let p = TRIM_HOOK.load(Ordering::Acquire);
        if p != 0 {
            // SAFETY: only set_trim_hook stores here, always from a fn().
            let f: fn() = unsafe { core::mem::transmute::<usize, fn()>(p) };
            f();
        }
    }
}

/// The trim a pass past the budget runs, outside every pgrc lock: passed images go as they pass, not at the next part
/// touch. Unset: they wait for the next trim.
static TRIM_HOOK: AtomicUsize = AtomicUsize::new(0);

pub fn set_trim_hook(f: fn()) {
    TRIM_HOOK.store(f as usize, Ordering::Release);
}

/// After a trim to `target` left `have` bytes: past the target, the next trim waits for an eighth of the budget more.
pub(crate) fn note_result(have: u64, target: u64) {
    RETRY_AT.store(mempolicy::cache::part_cache_retry_at(have, target, budget()), Ordering::Relaxed);
}

/// The account the cache's bytes are reported to as they are faulted (`true`) and freed (`false`): Gravity's runner
/// wires the running statement's memory ledger and the memory governor here, so that a statement's part cache counts
/// against its limit.
static ACCOUNT: AtomicUsize = AtomicUsize::new(0);

/// The statement a holder's census bytes were charged to (the governor's record, kept by the holder: 16 bytes), so the
/// free takes them back from that statement only while it runs.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Charged {
    pub slot: u32,
    pub epoch: u32,
    pub bytes: u64,
}

pub fn set_account_hook(f: fn(u64, bool, &mut Charged)) {
    ACCOUNT.store(f as usize, Ordering::Release);
}

#[inline]
fn account(n: u64, charged: bool, rec: &mut Charged) {
    let p = ACCOUNT.load(Ordering::Acquire);
    if p != 0 {
        // SAFETY: only set_account_hook stores here, always from a fn(u64, bool, &mut Charged).
        let f: fn(u64, bool, &mut Charged) = unsafe { core::mem::transmute::<usize, fn(u64, bool, &mut Charged)>(p) };
        f(n, charged, rec);
    }
}

/// The part cache's account in the memory ledger. Its bytes move there from the faulting thread's account as they are
/// counted here, and back to the evicting thread's just before that thread frees them, so this account is the census
/// and a backend's account nets to zero over a part's contents.
pub(crate) const LEDGER: memledger::Acct = memledger::Acct::of(memledger::Consumer::PartCache);

pub(crate) const OWNER: memledger::Owner = memledger::Owner::Cache(memledger::Holder::Of(memledger::Consumer::PartCache));

/// The part cache's account as a home: a registry-opened part's state (its maps' nodes, its stream directory, its
/// part-grain dictionary payloads) is allocated and freed there, whichever thread changes or drops it.
pub(crate) fn home() -> memledger::Home {
    memledger::Home::of(OWNER.acct())
}

/// The charge of `n` bytes a holder of the cache's contents just allocated on this thread: on the cache's account from
/// now, back on the freeing thread's at its drop.
pub(crate) fn holder_charge(n: u64) -> memledger::Charge {
    memledger::Charge::open(OWNER, memledger::Release::Evict, memledger::Kind::Region, memledger::charge::Door::Heap, n)
}

/// The bytes into the census since start: with the census level, the bytes that left it, a cross-check of
/// `PartRegistry::real_evictions`.
static LOADED: AtomicU64 = AtomicU64::new(0);

pub fn loaded_bytes() -> u64 {
    LOADED.load(Ordering::Relaxed)
}

/// `n` bytes into the census whose memory a holder's charge has on the cache's account already.
#[inline]
pub(crate) fn count(n: u64, rec: &mut Charged) {
    BYTES.fetch_add(n, Ordering::Relaxed);
    LOADED.fetch_add(n, Ordering::Relaxed);
    account(n, true, rec);
}

/// `n` bytes out of the census (saturating: a debit never wraps it); the bytes it held of them.
#[inline]
pub(crate) fn uncount(n: u64, rec: &mut Charged) -> u64 {
    let cur = match BYTES.fetch_update(Ordering::Relaxed, Ordering::Relaxed, |c| Some(c.saturating_sub(n))) {
        Ok(c) | Err(c) => c,
    };
    account(n.min(cur), false, rec);
    n.min(cur)
}

pub fn owed() -> u64 {
    OWED.load(Ordering::Relaxed)
}

/// An image its part let go of stays counted while another holder keeps it (`openpart`'s owed chunk).
pub(crate) fn owe(n: u64) {
    OWED.fetch_add(n, Ordering::Relaxed);
    OWES.fetch_add(1, Ordering::Relaxed);
}

/// An owed image's last holder dropped it.
pub(crate) fn repay(n: u64) {
    let _ = OWED.fetch_update(Ordering::Relaxed, Ordering::Relaxed, |v| Some(v.saturating_sub(n)));
    // an image outlives its part's record here, so its statement keeps it to its end
    uncount(n, &mut Charged::default());
}

/// A trim past its target may run the evicted hook for owed images: some are counted, and one became owed since the
/// hook last ran.
pub(crate) fn owed_since_hook() -> bool {
    owed() > 0 && OWES.load(Ordering::Relaxed) != OWES_AT_HOOK.load(Ordering::Relaxed)
}

/// Stamps a part's use into `at`, the key the content trim evicts in ascending order: the statement epoch in the high
/// bits, the epoch's first-use clock inverted in the low bits. Only a part's first use in an epoch stamps, so the
/// order is the statement's first-touch order. Older statements' parts go first; inside one statement its latest first
/// touches go first, so it keeps the parts it read first. True at the part's first use in this epoch.
///
/// Plain LRU would re-fault a repeated statement whose working set W is past the budget in full at every run (W 5.5
/// GiB, budget 3.5 GiB): the trim at its start keeps the previous run's tail, which the run's own first touches evict
/// while it re-faults its head. With the head kept, the run reads it first, in use from then on, and re-faults only W
/// minus what the trim kept. Concurrent statements interleave epochs: a statement's parts then order nearer plain LRU.
///
/// `at` is the part's own atomic (`OpenPart::cache_used`), on the crate's loom shim; the epoch and clock are std's.
#[inline]
pub(crate) fn stamp(at: &pgsync::atomic::AtomicU64) -> bool {
    let epoch = EPOCH.load(Ordering::Relaxed);
    if at.load(Ordering::Relaxed) >> SEQ_BITS != epoch {
        let seq = CLOCK.fetch_add(1, Ordering::Relaxed).min(SEQ_MASK);
        at.store((epoch << SEQ_BITS) | (SEQ_MASK - seq), Ordering::Relaxed);
        return true;
    }
    false
}

/// The use stamp at the cache's coldest tenth of bytes (`PartRegistry::publish_tail`, each broker plan); a use of a
/// resident part stamped at or below it is a tail hit. 0: none published.
static TAIL_STAMP: AtomicU64 = AtomicU64::new(0);

pub fn tail_stamp() -> u64 {
    TAIL_STAMP.load(Ordering::Relaxed)
}

pub(crate) fn set_tail_stamp(stamp: u64) {
    TAIL_STAMP.store(stamp, Ordering::Relaxed);
}

#[inline]
pub fn epoch() -> u64 {
    EPOCH.load(Ordering::Relaxed)
}

pub fn statement_epoch() -> u64 {
    epoch()
}

/// The statement epoch of a use stamp.
#[inline]
pub(crate) fn epoch_of(stamp: u64) -> u64 {
    stamp >> SEQ_BITS
}

/// The hook a trim that evicted anything runs, outside every pgrc lock.
pub fn set_evicted_hook(f: fn()) {
    HOOK.store(f as usize, Ordering::Release);
}

/// The hook a trim that let parts' faces go runs, outside every pgrc lock: its owner drops the [`crate::FaceHold`]s
/// that went stale ([`crate::OpenPart::evict_faces`]) with the bodies they count.
pub fn set_faces_hook(f: fn()) {
    FACES_HOOK.store(f as usize, Ordering::Release);
}

/// Runs the faces hook (outside every pgrc lock); `false` when none is set.
pub(crate) fn run_faces_hook() -> bool {
    let p = FACES_HOOK.load(Ordering::Acquire);
    if p == 0 {
        return false;
    }
    // SAFETY: only set_faces_hook stores here, always from a fn().
    let f: fn() = unsafe { core::mem::transmute::<usize, fn()>(p) };
    f();
    true
}

/// `dict_images`: the trim evicted dictionary images, which the hook's owner may hold handles to.
pub(crate) fn note_trim(parts: u64, bytes: u64, dict_images: bool) {
    TRIMS.fetch_add(1, Ordering::Relaxed);
    EVICTED_PARTS.fetch_add(parts, Ordering::Relaxed);
    EVICTED_BYTES.fetch_add(bytes, Ordering::Relaxed);
    if dict_images {
        run_evicted_hook();
    }
}

/// Runs the evicted hook (outside every pgrc lock); `false` when none is set.
pub(crate) fn run_evicted_hook() -> bool {
    let p = HOOK.load(Ordering::Acquire);
    if p == 0 {
        return false;
    }
    // SAFETY: only set_evicted_hook stores here, always from a fn().
    let f: fn() = unsafe { core::mem::transmute::<usize, fn()>(p) };
    OWES_AT_HOOK.store(OWES.load(Ordering::Relaxed), Ordering::Relaxed);
    f();
    true
}

/// The hook a content trim runs when it ended past its target with parts in use, which it never evicts. Its owner lets
/// go the uses it keeps for no running statement (Gravity: the decode cursors its parked worker sets keep across
/// statements, each a [`crate::openpart::PartUse`] that pins every cached stream of its part) and returns whether it
/// did; the trim then passes over the parts again. Unset: the trim stops short.
static SHORT_HOOK: AtomicUsize = AtomicUsize::new(0);

pub fn set_short_hook(f: fn() -> bool) {
    SHORT_HOOK.store(f as usize, Ordering::Release);
}

/// Runs the short hook (outside every pgrc lock); `false` when none is set or it let nothing go.
pub(crate) fn run_short_hook() -> bool {
    let p = SHORT_HOOK.load(Ordering::Acquire);
    if p == 0 {
        return false;
    }
    // SAFETY: only set_short_hook stores here, always from a fn() -> bool.
    let f: fn() -> bool = unsafe { core::mem::transmute::<usize, fn() -> bool>(p) };
    f()
}

/// The gate a content trim asks before it evicts a part whose every use is a parked executor's (`OpenPart::live_users`
/// 0, `users` not): Gravity answers from the memory budget's free bytes. Unset: `false`, such parts stay.
static PARKED_HOOK: AtomicUsize = AtomicUsize::new(0);

pub fn set_parked_hook(f: fn() -> bool) {
    PARKED_HOOK.store(f as usize, Ordering::Release);
}

/// Whether a trim may evict the parts only parked executors use now; read once per trim.
pub(crate) fn parked_evictable() -> bool {
    let p = PARKED_HOOK.load(Ordering::Acquire);
    if p == 0 {
        return false;
    }
    // SAFETY: only set_parked_hook stores here, always from a fn() -> bool.
    let f: fn() -> bool = unsafe { core::mem::transmute::<usize, fn() -> bool>(p) };
    f()
}

/// A trim poisons the images no holder shares that it evicts from a part only parked executors use, so a pointer a
/// parked executor kept into one reads 0xDB bytes, not the column's. Set in Gravity's debug builds and by
/// `PGRUST_GRAVITY_RELEASE_POISON=1`.
static PARK_POISON: AtomicBool = AtomicBool::new(false);

pub fn set_park_poison(on: bool) {
    PARK_POISON.store(on, Ordering::Relaxed);
}

pub(crate) fn park_poison() -> bool {
    PARK_POISON.load(Ordering::Relaxed)
}

/// The bytes the parked-only evictions poisoned: a poisoned run's witness that it ran.
static PARK_POISONED: AtomicU64 = AtomicU64::new(0);

pub(crate) fn note_park_poisoned(b: u64) {
    PARK_POISONED.fetch_add(b, Ordering::Relaxed);
}

pub fn park_poisoned_bytes() -> u64 {
    PARK_POISONED.load(Ordering::Relaxed)
}

/// `(trims, parts evicted, bytes evicted)`.
pub fn counters() -> (u64, u64, u64) {
    (TRIMS.load(Ordering::Relaxed), EVICTED_PARTS.load(Ordering::Relaxed), EVICTED_BYTES.load(Ordering::Relaxed))
}
