//! ivfscan.c: the rows of the nearest lists, sorted by distance; an iterative scan goes on with the next lists when they
//! are used up.

use bufmgr::{LockBuffer, UnlockReleaseBuffer, BUFFER_LOCK_SHARE};
use datum::Datum;
use mcx::Mcx;
use pgvector_hnsw::layout::{page_opaque_nextblkno, INVALID_BLOCK};
use pgvector_hnsw::utils::buf_page_bytes;
use types_core::{BlockNumber, FLOAT8OID, TIDOID};
use types_error::{ErrorLocation, PgError, PgResult, DEBUG1};
use types_fmgr::function_call2_coll_in;
use types_hnsw::{nearer, HnswSupport};
use types_rel::Relation;
use types_relscan::{relation_get_index_scan, IndexScanDescData, IndexScanOpaque};
use types_scan::scankey::{ScanKeyData, SK_ISNULL};
use types_scan::ScanDirection;
use types_snapshot::IsMVCCSnapshot;
use types_tuple::itemptr::ItemPointerData;

use crate::heap::{most_rows, Nearest, Row};
use crate::page::{corrupt, page_of, read_meta, row, visit_lists, Chain, Meta};
use crate::sort::RowSort;

const FLOAT8_LESS_OPERATOR: u32 = 672;
/// Memory of the sort, in KiB.
const SORT_MEMORY: i32 = 64;

struct Scan {
    support: HnswSupport,
    meta: Meta,
    /// Lists that one round reads.
    probes: usize,
    /// Lists that the whole scan may read.
    max_probes: usize,
    /// The rows of a round, while they fit into work_mem.
    heap: Nearest,
    /// The sort that takes all of them once they do not, and whether this round is in it.
    sort: Option<RowSort>,
    sorting: bool,
    begun: bool,
    /// The value asked for, flat and normalized; none for a null.
    value: Option<Vec<u8>>,
    /// First pages of the nearest lists, the nearest first, and how many of them are read.
    lists: Vec<BlockNumber>,
    read: usize,
}

fn state<'a>(scan: &'a mut IndexScanDescData<'_>) -> &'a mut Scan {
    match &mut scan.opaque {
        IndexScanOpaque::Ivfflat(state) => state
            .downcast_mut()
            .expect("the state ivfflatbeginscan made"),
        _ => unreachable!("not a scan of ivfflat"),
    }
}

pub fn ivfflatbeginscan<'mcx>(
    mcx: Mcx<'mcx>,
    index: &Relation<'mcx>,
    nkeys: i32,
    norderbys: i32,
) -> PgResult<IndexScanDescData<'mcx>> {
    use guc_tables::vars;
    let meta = read_meta(index)?;
    let probes = crate::probes(meta.lists);
    let max_probes = match vars::ivfflat_iterative_scan.read() {
        0 => probes,
        _ => probes.max(vars::ivfflat_max_probes.read()),
    };
    let scan = Scan {
        support: crate::support(index)?,
        meta,
        probes: probes.min(meta.lists as i32) as usize,
        max_probes: max_probes.min(meta.lists as i32) as usize,
        heap: Nearest::new(most_rows(
            init_small::globals::work_mem() as usize * 1024,
            SORT_MEMORY as usize * 1024,
        )),
        sort: None,
        sorting: false,
        begun: false,
        value: None,
        lists: Vec::new(),
        read: 0,
    };
    relation_get_index_scan(
        mcx,
        index,
        nkeys,
        norderbys,
        IndexScanOpaque::Ivfflat(Box::new(scan)),
        xact::TransactionStartedDuringRecovery(),
    )
}

pub fn ivfflatrescan(
    scan: &mut IndexScanDescData<'_>,
    keys: Option<&[ScanKeyData]>,
    orderbys: Option<&[ScanKeyData]>,
) -> PgResult<()> {
    let state = state(scan);
    state.begun = false;
    state.value = None;
    for (to, from) in [(&mut scan.keyData, keys), (&mut scan.orderByData, orderbys)] {
        for (to, from) in to.iter_mut().zip(from.unwrap_or_default()) {
            *to = from.clone();
        }
    }
    Ok(())
}

pub fn ivfflatendscan(scan: &mut IndexScanDescData<'_>) -> PgResult<()> {
    scan.opaque = IndexScanOpaque::Ivfflat(Box::new(()));
    Ok(())
}

impl Scan {
    /// GetScanValue.
    fn set_value(&mut self, order_by: &ScanKeyData) -> PgResult<()> {
        self.value = None;
        if order_by.sk_flags & SK_ISNULL != 0 {
            return Ok(());
        }
        let scratch = mcx::MemoryContext::new_wholesale("ivfflat scan value");
        let mut value = pgvector::kind::flat(scratch.mcx(), order_by.sk_argument)?;
        if self.support.normprocinfo.is_some() {
            value = pgvector::kind::normalize(self.support.kind, scratch.mcx(), &value)?;
        }
        pgvector::kind::check_dim(self.support.kind, self.meta.dimensions as i32, &value)?;
        self.value = Some(mcx::std_vec_from_slice("ivfflat scan", &value)?);
        Ok(())
    }

    /// A value's distance to the one asked for; each is as far from a null as the other.
    fn distance(&mut self, mcx: Mcx<'_>, value: Datum) -> PgResult<f64> {
        let Some(asked) = &self.value else {
            return Ok(0.0);
        };
        let asked = Datum::from_usize(asked.as_ptr() as usize);
        let HnswSupport {
            procinfo,
            collation,
            ..
        } = &mut self.support;
        Ok(function_call2_coll_in(procinfo, *collation, mcx, value, asked)?.as_f64())
    }

