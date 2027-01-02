//! pgvector 1.0.0 hnswbuild.c: the graph is built in memory (graph.rs), written to the index when it is complete or
//! takes more than maintenance_work_mem (flush.rs), and what is left then goes in row by row as an INSERT does it.

mod flush;
mod graph;

use backend_progress::pgstat_progress_update_param;
use backend_progress::progress::{PROGRESS_CREATEIDX_SUBPHASE, PROGRESS_CREATEIDX_TUPLES_DONE};
use build_parallel::{Leader, Scanned, Shared};
use datum::Datum;
use execindexing::IndexInfo;
use mcx::{Mcx, MemoryContext};
use pgsync::atomic::Ordering::Relaxed;
use pgsync::RwLock;
use pgvector_hnsw::insert::{form_index_value, insert_tuple_on_disk, random_level};
use pgvector_hnsw::layout::hnsw_get_max_level;
use pgvector_hnsw::pages::record_free_space;
use pgvector_hnsw::utils::*;
use types_core::{ForkNumber, VARBITOID};
use types_error::{
    ErrorLocation, PgError, PgResult, DEBUG1, ERRCODE_FEATURE_NOT_SUPPORTED,
    ERRCODE_INVALID_PARAMETER_VALUE,
};
use types_hnsw::*;
use types_rel::Relation;
use types_storage::bufpage::PageRef;
use types_tuple::itemptr::ItemPointerData;

use flush::Target;
use graph::{read, write, Element, Graph, Inserter};

const PROGRESS_HNSW_PHASE_LOAD: i64 = 2;
const MIB: usize = 1024 * 1024;

pub struct IndexBuildResult {
    pub heap_tuples: f64,
    pub index_tuples: f64,
}

/// What one participant builds with: HnswBuildState without the graph, which all of them share.
struct Build<'a, 'mcx> {
    target: Target<'a, 'mcx>,
    ml: f64,
    max_level: i32,
    inserter: Inserter,
    scratch: MemoryContext,
}

impl<'a, 'mcx> Build<'a, 'mcx> {
    /// InitBuildState.
    fn new(index: &'a Relation<'mcx>, fork: ForkNumber) -> PgResult<Self> {
        let refused = |code, message: &str| Err(PgError::error(message).with_sqlstate(code).into());
        if index.rd_att.attr(0).atttypid == VARBITOID {
            return refused(
                ERRCODE_FEATURE_NOT_SUPPORTED,
                "type not supported for hnsw index",
            );
        }
        let support = init_support(index, HNSW_TYPE_INFO_PROC)?;
        let max_dims = max_dimensions(support.kind);
        let m = hnsw_get_m(index);
        let ef_construction = hnsw_get_ef_construction(index);
        let dimensions = index.rd_att.attr(0).atttypmod;
        if dimensions < 1 {
            return refused(
                ERRCODE_INVALID_PARAMETER_VALUE,
                "column does not have dimensions",
            );
        }
        if dimensions > max_dims {
            return Err(too_many_dimensions(
                support.kind,
                dimensions,
                max_dims,
                "hnsw",
            ));
        }
        if ef_construction < 2 * m {
            let message = "ef_construction must be greater than or equal to 2 * m";
            return refused(ERRCODE_INVALID_PARAMETER_VALUE, message);
        }
        Ok(Build {
            target: Target {
                index,
                fork,
                dimensions,
                m,
                ef_construction,
            },
            ml: hnsw_get_ml(m),
            max_level: hnsw_get_max_level(m),
            inserter: Inserter::new(support, m, ef_construction),
            scratch: MemoryContext::new_wholesale("Hnsw build temporary context"),
        })
    }

