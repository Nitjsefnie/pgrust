//! The pages (ivfflat.h): a meta page; from block 1 on the pages of the list items, each a center with the first page of
//! its rows and the one where an insert begins; and a chain of pages with the rows of each list.

use core::ops::Range;
use core::ptr::NonNull;

use bufmgr::{LockBuffer, UnlockReleaseBuffer, BUFFER_LOCK_EXCLUSIVE, BUFFER_LOCK_SHARE};
use datum::Datum;
use generic_xlog::{GenericXLogFinish, GenericXLogStart};
use pgvector_hnsw::layout::{page_opaque_nextblkno, INVALID_BLOCK};
use pgvector_hnsw::utils::{buf_page_bytes, PAGE_CONTENTS_OFF};
use types_core::{BlockNumber, Buffer, ForkNumber, BLCKSZ};
use types_error::{PgError, PgResult, ERRCODE_INDEX_CORRUPTED};
use types_rel::Relation;
use types_storage::buf::BufferAccessStrategy;
use types_storage::bufpage::PageRef;
use types_storage::storage::ReadBufferMode;
use types_tuple::itemptr::ItemPointerData;

pub const IVFFLAT_PAGE_ID: u16 = 0xFF84;
const MAGIC: u32 = 0x14FF1A7;
const VERSION: u32 = 1;
const METAPAGE_BLKNO: BlockNumber = 0;
const HEAD_BLKNO: BlockNumber = 1;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Meta {
    pub dimensions: u16,
    pub lists: u16,
}

/// Where the meta data stands in its page.
pub const META: Range<usize> = PAGE_CONTENTS_OFF..PAGE_CONTENTS_OFF + 12;

impl Meta {
    pub fn to_bytes(self) -> [u8; 12] {
        let mut b = [0; 12];
        b[..4].copy_from_slice(&MAGIC.to_ne_bytes());
        b[4..8].copy_from_slice(&VERSION.to_ne_bytes());
        b[8..10].copy_from_slice(&self.dimensions.to_ne_bytes());
        b[10..].copy_from_slice(&self.lists.to_ne_bytes());
        b
    }

    pub fn from_bytes(b: &[u8]) -> Option<Meta> {
        let u16_at = |at: usize| u16::from_ne_bytes([b[at], b[at + 1]]);
        (b[..4] == MAGIC.to_ne_bytes()).then(|| Meta {
            dimensions: u16_at(8),
            lists: u16_at(10),
        })
    }
}

/// IvfflatGetMetaPageInfo.
pub fn read_meta(index: &Relation<'_>) -> PgResult<Meta> {
    let buf = bufmgr::ReadBuffer(index, METAPAGE_BLKNO)?;
    LockBuffer(buf, BUFFER_LOCK_SHARE)?;
    let meta = Meta::from_bytes(&buf_page_bytes(buf)[META]);
    UnlockReleaseBuffer(buf)?;
    meta.ok_or_else(|| PgError::error("ivfflat index is not valid").into())
}

#[track_caller]
#[cold]
pub fn corrupt(index: &Relation<'_>, what: &str) -> Box<PgError> {
    PgError::error(format!("ivfflat index \"{}\" {what}", index.name()))
        .with_sqlstate(ERRCODE_INDEX_CORRUPTED)
        .into()
}

/// The page of a buffer the caller has locked.
pub fn page_of(buf: Buffer) -> PageRef<'static> {
    // SAFETY: pinned and locked by the caller, who ends every use before the lock.
    unsafe { PageRef::from_raw(bufmgr_seams::buffer_get_page::call(buf)) }
}

/// Where item `offno` stands in its page.
fn item_range(page: &PageRef<'_>, offno: u16) -> Range<usize> {
    let (p, len) = page.item_raw(page.item_id(offno));
    let start = p as usize - page.as_ptr() as usize;
    start..start + len as usize
}

/// A walk along pages that name each other, one chain after the other.
pub struct Chain<'r, 'mcx> {
    index: &'r Relation<'mcx>,
    steps: BlockNumber,
    blocks: BlockNumber,
}

impl<'r, 'mcx> Chain<'r, 'mcx> {
    pub fn new(index: &'r Relation<'mcx>) -> Self {
        Chain {
            index,
            steps: 0,
            blocks: 0,
        }
    }

