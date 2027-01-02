//! Passes 3 and 4: nothing leads to the elements about to go any more.

use super::*;
use types_storage::bufpage::PageRef;

/// RepairDeleting: clears the neighbors of the elements about to go, which a running iterative scan may still reach.
/// Only once the graph is repaired: it stays connected until then.
pub(super) fn repair_deleting(vs: &VacState<'_, '_, '_>) -> PgResult<()> {
    // Inserts and scans that began before this may visit them, later ones do not.
    for lock in [HNSW_UPDATE_LOCK, HNSW_SCAN_LOCK] {
        lmgr::LockPage(vs.index, lock, ExclusiveLock)?;
        lmgr::UnlockPage(vs.index, lock, ExclusiveLock)?;
    }
    let mut blkno = HNSW_HEAD_BLKNO;
    while blkno != INVALID_BLOCK {
        vacuum_delay()?;
        let buf = read_bulk(vs, blkno)?;
        LockBuffer(buf, BUFFER_LOCK_SHARE)?;
        let page = buf_page_bytes(buf);
        // SAFETY: share lock held.
        let items = unsafe { PageRef::from_raw(core::ptr::NonNull::from(page).cast()) };
        let neighbors: Vec<(BlockNumber, u16)> = (1..=items.max_offset_number())
            .map(|offno| ElementTupleView {
                bytes: item_bytes(&items, offno),
            })
            .filter(|e| {
                e.tuple_type() == HNSW_ELEMENT_TUPLE_TYPE
                    && e.deleted() == 0
                    && !itemptr_is_valid(e.heaptid_bytes(0))
            })
            .map(|e| e.neighbortid())
            .collect();
        blkno = page_opaque_nextblkno(page);
        UnlockReleaseBuffer(buf)?;
        for (page, offno) in neighbors {
            clear_neighbors(vs, page, offno)?;
        }
    }
    Ok(())
}

/// RepairDeletingNeighbors.
fn clear_neighbors(vs: &VacState<'_, '_, '_>, blkno: BlockNumber, offno: u16) -> PgResult<()> {
    let buf = read_bulk(vs, blkno)?;
    LockBuffer(buf, BUFFER_LOCK_EXCLUSIVE)?;
    let mut state = GenericXLogStart(vs.op_mcx, vs.index)?;
    let image = core::ptr::NonNull::from(state.register_buffer(buf, 0)?);
    // SAFETY: the registered image, borrowed for writing; `item_raw` keeps the item inside it.
    let tuple = unsafe {
        let page = PageRef::from_raw(image.cast());
        let (at, len) = page.item_raw(page.item_id(offno));
        core::slice::from_raw_parts_mut(at.cast_mut(), len as usize)
    };
    for i in 0..(NeighborTupleView { bytes: tuple }).count() as usize {
        part_mut(tuple, neighbor_tid(i))
            .copy_from_slice(&itemptr_encode(INVALID_BLOCK, INVALID_OFFSET));
    }
    GenericXLogFinish(state)?;
    UnlockReleaseBuffer(buf)
}

/// ConfirmRepaired.
pub(super) fn confirm_repaired(vs: &VacState<'_, '_, '_>) -> PgResult<()> {
    let mut blkno = HNSW_HEAD_BLKNO;
    while blkno != INVALID_BLOCK {
        vacuum_delay()?;
        let buf = read_bulk(vs, blkno)?;
        LockBuffer(buf, BUFFER_LOCK_SHARE)?;
        let page = buf_page_bytes(buf);
        // SAFETY: share lock held.
        let pr = unsafe {
            PageRef::from_raw(core::ptr::NonNull::new(page.as_ptr() as *mut u8).unwrap())
        };
        let maxoffno = pr.max_offset_number();
        for offno in 1..=maxoffno {
            let etup = ElementTupleView {
                bytes: item_bytes(&pr, offno),
            };
            if etup.tuple_type() != HNSW_ELEMENT_TUPLE_TYPE || etup.deleted() != 0 {
                continue;
            }
            let (np, no) = etup.neighbortid();
            let (nbuf, npr_owned);
            let npr: PageRef<'_>;
            if np == blkno {
                nbuf = buf;
                npr = pr;
            } else {
                nbuf = read_bulk(vs, np)?;
                LockBuffer(nbuf, BUFFER_LOCK_SHARE)?;
                let npage = buf_page_bytes(nbuf);
                // SAFETY: share lock held.
                npr_owned = unsafe {
                    PageRef::from_raw(core::ptr::NonNull::new(npage.as_ptr() as *mut u8).unwrap())
                };
                npr = npr_owned;
            }
            let ntup = NeighborTupleView {
                bytes: item_bytes(&npr, no),
            };
            for i in 0..ntup.count() as usize {
                let tid = ntup.indextid_bytes(i);
                if !itemptr_is_valid(tid) {
                    continue;
                }
                if vs.deleting.contains_key(&itemptr_decode(tid)) {
                    return Err(types_error::PgError::error("hnsw graph not repaired").into());
                }
            }
            if nbuf != buf {
                UnlockReleaseBuffer(nbuf)?;
            }
        }
        let next = page_opaque_nextblkno(page);
        UnlockReleaseBuffer(buf)?;
        blkno = next;
    }
    Ok(())
}
