//! The entries of a memoize cache: made, found, evicted (nodeMemoize.c).

use super::*;

impl<'mcx> MemoizeState<'mcx> {
    pub(super) fn lru_unlink(&mut self, ix: u32) {
        let (prev, next) = {
            let e = self.entries[ix as usize].as_ref().expect("live entry");
            (e.lru_prev, e.lru_next)
        };
        match prev {
            INVALID => self.lru_head = next,
            p => {
                self.entries[p as usize]
                    .as_mut()
                    .expect("live entry")
                    .lru_next = next
            }
        }
        match next {
            INVALID => self.lru_tail = prev,
            n => {
                self.entries[n as usize]
                    .as_mut()
                    .expect("live entry")
                    .lru_prev = prev
            }
        }
    }

    pub(super) fn lru_push_tail(&mut self, ix: u32) {
        let old_tail = self.lru_tail;
        {
            let e = self.entries[ix as usize].as_mut().expect("live entry");
            e.lru_prev = old_tail;
            e.lru_next = INVALID;
        }
        match old_tail {
            INVALID => self.lru_head = ix,
            t => {
                self.entries[t as usize]
                    .as_mut()
                    .expect("live entry")
                    .lru_next = ix
            }
        }
        self.lru_tail = ix;
    }

    pub(super) fn lru_move_tail(&mut self, ix: u32) {
        if self.lru_tail != ix {
            self.lru_unlink(ix);
            self.lru_push_tail(ix);
        }
    }
}

// SAFETY (all image helpers): images live in the table context until freed
// here or reset. size must equal the exact alloc layout (t_len, or
// TUPLE_PREFIX + t_len): the Aset is exact-accounting.
pub(super) unsafe fn free_image(mcx: Mcx<'_>, base: NonNull<u8>, size: usize) {
    unsafe { mcx.deallocate(base, Layout::from_size_align_unchecked(size, 8)) };
}

#[inline]
pub(super) unsafe fn tuple_of(node: NonNull<u8>) -> NonNull<MinimalTupleData> {
    unsafe { NonNull::new_unchecked(node.as_ptr().add(TUPLE_PREFIX)).cast() }
}

#[inline]
pub(super) unsafe fn next_of(node: NonNull<u8>) -> Option<NonNull<u8>> {
    unsafe { NonNull::new(node.as_ptr().cast::<*mut u8>().read()) }
}

#[inline]
pub(super) unsafe fn set_next(node: NonNull<u8>, next: Option<NonNull<u8>>) {
    let raw = next.map_or(core::ptr::null_mut(), NonNull::as_ptr);
    unsafe { node.as_ptr().cast::<*mut u8>().write(raw) };
}

#[inline]
pub(super) unsafe fn tuple_t_len(node: NonNull<u8>) -> u32 {
    unsafe { tuple_of(node).as_ref().t_len }
}

pub(super) fn entry_purge_tuples(node: &mut MemoizeState<'_>, ix: u32) {
    let mcx = table_mcx(node.table_ctx);
    let entry = node.entries[ix as usize].as_mut().expect("live entry");
    let mut freed: u64 = 0;
    let mut cur = entry.tuplehead;
    while let Some(t) = cur {
        // SAFETY: owned chain nodes in the table context.
        unsafe {
            let next = next_of(t);
            let t_len = tuple_t_len(t);
            freed += cache_tuple_bytes(t_len);
            free_image(mcx, t, TUPLE_PREFIX + t_len as usize);
            cur = next;
        }
    }
    entry.complete = false;
    entry.tuplehead = None;
    node.mem_used -= freed;
}

pub(super) fn remove_cache_entry(node: &mut MemoizeState<'_>, ix: u32) {
    node.lru_unlink(ix);
    entry_purge_tuples(node, ix);
    let mcx = table_mcx(node.table_ctx);
    let entry = node.entries[ix as usize].take().expect("live entry");
    node.mem_used -= empty_entry_bytes(unsafe { entry.params.as_ref() }.t_len);
    match node.hashtab.find_entry(entry.hash as u64, |&e| e == ix) {
        Ok(occ) => {
            occ.remove();
        }
        Err(_) => types_error::elog_error!("could not find memoization table entry"),
    }
    // SAFETY: the key image is owned by this entry.
    unsafe {
        free_image(
            mcx,
            entry.params.cast(),
            entry.params.as_ref().t_len as usize,
        )
    };
    node.free_slots.push(ix);
}

