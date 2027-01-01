use gravity_abi::{word, PtrWord, Word};
use crate::host_abi::*;


/// The claim state the IR reads by offset.
#[repr(C)]
pub struct AggState {
    pub t: Word<*mut T1>,
    pub heads: Word<*mut u64>,
    pub table: Word<*mut u8>,
    pub mask: u64,
    pub thresh: u64,
    pub delta: u64,
    pub pmask: u64,
    pub pbits: u64,
    pub layout: Word<*const RecordLayout>,
    /// The table's image arena by reference, set at every claim's open: `arena_cur` = `T1::img_words(t)`,
    /// `arena_chunk` = `IMG_BY_REF`, `arena_end` the table itself (`T1::img_table`). The arena lives in the worker's
    /// T1 header, kept across its claims: in this claim-lived state every claim pinned a fresh chunk (17 GB for a
    /// large grouped scan at width 8). The copy hosts resolve it (`T1::img_resolve`).
    pub arena_cur: Word<*mut u8>,
    pub arena_end: Word<*mut u8>,
    pub arena_chunk: u64,
}

pub const AGG_STATE_BYTES: u32 = size_of::<AggState>() as u32;
/// The row loop's bypass word behind `AggState` (after the append count): written by `agg_open`'s IR, and by `locate`
/// when a `T1_EST` table's bypass is confirmed mid-claim.
pub const AGG_BYPASS_WORD: usize = AGG_STATE_BYTES as usize + 8;
/// Evictions that confirm the planner's estimate (`T1_EST`), with the table at least half full: fewer groups than half
/// the slots never confirm it, whatever their home collisions evict.
const EST_CONFIRM: u64 = 64;
pub use gravity_abi::breaker::T1_MIN_SLOTS as AGG_MIN_SLOTS;

pub fn t1_bytes(groups: u64, rec: u64) -> u32 {
    if groups == 0 {
        return t1_default_bytes();
    }
    // past 2^60 groups no power of two is above `groups × ADAPT_FACTOR`: the largest table
    let slots = groups.saturating_mul(ADAPT_FACTOR).checked_next_power_of_two().unwrap_or(u64::MAX).max(AGG_MIN_SLOTS);
    slots.saturating_mul(rec).min(t1_open_bytes(groups, rec) as u64) as u32
}

/// 0 = the breaker's default.
fn radix_bits(bits: u64) -> u8 {
    if bits as u8 == 0 { gravity_abi::breaker::PARTITION_DEFAULT_BITS } else { (bits as u8).min(T1_MAX_PARTS.trailing_zeros() as u8) }
}

/// A keyed table's partition bits from the IR's: the bound only adds partitions past the default of 16, so 1..3 bits
/// open at the default, as no bound does. Taken as they came, a fold of 36k pairs at one worker ran in 2 partitions,
/// 1.06 to 1.14 times slower than in 16. The open's no-estimate bypass rule reads the IR's bits as they are
/// (`bypass_from_open`).
pub fn table_bits(bits: u64) -> u64 {
    if (bits as u8) < gravity_abi::breaker::PARTITION_DEFAULT_BITS { 0 } else { bits }
}

/// The bits a fold's phase-1 table opens with: the radix bits (the breaker's default with none) re-cut to the machine
/// slice, capped by the region's share (`granted_bits`), below the wide width no further than each partition's
/// expected `groups` of `rec` bytes still fit the share (`fit_bits`), then floored by width (`opened_bits`). A live
/// table keeps the partitions it was laid with. One that started small (`laid_cut`), or whose worker share the pool's
/// room opened smaller (`open_cut`), is cut by the share the driver's answer carries: every phase-1 partial of one
/// owner phase has to hold the same partitions.
/// # Safety
/// `ctx` is the claim's, its partial region armed with the share.
pub unsafe fn fold_bits(ctx: *const Ctx, bits: u64, arm_run: bool, groups: u64, rec: u64, lay: u64) -> u8 {
    use gravity_abi::breaker::TABLE_T1;
    let t = T1::view(partial(ctx as *mut Ctx));
    // whatever its limit now: a reserved table's grows in place past the share. Its shape is asserted at every reopen
    // (`T1::at_laid`), and only its first open asks the driver for a cut
    if t.cap != 0 && t.kind == TABLE_T1 {
        return t.pbits;
    }
    cut_bits(bits, if lay != 0 { lay } else { t.limit as u64 }, (*ctx).width, arm_run, groups, rec)
}

/// `fold_bits`' rule over the bytes a table is cut by.
fn cut_bits(bits: u64, share: u64, width: u16, arm_run: bool, groups: u64, rec: u64) -> u8 {
    use gravity_abi::breaker::{fit_bits, granted_bits, machine_bits, machine_slice, opened_bits, PARTITION_WIDE_WIDTH};
    let b = machine_bits(radix_bits(bits), machine_slice());
    let granted = granted_bits(b, share, t1_default_bytes() as u64);
    let capped = if width < PARTITION_WIDE_WIDTH { granted.max(fit_bits(b, groups, rec, share)) } else { granted };
    opened_bits(capped, width, arm_run)
}

/// The bytes a started-small region's partitions are cut by: its share, else (an answer without one) its reservation,
/// whose cut opens up to `T1_MAX_PARTS` partitions where the share opens a few hundred.
pub fn laid_cut(reserve: u64, share: u64) -> u64 {
    if share != 0 { share } else { reserve }
}

/// The bytes `fold_bits` cuts by, from the driver's `need` 0 answer: a started-small region's `laid_cut`, else the
/// section's share, carried only for a worker share the pool's room opened smaller (`WorkerSlot::share_cut`): cut by
/// its own limit it opened fewer partitions, and the owner phase read past its head words. 0: the table's limit.
pub fn open_cut(reserve: u64, laid: bool, share: u64) -> u64 {
    if laid { laid_cut(reserve, share) } else { share }
}

/// The bypass rule for a shape with no estimate: the partition space `2^bits × 512 KiB` past `ADAPT_FACTOR` times the
/// table's bytes. Bytes against bytes, so that a record size off a power of two never flips a fold of few groups to a
/// record per run.
fn bypass_from_open(t: &T1, bits: u8, groups: u64, rec: u64) -> bool {
    if groups != 0 {
        return false;
    }
    let table = (t1_default_bytes() as u64).min(2 * t.cap as u64 * rec);
    (1u64 << bits) * (t1_default_bytes() as u64) > ADAPT_FACTOR * table
}

/// The table never flips to the bypass at run time, so that a hosted state lives per group and partial, never per row.
fn hosted_layout(l: &RecordLayout) -> bool {
    l.slot_kinds().iter().any(|k| k.is_hosted())
}

/// The estimate (or the groups the last execution observed) past `est_bypass_load` keys a slot asks for the bypass,
/// confirmed by `EST_CONFIRM` evictions, never taken blind: 4 groups over two char(n) columns are estimated at 6 M (no
/// ndistinct for char(n)), and a blind bypass appended every input row, 4 GB for one owner to fold.
fn estimate_asks_bypass(t: &T1, groups: u64, width: u16) -> bool {
    groups > est_bypass_load(width) * t.cap as u64
}

/// Keys a slot past which the estimate asks for the bypass, by width. From `PARTITION_WIDE_WIDTH` workers one: every
/// worker's table sees the keys, `observe` never fires below 95 % evictions, and the appended rows fold on every
/// worker in the owner phase. Measured at 8 workers: count(DISTINCT) of 36k to 512k spread keys over 2M rows 0.49 to
/// 0.59 times as long, GROUP BY of 20k to 128k keys with a 24-byte record 0.53, keys at or under the slots 0.98 to
/// 1.02, keys with locality 0.83 to 1.00. Below it `ADAPT_FACTOR`: one owner folds every appended row, and keys with
/// locality fold in the table at about a record a key, so an early bypass took 1.62 to 1.70 times as long for
/// count(DISTINCT) of 200k such keys, where spread keys took 0.73 to 0.84. At the confirmation `T1::folds` tells the
/// two apart.
fn est_bypass_load(width: u16) -> u64 {
    if width >= gravity_abi::breaker::PARTITION_WIDE_WIDTH { 1 } else { ADAPT_FACTOR }
}