    /// The next walk begins.
    pub fn restart(&mut self) {
        self.steps = 0;
    }

    /// Pins block `blkno` of the chain; to be called without a lock, so that the walk can be cancelled. The number comes
    /// from a page: one that is none, or more steps than the index has blocks, is damage.
    pub fn pin(&mut self, blkno: BlockNumber, strategy: BufferAccessStrategy) -> PgResult<Buffer> {
        postgres_seams::check_for_interrupts::call()?;
        self.steps += 1;
        if self.steps > self.blocks {
            self.blocks =
                bufmgr::RelationGetNumberOfBlocksInFork(self.index, ForkNumber::MAIN_FORKNUM)?;
        }
        if self.steps > self.blocks {
            return Err(corrupt(self.index, "has a chain of pages without an end"));
        }
        if blkno >= self.blocks {
            self.blocks =
                bufmgr::RelationGetNumberOfBlocksInFork(self.index, ForkNumber::MAIN_FORKNUM)?;
        }
        if blkno == INVALID_BLOCK || blkno >= self.blocks {
            return Err(corrupt(
                self.index,
                &format!("names block {blkno}, which it does not have"),
            ));
        }
        bufmgr::ReadBufferExtended(
            self.index,
            ForkNumber::MAIN_FORKNUM,
            blkno,
            ReadBufferMode::Normal,
            strategy,
        )
    }
}

/// One item of the list pages.
pub struct List<'a> {
    /// The item's own place.
    pub at: (BlockNumber, u16),
    pub start_page: BlockNumber,
    pub insert_page: BlockNumber,
    center: &'a [u8],
}

impl<'a> List<'a> {
    /// Bytes of an item before its center.
    pub const HEADER: usize = 8;

