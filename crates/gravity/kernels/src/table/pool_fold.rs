use crate::host_abi::*;
use gravity_abi::PtrWord;

/// A flush without a file: the table drains into the pool, which grows or folds by key, until a quarter of it is
/// free; past that `T1_NOFOLD`. A large floor folds before each doubling, and skips it where it freed three eighths.
pub(super) unsafe fn folded_in_memory(ctx: *mut Ctx, st: *mut AggState) -> Result<bool, i64> {
    use gravity_abi::breaker::{T1_FLOOR, T1_FOLD_FIRST, T1_NOFOLD};
    use gravity_fn::arena::AVec;
    let (t, layout) = ((*st).t.ptr(), &*(*st).layout.ptr());
    // a never-compacted table that started small still grows its pool in place first
    let nofold = (*t).flags & (T1_NOFOLD | gravity_abi::breaker::T1_GROWS) == T1_NOFOLD;
    let folds = folds_by_key(t, layout);
    let held = (*t).held_blocks() != 0;
    let floor =
        held || (*t).flags & (T1_HOLD | T1_FLOOR) == T1_FLOOR && !nofold && (*t).buffered != 0;
    let large = |t: *mut T1| {
        folds
            && (held || (*t).pool_growth() != 0)
            && (*t).nblocks as u64 * (*t).block_bytes as u64 >= T1_FOLD_FIRST
    };
    if floor && !large(t) && floor_grown(ctx, t, &large) {
        return Ok(true);
    }
    let mut first = floor && large(t);
    if !folds {
        return Ok(false);
    }
    let a = fold_scratch(ctx, t, layout);
    let mut map = AVec::<u32>::new();
    map.resize(&a, (*t).nblocks as usize, 0).map_err(refused)?;
    loop {
        let drained = T1::drain(t);
        let before = (*t).next_block;
        let whole = compacted(t, layout, &a, &mut map, (*t).nblocks.ilog2() as usize)?;
        if first {
            if whole
                && 8 * ((*t).nblocks - (*t).next_block) as u64 >= 3 * (*t).nblocks as u64
                && T1::drain(t)
            {
                crate::table::img_reclaim::reclaim(t, &a).map_err(refused)?;
                return Ok(true);
            }
            if floor_grown(ctx, t, &|_| false) {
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

/// Not a held table's, a hosted state's or a float slot's.
unsafe fn folds_by_key(t: *const T1, layout: &RecordLayout) -> bool {
    use gravity_abi::breaker::T1_NOFOLD;
    let raises = |k: SlotKind| {
        matches!(
            k,
            SlotKind::SumF64 | SlotKind::SumF32 | SlotKind::F64Accum | SlotKind::AggState
        )
    };
    (*t).flags & (T1_HOLD | T1_NOFOLD) == 0
        && (*t).buffered != 0
        && !layout.slot_kinds().iter().any(|&k| raises(k))
}

unsafe fn fold_scratch(
    ctx: *mut Ctx,
    t: *mut T1,
    layout: &RecordLayout,
) -> gravity_fn::arena::OpArena {
    use gravity_fn::arena::{Kind, OpArena};
    // the map, the index (at most four slots a record of the longest chain) and the reclaim's
    let recs = (*t).nblocks as usize
        * (gravity_abi::breaker::BLOCK_BYTES as usize / (layout.size() as usize).max(1));
    let most = 4 * (*t).nblocks as usize + 16 * recs + crate::table::img_reclaim::scratch_bound(t);
    let owner = match most >= gravity_abi::program::ARENA_SCRATCH_MIN {
        true => OpArena::own_owner_kind(ctx),
        false => None,
    };
    let (o, k) = owner.map_or((None, Kind::HashAgg), |(o, k)| (Some(o), k));
    OpArena::scratch_of(o, k)
}

fn refused(r: gravity_fn::arena::Refused) -> i64 {
    crate::ops::agg::trans::entries::failed(crate::ops::agg::trans::entries::out_of_memory(
        r.bytes as usize,
    ))
}

unsafe fn compacted(
    t: *mut T1,
    layout: &RecordLayout,
    a: &gravity_fn::arena::OpArena,
    map: &mut gravity_fn::arena::AVec<u32>,
    from: usize,
) -> Result<bool, i64> {
    let mut index = gravity_fn::arena::AVec::<u32>::new();
    index
        .resize(a, (2 * (*t).longest_chain()).max(2).next_power_of_two(), 0)
        .map_err(refused)?;
    let (_, whole) = T1::compact(
        t,
        index.as_mut_slice(a),
        map.as_mut_slice(a),
        3,
        from,
        &mut |into, from| {
            Rec::at(into, layout)
                .fold_newer(&Rec::at(from as *mut u8, layout))
                .is_ok()
        },
    );
    // the newest carve back: the map's growth extends it in place
    index.release(a);
    Ok(whole)
}

/// At a worker's last claim: what its pool keeps twice, the owners' region would hold twice more.
pub(super) unsafe fn folded_at_end(ctx: *mut Ctx, st: *mut AggState) -> Result<(), i64> {
    use gravity_abi::breaker::{T1_FLOOR, T1_FOLD_FIRST};
    let (t, layout) = ((*st).t.ptr(), &*(*st).layout.ptr());
    if (*ctx).claim.hi != u64::MAX
        || (*t).flags & T1_FLOOR == 0
        || 2 * (*t).buffered * (layout.size() as u64) < T1_FOLD_FIRST
        || !folds_by_key(t, layout)
    {
        return Ok(());
    }
    let a = fold_scratch(ctx, t, layout);
    let mut map = gravity_fn::arena::AVec::<u32>::new();
    map.resize(&a, (*t).nblocks as usize, 0).map_err(refused)?;
    compacted(t, layout, &a, &mut map, (*t).parts() / 2).map(|_| ())
}

unsafe fn floor_grown(ctx: *mut Ctx, t: *mut T1, large: &dyn Fn(*mut T1) -> bool) -> bool {
    loop {
        let drained = T1::drain(t);
        if drained && 4 * ((*t).nblocks - (*t).next_block) >= (*t).nblocks {
            return true;
        }
        if large(t) || !pool_grown(ctx, t) {
            return false;
        }
    }
}

/// By the blocks held back, then by a draw.
unsafe fn pool_grown(ctx: *mut Ctx, t: *mut T1) -> bool {
    let held = T1::open_held(t);
    let need = (*t).pool_growth();
    if held || need == 0 || gravity_abi::program::region_commit(ctx, need) != need {
        return held;
    }
    let grown = T1::grow_pool(t, need);
    debug_assert!(
        grown,
        "a drawn growth fits the reservation the table was laid in"
    );
    grown
}
