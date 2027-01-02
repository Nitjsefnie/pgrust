use crate::utils::*;
use datum::Datum;
use mcx::{Mcx, PgBox, PgVec};
use types_core::InvalidOid;
use types_error::{PgError, PgResult};
use types_fmgr::FmgrInfo;
use types_hnsw::*;
use types_rel::Relation;
use types_relscan::{relation_get_index_scan, IndexScanDescData, IndexScanOpaque};
use types_scan::scankey::{ScanKeyData, SK_ISNULL};
use types_snapshot::IsMVCCSnapshot;
use types_tuple::itemptr::ItemPointerData;

fn opaque<'a, 'mcx>(
    scan: &'a mut IndexScanDescData<'mcx>,
) -> &'a mut HnswScanOpaqueData<'mcx> {
    match &mut scan.opaque {
        IndexScanOpaque::Hnsw(so) => so,
        _ => unreachable!("non-hnsw scan opaque"),
    }
}

pub fn hnswbeginscan<'mcx>(
    mcx: Mcx<'mcx>,
    index: &Relation<'mcx>,
    nkeys: i32,
    norderbys: i32,
) -> PgResult<IndexScanDescData<'mcx>> {
    let support = init_support(index, HNSW_TYPE_INFO_PROC)?;
    let max_memory = (init_small::globals::work_mem() as f64
        * guc_tables::vars::hnsw_scan_mem_multiplier.read()
        * 1024.0
        + 256.0)
        .min((usize::MAX / 2) as f64) as usize;

    let so = HnswScanOpaqueData {
        mcx,
        first: true,
        m: 0,
        tuples: 0,
        previous_distance: f64::NEG_INFINITY,
        max_memory,
        mem_used: 0,
        value: None,
        support,
        w: Vec::new(),
        visited: Default::default(),
        discarded: None,
    };
    relation_get_index_scan(
        mcx,
        index,
        nkeys,
        norderbys,
        IndexScanOpaque::Hnsw(PgBox::new_in(so, mcx)),
        xact::TransactionStartedDuringRecovery(),
    )
}

pub fn hnswrescan(
    scan: &mut IndexScanDescData<'_>,
    keys: Option<&[ScanKeyData]>,
    orderbys: Option<&[ScanKeyData]>,
) -> PgResult<()> {
    let nkeys = scan.numberOfKeys;
    let norderbys = scan.numberOfOrderBys;
    if let Some(keys) = keys {
        if nkeys > 0 {
            for (dst, src) in scan.keyData.iter_mut().zip(keys.iter()) {
                *dst = src.clone();
            }
        }
    }
    if let Some(orderbys) = orderbys {
        if norderbys > 0 {
            for (dst, src) in scan.orderByData.iter_mut().zip(orderbys.iter()) {
                *dst = src.clone();
            }
        }
    }
    let so = opaque(scan);
    so.first = true;
    so.tuples = 0;
    so.mem_used = 0;
    so.previous_distance = f64::NEG_INFINITY;
    // C: MemoryContextReset(so->tmpCtx) — value/w/visited/discarded live
    // there. These are owned allocations, so reassignment frees them and
    // memory stays bounded across arbitrarily many rescans.
    so.value = None;
    so.w = Vec::new();
    so.visited = Default::default();
    so.discarded = None;
    Ok(())
}

pub fn hnswendscan(scan: &mut IndexScanDescData<'_>) -> PgResult<()> {
    let so = opaque(scan);
    so.value = None;
    so.w = Vec::new();
    so.visited = Default::default();
    so.discarded = None;
    Ok(())
}