/// A bit on `agg_open`'s `groups`: the estimate sizes the table but never sets the bypass. The table is held
/// (`T1_HOLD`: pass 1 of the floor form, drained per part, so that the section-lived table never reads as thrashing to
/// `observe()`).
pub const AGG_GROUPS_OBSERVE: u64 = 1 << 62;
/// A bit on `agg_open`'s `groups`: bypassed by declaration (the floor form's pass 2, one record per admitted run,
/// merged by the owners: its 21k (key, part) records would thrash 8192 slots).
pub const AGG_GROUPS_BYPASS: u64 = 1 << 61;
pub const AGG_SECTION_DONE: i64 = 1;

crate::contract::host! {
    /// The table lives for the section: laid out at the worker's first claim, kept across its claims, drained once
    /// under the `SECTION_END` claim (`AGG_SECTION_DONE`).
    #[guard(ERROR)]
    pub unsafe fn agg_open(ctx: *mut Ctx, st: *mut u8, layout: *const RecordLayout, bits: u64, groups: u64) -> i64 {
        let st = st as *mut AggState;
        let rec = (*layout).size() as u64;
        let (observe_only, declared) = (groups & AGG_GROUPS_OBSERVE != 0, groups & AGG_GROUPS_BYPASS != 0);
        let groups = groups & !(AGG_GROUPS_OBSERVE | AGG_GROUPS_BYPASS);
        // a set operation's side may own a region reserved past its share (0 = none): its pool then grows in place. A
        // region that started small (`laid`) is laid out at its reservation.
        let own = partial(ctx);
        let (reserve, floor, laid, cut) = if (*(own as *const T1)).cap == 0 { gravity_abi::program::region_reserve_laid(ctx) } else { (0, false, false, 0) };
        let pbits = fold_bits(ctx, table_bits(bits), (*ctx).flags & gravity_abi::ctx::FLAG_ARM_RUN != 0, groups, rec, open_cut(reserve, laid, cut));
        let bits = radix_bits(bits);
        let first = t1_bytes(groups, rec);
        let t = T1::at_laid(own, &*layout, pbits, first, first, SHARE, reserve, laid) as *mut T1;
        if floor && (*t).flags & gravity_abi::breaker::T1_RESERVED != 0 {
            (*t).flags |= gravity_abi::breaker::T1_FLOOR; // D2894: its pool commits before it compacts
        }
        T1::hold_pool(t, gravity_abi::breaker::T1_FOLD_FIRST);
        // the hold is the claim's, not the region's: a pipeline without the hold word drops it
        if observe_only {
            (*t).flags |= T1_HOLD;
        } else {
            (*t).flags &= !(T1_HOLD | T1_EST);
            let hosted = hosted_layout(&*layout);
            if declared || (!hosted && bypass_from_open(&*t, bits, groups, rec)) {
                (*t).flags |= T1_BYPASS;
            } else if !hosted && (*t).flags & T1_BYPASS == 0 && estimate_asks_bypass(&*t, groups, (*ctx).width) {
                (*t).flags |= T1_EST;
            }
        }
        let base = t as *mut u8;
        *st = AggState { t: word(t), heads: word(base.add(T1_HDR) as *mut u64), table: word(base.add((*t).table_off as usize)), mask: (*t).cap as u64 - 1, thresh: rec << HEAD_LEFT, delta: rec.wrapping_sub(rec << HEAD_LEFT), pmask: (1u64 << pbits) - 1, pbits: pbits as u64, layout: word(layout), arena_cur: word(T1::img_words(t) as *mut u8), arena_end: word(t as *mut u8), arena_chunk: IMG_BY_REF };
        if (*ctx).claim.is_section_end() {
            return match agg_finish(ctx, st as *mut u8) {
                0 => AGG_SECTION_DONE,
                e => e,
            };
        }
        0
    }
}

/// A host's failure (0), named for the raise: `raise::HOST` carries no text of its own.
#[cold]
fn no_pin(_what: &str, bytes: usize) -> i64 {
    pin_refused(bytes);
    0
}

/// A `Program.pin` the grant pool refused, stashed as PostgreSQL's "out of memory" (53200) for the raise that follows.
/// Every statement-lived image copy names it so.
#[cold]
pub fn pin_refused(bytes: usize) {
    gravity_fn::stash_error(crate::ops::agg::trans::entries::out_of_memory_in(bytes, "a Gravity pinned region (the statement's pinned pool is full)"));
}

crate::contract::host! {
    /// `agg_image_put` without a state: into a pinned region of its own (the plain fold's one record: a copy per
    /// improvement of its extreme, never per row).
    #[guard(0)]
    pub unsafe fn agg_image_pin(ctx: *mut Ctx, ptr: *const u8, len: u64) -> i64 {
        let need = (len as usize + 4 + 7) & !7;
        let d = gravity_abi::program::pin(ctx, need as u64);
        if d.is_null() {
            return no_pin("pin", need);
        }
        core::ptr::write_unaligned(d as *mut u32, ((len as u32 + 4) << 2).to_le());
        core::ptr::copy_nonoverlapping(ptr, d.add(4), len as usize);
        d as i64
    }
}

crate::contract::host! {
    /// Copied into the owner's arena as a 4-byte-header varlena, its datum address returned (0 when the arena cannot
    /// grow): once per new group. The chunks are the driver's pinned ones (the ctx bump arena is rewound at every
    /// Call), so a pointer merged into another worker's record or spilled with it stays valid to the statement's end.
    #[guard(0)]
    pub unsafe fn agg_image_put(ctx: *mut Ctx, st: *mut u8, ptr: *const u8, len: u64) -> i64 {
        let w = T1::img_words((*(st as *mut AggState)).t.ptr());
        let need = (len as usize + 4 + 7) & !7;
        let d = gravity_abi::breaker::img_bump(w, need, |bytes| gravity_abi::program::pin(ctx, bytes));
        if d.is_null() {
            return no_pin("put", need);
        }
        core::ptr::write_unaligned(d as *mut u32, ((len as u32 + 4) << 2).to_le());
        core::ptr::copy_nonoverlapping(ptr, d.add(4), len as usize);
        d as i64
    }
}

crate::contract::host! {
    /// Which record slots hold a key copy's address (`IMG_SLOTS_KNOWN`), for an in-memory compact's reclaim
    /// (table/img_reclaim.rs). Called after the open by a table whose records keep key copies.
    pub unsafe fn agg_copies(st: *mut u8, mask: u64) -> i64 {
        *T1::img_slots((*(st as *mut AggState)).t.ptr()) = mask;
        0
    }
}

pub(crate) unsafe fn agg_flush(ctx: *mut Ctx, st: *mut AggState) -> Result<(), i64> {
    T1::dedupe_flushed((*st).t.ptr());
    if folded_in_memory(ctx, st)? {
        (*(*st).t.ptr()).refills();
        return Ok(());
    }
    match spill(ctx, SPILL_SCATTER, (*st).pbits as i64) {
        n if n < 0 && matches!(gravity_abi::status::Status::decode(n), gravity_abi::status::Status::Bad(_)) => {
            let t = (*st).t.ptr();
            Err(bare(&format!("agg_flush: scatter returned {n:#x} (T1 buffered {} len {} cap {} parts {} block_bytes {} nblocks {} next_block {} flushes {} kind {} limit {}; worker {}/{} claim {}..{})", (*t).buffered, (*t).len, (*t).cap, (*t).parts(), (*t).block_bytes, (*t).nblocks, (*t).next_block, (*t).flushes, (*t).kind, (*t).limit, (*ctx).worker_ordinal, (*ctx).width, (*ctx).claim.lo, (*ctx).claim.hi))) // alloc: Cold
        }
        n if n < 0 => Err(n),
        _ => Ok(()),
    }
}

