//! Where an insert finds room.

use super::*;

// GetInsertPage.
pub(super) fn get_insert_page(index: &Relation<'_>) -> PgResult<BlockNumber> {
    Ok(read_meta(index)?.insert_page)
}

pub(super) struct FreeOffsetResult {
    pub(super) nbuf: Buffer,
    pub(super) npage: *mut u8,
    pub(super) free_offno: u16,
    pub(super) free_neighbor_offno: u16,
    pub(super) tuple_version: u8,
}

// HnswFreeOffset: hunt for a deleted element with room for both tuples.
#[allow(clippy::too_many_arguments)]
pub(super) fn hnsw_free_offset(
    index: &Relation<'_>,
    buf: Buffer,
    page: *mut u8,
    etup_size: usize,
    ntup_size: usize,
    mut new_insert_page: Option<&mut BlockNumber>,
) -> PgResult<Option<FreeOffsetResult>> {
    // SAFETY: exclusive lock held on buf.
    let pr = unsafe { page_ref(page) };
    let maxoffno = pr.max_offset_number();
    for offno in 1..=maxoffno {
        let etup = ElementTupleView {
            bytes: item_bytes_at(page, offno),
        };
        if etup.tuple_type() != HNSW_ELEMENT_TUPLE_TYPE {
            continue;
        }
        if etup.deleted() == 0 {
            continue;
        }
        let element_page = bufmgr::BufferGetBlockNumber(buf);
        let (neighbor_page, neighbor_offno) = etup.neighbortid();

        if let Some(page @ &mut INVALID_BLOCK) = new_insert_page.as_deref_mut() {
            *page = element_page;
        }

        let (nbuf, npage) = if neighbor_page == element_page {
            (buf, page)
        } else {
            let nbuf = read_index_buffer_checked(index, neighbor_page)?;
            LockBuffer(nbuf, BUFFER_LOCK_EXCLUSIVE)?;
            (nbuf, bufmgr_seams::buffer_get_page::call(nbuf).as_ptr())
        };

        let eitem_len = {
            let id = pr.item_id(offno);
            let (_, len) = pr.item_raw(id);
            len as usize
        };
        // SAFETY: nbuf locked above (or == buf).
        let npr = unsafe { page_ref(npage) };
        let nitem_len = {
            let id = npr.item_id(neighbor_offno);
            let (_, len) = npr.item_raw(id);
            len as usize
        };

        let page_free = eitem_len + pr.exact_free_space();
        let mut npage_free = nitem_len;
        if neighbor_page != element_page {
            npage_free += npr.exact_free_space();
        } else if page_free >= etup_size {
            npage_free += page_free - etup_size;
        }

        if page_free >= etup_size && npage_free >= ntup_size {
            return Ok(Some(FreeOffsetResult {
                nbuf,
                npage,
                free_offno: offno,
                free_neighbor_offno: neighbor_offno,
                tuple_version: etup.version(),
            }));
        } else if nbuf != buf {
            UnlockReleaseBuffer(nbuf)?;
        }
    }
    Ok(None)
}

// HnswInsertAppendPage.
pub(super) fn insert_append_page(
    index: &Relation<'_>,
    state: Option<&mut PgBox<'_, GenericXLogState>>,
    page: *mut u8,
    building: bool,
) -> PgResult<(Buffer, *mut u8)> {
    lmgr::LockRelationForExtension(index, ExclusiveLock)?;
    let nbuf = new_buffer(index, ForkNumber::MAIN_FORKNUM)?;
    lmgr::UnlockRelationForExtension(index, ExclusiveLock)?;

    let npage = if building {
        bufmgr_seams::buffer_get_page::call(nbuf).as_ptr()
    } else {
        let state = state.expect("xlog state");
        state
            .register_buffer(nbuf, generic_xlog::GENERIC_XLOG_FULL_IMAGE)?
            .as_mut_ptr()
    };
    // SAFETY: nbuf exclusively locked by new_buffer.
    unsafe {
        init_page(page_bytes_mut(npage), HNSW_PAGE_ID);
        page_opaque_set_nextblkno(page_bytes_mut(page), bufmgr::BufferGetBlockNumber(nbuf));
    }
    Ok((nbuf, npage))
}

/// A page where the free space map has room for an element of `size` bytes, once each in at most three tries: whether
/// the neighbors fit too shows only on the page.
pub(super) fn page_with_space(
    index: &Relation<'_>,
    size: usize,
    tried: &mut Vec<BlockNumber>,
) -> PgResult<Option<BlockNumber>> {
    if tried.len() == 3 {
        return Ok(None);
    }
    let page = freespace::GetPageWithFreeSpace(index, size)?;
    // The meta page is never in the map, unless it is damaged.
    if page == INVALID_BLOCK || page < HNSW_HEAD_BLKNO || tried.contains(&page) {
        return Ok(None);
    }
    tried.push(page);
    Ok(Some(page))
}