    /// InsertTuple; whether the row is in the index.
    fn insert(
        &mut self,
        shared: &RwLock<Graph>,
        value: Datum,
        heaptid: &ItemPointerData,
    ) -> PgResult<bool> {
        self.scratch.reset();
        let support = &mut self.inserter.support;
        let Some(image) = form_index_value(self.scratch.mcx(), value, support)? else {
            return Ok(false);
        };
        pgvector::kind::check_dim(support.kind, self.target.dimensions, &image)?;
        loop {
            let graph = read(shared);
            // The level is drawn behind this check, as C does it: a row that goes to disk draws its own.
            let full = graph.memory_used.load(Relaxed) >= graph.memory_total;
            if graph.flushed || full {
                drop(graph);
                if full {
                    self.target.flush_full(&mut write(shared))?;
                }
                return insert_tuple_on_disk(self.target.index, support, &image, heaptid, true);
            }
            let Some(element) = graph.take() else {
                drop(graph);
                write(shared).grow()?;
                continue;
            };
            let level = random_level(self.ml, self.max_level);
            graph
                .memory_used
                .fetch_add(Element::memory(level, self.target.m, &image), Relaxed);
            graph.put(element, Element::new(level, &image, heaptid)?);
            self.inserter.insert(&graph, element)?;
            return Ok(true);
        }
    }

    /// A participant's part of the scan, or with no `parallel` the whole of it: the rows of the table in it.
    fn scan(
        &mut self,
        mcx: Mcx<'mcx>,
        heap: &Relation<'mcx>,
        index_info: &mut IndexInfo<'mcx>,
        graph: &RwLock<Graph>,
        parallel: Option<&tableam::ParallelTableScanDescShared>,
        progress: bool,
    ) -> PgResult<f64> {
        let index = self.target.index;
        let insert = |_: &Relation<'mcx>,
                      tid: &ItemPointerData,
                      values: &[Datum],
                      isnull: &[bool],
                      _alive: bool| {
            if !isnull[0] && self.insert(graph, values[0], tid)? {
                let done = read(graph).indtuples.fetch_add(1, Relaxed) + 1;
                pgstat_progress_update_param(PROGRESS_CREATEIDX_TUPLES_DONE, done as i64);
            }
            Ok(())
        };
        match parallel {
            None => execindexing::table_index_build_scan(
                mcx, heap, index, index_info, true, progress, insert,
            ),
            Some(scan) => execindexing::table_index_build_scan_parallel(
                mcx, heap, index, index_info, progress, scan, insert,
            ),
        }
    }
}

/// HnswParallelScanAndInsert.
fn parallel_scan_and_insert<'mcx>(
    mcx: Mcx<'mcx>,
    heap: &Relation<'mcx>,
    index: &Relation<'mcx>,
    shared: &Shared<RwLock<Graph>>,
    who: &str,
) -> PgResult<()> {
    let mut index_info = execindexing::BuildIndexInfo(mcx, index)?;
    index_info.ii_Concurrent = shared.isconcurrent;
    let mut build = Build::new(index, ForkNumber::MAIN_FORKNUM)?;
    let scan = Some(&shared.scan);
    let reltuples = build.scan(
        mcx,
        heap,
        &mut index_info,
        &shared.state,
        scan,
        who == "leader",
    )?;
    shared.finished(Scanned {
        reltuples,
        brokenhotchain: index_info.ii_BrokenHotChain,
        ..Scanned::default()
    });
    debug(
        format!("{who} processed {reltuples} tuples"),
        "HnswParallelScanAndInsert",
    )
}

fn debug(message: String, function: &'static str) -> PgResult<()> {
    elog::ereport(DEBUG1)
        .errmsg(message)
        .finish(ErrorLocation::new(file!(), line!() as i32, function))
}

/// HnswParallelBuildMain.
fn parallel_build_main(pshared: &parallel::ParallelShared) -> PgResult<()> {
    build_parallel::worker(pshared, |mcx, heap, index, shared| {
        parallel_scan_and_insert(mcx, heap, index, shared, "worker")
    })
}

/// ComputeParallelWorkers: once index.c has found workers to be safe and of use, as many as the settings allow.
fn parallel_workers(heap: &Relation<'_>, index_info: &IndexInfo<'_>) -> i32 {
    if index_info.ii_ParallelWorkers == 0 {
        return 0;
    }
    let most = guc_tables::vars::max_parallel_maintenance_workers.read();
    match heap.get_parallel_workers(-1) {
        -1 => most,
        workers => workers.min(most),
    }
}