pub(super) fn cache_purge_all(node: &mut MemoizeState<'_>) {
    let evictions = node.entries.iter().filter(|e| e.is_some()).count() as u64;
    cache_free_all(node);
    node.stats.cache_evictions += evictions;
}

// C resets the table context wholesale; this aset's accounting demands
// balanced frees, so walk the entries first (purge/end only — rare).
pub(super) fn cache_free_all(node: &mut MemoizeState<'_>) {
    let mcx = table_mcx(node.table_ctx);
    for i in 0..node.entries.len() {
        if node.entries[i].is_some() {
            entry_purge_tuples(node, i as u32);
            let entry = node.entries[i].take().expect("live entry");
            // SAFETY: the key image is owned by this entry.
            unsafe {
                free_image(
                    mcx,
                    entry.params.cast(),
                    entry.params.as_ref().t_len as usize,
                )
            };
        }
    }
    // SAFETY: sole reference; every allocation was just freed.
    unsafe { (*node.table_ctx.as_ptr()).reset() };
    node.entries.clear();
    node.free_slots.clear();
    node.hashtab.clear();
    node.lru_head = INVALID;
    node.lru_tail = INVALID;
    node.last_tuple = None;
    node.entry = INVALID;
    node.mem_used = 0;
}

/// Returns false when `specialkey` got evicted.
pub(super) fn cache_reduce_memory(node: &mut MemoizeState<'_>, specialkey: u32) -> bool {
    let mut specialkey_intact = true;
    let mut evictions: u64 = 0;
    if node.mem_used > node.stats.mem_peak {
        node.stats.mem_peak = node.mem_used;
    }
    debug_assert!(node.mem_used > node.mem_limit);
    let mut ix = node.lru_head;
    while ix != INVALID {
        let next = node.entries[ix as usize]
            .as_ref()
            .expect("live entry")
            .lru_next;
        if ix == specialkey {
            specialkey_intact = false;
        }
        remove_cache_entry(node, ix);
        evictions += 1;
        if node.mem_used <= node.mem_limit {
            break;
        }
        ix = next;
    }
    node.stats.cache_evictions += evictions;
    specialkey_intact
}

