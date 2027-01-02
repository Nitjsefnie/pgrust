//! The parallel part of ivfbuild.c: every participant assigns its share of the rows to the centers and sorts them, and
//! the leader merges the sorted shares.

use std::sync::Arc;

use build_parallel::{Leader, Scanned, Shared};
use execindexing::IndexInfo;
use init_small::globals::maintenance_work_mem;
use mcx::Mcx;
use tuplesort::{Sharedsort, SortCoordinate};
use types_core::ForkNumber;
use types_error::{ErrorLocation, PgResult, DEBUG1};
use types_rel::Relation;

use crate::kmeans::Values;
use crate::Build;

/// IvfflatShared's own part.
pub struct Sorting {
    centers: Arc<Values>,
    sort: Arc<Sharedsort>,
    participants: i32,
}

fn debug(message: String, function: &'static str) -> PgResult<()> {
    elog::ereport(DEBUG1)
        .errmsg(message)
        .finish(ErrorLocation::new(file!(), line!() as i32, function))
}

/// IvfflatBeginParallel up to where the leader joins in.
pub fn begin(
    heap: &Relation<'_>,
    index: &Relation<'_>,
    info: &IndexInfo<'_>,
    centers: &Arc<Values>,
) -> PgResult<Option<Leader<Sorting>>> {
    let request = info.ii_ParallelWorkers;
    let entry = ("IvfflatParallelBuildMain", build_main as _);
    let leader = Leader::begin(heap, index, info.ii_Concurrent, request, entry, || {
        Ok(Sorting {
            centers: Arc::clone(centers),
            sort: tuplesort::tuplesort_initialize_shared(request + 1)?,
            participants: request + 1,
        })
    })?;
    if let Some(leader) = &leader {
        debug(
            format!("using {} parallel workers", leader.workers),
            "IvfflatBeginParallel",
        )?;
    }
    Ok(leader)
}

/// The leader's sort: the merge of what the participants have sorted.
pub fn merge(leader: &Leader<Sorting>) -> SortCoordinate {
    SortCoordinate {
        is_worker: false,
        n_participants: leader.workers + 1,
        sharedsort: Arc::clone(&leader.shared.state.sort),
    }
}

/// IvfflatLeaderParticipateAsWorker.
pub fn lead<'mcx>(
    mcx: Mcx<'mcx>,
    heap: &Relation<'mcx>,
    index: &Relation<'mcx>,
    leader: &Leader<Sorting>,
) -> PgResult<()> {
    let memory = maintenance_work_mem() / (leader.workers + 1);
    scan_and_sort(mcx, heap, index, &leader.shared, memory, "leader")
}

/// IvfflatParallelBuildMain.
fn build_main(pshared: &parallel::ParallelShared) -> PgResult<()> {
    build_parallel::worker(pshared, |mcx, heap, index, shared: &Shared<Sorting>| {
        let memory = maintenance_work_mem() / shared.state.participants;
        scan_and_sort(mcx, heap, index, shared, memory, "worker")
    })
}

/// IvfflatParallelScanAndSort.
fn scan_and_sort<'mcx>(
    mcx: Mcx<'mcx>,
    heap: &Relation<'mcx>,
    index: &Relation<'mcx>,
    shared: &Shared<Sorting>,
    memory: i32,
    who: &str,
) -> PgResult<()> {
    let mut info = execindexing::BuildIndexInfo(mcx, index)?;
    info.ii_Concurrent = shared.isconcurrent;
    let mut build = Build::new(mcx, index, ForkNumber::MAIN_FORKNUM)?;
    let Sorting { centers, sort, .. } = &shared.state;
    let mut sort = build.begin_sort(memory)?.coordinated(&SortCoordinate {
        is_worker: true,
        n_participants: -1,
        sharedsort: Arc::clone(sort),
    });
    let (table, scan) = ((heap, &mut info), Some(&shared.scan));
    let (reltuples, indtuples) = build.assign(table, centers, &mut sort, scan, who == "leader")?;
    sort.performsort()?;
    shared.finished(Scanned {
        reltuples,
        indtuples,
        brokenhotchain: info.ii_BrokenHotChain,
        ..Scanned::default()
    });
    debug(
        format!("{who} processed {reltuples} tuples"),
        "IvfflatParallelScanAndSort",
    )
}