/// A flush done in memory, as PostgreSQL's HashAggregate spills only once its groups pass hash_mem: the table drains
/// into the pool and the buffers fold by key (`T1::compact`), in turn, until the table is empty with a quarter of the
/// pool's blocks free. Past that `T1_NOFOLD` is set, and this and every later flush spill. Not for a held table, a
/// hosted state (its combine is the owner fold's) or a float slot (a merge's overflow leaves its record garbage). A
/// `T1_RESERVED` table commits more of its reservation in place first. A buffer's records of a key are in row order,
/// so the newer folds into the older (an order-key layout's tie takes the newer member, as PostgreSQL does). A
/// `T1_FLOOR` table commits its floor before any of this, one laid whole opens what it holds back, but one of
/// `T1_FOLD_FIRST` bytes folds before each doubling, and does not double where at most five eighths of its records
/// stay: a record is read again under three times. Its sample stops the fold above three quarters only: the first
/// chains can keep more. The compact's lists are one scratch arena on the table's own breaker slot owner when they may
/// reach `ARENA_SCRATCH_MIN`; a carve it refuses is the statement's out of memory (`Err`, the error stashed).
unsafe fn folded_in_memory(ctx: *mut Ctx, st: *mut AggState) -> Result<bool, i64> {
    use gravity_abi::breaker::{T1_FLOOR, T1_FOLD_FIRST, T1_NOFOLD};
    use gravity_fn::arena::{AVec, Kind, OpArena};
    let (t, layout) = ((*st).t.ptr(), &*(*st).layout.ptr());
    // a never-compacted table that started small still grows its pool in place first
    let nofold = (*t).flags & (T1_NOFOLD | gravity_abi::breaker::T1_GROWS) == T1_NOFOLD;
    let raises = |k: SlotKind| matches!(k, SlotKind::SumF64 | SlotKind::SumF32 | SlotKind::F64Accum | SlotKind::AggState);
    let folds = (*t).flags & (T1_HOLD | T1_NOFOLD) == 0 && (*t).buffered != 0 && !layout.slot_kinds().iter().any(|&k| raises(k));
    let held = (*t).held_blocks() != 0;
    let floor = held || (*t).flags & (T1_HOLD | T1_FLOOR) == T1_FLOOR && !nofold && (*t).buffered != 0;
    let mut first = floor && folds && (held || (*t).pool_growth() != 0) && (*t).nblocks as u64 * (*t).block_bytes as u64 >= T1_FOLD_FIRST;
    if floor && !first && floor_grown(ctx, t) {
        return Ok(true);
    }
    if !folds {
        return Ok(false);
    }
    let refused = |r: gravity_fn::arena::Refused| crate::ops::agg::trans::entries::failed(crate::ops::agg::trans::entries::out_of_memory(r.bytes as usize));
    // the map, the index (at most four slots a record of the longest chain) and the reclaim's
    let recs = (*t).nblocks as usize * (gravity_abi::breaker::BLOCK_BYTES as usize / (layout.size() as usize).max(1));
    let most = 4 * (*t).nblocks as usize + 16 * recs + crate::table::img_reclaim::scratch_bound(t);
    let owner = match most >= gravity_abi::program::ARENA_SCRATCH_MIN { true => OpArena::own_owner_kind(ctx), false => None };
    let (o, k) = owner.map_or((None, Kind::HashAgg), |(o, k)| (Some(o), k));
    let a = OpArena::scratch_of(o, k);
    let mut map = AVec::<u32>::new();
    map.resize(&a, (*t).nblocks as usize, 0).map_err(refused)?;
    loop {
        let drained = T1::drain(t);
        let before = (*t).next_block;
        let mut index = AVec::<u32>::new();
        index.resize(&a, (2 * (*t).longest_chain()).max(2).next_power_of_two(), 0).map_err(refused)?;
        let (_, whole) = T1::compact(t, index.as_mut_slice(&a), map.as_mut_slice(&a), 3, &mut |into, from| Rec::at(into, layout).fold_newer(&Rec::at(from as *mut u8, layout)).is_ok());
        // the newest carve back: the map's growth below extends it in place
        index.release(&a);
        if first {
            if whole && 8 * ((*t).nblocks - (*t).next_block) as u64 >= 3 * (*t).nblocks as u64 && T1::drain(t) {
                crate::table::img_reclaim::reclaim(t, &a).map_err(refused)?;
                return Ok(true);
            }
            if floor_grown(ctx, t) {
                return Ok(true);
            }
            first = false;
            map.resize(&a, (*t).nblocks as usize, 0).map_err(refused)?;
            continue;
        }
        let free = |t: *mut T1| 4 * ((*t).nblocks - (*t).next_block) >= (*t).nblocks;
        let (mut room, mut grew) = (free(t), false);
        while !room && pool_grown(ctx, t) {
            map.resize(&a, (*t).nblocks as usize, 0).map_err(refused)?;
            (room, grew) = (free(t), true);
        }
        if drained && room {
            // the table is empty and every record in the pool: the images the folds left behind go
            crate::table::img_reclaim::reclaim(t, &a).map_err(refused)?;
            return Ok(true);
        }
        // a grown pool drains on (its new blocks take the table's rest); else a compact that freed nothing gives up
        if !room || (!grew && (*t).next_block == before) {
            (*t).flags |= T1_NOFOLD;
            return Ok(false);
        }
    }
}

/// A `T1_FLOOR` table's flush before any compact: the table drains into the pool, which doubles in place whenever it
/// has no room or keeps under a quarter of its blocks free, as HashAggregate fills hash_mem before it spills (a
/// compact under it re-read the pool every time it filled). Records are only moved, never folded, so a float slot or a
/// hosted state rides it too. False when the floor is spent or a commit refused.
unsafe fn floor_grown(ctx: *mut Ctx, t: *mut T1) -> bool {
    loop {
        let drained = T1::drain(t);
        if drained && 4 * ((*t).nblocks - (*t).next_block) >= (*t).nblocks {
            return true;
        }
        if !pool_grown(ctx, t) {
            return false;
        }
    }
}

/// By the blocks it holds back, then by bytes the driver draws, to its reservation; false when that is spent, there is
/// none, or the draw refused.
unsafe fn pool_grown(ctx: *mut Ctx, t: *mut T1) -> bool {
    let held = T1::open_held(t);
    let need = (*t).pool_growth();
    if held || need == 0 || gravity_abi::program::region_commit(ctx, need) != need {
        return held;
    }
    let grown = T1::grow_pool(t, need);
    debug_assert!(grown, "a drawn growth fits the reservation the table was laid in");
    grown
}

/// `ERROR` with the failed compare's own error, left in the stash for the statement to raise; `bare(what)` only when
/// nothing is stashed, since it would overwrite it.
#[cold]
pub(crate) fn cmp_failed(what: &str) -> i64 {
    match gravity_fn::take_error() {
        Some(e) => {
            gravity_fn::stash_error(e);
            ERROR
        }
        None => bare(what),
    }
}

/// No driver error is behind it: the reason is stashed so that the statement's error names it.
#[cold]
pub(crate) fn bare(what: &str) -> i64 {
    gravity_fn::stash_error(Box::new(gravity_fn::PgError::error(&format!("gravity: {what}")))); // alloc: Cold
    ERROR
}