// GetScanValue: detoast, then normalize for cosine-family opclasses.
// Scratch goes in a local AllocSet (C allocates in tmpCtx); the returned image
// is owned so it frees at the next rescan.
fn get_scan_value(
    support: &mut HnswSupport,
    orderby: &ScanKeyData,
) -> PgResult<Option<Vec<u8>>> {
    if orderby.sk_flags & SK_ISNULL != 0 {
        return Ok(None);
    }
    let tmp = mcx::MemoryContext::new_wholesale("hnsw scan value");
    let mut img = pgvector::kind::flat(tmp.mcx(), orderby.sk_argument)?;
    if support.normprocinfo.is_some() {
        img = pgvector::kind::normalize(support.kind, tmp.mcx(), &img)?;
    }
    Ok(Some(::mcx::std_vec_from_slice("pgvector_hnsw", &img)?))
}

fn pool_elem_to_scan(pool: &ElementPool<'_>, sc: &SearchCandidate) -> HnswScanElement {
    let e = pool.get(sc.element);
    HnswScanElement {
        blkno: e.blkno,
        offno: e.offno,
        level: e.level,
        version: e.version,
        heaptids: e.heaptids,
        heaptids_len: e.heaptids_len,
        neighbor_page: e.neighbor_page,
        neighbor_offno: e.neighbor_offno,
        distance: sc.distance,
    }
}

// What one element kept takes in C's tmpCtx: an HnswElementData of 128 bytes and an HnswSearchCandidate of 64, each with
// its chunk header.
const SCAN_TUPLE_MEM: usize = 208;

/// What C's `MemoryContextMemAllocated(so->tmpCtx)` shows after a search: blocks of 8 KiB, 16 KiB and so on up to 8 MiB
/// for the most elements kept at once (C frees an element it has returned and uses its chunk again) and the table of
/// visited ones, 8 bytes an entry.
fn note_memory(so: &mut HnswScanOpaqueData<'_>) {
    let kept = (so.w.len() + so.discarded.as_ref().map_or(0, |d| d.items.len())) * SCAN_TUPLE_MEM;
    let blocks = ((kept.div_ceil(8 << 10) + 1).next_power_of_two() - 1) * (8 << 10);
    let visited = (so.visited.len() * 10 / 9).next_power_of_two() * 8;
    so.mem_used = so.mem_used.max(blocks.min(kept + (8 << 20)) + visited);
}

// GetScanItems (algorithm 5).
fn get_scan_items(scan: &mut IndexScanDescData<'_>) -> PgResult<()> {
    let index = scan
        .indexRelation
        .as_ref()
        .expect("index open")
        .alias();
    let so = match &mut scan.opaque {
        IndexScanOpaque::Hnsw(so) => &mut **so,
        _ => unreachable!(),
    };
    let meta = read_meta(&index)?;
    if let Some(v) = &so.value {
        pgvector::kind::check_dim(so.support.kind, meta.dimensions as i32, v)?;
    }
    so.m = meta.m as i32;
    let q = so
        .value
        .as_ref()
        .map(|v| Datum::from_usize(v.as_ptr() as usize));

    let Some(entry) = meta_entry_point(&meta) else {
        return Ok(());
    };

    let tmp = mcx::MemoryContext::new_wholesale("hnsw scan search");
    let tmcx = tmp.mcx();
    let mut pool = ElementPool::new(tmcx);
    let mut support = so.support.clone();

    let ep_id = pool.from_block(entry.blkno, entry.offno);
    pool.get_mut(ep_id).level = entry.level;
    let mut ep_dist = 0.0f64;
    load_element(&mut pool, ep_id, Some(&mut ep_dist), q, &index, &mut support, false, None)?;

    let mut ep: PgVec<'_, SearchCandidate> = mcx::vec_with_capacity_in_infallible(tmcx, 1);
    ep.push(SearchCandidate { element: ep_id, distance: ep_dist });

    let mut lc = entry.level as i32;
    while lc >= 1 {
        let mut visited = Visited::with_capacity_and_hasher(64, Default::default());
        ep = search_layer_disk(
            &mut pool, q, ep, 1, lc, &index, &mut support, so.m, false, None, &mut visited,
            None, true, None,
        )?;
        lc -= 1;
    }

    let ef_search = guc_tables::vars::hnsw_ef_search.read();
    // C reads the hnsw_iterative_scan GUC at each use (no cached copy).
    let iterative = guc_tables::vars::hnsw_iterative_scan.read() != HNSW_ITERATIVE_SCAN_OFF;
    let mut discarded = iterative.then(|| DiscardedHeap::new(tmcx));

    // Layer-0 visited persists across iterations in so.visited. so.m is clamped
    // to the reloption range by validate_meta_fields above, so this capacity is
    // bounded; try_reserve keeps even a large ef_search from aborting on OOM.
    let visited0_cap = (ef_search * so.m * 2).max(0) as usize;
    so.visited
        .try_reserve(visited0_cap)
        .map_err(|_| tmcx.oom(visited0_cap))?;
    let mut tuples = so.tuples;
    let w = search_layer_disk(
        &mut pool,
        q,
        ep,
        ef_search,
        0,
        &index,
        &mut support,
        so.m,
        false,
        None,
        &mut so.visited,
        discarded.as_mut(),
        true,
        Some(&mut tuples),
    )?;
    so.tuples = tuples;
    so.support = support;

    so.w = ::mcx::std_vec_with_capacity("pgvector_hnsw", w.len())?;
    for sc in w.iter() {
        so.w.push(pool_elem_to_scan(&pool, sc));
    }
    if let Some(dh) = discarded {
        let mut out = DistanceMinHeap::new();
        for sc in dh.items.iter() {
            out.push(pool_elem_to_scan(&pool, sc));
        }
        so.discarded = Some(out);
    }
    note_memory(so);
    Ok(())
}

