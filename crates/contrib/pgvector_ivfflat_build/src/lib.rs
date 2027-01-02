//! ivfbuild.c: samples of the table give the centers, then every row is sorted to its nearest center and written.

mod kmeans;
mod workers;

use std::sync::Arc;

use backend_progress::pgstat_progress_update_param;
use backend_progress::progress::*;
use bufmgr::{MarkBufferDirty, UnlockReleaseBuffer};
use datum::Datum;
use execindexing::IndexInfo;
use mcx::Mcx;
use pgvector_hnsw::insert::form_index_value;
use pgvector_hnsw::layout::{INVALID_BLOCK, MAXALIGN};
use pgvector_hnsw::utils::{
    buf_page_bytes_mut, buf_page_mut, build_append_page, get_distance, index_getprocid, new_page,
    relation_needs_wal,
};
use pgvector_ivfflat::insert::{form_row, row_bytes};
use pgvector_ivfflat::page::{
    add_item, page_of, set_built_pages, List, Meta, IVFFLAT_PAGE_ID, META,
};
use pgvector_ivfflat::sort::RowSort;
use pgvector_ivfflat::{
    max_dimensions, IVFFLAT_DEFAULT_LISTS, IVFFLAT_KMEANS_DISTANCE_PROC, IVFFLAT_KMEANS_NORM_PROC,
};
use types_core::{BlockNumber, ForkNumber, INT4OID, TIDOID, VARBITOID};
use types_error::{
    ErrorLocation, PgError, PgResult, ERRCODE_FEATURE_NOT_SUPPORTED,
    ERRCODE_INVALID_PARAMETER_VALUE, ERRCODE_PROGRAM_LIMIT_EXCEEDED, NOTICE,
};
use types_hnsw::HnswSupport;
use types_rel::Relation;
use types_storage::bufpage::MaxHeapTuplesPerPage;
use types_tuple::itemptr::ItemPointerData;

use kmeans::{check_memory, Values};

const INT4_LESS_OPERATOR: u32 = 97;
const PHASE_KMEANS: i64 = 2;
const PHASE_ASSIGN: i64 = 3;
const PHASE_LOAD: i64 = 4;

pub struct IndexBuildResult {
    pub heap_tuples: f64,
    pub index_tuples: f64,
}

struct Build<'a, 'mcx> {
    mcx: Mcx<'mcx>,
    index: &'a Relation<'mcx>,
    fork: ForkNumber,
    /// The distance and norm of the rows, and those of k-means.
    support: HnswSupport,
    kmeans: HnswSupport,
    dim: usize,
    lists: usize,
    memory_used: usize,
}

/// The table of a build; an unlogged index's init fork has none.
type Table<'a, 'mcx> = Option<(&'a Relation<'mcx>, &'a mut IndexInfo<'mcx>)>;

impl<'a, 'mcx> Build<'a, 'mcx> {
    /// InitBuildState.
    fn new(mcx: Mcx<'mcx>, index: &'a Relation<'mcx>, fork: ForkNumber) -> PgResult<Self> {
        let invalid =
            |message: &str| PgError::error(message).with_sqlstate(ERRCODE_INVALID_PARAMETER_VALUE);
        let column = index.rd_att.attr(0);
        if column.atttypid == VARBITOID {
            return Err(PgError::error("type not supported for ivfflat index")
                .with_sqlstate(ERRCODE_FEATURE_NOT_SUPPORTED)
                .into());
        }
        let support = pgvector_ivfflat::support(index)?;
        let (dim, most) = (column.atttypmod, max_dimensions(support.kind));
        if dim < 0 {
            return Err(invalid("column does not have dimensions").into());
        }
        if dim > most {
            return Err(PgError::error(format!(
                "column cannot have more than {most} dimensions for ivfflat index"
            ))
            .with_sqlstate(ERRCODE_PROGRAM_LIMIT_EXCEEDED)
            .into());
        }
        let norm = index_getprocid(index, IVFFLAT_KMEANS_NORM_PROC);
        if norm != 0 && dim == 1 {
            return Err(invalid("dimensions must be greater than one for this opclass").into());
        }
        let distance = index_getprocid(index, IVFFLAT_KMEANS_DISTANCE_PROC);
        if distance == 0 {
            let message = format!("missing support function 3 for index \"{}\"", index.name());
            return Err(PgError::error(message).into());
        }
        let kmeans = HnswSupport {
            procinfo: fmgr_seams::fmgr_info::call(distance)?,
            normprocinfo: if norm == 0 {
                None
            } else {
                Some(fmgr_seams::fmgr_info::call(norm)?)
            },
            ..support.clone()
        };
        let options = index.rd_options.as_ref().and_then(|o| o.ivfflat());
        let (dim, lists) = (
            dim as usize,
            options.map_or(IVFFLAT_DEFAULT_LISTS, |o| o.lists) as usize,
        );
        let memory_used = Values::bytes(support.kind, dim, lists);
        check_memory(memory_used)?;
        Ok(Build {
            mcx,
            index,
            fork,
            support,
            kmeans,
            dim,
            lists,
            memory_used,
        })
    }