crate::contract::host! {
    /// Called when the head has no room (the `appended` records counted first). The head word, or a status below zero.
    #[guard(ERROR)]
    pub unsafe fn agg_block(ctx: *mut Ctx, st: *mut u8, part: u64, appended: u64) -> i64 {
        let st = st as *mut AggState;
        let t = (*st).t.ptr();
        (*t).buffered += appended;
        let mut ap = T1::appender(t);
        if !ap.ensure(part as u32) {
            ap.finish();
            if let Err(e) = agg_flush(ctx, st) {
                return e;
            }
            ap = T1::appender(t);
            if !ap.ensure(part as u32) {
                return unsupported(UNSUPPORTED_SCRATCH);
            }
        }
        ap.finish();
        let head = *(*st).heads.ptr().add(part as usize);
        if (head as i64) <= 0 || head & HEAD_POS & 7 != 0 || part > (*st).pmask {
            return bare(&format!("agg_block: a head word that is no head: part {part} of {} (pbits {}), head {head:#x}, t {:p} heads {:p} table {:p}, T1 parts {} cap {} block_bytes {} nblocks {} next_block {} kind {} limit {}", (*st).pmask + 1, (*st).pbits, t, (*st).heads.ptr(), (*st).table.ptr(), (*t).parts(), (*t).cap, (*t).block_bytes, (*t).nblocks, (*t).next_block, (*t).kind, (*t).limit)); // alloc: Cold
        }
        head as i64
    }
}

pub(crate) unsafe fn locate(ctx: *mut Ctx, st: *mut AggState, keys: &[u64]) -> Result<*mut u8, i64> {
    let t = (*st).t.ptr();
    let pbits = (*st).pbits as u8;
    let hash = KeyHash::of(keys);
    if (*t).flags & T1_BYPASS != 0 {
        // a pair-collapse record goes to its group's partition, as the IR's image road and the drain route it
        let part = ((*t).route(keys, hash)).part(pbits as u32);
        return match T1::append_new(t, part, keys) {
            Some(r) => Ok(r),
            None => {
                agg_flush(ctx, st)?;
                T1::append_new(t, part, keys).ok_or(unsupported(UNSUPPORTED_SCRATCH))
            }
        };
    }
    if let Some(p) = T1::probe(t, keys, hash) {
        return Ok(p);
    }
    if (*t).flags & T1_EST != 0 && (*t).evictions >= EST_CONFIRM && 2 * (*t).len as u64 >= (*t).cap as u64 {
        if (*t).folds() {
            // the keys come in runs the table folds: the estimate is dropped, `observe` watches from here on
            (*t).flags &= !T1_EST;
            return locate(ctx, st, keys);
        }
        // confirmed by evictions: the table drained, the claim's row loop told (its bypass word), this record appended
        while !T1::drain(t) {
            agg_flush(ctx, st)?;
        }
        (*t).flags = ((*t).flags & !T1_EST) | T1_BYPASS;
        *((st as *mut u8).add(AGG_BYPASS_WORD) as *mut u64) = T1_BYPASS as u64;
        return locate(ctx, st, keys);
    }
    let home = (*t).home(hash);
    if !T1::evict(t, home) {
        agg_flush(ctx, st)?;
        return T1::probe(t, keys, hash).ok_or(unsupported(UNSUPPORTED_SCRATCH));
    }
    let r = T1::open_at_hashed(t, home, keys, hash);
    let size = (*(*st).layout.ptr()).size() as usize;
    // a record wider than the copy below stays in table mode
    if size <= 256 && (*t).flags & T1_EST == 0 && (*t).observe() && !hosted_layout(&*(*st).layout.ptr()) && !(*t).folds() {
        let mut tmp = [0u8; 256];
        core::ptr::copy_nonoverlapping(r, tmp.as_mut_ptr(), size);
        // the open is undone before the drain, since the record leaves as `tmp`: left open, its slot made the drain
        // miscount or append it twice
        core::ptr::write_bytes(r, 0, size);
        (*t).len -= 1;
        while !T1::drain(t) {
            agg_flush(ctx, st)?;
        }
        (*t).flags |= T1_BYPASS;
        let part = ((*t).route(keys, hash)).part(pbits as u32);
        let dst = match T1::reserve_for(t, part) {
            Some(d) => d,
            None => {
                agg_flush(ctx, st)?;
                T1::reserve_for(t, part).ok_or(unsupported(UNSUPPORTED_SCRATCH))?
            }
        };
        core::ptr::copy_nonoverlapping(tmp.as_ptr(), dst, size);
        return Ok(dst);
    }
    Ok(r)
}

/// A record merge's float overflow as the host's status.
pub(crate) fn o_status(_: gravity_abi::breaker::FloatOverflow) -> i64 {
    gravity_abi::breaker::FloatOverflow::STATUS
}

crate::contract::host! {
    /// The run's record located (its home pair, the occupant evicted; appended in the bypass) and the image `img` (a
    /// record of the layout) folded into it.
    #[guard(ERROR)]
    pub unsafe fn agg_miss(ctx: *mut Ctx, st: *mut u8, img: *const u8) -> i64 {
        let st = st as *mut AggState;
        let layout = &*(*st).layout.ptr();
        let src = Rec::at(img as *mut u8, layout);
        match locate(ctx, st, src.keys()) {
            Ok(p) => match Rec::at(p, layout).fold_newer(&src) {
                Ok(()) => 0,
                Err(o) => o_status(o),
            },
            Err(e) => e,
        }
    }
}

crate::contract::host! {
    /// `agg_miss` for the pointer front: the record's address when it landed in the table (the front caches it), 0
    /// when it went to a partition buffer (never cached), a status below zero on failure.
    #[guard(ERROR)]
    pub unsafe fn agg_miss_at(ctx: *mut Ctx, st: *mut u8, img: *const u8) -> i64 {
        let st = st as *mut AggState;
        let layout = &*(*st).layout.ptr();
        let src = Rec::at(img as *mut u8, layout);
        match locate(ctx, st, src.keys()) {
            Ok(p) => {
                if let Err(o) = Rec::at(p, layout).fold_newer(&src) {
                    return o_status(o);
                }
                let t = (*st).t.ptr();
                let (base, end) = ((*st).table.ptr() as usize, (*st).table.ptr() as usize + (*t).cap as usize * layout.size() as usize);
                if (*t).flags & T1_BYPASS == 0 && (base..end).contains(&(p as usize)) { p as i64 } else { 0 }
            }
            Err(e) => e,
        }
    }
}

crate::contract::host! {
    /// At a serial producer's end, or the section end through `agg_open`; a full pool is spilled.
    #[guard(ERROR)]
    pub unsafe fn agg_finish(ctx: *mut Ctx, st: *mut u8) -> i64 {
        let st = st as *mut AggState;
        while !T1::drain((*st).t.ptr()) {
            if let Err(e) = agg_flush(ctx, st) {
                return e;
            }
        }
        0
    }
}

crate::contract::host! {
    /// The seeded second fold: the records of consumed region `k` (a plain `HashAgg` table, a serial worker's T1 or
    /// the owner phase's regions) fold into this call's table by key: one probe per group of the seed and never a read
    /// of its rows. With `plain`, `st` is the plain fold's one record and every seed record folds into it.
    #[guard(ERROR)]
    pub unsafe fn agg_absorb(ctx: *mut Ctx, st: *mut u8, layout: *const RecordLayout, k: u64, plain: u64) -> i64 {
        let src = consumed(ctx, k as usize);
        if src.is_null() {
            return 0;
        }
        let layout = &*layout;
        let rec = layout.size() as usize;
        let fold = |r: Rec<'_>| -> Result<(), i64> {
            let dst = if plain != 0 { st } else { locate(ctx, st as *mut AggState, r.keys())? };
            Rec::at(dst, layout).fold(&r).map_err(o_status)
        };
        let mut r = Ok(());
        match table_kind(src) {
            TABLE_T1 => {
                let t = T1::view(src);
                for x in t.records() {
                    r = r.and_then(|_| fold(x));
                }
                for part in 0..t.parts() as u32 {
                    for b in t.chain(part) {
                        for i in 0..b.recs {
                            r = r.and_then(|_| fold(Rec::at(b.ptr.add(i * rec) as *mut u8, layout)));
                        }
                    }
                }
            }
            TABLE_OWNED => {
                // per owner the (offset, count) directory of its groups
                let o = Owned::view(src);
                for j in 0..o.nowners as usize {
                    let h = OwnerTop::view(o.owner(j));
                    let dir = o.owner(j).add(OWNERTOP_HDR) as *const u32;
                    for g in 0..h.worst as usize {
                        let (off, m) = (*dir.add(2 * g) as usize, *dir.add(2 * g + 1) as usize);
                        for i in 0..m {
                            r = r.and_then(|_| fold(Rec::at(o.owner(j).add(off + i * rec), layout)));
                        }
                    }
                }
            }
            _ => {
                for x in HashAgg::view(src).records() {
                    r = r.and_then(|_| fold(x));
                }
            }
        }
        match r {
            Ok(()) => 0,
            Err(e) => e,
        }
    }
}