    /// GetScanLists: the `max_probes` nearest lists.
    fn find_lists(&mut self, index: &Relation<'_>) -> PgResult<()> {
        let scratch = mcx::MemoryContext::new_wholesale("ivfflat scan lists");
        let count = self.meta.lists as usize;
        let mut all: Vec<(f64, usize, BlockNumber)> =
            mcx::std_vec_with_capacity("ivfflat scan", count)?;
        visit_lists(index, |list| {
            if all.len() == count {
                return Err(corrupt(index, "has more lists than it was built with"));
            }
            let distance = self.distance(scratch.mcx(), list.center())?;
            all.push((distance, all.len(), list.start_page));
            Ok(())
        })?;
        let nearer = |a: &(f64, usize, BlockNumber), b: &(f64, usize, BlockNumber)| {
            nearer(b.0, a.0).cmp(&nearer(a.0, b.0)).then(a.1.cmp(&b.1))
        };
        if self.max_probes < all.len() {
            all.select_nth_unstable_by(self.max_probes, nearer);
            all.truncate(self.max_probes);
        }
        all.sort_unstable_by(nearer);
        self.lists.clear();
        mcx::std_vec_reserve("ivfflat scan", &mut self.lists, all.len())?;
        self.lists.extend(all.iter().map(|list| list.2));
        self.read = 0;
        Ok(())
    }

    /// AddScanItem.
    fn add_row(&mut self, row: Row) -> PgResult<()> {
        if !self.sorting {
            if self.heap.add(row)? {
                return Ok(());
            }
            let sort = match &mut self.sort {
                Some(sort) => sort,
                none => none.insert(RowSort::begin(
                    &[("distance", FLOAT8OID), ("heaptid", TIDOID)],
                    FLOAT8_LESS_OPERATOR,
                    SORT_MEMORY,
                )?),
            };
            let rows = self.heap.rows();
            for row in rows {
                put(sort, row)?;
            }
            self.sorting = true;
            elog::ereport(DEBUG1)
                .errmsg(format!(
                    "ivfflat scan no longer fits into work_mem after {} tuples",
                    rows.len()
                ))
                .finish(ErrorLocation::new(file!(), line!() as i32, "AddScanItem"))?;
        }
        put(self.sort.as_mut().expect("begun"), &row)
    }

    /// GetScanItems: the rows of the next `probes` lists, sorted.
    fn sort_rows(&mut self, index: &Relation<'_>) -> PgResult<()> {
        self.heap.clear();
        self.sorting = false;
        if let Some(sort) = &mut self.sort {
            sort.reset()?;
        }
        let mut scratch = mcx::MemoryContext::new_wholesale("ivfflat scan page");
        let mut chain = Chain::new(index);
        let end = self.lists.len().min(self.read + self.probes);
        while self.read < end {
            let mut blkno = self.lists[self.read];
            self.read += 1;
            chain.restart();
            while blkno != INVALID_BLOCK {
                let buf = chain.pin(blkno, None)?;
                LockBuffer(buf, BUFFER_LOCK_SHARE)?;
                let page = page_of(buf);
                for offno in 1..=page.max_offset_number() {
                    let (tid, value) = row(index, &page, offno)?;
                    let distance = self.distance(scratch.mcx(), value)?;
                    self.add_row(Row { tid, distance })?;
                }
                blkno = page_opaque_nextblkno(buf_page_bytes(buf));
                UnlockReleaseBuffer(buf)?;
                scratch.reset();
            }
        }
        match &mut self.sort {
            Some(sort) if self.sorting => sort.performsort(),
            _ => {
                self.heap.build();
                Ok(())
            }
        }
    }

    fn next_row(&mut self, index: &Relation<'_>) -> PgResult<Option<ItemPointerData>> {
        loop {
            let row = match &mut self.sort {
                Some(sort) if self.sorting => {
                    let mut values = [Datum::null(); 2];
                    sort.getvalues(true, &mut values, &mut [false; 2])?
                        .then(|| {
                            // SAFETY: the row's tid, in the sort's own memory until the next call.
                            unsafe {
                                (values[1].as_usize() as *const ItemPointerData).read_unaligned()
                            }
                        })
                }
                _ => self.heap.pop(),
            };
            if row.is_some() || self.read == self.lists.len() {
                return Ok(row);
            }
            self.sort_rows(index)?;
        }
    }
}

/// AddSortItem.
fn put(sort: &mut RowSort, row: &Row) -> PgResult<()> {
    let tid = Datum::from_usize(&raw const row.tid as usize);
    sort.putvalues(&[Datum::from_f64(row.distance), tid], &[false, false])
}

pub fn ivfflatgettuple(
    scan: &mut IndexScanDescData<'_>,
    _direction: ScanDirection,
) -> PgResult<bool> {
    let index = scan.indexRelation.as_ref().expect("index open").alias();
    if !state(scan).begun {
        scan.xs_pgstat.count(1, 0, 0);
        scan.xs_nsearches += 1;
        let Some(order_by) = scan.orderByData.first().cloned() else {
            return Err(PgError::error("cannot scan ivfflat index without order").into());
        };
        // The rows are sorted without a pin on their pages, which a vacuum could empty in the meantime.
        if scan
            .xs_snapshot
            .as_ref()
            .is_some_and(|snapshot| !IsMVCCSnapshot(snapshot))
        {
            return Err(PgError::error("non-MVCC snapshots are not supported with ivfflat").into());
        }
        let state = state(scan);
        state.set_value(&order_by)?;
        state.find_lists(&index)?;
        state.sort_rows(&index)?;
        state.begun = true;
    }
    let Some(tid) = state(scan).next_row(&index)? else {
        return Ok(false);
    };
    scan.xs_heaptid = tid;
    scan.xs_recheck = false;
    scan.xs_recheckorderby = false;
    Ok(true)
}