    /// ComputeCenters.
    fn centers(&mut self, table: &mut Table<'_, 'mcx>) -> PgResult<Values> {
        pgstat_progress_update_param(PROGRESS_CREATEIDX_SUBPHASE, PHASE_KMEANS);
        let mut target = 1;
        let mut blocks = 0;
        if let Some((heap, _)) = table {
            blocks = bufmgr::RelationGetNumberOfBlocksInFork(heap, ForkNumber::MAIN_FORKNUM)?;
            // 50 samples a list and at least 10,000, but not more than there can be rows.
            target = (self.lists * 50)
                .max(10000)
                .min(blocks as usize * MaxHeapTuplesPerPage)
                .max(1);
        }
        let kind = self.support.kind;
        self.memory_used = self
            .memory_used
            .saturating_add(Values::bytes(kind, self.dim, target));
        check_memory(self.memory_used)?;
        let mut samples = Values::with_room(kind, self.dim, target)?;
        if let Some((heap, info)) = table {
            self.sample(heap, info, blocks, target, &mut samples)?;
            if samples.len() < self.lists {
                elog::ereport(NOTICE)
                    .errmsg("ivfflat index created with little data".to_string())
                    .errdetail("This will cause low recall.".to_string())
                    .errhint("Drop the index until the table has more data.".to_string())
                    .finish(ErrorLocation::new(
                        file!(),
                        line!() as i32,
                        "ComputeCenters",
                    ))?;
            }
        }
        let centers = kmeans::centers(&mut self.kmeans, &samples, self.lists, self.memory_used)?;
        // CheckNorms: no zero vector as a center of cosine distance.
        if let Some(norm) = &mut self.support.normprocinfo {
            let scratch = mcx::MemoryContext::new_wholesale("ivfflat center norms");
            for i in 0..centers.len() {
                let norm = types_fmgr::function_call1_coll_in(
                    norm,
                    self.support.collation,
                    scratch.mcx(),
                    centers.datum(i),
                )?;
                if norm.as_f64() == 0.0 {
                    return Err(PgError::error("Zero norm detected. Please report a bug.").into());
                }
            }
        }
        Ok(centers)
    }

    /// SampleRows: as ANALYZE does it, `target` blocks drawn and from their rows a reservoir of `target`.
    fn sample(
        &mut self,
        heap: &Relation<'mcx>,
        info: &mut IndexInfo<'mcx>,
        blocks: BlockNumber,
        target: usize,
        samples: &mut Values,
    ) -> PgResult<()> {
        let random = || pg_prng::global_prng(|p| p.next_u32());
        let mut drawn = sampling::block_sampler_init(blocks, target as u32, random()).0;
        let mut reservoir = sampling::reservoir_init_selection_state(random(), target as u32);
        let (mut seen, mut skip) = (0.0f64, -1.0f64);
        let mut scratch = mcx::MemoryContext::new_wholesale("Ivfflat build temporary context");
        let (kind, dim, kmeans) = (self.support.kind, self.dim as i32, &mut self.kmeans);
        while drawn.has_more() {
            postgres_seams::check_for_interrupts::call()?;
            execindexing::table_index_build_range_scan(
                self.mcx,
                heap,
                self.index,
                info,
                false,
                false,
                false,
                drawn.next(),
                1,
                |_, _, values, isnull, _| {
                    if isnull[0] {
                        return Ok(());
                    }
                    scratch.reset();
                    let value = pgvector::kind::flat(scratch.mcx(), values[0])?;
                    pgvector::kind::check_dim(kind, dim, &value)?;
                    // What has no direction is no sample of a spherical k-means.
                    if let Some(norm) = &mut kmeans.normprocinfo {
                        let at = Datum::from_usize(value.as_ptr() as usize);
                        let norm = types_fmgr::function_call1_coll_in(
                            norm,
                            kmeans.collation,
                            scratch.mcx(),
                            at,
                        )?;
                        if norm.as_f64().is_nan() || norm.as_f64() <= 0.0 {
                            return Ok(());
                        }
                    }
                    if samples.len() < target {
                        samples.push(&value)?;
                    } else {
                        if skip < 0.0 {
                            skip =
                                sampling::reservoir_get_next_s(&mut reservoir, seen, target as u32);
                        }
                        if skip <= 0.0 {
                            let at = target as f64
                                * sampling::sampler_random_fract(&mut reservoir.randstate);
                            samples.set(at as usize, &value)?;
                        }
                        skip -= 1.0;
                    }
                    seen += 1.0;
                    Ok(())
                },
            )?;
        }
        if self.kmeans.normprocinfo.is_some() {
            samples.normalize(kind)?;
        }
        Ok(())
    }