/// `agg_cascade`'s descriptor (lowerv4 ops/agg/cascade.rs lays it on the stack): the header words, `2 * nparents`
/// words (each candidate parent's consumed region and the tag word its records carry), the key words' AND masks and OR
/// masks (`nkeys` each: the set's own tag; a NULL key's image words 0 and its flag set), then `nreps` slot indexes (a
/// NULL key's representative, cleared).
pub const CASCADE_NPARENTS: usize = 0;
pub const CASCADE_TAG_WORD: usize = 1;
pub const CASCADE_NREPS: usize = 2;
pub const CASCADE_HDR: usize = 3;

pub const fn cascade_desc_words(nparents: usize, nkeys: usize, nreps: usize) -> usize {
    CASCADE_HDR + 2 * nparents + 2 * nkeys + nreps
}

crate::contract::host! {
    /// The running claim's share of a cascaded grouping set's input: of the candidate parents the one holding the
    /// fewest records (all are sealed before this pipeline runs, so every claim reads the same one); each record of
    /// the parent's set in the claim's slices is copied, its keys rewritten under the masks and folded by key, as the
    /// owner phase merges. 0, or a status below zero. A parent no owner phase laid is `UNSUPPORTED_SCRATCH`, never a
    /// bare error.
    #[guard(ERROR)]
    pub unsafe fn agg_cascade(ctx: *mut Ctx, st: *mut u8, desc: *const u64) -> i64 {
        let st = st as *mut AggState;
        let layout = &*(*st).layout.ptr();
        let (np, tw, nreps) = (*desc.add(CASCADE_NPARENTS) as usize, *desc.add(CASCADE_TAG_WORD) as usize, *desc.add(CASCADE_NREPS) as usize);
        let nk = layout.nkeys();
        let parents = core::slice::from_raw_parts(desc.add(CASCADE_HDR), 2 * np);
        let and = core::slice::from_raw_parts(desc.add(CASCADE_HDR + 2 * np), nk);
        let or = core::slice::from_raw_parts(desc.add(CASCADE_HDR + 2 * np + nk), nk);
        let reps = core::slice::from_raw_parts(desc.add(CASCADE_HDR + 2 * np + 2 * nk), nreps);
        if tw >= nk {
            return bare("agg_cascade: a tag word past the record's keys");
        }
        let mut best: Option<(&Owned, u64, usize)> = None;
        for p in parents.chunks_exact(2) {
            let r = consumed(ctx, p[0] as usize);
            if r.is_null() || table_kind(r) != TABLE_OWNED || Owned::view(r).batched() {
                return unsupported(UNSUPPORTED_SCRATCH);
            }
            let o = Owned::view(r);
            let n = crate::table::emit::run_records(o);
            if best.is_none_or(|b| n < b.2) {
                best = Some((o, p[1], n));
            }
        }
        let Some((o, ptag, _)) = best else { return 0 };
        let size = layout.size() as usize;
        let mut stack = [0u64; 64];
        let buf = if size <= 8 * stack.len() { stack.as_mut_ptr() as *mut u8 } else { crate::util::scratch(ctx, size) };
        if buf.is_null() {
            return unsupported(UNSUPPORTED_SCRATCH);
        }
        // the parent emits them too, and other sets are folded from it meanwhile
        let sided = |k: &SlotKind| matches!(k, SlotKind::SumNumDyn | SlotKind::AvgNumDyn);
        let any_sided = layout.slot_kinds().iter().any(sided);
        let mut r = Ok(());
        crate::table::emit::claim_records(ctx, o, size, &mut |base, off, m| {
            for i in 0..m {
                if r.is_err() {
                    return;
                }
                let src = base.add(off + i * size);
                if *(src as *const u64).add(tw) != ptag {
                    continue;
                }
                core::ptr::copy_nonoverlapping(src, buf, size);
                let w = buf as *mut u64;
                for k in 0..nk {
                    *w.add(k) = (*w.add(k) & and[k]) | or[k];
                }
                for &j in reps {
                    let j = j as usize;
                    *(buf.add(layout.slot_off(j) as usize) as *mut u64) = if layout.mincode(j) { gravity_abi::breaker::MINCODE_NONE } else { 0 };
                    if layout.has_validity() {
                        let (b, sh) = layout.valid_bit(j);
                        *buf.add(b) &= !(1u8 << sh);
                    }
                }
                let rec = Rec::at(buf, layout);
                for (j, _) in layout.slot_kinds().iter().enumerate().filter(|(_, k)| any_sided && sided(k)) {
                    let images = T1::img_words((*st).t.ptr());
                    let node = |need| gravity_abi::breaker::img_bump(images, need, |bytes| gravity_abi::program::pin(ctx, bytes));
                    if !rec.borrow_num_sides(j, node) {
                        pin_refused(size_of::<gravity_abi::breaker::NumNode>());
                        r = Err(gravity_abi::status::raised(gravity_abi::status::raise::bit(gravity_abi::status::raise::HOST)));
                        return;
                    }
                }
                r = locate(ctx, st, rec.keys()).and_then(|d| Rec::at(d, layout).fold(&rec).map_err(o_status));
            }
        });
        match r {
            Ok(()) => 0,
            Err(e) => e,
        }
    }
}


/// The two-pass first pass's claim state (`agg_block` is its block): the bare T1's `AggState`, the floor's bound, the
/// IR's append count since the last `agg_block`, which has to lie inside the struct, and the floor's words in the
/// claim's arena.
#[repr(C)]
pub struct Pass1State {
    pub agg: AggState,
    pub bound: i64,
    pub floor_n: u64,
    pub floor_len: u64,
    pub floor_worst: u64,
    pub app: u64,
    /// The top's tie order on the key is descending: the floor keeps the claim's `n` largest keys.
    pub desc: u64,
    /// The key's words order unsigned (bool, "char", oid, xid8, pg_lsn), else signed.
    pub unsigned: u64,
    /// The statement's shared floor (`PASS1_SHARED_*` words), 0 when there is none.
    pub shared: u64,
    /// The floor's `floor_n` words, drawn from the claim's arena at `pass1_open`, not the stack: a top of 1,000,000
    /// takes 8 MB.
    pub floor: u64,
}

/// `pass1_open`'s order word.
pub const PASS1_DESC: u64 = 1;
pub const PASS1_UNSIGNED: u64 = 2;

/// The shared floor's words (exec ops/sort/topn/proto.rs lays them zeroed per execution): a lock word (0 free), the
/// keys it holds, their `n`-th best once it holds `n`, then its keys in the top's tie order, best first, and `n` words
/// a merge writes before it copies them back.
pub const PASS1_SHARED_LOCK: usize = 0;
pub const PASS1_SHARED_LEN: usize = 1;
pub const PASS1_SHARED_BOUND: usize = 2;
pub const PASS1_SHARED_KEYS: usize = 3;

pub const fn pass1_shared_words(n: u64) -> usize {
    PASS1_SHARED_KEYS + 2 * n as usize
}