// ResumeScanItems.
fn resume_scan_items(scan: &mut IndexScanDescData<'_>) -> PgResult<()> {
    let index = scan
        .indexRelation
        .as_ref()
        .expect("index open")
        .alias();
    let so = match &mut scan.opaque {
        IndexScanOpaque::Hnsw(so) => &mut **so,
        _ => unreachable!(),
    };
    so.w = Vec::new();
    let batch_size = guc_tables::vars::hnsw_ef_search.read();
    if so.discarded.as_ref().is_none_or(|d| d.is_empty()) {
        return Ok(());
    }

    let tmp = mcx::MemoryContext::new_wholesale("hnsw scan resume");
    let tmcx = tmp.mcx();
    let mut pool = ElementPool::new(tmcx);
    let mut support = so.support.clone();
    let q = so
        .value
        .as_ref()
        .map(|v| Datum::from_usize(v.as_ptr() as usize));

    let mut ep: PgVec<'_, SearchCandidate> =
        mcx::vec_with_capacity_in_infallible(tmcx, batch_size as usize);
    {
        let dh = so.discarded.as_mut().expect("checked");
        for _ in 0..batch_size {
            let Some(e) = dh.pop() else { break };
            let id = pool.from_block(e.blkno, e.offno);
            let pe = pool.get_mut(id);
            pe.level = e.level;
            pe.version = e.version;
            pe.heaptids = e.heaptids;
            pe.heaptids_len = e.heaptids_len;
            pe.neighbor_page = e.neighbor_page;
            pe.neighbor_offno = e.neighbor_offno;
            ep.push(SearchCandidate { element: id, distance: e.distance });
        }
    }

    let mut discarded = DiscardedHeap::new(tmcx);
    let mut tuples = so.tuples;
    let w = search_layer_disk(
        &mut pool,
        q,
        ep,
        batch_size,
        0,
        &index,
        &mut support,
        so.m,
        false,
        None,
        &mut so.visited,
        Some(&mut discarded),
        false,
        Some(&mut tuples),
    )?;
    so.tuples = tuples;
    so.support = support;

    so.w = ::mcx::std_vec_with_capacity("pgvector_hnsw", w.len())?;
    for sc in w.iter() {
        so.w.push(pool_elem_to_scan(&pool, sc));
    }
    let out = so.discarded.as_mut().expect("checked");
    for sc in discarded.items.iter() {
        out.push(pool_elem_to_scan(&pool, sc));
    }
    note_memory(so);
    Ok(())
}

