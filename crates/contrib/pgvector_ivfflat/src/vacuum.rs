//! ivfvacuum.c.

use bufmgr::{LockBufferForCleanup, UnlockReleaseBuffer};
use core::ptr::NonNull;
use generic_xlog::{GenericXLogFinish, GenericXLogStart};
use nbtree::IndexVacuumInfo;
use pgvector_hnsw::layout::{page_opaque_nextblkno, INVALID_BLOCK};
use pgvector_hnsw::utils::buf_page_bytes;
use pgvector_hnsw::vacuum::{tid_reaped, Progress};
use types_core::BlockNumber;
use types_error::PgResult;
use types_nbtree::genam::IndexBulkDeleteResult;
use types_storage::bufpage::PageMut;
use types_tuple::itemptr::ItemPointerData;

use crate::page::{page_of, read_meta, row, set_insert_page, visit_lists, Chain};

pub fn ivfflatbulkdelete(
    info: &IndexVacuumInfo<'_, '_>,
    stats: Option<IndexBulkDeleteResult>,
    dead_items: &[ItemPointerData],
) -> PgResult<IndexBulkDeleteResult> {
    bulk_delete(info, stats, &mut |tid| Ok(tid_reaped(dead_items, tid)))
}

/// validate_index's form: every row is reported and none goes.
pub fn ivfflatbulkdelete_collect(
    info: &IndexVacuumInfo<'_, '_>,
    callback: &mut (dyn FnMut(&ItemPointerData) -> PgResult<()> + '_),
) -> PgResult<IndexBulkDeleteResult> {
    bulk_delete(info, None, &mut |tid| callback(tid).map(|()| false))
}

fn bulk_delete(
    info: &IndexVacuumInfo<'_, '_>,
    stats: Option<IndexBulkDeleteResult>,
    is_dead: &mut dyn FnMut(&ItemPointerData) -> PgResult<bool>,
) -> PgResult<IndexBulkDeleteResult> {
    let index = info.index;
    let mut stats = stats.unwrap_or_default();
    let mut progress = Progress::new(index, "ivfflat", 1_000_000)?;
    // Neither the lists' places nor their first pages ever change.
    let mut lists: Vec<((BlockNumber, u16), BlockNumber)> =
        mcx::std_vec_with_capacity("ivfflat vacuum", read_meta(index)?.lists as usize)?;
    visit_lists(index, |list| {
        lists.push((list.at, list.start_page));
        Ok(())
    })?;
    for _ in lists.chunk_by(|a, b| a.0 .0 == b.0 .0) {
        progress.block_done()?;
    }

    let mut scratch = mcx::MemoryContext::new_wholesale("ivfflat vacuum xlog");
    let mut chain = Chain::new(index);
    let mut dead: Vec<u16> = Vec::new();
    for (list, mut blkno) in lists {
        let mut with_room = None;
        chain.restart();
        while blkno != INVALID_BLOCK {
            vacuum_seams::vacuum_delay_point::call(false)?;
            let buf = chain.pin(blkno, info.strategy.clone())?;
            // No row may go from a page that another backend has pinned (PostgreSQL's index-locking.html).
            LockBufferForCleanup(buf)?;
            let page = page_of(buf);
            dead.clear();
            for offno in 1..=page.max_offset_number() {
                if is_dead(&row(index, &page, offno)?.0)? {
                    dead.push(offno);
                } else {
                    stats.num_index_tuples += 1.0;
                }
            }
            let next = page_opaque_nextblkno(buf_page_bytes(buf));
            let roomy = !dead.is_empty()
                || page.max_offset_number() == 0
                || page.free_space() >= page.item_raw(page.item_id(1)).1 as usize;
            if roomy {
                with_room = with_room.or(Some(blkno));
            }
            if !dead.is_empty() {
                stats.tuples_removed += dead.len() as f64;
                let mut state = GenericXLogStart(scratch.mcx(), index)?;
                let image = state.register_buffer(buf, 0)?;
                // SAFETY: the registered image, a whole page, borrowed for writing.
                unsafe { PageMut::from_raw(NonNull::from(image).cast()) }.index_multi_delete(&dead);
                GenericXLogFinish(state)?;
                scratch.reset();
            }
            UnlockReleaseBuffer(buf)?;
            progress.block_done()?;
            blkno = next;
        }
        if let Some(blkno) = with_room {
            set_insert_page(index, list, blkno, None)?;
        }
    }
    Ok(stats)
}