    /// CreateMetaPage.
    fn write_meta(&self) -> PgResult<()> {
        let buf = new_page(self.index, self.fork, IVFFLAT_PAGE_ID)?;
        let meta = Meta {
            dimensions: self.dim as u16,
            lists: self.lists as u16,
        };
        buf_page_bytes_mut(buf)[META].copy_from_slice(&meta.to_bytes());
        buf_page_mut(buf).set_pd_lower(META.end as u16);
        MarkBufferDirty(buf)?;
        UnlockReleaseBuffer(buf)
    }

    /// CreateListPages; returns where each list stands.
    fn write_lists(&self, centers: &Values) -> PgResult<Vec<(BlockNumber, u16)>> {
        let mut places = mcx::std_vec_with_capacity("ivfflat build", centers.len())?;
        let mut buf = new_page(self.index, self.fork, IVFFLAT_PAGE_ID)?;
        // C allots the center its size rounded up before it rounds up the whole.
        let center = centers.get(0).len().next_multiple_of(MAXALIGN);
        let mut item = mcx::std_vec_from_elem("ivfflat build", 0u8, List::HEADER + center)?;
        item[..List::HEADER].fill(0xFF);
        for i in 0..centers.len() {
            let center = centers.get(i);
            item[List::HEADER..][..center.len()].copy_from_slice(center);
            if page_of(buf).free_space() < item.len() {
                build_append_page(self.index, &mut buf, self.fork, IVFFLAT_PAGE_ID)?;
            }
            let offno = add_item(self.index, buf_page_bytes_mut(buf), &item)?;
            places.push((bufmgr::BufferGetBlockNumber(buf), offno));
        }
        MarkBufferDirty(buf)?;
        UnlockReleaseBuffer(buf)?;
        Ok(places)
    }

    /// InitBuildSortState.
    fn begin_sort(&self, memory: i32) -> PgResult<RowSort> {
        let columns = [
            ("list", INT4OID),
            ("tid", TIDOID),
            ("vector", self.index.rd_att.attr(0).atttypid),
        ];
        RowSort::begin(&columns, INT4_LESS_OPERATOR, memory)
    }

    /// Every row of a scan, or of this participant's part of a `parallel` one, with the number of its nearest center
    /// into `sort`. Returns the rows of the table and of the index.
    fn assign(
        &mut self,
        (heap, info): (&Relation<'mcx>, &mut IndexInfo<'mcx>),
        centers: &Values,
        sort: &mut RowSort,
        parallel: Option<&tableam::ParallelTableScanDescShared>,
        progress: bool,
    ) -> PgResult<(f64, f64)> {
        let mut index_tuples = 0.0;
        let mut scratch = mcx::MemoryContext::new_wholesale("Ivfflat build temporary context");
        let (support, dim) = (&mut self.support, self.dim as i32);
        let put = |_: &Relation<'mcx>,
                   tid: &ItemPointerData,
                   values: &[Datum],
                   isnull: &[bool],
                   _alive: bool| {
            if isnull[0] {
                return Ok(());
            }
            scratch.reset();
            let Some(value) = form_index_value(scratch.mcx(), values[0], support)? else {
                return Ok(());
            };
            pgvector::kind::check_dim(support.kind, dim, &value)?;
            let value = Datum::from_usize(value.as_ptr() as usize);
            let (mut nearest, mut least) = (0, f64::MAX);
            for i in 0..centers.len() {
                let distance = get_distance(support, value, centers.datum(i))?;
                if distance < least {
                    (nearest, least) = (i as i32, distance);
                }
            }
            let tid = Datum::from_usize(core::ptr::from_ref(tid) as usize);
            index_tuples += 1.0;
            sort.putvalues(&[Datum::from_i32(nearest), tid, value], &[false; 3])
        };
        let (mcx, index) = (self.mcx, self.index);
        let heap_tuples = match parallel {
            None => {
                execindexing::table_index_build_scan(mcx, heap, index, info, true, progress, put)
            }
            Some(scan) => execindexing::table_index_build_scan_parallel(
                mcx, heap, index, info, progress, scan, put,
            ),
        }?;
        Ok((heap_tuples, index_tuples))
    }