/// `cache_lookup`; stable handles skip C's post-eviction re-find.
pub(super) fn cache_lookup<'mcx>(
    node: &mut MemoizeState<'mcx>,
    estate: &mut EStateData<'mcx>,
    found: &mut bool,
) -> PgResult<Option<u32>> {
    let kernel = node.kernel;
    let (hash, kernel_key, kernel_isnull);
    let existing = if kernel == ProbeKernel::Expr {
        prepare_probe_slot(node, estate)?;
        hash = probe_hash(node, estate)?;
        (kernel_key, kernel_isnull) = (Datum::null(), false);
        let per_tuple = estate.ecxt(node.ps_ExprContext).per_tuple_mcx();
        let slot_mcx = estate.es_query_cxt;

        let MemoizeState {
            entries,
            hashtab,
            tableslot,
            probeslot,
            eq_expr,
            key_attrs,
            binary_mode,
            ..
        } = node;
        let mut eq_err: Option<Box<PgError>> = None;
        let existing = hashtab
            .find(hash as u64, |&ix| {
                let e = entries[ix as usize].as_ref().expect("live entry");
                if e.hash != hash {
                    return false;
                }
                match probe_equal(
                    tableslot,
                    probeslot,
                    eq_expr.as_mut(),
                    key_attrs,
                    *binary_mode,
                    per_tuple,
                    slot_mcx,
                    e.params,
                ) {
                    Ok(m) => m,
                    Err(err) => {
                        eq_err = Some(err);
                        false
                    }
                }
            })
            .copied();
        if let Some(err) = eq_err {
            return Err(err);
        }
        existing
    } else {
        let (key, isnull) = eval_key(&mut node.param_exprs[0], node.ps_ExprContext, estate)?;
        (kernel_key, kernel_isnull) = (key, isnull);
        // upstream 49315de0c074 (18.4): Fix datum_image_*()'s inability to detect sign-extension variations
        // Both sides at attlen width (C DatumGetInt32 etc.): sign- and zero-extended words fold.
        let len = node.key_attrs[0].len;
        let h32 = match (kernel, isnull) {
            (_, true) => 0,
            (ProbeKernel::Int4, _) => hashfn::hash_bytes_uint32(key.as_u32()),
            (ProbeKernel::Int8, _) => hashfn::hash_bytes_uint32(hashint8_fold(key)),
            // datum_image_hash byval arm: the attlen-truncated word's bytes.
            _ => hashfn::hash_bytes(&truncate_byval(key, len).to_ne_bytes()),
        };
        hash = hashfn::murmurhash32(h32);
        let MemoizeState {
            entries, hashtab, ..
        } = node;
        // NOT DISTINCT over the entry's cached key word: grouping-equal fold
        // in logical mode, the binary probe_equal isnull fold for ByvalImage
        // (identical shape); byval datum_image_eq compares at attlen width.
        hashtab
            .find(hash as u64, |&ix| {
                let e = entries[ix as usize].as_ref().expect("live entry");
                e.hash == hash
                    && match (isnull, e.key_isnull) {
                        (false, false) => match kernel {
                            ProbeKernel::Int4 => e.key.as_i32() == key.as_i32(),
                            ProbeKernel::Int8 => e.key.as_i64() == key.as_i64(),
                            _ => truncate_byval(e.key, len) == truncate_byval(key, len),
                        },
                        (a, b) => a & b,
                    }
            })
            .copied()
    };
    if let Some(ix) = existing {
        *found = true;
        node.lru_move_tail(ix);
        return Ok(Some(ix));
    }
    *found = false;
    if kernel != ProbeKernel::Expr {
        // Misses are the rare leg: build the probeslot image only now (the
        // entry's params minimal tuple keeps C's accounting + rescan shape).
        exectuples::exec_clear_tuple(&mut node.probeslot, estate.es_query_cxt);
        let base = node.probeslot.base_mut();
        base.tts_values[0] = kernel_key;
        base.tts_isnull[0] = kernel_isnull;
        exectuples::exec_store_virtual_tuple(&mut node.probeslot);
    }

    let params = exectuples::exec_copy_slot_minimal_tuple(
        &mut node.probeslot,
        estate.es_query_cxt,
        table_mcx(node.table_ctx),
        0,
    )?;
    let params_ptr =
        NonNull::new(params.as_ptr().cast_mut().cast::<MinimalTupleData>()).expect("key image");
    let params_len = params.t_len();
    core::mem::forget(params);

    let ix = match node.free_slots.pop() {
        Some(ix) => ix,
        None => {
            let ix = node.entries.len() as u32;
            assert!(ix != INVALID, "memoize cache slot ids exhausted");
            node.entries.push(None);
            ix
        }
    };
    node.entries[ix as usize] = Some(CacheEntry {
        params: params_ptr,
        tuplehead: None,
        hash,
        complete: false,
        lru_prev: INVALID,
        lru_next: INVALID,
        key: kernel_key,
        key_isnull: kernel_isnull,
    });
    let entries_ref = &node.entries;
    node.hashtab.insert_unique(hash as u64, ix, |&i| {
        entries_ref[i as usize].as_ref().expect("live entry").hash as u64
    });
    node.mem_used += empty_entry_bytes(params_len);
    node.lru_push_tail(ix);
    node.last_tuple = None;

    if node.mem_used > node.mem_limit && !cache_reduce_memory(node, ix) {
        return Ok(None);
    }
    Ok(Some(ix))
}

pub(super) fn cache_store_tuple<'mcx>(
    node: &mut MemoizeState<'mcx>,
    estate: &mut EStateData<'mcx>,
    slot: ExecSlotId,
) -> PgResult<bool> {
    let slot_mcx = estate.es_query_cxt;
    let tup = exectuples::exec_copy_slot_minimal_tuple(
        estate.slot_mut(slot),
        slot_mcx,
        table_mcx(node.table_ctx),
        TUPLE_PREFIX,
    )?;
    let t_len = tup.t_len();
    // SAFETY: prefix sits TUPLE_PREFIX bytes before the image.
    let tnode = unsafe { NonNull::new_unchecked(tup.as_ptr().cast_mut().sub(TUPLE_PREFIX)) };
    core::mem::forget(tup);
    // SAFETY: fresh chain node.
    unsafe { set_next(tnode, None) };

    node.mem_used += cache_tuple_bytes(t_len);
    let ix = node.entry;
    let entry = node.entries[ix as usize].as_mut().expect("current entry");
    if entry.tuplehead.is_none() {
        entry.tuplehead = Some(tnode);
    } else {
        // SAFETY: last_tuple is the live tail of this entry's chain.
        unsafe { set_next(node.last_tuple.expect("chain tail"), Some(tnode)) };
    }
    node.last_tuple = Some(tnode);

    if node.mem_used > node.mem_limit && !cache_reduce_memory(node, ix) {
        return Ok(false);
    }
    Ok(true)
}
