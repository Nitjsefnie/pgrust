//! New pages of an index of pgvector, hnsw's or ivfflat's.

use bufmgr::{
    LockBuffer, MarkBufferDirty, UnlockReleaseBuffer, BUFFER_LOCK_EXCLUSIVE, BUFFER_LOCK_UNLOCK,
};
use types_core::{BlockNumber, Buffer, ForkNumber};
use types_error::PgResult;
use types_rel::Relation;
use types_storage::bufpage::{PageMut, PageRef};

use crate::layout::*;
use crate::utils::{buf_page_bytes_mut, item_bytes};
use types_hnsw::HNSW_ELEMENT_TUPLE_TYPE;

// HnswNewBuffer: ReadBufferExtended(P_NEW) + exclusive lock.
pub fn new_buffer(index: &Relation<'_>, fork_num: ForkNumber) -> PgResult<Buffer> {
    let (buffer, extended_by) = bufmgr_seams::extend_buffered_rel_by::call(
        index,
        fork_num,
        None,
        bufmgr_seams::EB_LOCK_FIRST,
        1,
    )?;
    debug_assert!(extended_by == 1);
    Ok(buffer)
}

// HnswInitPage and IvfflatInitPage.
pub fn init_page(page: &mut [u8; types_core::BLCKSZ], page_id: u16) {
    // SAFETY: exclusive access to the whole page.
    let mut pm = unsafe { PageMut::from_raw(core::ptr::NonNull::from(&mut *page).cast()) };
    pm.init(HNSW_PAGE_OPAQUE_SIZE);
    page_opaque_init(page, page_id);
}

pub fn new_page(index: &Relation<'_>, fork_num: ForkNumber, page_id: u16) -> PgResult<Buffer> {
    let buf = new_buffer(index, fork_num)?;
    init_page(buf_page_bytes_mut(buf), page_id);
    Ok(buf)
}

/// HnswRecordPageWithFreeSpace: the largest element that fits in place of a deleted one or, without one, as a new one
/// with its neighbors.
pub fn record_free_space(
    index: &Relation<'_>,
    blkno: BlockNumber,
    page: PageRef<'_>,
    m: i32,
) -> PgResult<()> {
    let deleted = (1..=page.max_offset_number())
        .map(|offno| ElementTupleView {
            bytes: item_bytes(&page, offno),
        })
        .filter(|e| e.tuple_type() == HNSW_ELEMENT_TUPLE_TYPE && e.deleted() != 0)
        .map(|e| e.bytes.len() + page.exact_free_space())
        .max();
    let neighbors = neighbor_tuple_size(0, m) + SIZE_OF_ITEM_ID;
    let space = deleted.unwrap_or_else(|| page.free_space().saturating_sub(neighbors));
    freespace::RecordPageWithFreeSpace(index, blkno, space)
}

/// HnswBuildAppendPage and IvfflatAppendPage.
pub fn build_append_page(
    index: &Relation<'_>,
    buf: &mut Buffer,
    fork_num: ForkNumber,
    page_id: u16,
) -> PgResult<()> {
    let newbuf = new_buffer(index, fork_num)?;
    page_opaque_set_nextblkno(
        buf_page_bytes_mut(*buf),
        bufmgr::BufferGetBlockNumber(newbuf),
    );
    MarkBufferDirty(*buf)?;
    UnlockReleaseBuffer(*buf)?;
    LockBuffer(newbuf, BUFFER_LOCK_UNLOCK)?;
    postgres_seams::check_for_interrupts::call()?;
    LockBuffer(newbuf, BUFFER_LOCK_EXCLUSIVE)?;
    *buf = newbuf;
    init_page(buf_page_bytes_mut(newbuf), page_id);
    Ok(())
}