    fn from_item(at: (BlockNumber, u16), item: &'a [u8]) -> Option<List<'a>> {
        let u32_at = |i: usize| Some(u32::from_ne_bytes(*item.get(i..)?.first_chunk()?));
        // A plain 4-byte header: the two low bits are zero.
        let header = u32_at(8)?;
        let center = item
            .get(8..8 + (header >> 2) as usize)
            .filter(|c| header & 3 == 0 && c.len() >= 8)?;
        Some(List {
            at,
            start_page: u32_at(0)?,
            insert_page: u32_at(4)?,
            center,
        })
    }

    pub fn center(&self) -> Datum {
        Datum::from_usize(self.center.as_ptr() as usize)
    }
}

/// Shows `visit` every list of the index in turn; the page is locked for reading while it looks.
pub fn visit_lists(
    index: &Relation<'_>,
    mut visit: impl FnMut(List<'_>) -> PgResult<()>,
) -> PgResult<()> {
    let mut chain = Chain::new(index);
    let mut blkno = HEAD_BLKNO;
    while blkno != INVALID_BLOCK {
        let buf = chain.pin(blkno, None)?;
        LockBuffer(buf, BUFFER_LOCK_SHARE)?;
        let (page, bytes) = (page_of(buf), buf_page_bytes(buf));
        for offno in 1..=page.max_offset_number() {
            let list = List::from_item((blkno, offno), &bytes[item_range(&page, offno)]);
            visit(list.ok_or_else(|| corrupt(index, "has a damaged list"))?)?;
        }
        blkno = page_opaque_nextblkno(bytes);
        UnlockReleaseBuffer(buf)?;
    }
    Ok(())
}

/// The row an item of a list's pages stands for and its value, whole: the value lies in the page and may have a short
/// header or be compressed.
pub fn row(
    index: &Relation<'_>,
    page: &PageRef<'_>,
    offno: u16,
) -> PgResult<(ItemPointerData, Datum)> {
    let (item, len) = page.item_raw(page.item_id(offno));
    // SAFETY: `item_raw` keeps the item inside the page, and each read below is inside the item: an index tuple is 8
    // bytes of header and, without nulls, its value, whose size is read only where its header is there.
    unsafe {
        let len = len as usize;
        let value = item.add(nbtree::itup::INDEX_TUPLE_HEADER_SIZE);
        let whole = len >= 16
            && !nbtree::itup::index_tuple_has_nulls(item)
            && *value != 1
            // The smallest value is a bit: a header of one byte, its length and one byte more.
            && (6..=len - 8).contains(&types_tuple::varatt::varsize_any(value));
        if !whole {
            return Err(corrupt(index, "has a damaged row"));
        }
        Ok((nbtree::itup::t_tid(item), Datum::from_usize(value as usize)))
    }
}

/// IvfflatUpdateList of a running server: the list at `at` takes inserts from page `to` on. An insert that began at page
/// `from` leaves a list alone that would go below it, since a vacuum has found room in between.
pub fn set_insert_page(
    index: &Relation<'_>,
    at: (BlockNumber, u16),
    to: BlockNumber,
    from: Option<BlockNumber>,
) -> PgResult<()> {
    let buf = bufmgr::ReadBuffer(index, at.0)?;
    LockBuffer(buf, BUFFER_LOCK_EXCLUSIVE)?;
    let item = item_range(&page_of(buf), at.1);
    let now = List::from_item(at, &buf_page_bytes(buf)[item.clone()])
        .ok_or_else(|| corrupt(index, "has a damaged list"))?
        .insert_page;
    if now != to && from.is_none_or(|from| to >= from) {
        let scratch = mcx::MemoryContext::new_wholesale("ivfflat list xlog");
        let mut state = GenericXLogStart(scratch.mcx(), index)?;
        write_list_pages(state.register_buffer(buf, 0)?, item, None, to);
        GenericXLogFinish(state)?;
    }
    UnlockReleaseBuffer(buf)
}

fn write_list_pages(
    page: &mut [u8; BLCKSZ],
    item: Range<usize>,
    start: Option<BlockNumber>,
    insert: BlockNumber,
) {
    let item = &mut page[item];
    if let Some(start) = start {
        item[..4].copy_from_slice(&start.to_ne_bytes());
    }
    item[4..8].copy_from_slice(&insert.to_ne_bytes());
}

/// IvfflatUpdateList of a build, which logs its pages whole at its end.
pub fn set_built_pages(
    index: &Relation<'_>,
    fork: ForkNumber,
    at: (BlockNumber, u16),
    start: BlockNumber,
    insert: BlockNumber,
) -> PgResult<()> {
    let buf = bufmgr::ReadBufferExtended(index, fork, at.0, ReadBufferMode::Normal, None)?;
    LockBuffer(buf, BUFFER_LOCK_EXCLUSIVE)?;
    let item = item_range(&page_of(buf), at.1);
    write_list_pages(
        pgvector_hnsw::utils::buf_page_bytes_mut(buf),
        item,
        Some(start),
        insert,
    );
    bufmgr::MarkBufferDirty(buf)?;
    UnlockReleaseBuffer(buf)
}

/// Adds an item behind the others of a page that has room for it.
pub fn add_item(index: &Relation<'_>, page: &mut [u8; BLCKSZ], item: &[u8]) -> PgResult<u16> {
    // SAFETY: the whole page, borrowed for writing.
    let mut page = unsafe { types_storage::bufpage::PageMut::from_raw(NonNull::from(page).cast()) };
    page.add_item(item, 0, 0).ok_or_else(|| {
        PgError::error(format!("failed to add index item to \"{}\"", index.name())).into()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_meta_page_reads_as_written() {
        let meta = Meta {
            dimensions: 2000,
            lists: 32768,
        };
        assert_eq!(Meta::from_bytes(&meta.to_bytes()), Some(meta));
        assert_eq!(Meta::from_bytes(&[0; 12]), None);
    }

    // Whatever stands in a damaged list item, its center stays inside it.
    #[test]
    fn a_center_longer_than_its_item_is_refused() {
        let item = |header: u32| {
            let mut b = vec![0u8; 24];
            b[..4].copy_from_slice(&7u32.to_ne_bytes());
            b[4..8].copy_from_slice(&9u32.to_ne_bytes());
            b[8..12].copy_from_slice(&header.to_ne_bytes());
            b
        };
        let good = item(16 << 2);
        let list = List::from_item((1, 1), &good).unwrap();
        assert_eq!(
            (list.start_page, list.insert_page, list.center.len()),
            (7, 9, 16)
        );
        for header in [17 << 2, 7 << 2, 16 << 2 | 2, 1, u32::MAX] {
            assert!(
                List::from_item((1, 1), &item(header)).is_none(),
                "{header:#x}"
            );
        }
        assert!(List::from_item((1, 1), &good[..11]).is_none());
    }
}