pub const PASS1_STATE_BYTES: u32 = size_of::<Pass1State>() as u32;
pub const PASS1_BOUND: i32 = core::mem::offset_of!(Pass1State, bound) as i32;
pub const PASS1_APP: i32 = core::mem::offset_of!(Pass1State, app) as i32;
static BARE_LAYOUT: RecordLayout = crate::ops::sort::topn::t3::BARE;

crate::contract::host! {
    /// The bare table in the append mode at the declared bits, the floor empty (`order`: `PASS1_*`; `shared`: the
    /// statement's shared floor or 0).
    #[guard(ERROR)]
    pub unsafe fn pass1_open(ctx: *mut Ctx, st: *mut u8, bits: u64, n: u64, order: u64, shared: u64) -> i64 {
        let st = st as *mut Pass1State;
        let rec = BARE_LAYOUT.size() as u64;
        let own = partial(ctx);
        let (reserve, floor, laid, cut) = if (*(own as *const T1)).cap == 0 { gravity_abi::program::region_reserve_laid(ctx) } else { (0, false, false, 0) };
        // drawn before the bare table takes its region
        let floor_keys = if n == 0 { core::ptr::null_mut() } else { gravity_abi::ctx::arena_alloc(ctx, 8 * n as usize) };
        if n > 0 && floor_keys.is_null() {
            return unsupported(UNSUPPORTED_SCRATCH);
        }
        let pbits = fold_bits(ctx, bits, false, 0, rec, open_cut(reserve, laid, cut));
        let t = if laid { T1::at_laid(own, &BARE_LAYOUT, pbits, t1_default_bytes(), t1_default_bytes(), SHARE, reserve, true) } else { T1::at(own, &BARE_LAYOUT, pbits, t1_default_bytes(), SHARE) } as *mut T1;
        // never compacted: the bare table counts by observation (a key's records are its sightings), and a fold of
        // same-key records would lose a second sighting. A full pool spills instead, past what a started-small region
        // grows in place
        (*t).flags |= T1_BYPASS | gravity_abi::breaker::T1_NOFOLD;
        if laid && floor && (*t).flags & gravity_abi::breaker::T1_RESERVED != 0 {
            (*t).flags |= gravity_abi::breaker::T1_FLOOR | gravity_abi::breaker::T1_GROWS;
        }
        let base = t as *mut u8;
        (*st).agg = AggState { t: word(t), heads: word(base.add(T1_HDR) as *mut u64), table: word(base.add((*t).table_off as usize)), mask: (*t).cap as u64 - 1, thresh: rec << HEAD_LEFT, delta: rec.wrapping_sub(rec << HEAD_LEFT), pmask: (1u64 << pbits) - 1, pbits: pbits as u64, layout: word(&BARE_LAYOUT as *const RecordLayout), arena_cur: word(T1::img_words(t) as *mut u8), arena_end: word(t as *mut u8), arena_chunk: IMG_BY_REF };
        (*st).desc = (order & PASS1_DESC != 0) as u64;
        (*st).unsigned = (order & PASS1_UNSIGNED != 0) as u64;
        (*st).floor_n = n;
        (*st).floor_len = 0;
        (*st).floor_worst = 0;
        (*st).app = 0;
        (*st).shared = shared;
        (*st).floor = floor_keys as u64;
        (*st).bound = tighter(st, empty_bound(st));
        0
    }
}

/// # Safety
/// `(*st).shared` is the statement's shared floor (not 0) of `floor_n` keys.
unsafe fn shared_word<'a>(st: *mut Pass1State, i: usize) -> &'a core::sync::atomic::AtomicU64 {
    &*((*st).shared as *const core::sync::atomic::AtomicU64).add(i)
}

/// Once it holds `n` keys: `n` distinct keys of the statement rank at or before it, so a key of one row that ranks
/// after it is never among the top's `n` groups.
unsafe fn shared_bound(st: *mut Pass1State) -> Option<i64> {
    use core::sync::atomic::Ordering::Acquire;
    if (*st).shared == 0 || shared_word(st, PASS1_SHARED_LEN).load(Acquire) != (*st).floor_n {
        return None;
    }
    Some(shared_word(st, PASS1_SHARED_BOUND).load(Acquire) as i64)
}

/// `own` or the shared floor's bound, whichever ranks first.
unsafe fn tighter(st: *mut Pass1State, own: i64) -> i64 {
    match shared_bound(st) {
        Some(b) if worse(st, own, b) => b,
        _ => own,
    }
}

/// Under the shared floor's lock it becomes the `n` best distinct keys of both, and the claim's floor keeps (best
/// first) only its keys that entered, the ones the claim appends once more; their count. A key that did not enter
/// ranks after `n` distinct keys, or is a shared key already (two sightings). Without a shared floor the claim keeps
/// its whole floor.
unsafe fn shared_merge(st: *mut Pass1State) -> usize {
    use core::sync::atomic::Ordering::{Acquire, Relaxed, Release};
    let (n, len) = ((*st).floor_n as usize, (*st).floor_len as usize);
    if (*st).shared == 0 || len == 0 {
        return len;
    }
    let f = floor_of(st);
    // none of the claim's keys enters: no lock taken
    if shared_bound(st).is_some_and(|b| !worse(st, b, f[0])) {
        return 0;
    }
    let lock = shared_word(st, PASS1_SHARED_LOCK);
    while lock.compare_exchange_weak(0, 1, Acquire, Relaxed).is_err() {
        core::hint::spin_loop();
    }
    let slen = shared_word(st, PASS1_SHARED_LEN).load(Relaxed) as usize;
    let key = |i: usize| shared_word(st, PASS1_SHARED_KEYS + i).load(Relaxed) as i64;
    let out = |o: usize, k: i64| shared_word(st, PASS1_SHARED_KEYS + n + o).store(k as u64, Relaxed);
    let (mut i, mut j, mut o, mut kept) = (0, 0, 0, 0);
    while o < n && (i < slen || j < len) {
        // the claim's key next when the shared one ranks after it (or the shared ones ran out); an equal key once, as
        // shared
        if j < len && (i >= slen || worse(st, key(i), f[j])) {
            let k = f[j];
            f[kept] = k; // kept <= j: the keys not yet read stay where they are
            out(o, k);
            kept += 1;
            j += 1;
        } else {
            if j < len && key(i) == f[j] {
                j += 1;
            }
            out(o, key(i));
            i += 1;
        }
        o += 1;
    }
    if kept > 0 {
        for x in 0..o {
            shared_word(st, PASS1_SHARED_KEYS + x).store(shared_word(st, PASS1_SHARED_KEYS + n + x).load(Relaxed), Relaxed);
        }
        if o == n {
            shared_word(st, PASS1_SHARED_BOUND).store(key(n - 1) as u64, Release);
        }
        shared_word(st, PASS1_SHARED_LEN).store(o as u64, Release);
    }
    lock.store(0, Release);
    kept
}

unsafe fn floor_of<'a>(st: *mut Pass1State) -> &'a mut [i64] {
    core::slice::from_raw_parts_mut((*st).floor as *mut i64, (*st).floor_len as usize)
}

/// While the floor is not full every key is at or under it (the IR offers `k <= bound`, descending `k >= bound`).
unsafe fn empty_bound(st: *mut Pass1State) -> i64 {
    match ((*st).desc != 0, (*st).unsigned != 0) {
        (false, false) => i64::MAX,
        (true, false) => i64::MIN,
        (false, true) => u64::MAX as i64,
        (true, true) => 0,
    }
}

unsafe fn worse(st: *mut Pass1State, a: i64, b: i64) -> bool {
    let after = if (*st).unsigned != 0 { (a as u64) > (b as u64) } else { a > b };
    let before = if (*st).unsigned != 0 { (a as u64) < (b as u64) } else { a < b };
    if (*st).desc != 0 { before } else { after }
}