    /// InsertTuples: the pages of each list, one list after the other.
    fn write_rows(&self, sort: &mut RowSort, places: &[(BlockNumber, u16)]) -> PgResult<()> {
        let mut scratch = mcx::MemoryContext::new_wholesale("ivfflat build rows");
        let mut values = [Datum::null(); 3];
        let mut more = sort.getvalues(true, &mut values, &mut [false; 3])?;
        let mut written = 0;
        for (i, place) in places.iter().enumerate() {
            postgres_seams::check_for_interrupts::call()?;
            let mut buf = new_page(self.index, self.fork, IVFFLAT_PAGE_ID)?;
            let start = bufmgr::BufferGetBlockNumber(buf);
            while more && values[0].as_i32() == i as i32 {
                // SAFETY: the row's tid, in the sort's own memory until the next row is fetched.
                let tid =
                    unsafe { (values[1].as_usize() as *const ItemPointerData).read_unaligned() };
                let row = form_row(scratch.mcx(), self.index, values[2], &tid)?;
                if page_of(buf).free_space() < row.size() {
                    build_append_page(self.index, &mut buf, self.fork, IVFFLAT_PAGE_ID)?;
                }
                add_item(self.index, buf_page_bytes_mut(buf), row_bytes(&row))?;
                drop(row);
                scratch.reset();
                written += 1;
                pgstat_progress_update_param(PROGRESS_CREATEIDX_TUPLES_DONE, written);
                more = sort.getvalues(true, &mut values, &mut [false; 3])?;
            }
            let insert = bufmgr::BufferGetBlockNumber(buf);
            debug_assert!(insert != INVALID_BLOCK);
            MarkBufferDirty(buf)?;
            UnlockReleaseBuffer(buf)?;
            set_built_pages(self.index, self.fork, *place, start, insert)?;
        }
        Ok(())
    }
}

/// BuildIndex.
fn build<'mcx>(
    mcx: Mcx<'mcx>,
    mut table: Table<'_, 'mcx>,
    index: &Relation<'mcx>,
    fork: ForkNumber,
) -> PgResult<IndexBuildResult> {
    let mut build = Build::new(mcx, index, fork)?;
    let centers = build.centers(&mut table)?;
    build.write_meta()?;
    let places = build.write_lists(&centers)?;
    pgstat_progress_update_param(PROGRESS_CREATEIDX_SUBPHASE, PHASE_ASSIGN);
    let centers = Arc::new(centers);
    let leader = match &table {
        Some((heap, info)) if info.ii_ParallelWorkers > 0 => {
            workers::begin(heap, index, info, &centers)?
        }
        _ => None,
    };
    let mut sort = build.begin_sort(init_small::globals::maintenance_work_mem())?;
    let (heap_tuples, index_tuples) = match (table, &leader) {
        (None, _) => (0.0, 0.0),
        (Some(table), None) => build.assign(table, &centers, &mut sort, None, true)?,
        (Some((heap, info)), Some(leader)) => {
            sort = sort.coordinated(&workers::merge(leader));
            workers::lead(mcx, heap, index, leader)?;
            let all = leader.wait()?;
            info.ii_BrokenHotChain |= all.brokenhotchain;
            (all.reltuples, all.indtuples)
        }
    };
    drop(centers);
    sort.performsort()?;
    pgstat_progress_update_param(PROGRESS_CREATEIDX_SUBPHASE, PHASE_LOAD);
    pgstat_progress_update_param(PROGRESS_CREATEIDX_TUPLES_TOTAL, index_tuples as i64);
    build.write_rows(&mut sort, &places)?;
    drop(sort);
    if let Some(leader) = leader {
        leader.end()?;
    }
    if relation_needs_wal(index) || fork == ForkNumber::INIT_FORKNUM {
        let blocks = bufmgr::RelationGetNumberOfBlocksInFork(index, fork)?;
        xloginsert::log_newpage_range(index, fork, 0, blocks, true)?;
    }
    Ok(IndexBuildResult {
        heap_tuples,
        index_tuples,
    })
}

pub fn ivfflatbuild<'mcx>(
    mcx: Mcx<'mcx>,
    heap: &Relation<'mcx>,
    index: &Relation<'mcx>,
    index_info: &mut IndexInfo<'mcx>,
) -> PgResult<IndexBuildResult> {
    build(
        mcx,
        Some((heap, index_info)),
        index,
        ForkNumber::MAIN_FORKNUM,
    )
}

pub fn ivfflatbuildempty(index: &Relation<'_>) -> PgResult<()> {
    let context = mcx::MemoryContext::new_wholesale("ivfflat buildempty");
    build(context.mcx(), None, index, ForkNumber::INIT_FORKNUM)?;
    Ok(())
}