pub fn hnswgettuple(
    scan: &mut IndexScanDescData<'_>,
    _direction: types_scan::ScanDirection,
) -> PgResult<bool> {
    if opaque(scan).first {
        scan.xs_pgstat.count(1, 0, 0);
        scan.xs_nsearches += 1;

        if scan.numberOfOrderBys == 0 || scan.orderByData.is_empty() {
            return Err(PgError::error("cannot scan hnsw index without order").into());
        }
        if let Some(snap) = scan.xs_snapshot.as_ref() {
            if !IsMVCCSnapshot(snap) {
                return Err(
                    PgError::error("non-MVCC snapshots are not supported with hnsw").into(),
                );
            }
        }

        let index = scan.indexRelation.as_ref().expect("index open").alias();
        {
            let orderby = scan.orderByData[0].clone();
            let so = match &mut scan.opaque {
                IndexScanOpaque::Hnsw(so) => &mut **so,
                _ => unreachable!(),
            };
            let mut support = so.support.clone();
            so.value = get_scan_value(&mut support, &orderby)?;
            so.support = support;
        }

        lmgr::LockPage(&index, HNSW_SCAN_LOCK, types_storage::lock::ShareLock)?;
        let r = get_scan_items(scan);
        lmgr::UnlockPage(&index, HNSW_SCAN_LOCK, types_storage::lock::ShareLock)?;
        r?;
        opaque(scan).first = false;
    }

    loop {
        let index = scan.indexRelation.as_ref().expect("index open").alias();
        let (need_resume, drain_one, done) = {
            let so = opaque(scan);
            if !so.w.is_empty() {
                (false, false, false)
            } else if guc_tables::vars::hnsw_iterative_scan.read() == HNSW_ITERATIVE_SCAN_OFF {
                (false, false, true)
            } else if so.discarded.is_none() {
                (false, false, true)
            } else if so.tuples >= guc_tables::vars::hnsw_max_scan_tuples.read() as i64
                || so.mem_used > so.max_memory
            {
                if so.discarded.as_ref().expect("some").is_empty() {
                    (false, false, true)
                } else {
                    (false, true, false)
                }
            } else {
                (true, false, false)
            }
        };
        if done {
            break;
        }
        if drain_one {
            let so = opaque(scan);
            let e = so.discarded.as_mut().expect("some").pop().expect("nonempty");
            so.w.push(e);
        } else if need_resume {
            lmgr::LockPage(&index, HNSW_SCAN_LOCK, types_storage::lock::ShareLock)?;
            let r = resume_scan_items(scan);
            lmgr::UnlockPage(&index, HNSW_SCAN_LOCK, types_storage::lock::ShareLock)?;
            r?;
            if opaque(scan).w.is_empty() {
                break;
            }
        }

        let so = opaque(scan);
        let last = so.w.len() - 1;
        if so.w[last].heaptids_len == 0 {
            so.w.pop();
            continue;
        }
        let sc_distance = so.w[last].distance;
        let e = &mut so.w[last];
        e.heaptids_len -= 1;
        let heaptid: ItemPointerData = e.heaptids[e.heaptids_len as usize];

        if guc_tables::vars::hnsw_iterative_scan.read() == HNSW_ITERATIVE_SCAN_STRICT {
            if sc_distance < so.previous_distance {
                continue;
            }
            so.previous_distance = sc_distance;
        }

        scan.xs_heaptid = heaptid;
        scan.xs_recheck = false;
        scan.xs_recheckorderby = false;
        // Order-by value is not returned (amcanorderbyop distance only).
        for v in scan.xs_orderbynulls.iter_mut() {
            *v = true;
        }
        let _ = InvalidOid;
        return Ok(true);
    }
    Ok(false)
}

// Marker so FmgrInfo stays nameable from this module (support carrier).
#[allow(dead_code)]
fn _support_ty(_: &FmgrInfo) {}