crate::contract::host! {
    /// For a key the IR found at or under the bound: into the floor, the worst replaced once it is full, the bound
    /// back into the state. The floor is kept in the tie order, best first, so an offer costs O(log n) compares and
    /// one shift (a scan took 681 ms for n = 1000 where n = 10 took 11).
    pub unsafe fn pass1_floor(_ctx: *mut Ctx, st: *mut u8, k: u64) -> i64 {
        let st = st as *mut Pass1State;
        let k = k as i64;
        let (len, n) = ((*st).floor_len as usize, (*st).floor_n as usize);
        // SAFETY: `floor` is the claim's `floor_n` words (`pass1_open` drew them from the arena)
        let floor = core::slice::from_raw_parts_mut((*st).floor as *mut i64, n);
        let at = floor[..len].partition_point(|&e| worse(st, k, e));
        if (at >= len || floor[at] != k) && at < n {
            let end = if len < n { len } else { n - 1 };
            floor.copy_within(at..end, at + 1);
            floor[at] = k;
            if len < n {
                (*st).floor_len += 1;
            }
            (*st).floor_worst = (*st).floor_len - 1;
        }
        (*st).bound = tighter(st, if (*st).floor_len < (*st).floor_n { empty_bound(st) } else { floor[n - 1] });
        0
    }
}

crate::contract::host! {
    /// The floor's keys are appended once more (the dup rule exports them) and the table drained. With a shared floor
    /// only the keys that entered it: every claim appending its own `n` made pass 2's admitted set about `n` times the
    /// claims (51,104 keys for a top of 100 over 511).
    #[guard(ERROR)]
    pub unsafe fn pass1_close(ctx: *mut Ctx, st: *mut u8) -> i64 {
        let st = st as *mut Pass1State;
        let agg = &mut (*st).agg as *mut AggState;
        let t = (*agg).t.ptr();
        let pbits = (*agg).pbits as u8;
        let floor = (*st).floor as *mut i64;
        let mut ap = T1::appender(t);
        for i in 0..shared_merge(st) {
            let k = *floor.add(i) as u64;
            let part = KeyHash::of(&[k]).part(pbits as u32);
            let mut w = ap.reserve(part);
            if w.is_none() {
                ap.finish();
                if let Err(e) = agg_flush(ctx, agg) {
                    return e;
                }
                ap = T1::appender(t);
                w = ap.reserve(part);
            }
            match w {
                Some(w) => *(w as *mut u64) = k,
                None => return unsupported(UNSUPPORTED_SCRATCH),
            }
        }
        ap.finish();
        (*st).floor_len = 0;
        (*st).floor_worst = 0;
        (*st).bound = empty_bound(st);
        while !T1::drain(t) {
            if let Err(e) = agg_flush(ctx, agg) {
                return e;
            }
        }
        0
    }
}

#[cfg(test)]
mod d1392_pin_refused_tests {
    use super::*;

    /// ERRCODE_OUT_OF_MEMORY is MAKE_SQLSTATE('5','3','2','0','0') = 8389.
    #[test]
    fn a_refused_image_pin_names_out_of_memory() {
        let mut program = Box::new(gravity_abi::ProgramBlock::NONE); // alloc: Cold
        let mut ctx = vec![0u64; gravity_abi::ctx::ctx_size(1) / 8]; // alloc: Cold
        // SAFETY: the words are a ctx image; `program` outlives every use.
        unsafe { (*(ctx.as_mut_ptr() as *mut Ctx)).program = &mut *program };
        drop(gravity_fn::take_error());
        let text = b"MAIL";
        // SAFETY: a bound ctx; `text` 4 readable bytes.
        let r = unsafe { agg_image_pin(ctx.as_mut_ptr() as *mut Ctx, text.as_ptr(), text.len() as u64) };
        assert_eq!(r, 0, "no room: the image host's failure");
        let e = gravity_fn::take_error().expect("a refused pin stashes its error for the HOST raise");
        assert_eq!((e.message(), e.sqlstate().0), ("out of memory", 8389));
        assert_eq!(e.detail(), Some("Failed on request of size 8 in a Gravity pinned region (the statement's pinned pool is full)."));
    }
}

#[cfg(test)]
mod pass1_floor_order_tests {
    use super::*;

    /// The floor after offering `keys` under `order` (`PASS1_*`): its keys sorted, and the bound.
    fn floor(order: u64, n: usize, keys: &[u64]) -> (Vec<u64>, i64) {
        let mut buf = vec![0u64; size_of::<Pass1State>() / 8 + n]; // alloc: Cold
        let st = buf.as_mut_ptr() as *mut Pass1State;
        // SAFETY: `buf` holds the state and its `n` floor words (the claim arena's, as `pass1_open` draws them); pass1_floor
        // reads no ctx.
        unsafe {
            (*st).floor = buf.as_mut_ptr().add(size_of::<Pass1State>() / 8) as u64;
            (*st).desc = (order & PASS1_DESC != 0) as u64;
            (*st).unsigned = (order & PASS1_UNSIGNED != 0) as u64;
            (*st).floor_n = n as u64;
            (*st).bound = empty_bound(st);
            for &k in keys {
                let b = (*st).bound;
                let under = match ((*st).desc != 0, (*st).unsigned != 0) {
                    (false, false) => k as i64 <= b,
                    (true, false) => k as i64 >= b,
                    (false, true) => k <= b as u64,
                    (true, true) => k >= b as u64,
                };
                if under {
                    pass1_floor(core::ptr::null_mut(), st as *mut u8, k);
                }
            }
            let mut f: Vec<u64> = floor_of(st).iter().map(|&k| k as u64).collect(); // alloc: Cold
            f.sort_unstable();
            (f, (*st).bound)
        }
    }

    /// An oid or xid8 past 2^63 / 2^31 sign-extended is a large unsigned word, never a small signed one.
    #[test]
    fn the_floor_orders_words_as_the_key_type_does() {
        let keys = [5u64, u64::MAX - 1, 3, 1u64 << 63, 1, 7];
        assert_eq!(floor(0, 2, &keys), (vec![1u64 << 63, u64::MAX - 1], -2)); // alloc: Cold
        assert_eq!(floor(PASS1_DESC, 2, &keys), (vec![5, 7], 5)); // alloc: Cold
        assert_eq!(floor(PASS1_UNSIGNED, 2, &keys), (vec![1, 3], 3)); // alloc: Cold
        assert_eq!(floor(PASS1_UNSIGNED | PASS1_DESC, 2, &keys), (vec![1u64 << 63, u64::MAX - 1], (1u64 << 63) as i64)); // alloc: Cold
        assert_eq!(floor(PASS1_UNSIGNED, 8, &[9, 2]).1, u64::MAX as i64);
        assert_eq!(floor(PASS1_UNSIGNED | PASS1_DESC, 8, &[9, 2]).1, 0);
    }

    /// Any offer sequence: repeats offered again across runs, keys equal to the bound, every order.
    #[test]
    fn the_floor_keeps_the_n_best_distinct_keys() {
        let mut x = 0x9e37_79b9_7f4a_7c15u64;
        let keys: Vec<u64> = (0..5000).map(|_| { x ^= x << 13; x ^= x >> 7; x ^= x << 17; x % 900 }).collect(); // alloc: Cold
        for (order, n) in [(0, 1), (0, 37), (PASS1_DESC, 37), (PASS1_UNSIGNED, 64), (PASS1_DESC, 899), (0, 1000)] {
            let mut want: Vec<u64> = keys.clone(); // alloc: Cold
            want.sort_unstable();
            want.dedup();
            if order & PASS1_DESC != 0 {
                want.reverse();
            }
            want.truncate(n);
            let bound = if want.len() == n { *want.last().unwrap() as i64 } else { floor(order, n, &[]).1 };
            want.sort_unstable();
            assert_eq!(floor(order, n, &keys), (want, bound), "order {order} n {n}");
        }
    }
}

#[cfg(test)]
mod d3157_shared_floor_tests {
    use super::*;