/// RecordFreeSpace.
fn record_all_free_space(index: &Relation<'_>, m: i32) -> PgResult<()> {
    for blkno in
        HNSW_HEAD_BLKNO..bufmgr::RelationGetNumberOfBlocksInFork(index, ForkNumber::MAIN_FORKNUM)?
    {
        let buf = bufmgr::ReadBuffer(index, blkno)?;
        bufmgr::LockBuffer(buf, bufmgr::BUFFER_LOCK_SHARE)?;
        // SAFETY: pinned and locked.
        let page = unsafe { PageRef::from_raw(bufmgr_seams::buffer_get_page::call(buf)) };
        record_free_space(index, blkno, page, m)?;
        bufmgr::UnlockReleaseBuffer(buf)?;
    }
    freespace::FreeSpaceMapVacuum(index)
}

/// BuildIndex.
fn build_index<'mcx>(
    mcx: Mcx<'mcx>,
    table: Option<(&Relation<'mcx>, &mut IndexInfo<'mcx>)>,
    index: &Relation<'mcx>,
    fork: ForkNumber,
) -> PgResult<IndexBuildResult> {
    let mut build = Build::new(index, fork)?;
    let memory = init_small::globals::maintenance_work_mem() as usize * 1024;
    let mut leader = None;
    if let Some((heap, index_info)) = &table {
        pgstat_progress_update_param(PROGRESS_CREATEIDX_SUBPHASE, PROGRESS_HNSW_PHASE_LOAD);
        let request = parallel_workers(heap, index_info);
        if request > 0 {
            let entry = ("HnswParallelBuildMain", parallel_build_main as _);
            let concurrent = index_info.ii_Concurrent;
            // C's shared area leaves room beside it, and its last MiB stays free for what is being inserted.
            let area = if memory > 3 * MIB {
                memory - 3 * MIB
            } else {
                memory
            };
            let graph = || Ok(RwLock::new(Graph::new(area.saturating_sub(MIB))));
            leader = Leader::begin(heap, index, concurrent, request, entry, graph)?;
        }
    }
    let serial;
    let graph = match &leader {
        Some(leader) => &leader.shared.state,
        None => {
            serial = RwLock::new(Graph::new(memory));
            &serial
        }
    };
    let heap_tuples = match (table, &leader) {
        (None, _) => 0.0,
        (Some((heap, index_info)), None) => build.scan(mcx, heap, index_info, graph, None, true)?,
        (Some((heap, index_info)), Some(leader)) => {
            debug(
                format!("using {} parallel workers", leader.workers),
                "HnswBeginParallel",
            )?;
            parallel_scan_and_insert(mcx, heap, index, &leader.shared, "leader")?;
            let all = leader.wait()?;
            index_info.ii_BrokenHotChain |= all.brokenhotchain;
            all.reltuples
        }
    };
    let index_tuples = {
        let graph = &mut *write(graph);
        if !graph.flushed {
            build.target.flush(graph)?;
        }
        *graph.indtuples.get_mut() as f64
    };
    if let Some(leader) = leader {
        leader.end()?;
    }

    if relation_needs_wal(index) || fork == ForkNumber::INIT_FORKNUM {
        let nblocks = bufmgr::RelationGetNumberOfBlocksInFork(index, fork)?;
        xloginsert::log_newpage_range(index, fork, 0, nblocks, true)?;
    }
    if build.inserter.support.kind.uses_free_space_map() && fork == ForkNumber::MAIN_FORKNUM {
        record_all_free_space(index, build.target.m)?;
    }
    Ok(IndexBuildResult {
        heap_tuples,
        index_tuples,
    })
}

pub fn hnswbuild<'mcx>(
    mcx: Mcx<'mcx>,
    heap: &Relation<'mcx>,
    index: &Relation<'mcx>,
    index_info: &mut IndexInfo<'mcx>,
) -> PgResult<IndexBuildResult> {
    build_index(
        mcx,
        Some((heap, index_info)),
        index,
        ForkNumber::MAIN_FORKNUM,
    )
}

pub fn hnswbuildempty(index: &Relation<'_>) -> PgResult<()> {
    let owner = MemoryContext::new_wholesale("hnsw buildempty");
    build_index(owner.mcx(), None, index, ForkNumber::INIT_FORKNUM)?;
    Ok(())
}
