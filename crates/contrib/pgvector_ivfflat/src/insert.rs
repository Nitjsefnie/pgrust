//! ivfinsert.c.

use bufmgr::{LockBuffer, UnlockReleaseBuffer, BUFFER_LOCK_EXCLUSIVE};
use datum::Datum;
use generic_xlog::{GenericXLogFinish, GenericXLogStart, GENERIC_XLOG_FULL_IMAGE};
use mcx::Mcx;
use pgvector_hnsw::insert::form_index_value;
use pgvector_hnsw::layout::{page_opaque_nextblkno, page_opaque_set_nextblkno, INVALID_BLOCK};
use pgvector_hnsw::utils::{buf_page_bytes, get_distance, init_page, new_buffer};
use types_core::{BlockNumber, ForkNumber};
use types_error::PgResult;
use types_hnsw::HnswSupport;
use types_rel::Relation;
use types_storage::lock::ExclusiveLock;
use types_tuple::itemptr::ItemPointerData;

use crate::page::{
    add_item, page_of, read_meta, set_insert_page, visit_lists, Chain, IVFFLAT_PAGE_ID,
};

/// The nearest list: its place and the page its inserts begin at (FindInsertPage).
fn nearest_list(
    index: &Relation<'_>,
    support: &mut HnswSupport,
    value: Datum,
) -> PgResult<((BlockNumber, u16), BlockNumber)> {
    let mut best = ((INVALID_BLOCK, 0), INVALID_BLOCK);
    let mut least = f64::MAX;
    visit_lists(index, |list| {
        let distance = get_distance(support, value, list.center())?;
        if distance < least || best.1 == INVALID_BLOCK {
            (best, least) = ((list.at, list.insert_page), distance);
        }
        Ok(())
    })?;
    Ok(best)
}

/// The image of an index tuple, as it stands in a page.
pub fn form_row<'m>(
    mcx: Mcx<'m>,
    index: &Relation<'_>,
    value: Datum,
    tid: &ItemPointerData,
) -> PgResult<nbtree::itup::ItupBuf<'m>> {
    let mut row = nbtree::itup::index_form_tuple(mcx, &index.rd_att, &[value], &[false])?;
    // SAFETY: a tuple of our own, just made.
    unsafe { nbtree::itup::set_t_tid(row.as_mut_ptr(), *tid) };
    Ok(row)
}

/// The bytes of `row`.
pub fn row_bytes<'a>(row: &'a nbtree::itup::ItupBuf<'_>) -> &'a [u8] {
    // SAFETY: the buffer is `size` bytes long.
    unsafe { core::slice::from_raw_parts(row.as_ptr(), row.size()) }
}

pub fn ivfflatinsert<'mcx>(
    _mcx: Mcx<'mcx>,
    index: &Relation<'mcx>,
    values: &[Datum],
    isnull: &[bool],
    heap_tid: &ItemPointerData,
    _heap: &Relation<'mcx>,
) -> PgResult<bool> {
    if isnull.first().copied().unwrap_or(true) {
        return Ok(false);
    }
    let context = mcx::MemoryContext::new_wholesale("Ivfflat insert temporary context");
    let mcx = context.mcx();
    let mut support = crate::support(index)?;
    let Some(value) = form_index_value(mcx, values[0], &mut support)? else {
        return Ok(false);
    };
    pgvector::kind::check_dim(support.kind, read_meta(index)?.dimensions as i32, &value)?;
    let value = Datum::from_usize(value.as_ptr() as usize);

    let (list, first) = nearest_list(index, &mut support, value)?;
    let row = form_row(mcx, index, value, heap_tid)?;
    let row = row_bytes(&row);
    let mut chain = Chain::new(index);
    let mut blkno = first;
    loop {
        let buf = chain.pin(blkno, None)?;
        LockBuffer(buf, BUFFER_LOCK_EXCLUSIVE)?;
        if page_of(buf).free_space() >= row.len() {
            let mut state = GenericXLogStart(mcx, index)?;
            add_item(index, state.register_buffer(buf, 0)?, row)?;
            GenericXLogFinish(state)?;
            UnlockReleaseBuffer(buf)?;
            break;
        }
        blkno = page_opaque_nextblkno(buf_page_bytes(buf));
        if blkno != INVALID_BLOCK {
            UnlockReleaseBuffer(buf)?;
            continue;
        }
        // The last page is full: a new one is linked to it with the row already inside.
        lmgr::LockRelationForExtension(index, ExclusiveLock)?;
        let new = new_buffer(index, ForkNumber::MAIN_FORKNUM)?;
        lmgr::UnlockRelationForExtension(index, ExclusiveLock)?;
        blkno = bufmgr::BufferGetBlockNumber(new);
        let mut state = GenericXLogStart(mcx, index)?;
        page_opaque_set_nextblkno(state.register_buffer(buf, 0)?, blkno);
        let page = state.register_buffer(new, GENERIC_XLOG_FULL_IMAGE)?;
        init_page(page, IVFFLAT_PAGE_ID);
        add_item(index, page, row)?;
        GenericXLogFinish(state)?;
        UnlockReleaseBuffer(buf)?;
        UnlockReleaseBuffer(new)?;
        break;
    }
    if blkno != first {
        set_insert_page(index, list, blkno, Some(first))?;
    }
    Ok(false)
}