    /// One claim of the bare pass 1 over `rows` (a run per row) beside the shared floor `shared` (0: none), as the IR
    /// and the hosts run it. Each row's key is sighted once, and each floor key the claim keeps once more: `sighted`
    /// counts them.
    fn claim(order: u64, n: usize, rows: &[u64], shared: u64, sighted: &mut std::collections::BTreeMap<u64, u32>) -> usize {
        let mut buf = vec![0u64; size_of::<Pass1State>() / 8 + n]; // alloc: Cold
        let st = buf.as_mut_ptr() as *mut Pass1State;
        // SAFETY: `buf` holds the state and its `n` floor words (the claim arena's, as `pass1_open` draws them); `shared` is
        // a zeroed shared floor of `n` keys or 0; the floor hosts read no ctx.
        unsafe {
            (*st).floor = buf.as_mut_ptr().add(size_of::<Pass1State>() / 8) as u64;
            (*st).desc = (order & PASS1_DESC != 0) as u64;
            (*st).unsigned = (order & PASS1_UNSIGNED != 0) as u64;
            (*st).floor_n = n as u64;
            (*st).shared = shared;
            (*st).bound = tighter(st, empty_bound(st));
            for &k in rows {
                *sighted.entry(k).or_default() += 1;
                let b = (*st).bound;
                let under = match ((*st).desc != 0, (*st).unsigned != 0) {
                    (false, false) => k as i64 <= b,
                    (true, false) => k as i64 >= b,
                    (false, true) => k <= b as u64,
                    (true, true) => k >= b as u64,
                };
                if under {
                    pass1_floor(core::ptr::null_mut(), st as *mut u8, k);
                }
            }
            let kept = shared_merge(st);
            for &k in &floor_of(st)[..kept] {
                *sighted.entry(k as u64).or_default() += 1;
            }
            kept
        }
    }

    /// Count descending, then the key in the tie order.
    fn top(order: u64, n: usize, counts: &std::collections::BTreeMap<u64, u32>) -> Vec<u64> {
        let rank = |k: u64| if order & PASS1_UNSIGNED != 0 { k as i128 } else { k as i64 as i128 };
        let mut all: Vec<(u32, u64)> = counts.iter().map(|(&k, &c)| (c, k)).collect(); // alloc: Cold
        all.sort_by(|a, b| b.0.cmp(&a.0).then(if order & PASS1_DESC != 0 { rank(b.1).cmp(&rank(a.1)) } else { rank(a.1).cmp(&rank(b.1)) }));
        all.into_iter().take(n).map(|(_, k)| k).collect() // alloc: Cold
    }

    /// For every order and every mix of one-row and repeated keys; and far fewer floor keys are appended once the
    /// claims are many.
    #[test]
    fn a_shared_floor_admits_the_top_and_appends_few_keys() {
        let mut x = 0x2545_f491_4f6c_dd1du64;
        let mut rnd = move || {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            x
        };
        for (order, n, domain) in [(0, 1, 1u64 << 40), (0, 10, 1 << 40), (PASS1_DESC, 10, 1 << 40), (PASS1_UNSIGNED, 37, u64::MAX), (PASS1_UNSIGNED | PASS1_DESC, 37, u64::MAX), (0, 100, 5000), (PASS1_DESC, 7, 300)] {
            let claims: Vec<Vec<u64>> = (0..200).map(|_| (0..400).map(|_| rnd() % domain).map(|k| if order & PASS1_UNSIGNED != 0 { k } else { k.wrapping_sub(domain / 2) }).collect()).collect(); // alloc: Cold
            let mut words = vec![0u64; pass1_shared_words(n as u64)]; // alloc: Cold
            let (mut own, mut shared) = (std::collections::BTreeMap::new(), std::collections::BTreeMap::new());
            let (mut own_kept, mut shared_kept) = (0, 0);
            for c in &claims {
                own_kept += claim(order, n, c, 0, &mut own);
                shared_kept += claim(order, n, c, words.as_mut_ptr() as u64, &mut shared);
            }
            let rows: std::collections::BTreeMap<u64, u32> = claims.iter().flatten().fold(Default::default(), |mut m, &k| {
                *m.entry(k).or_default() += 1;
                m
            });
            for (name, sighted) in [("own", &own), ("shared", &shared)] {
                for k in top(order, n, &rows) {
                    assert!(sighted.get(&k).copied().unwrap_or(0) >= 2, "{name} floors: top key {k} not admitted (order {order} n {n})");
                }
            }
            assert_eq!(own_kept, claims.len() * n, "the own floors append n a claim");
            assert!(shared_kept * 3 < own_kept, "order {order} n {n}: the shared floor appended {shared_kept} of {own_kept}");
            let mut best: Vec<u64> = rows.keys().copied().collect(); // alloc: Cold
            let rank = |k: &u64| if order & PASS1_UNSIGNED != 0 { *k as i128 } else { *k as i64 as i128 };
            best.sort_by_key(rank);
            if order & PASS1_DESC != 0 {
                best.reverse();
            }
            best.truncate(n);
            assert_eq!(&words[PASS1_SHARED_KEYS..PASS1_SHARED_KEYS + n], &best[..], "order {order} n {n}");
            assert_eq!((words[PASS1_SHARED_LOCK], words[PASS1_SHARED_LEN], words[PASS1_SHARED_BOUND]), (0, n as u64, best[n - 1]));
        }
    }
}

#[cfg(test)]
mod laid_cut_tests {
    use super::*;

    /// At a 13.5 MB worker share the reservation's 2 GB cut opened 8 times the partitions. A share past the answer's 4
    /// GiB saturation opens what the unsaturated one does.
    #[test]
    fn a_laid_region_is_cut_by_its_share() {
        let reserve = 2_056_486_912u64;
        for (width, groups, rec) in [(16u16, 0u64, 48u64), (4, 600_000, 48), (1, 5_000_000, 64)] {
            for share in [13_500_416u64, 64 << 20, 6 << 30] {
                let carried = gravity_abi::program::reserve_answer(gravity_abi::program::reserve_share_word(share)).3;
                let laid = cut_bits(11, laid_cut(reserve, carried), width, false, groups, rec);
                assert_eq!(laid, cut_bits(11, share, width, false, groups, rec), "width {width} share {share}: the committed road's bits");
            }
            assert_eq!(cut_bits(11, laid_cut(reserve, 0), width, false, groups, rec), cut_bits(11, reserve, width, false, groups, rec));
        }
        let (share, wide) = (13_500_416u64, 16u16);
        assert!(cut_bits(11, share, wide, false, 0, 48) < cut_bits(11, reserve, wide, false, 0, 48), "the share opens fewer partitions than the reservation");
    }

    /// Six partials at 1,024 partitions and two at 128 and 64 made the owner phase, reading every partial at the most,
    /// read past their head words. Below the wide width a smaller limit can open more instead.
    #[test]
    fn a_share_opened_smaller_is_cut_by_its_sections_share() {
        let share = 56_784_384u64;
        let carried = gravity_abi::program::reserve_answer(gravity_abi::program::reserve_share_word(share)).3;
        for (width, groups, rec, bits) in [(8u16, 0u64, 48u64, 10u64), (16, 0, 32, 11), (4, 600_000, 48, 11), (2, 5_000_000, 64, 9)] {
            let section = cut_bits(bits, share, width, false, groups, rec);
            assert_eq!(cut_bits(bits, open_cut(0, false, carried), width, false, groups, rec), section, "width {width}: the section's bits");
        }
        assert_eq!(open_cut(0, false, 0), 0, "no share carried: the table's limit");
        assert_eq!(open_cut(1 << 30, true, share), laid_cut(1 << 30, share), "a laid region: D3809's cut");
        for smaller in [7_094_272u64, 1_773_568] {
            assert!(cut_bits(10, smaller, 8, false, 0, 48) < cut_bits(10, share, 8, false, 0, 48), "cut by its own limit {smaller}, it opened fewer");
        }
    }
}
