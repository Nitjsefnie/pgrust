//! nbtsort.c parallel build: what its workers do (_bt_parallel_scan_and_sort), on `build_parallel`'s frame.

use std::sync::Arc;

use ::mcx::Mcx;
use ::types_error::PgResult;
use ::types_rel::Relation;
use backend_progress::pgstat_progress_update_param;
use backend_progress::progress::PROGRESS_CREATEIDX_SUBPHASE;
use build_parallel::{Leader, Scanned, Shared};
use execindexing::IndexInfo;
use tuplesort::{Sharedsort, SortCoordinate, Tuplesort, TUPLESORT_NONE};

use crate::spool::{Parts, Spool};
use crate::{PROGRESS_BTREE_PHASE_PERFORMSORT_1, PROGRESS_BTREE_PHASE_PERFORMSORT_2};

/// `BTShared`'s own part.
pub(crate) struct BTShared {
    isunique: bool,
    nulls_not_distinct: bool,
    scantuplesortstates: i32,
    pub(crate) sharedsort: Arc<Sharedsort>,
    pub(crate) sharedsort2: Option<Arc<Sharedsort>>,
    pub(crate) parts: Parts,
}

/// `_bt_begin_parallel`: launch the workers and join the heap scan as a participant.
pub(crate) fn bt_begin_parallel<'mcx>(
    mcx: Mcx<'mcx>,
    heap: &Relation<'mcx>,
    index: &Relation<'mcx>,
    index_info: &IndexInfo<'mcx>,
    request: i32,
) -> PgResult<Option<Leader<BTShared>>> {
    let scantuplesortstates = request + 1;
    let sort = || tuplesort::tuplesort_initialize_shared(scantuplesortstates);
    let entry = ("_bt_parallel_build_main", bt_parallel_build_main as _);
    let leader = Leader::begin(
        heap,
        index,
        index_info.ii_Concurrent,
        request,
        entry,
        || {
            Ok(BTShared {
                isunique: index_info.ii_Unique,
                nulls_not_distinct: index_info.ii_NullsNotDistinct,
                scantuplesortstates,
                sharedsort: sort()?,
                sharedsort2: if index_info.ii_Unique {
                    Some(sort()?)
                } else {
                    None
                },
                parts: Parts::default(),
            })
        },
    )?;
    if let Some(leader) = &leader {
        // With fewer workers than requested this share is somewhat larger than the workers'.
        let sortmem = init_small::globals::maintenance_work_mem() / (leader.workers + 1);
        bt_parallel_scan_and_sort(mcx, heap, index, &leader.shared, sortmem, true)?;
    }
    Ok(leader)
}

/// `_bt_parallel_build_main`: a launched worker's whole job.
fn bt_parallel_build_main(pshared: &parallel::ParallelShared) -> PgResult<()> {
    build_parallel::worker(pshared, |mcx, heap, index, shared: &Shared<BTShared>| {
        let sortmem =
            init_small::globals::maintenance_work_mem() / shared.state.scantuplesortstates;
        bt_parallel_scan_and_sort(mcx, heap, index, shared, sortmem, false)
    })
}

/// `_bt_parallel_scan_and_sort`: scan this participant's share of the heap
/// into its own partial tuplesort(s), sort them, and report the totals.
fn bt_parallel_scan_and_sort<'mcx>(
    mcx: Mcx<'mcx>,
    heap: &Relation<'mcx>,
    index: &Relation<'mcx>,
    shared: &Shared<BTShared>,
    sortmem: i32,
    progress: bool,
) -> PgResult<()> {
    let bt = &shared.state;
    let coordinate = |sharedsort: &Arc<Sharedsort>| SortCoordinate {
        is_worker: true,
        n_participants: -1,
        sharedsort: Arc::clone(sharedsort),
    };
    let own = coordinate(&bt.sharedsort);
    let mut sortstate = Spool::begin(
        heap,
        index,
        bt.isunique,
        bt.nulls_not_distinct,
        sortmem,
        Some(&own),
        Some(&bt.parts),
    )?;
    // The dead-tuple spool gets work_mem, unless this participant's share is
    // smaller.
    let memory2 = sortmem.min(init_small::globals::work_mem());
    let begin = |s| {
        let begin = Tuplesort::begin_index_btree_coordinated;
        begin(
            heap,
            index,
            false,
            false,
            memory2,
            Some(&coordinate(s)),
            TUPLESORT_NONE,
        )
    };
    let mut spool2 = bt.sharedsort2.as_ref().map(begin).transpose()?;

    let mut index_info = execindexing::BuildIndexInfo(mcx, index)?;
    index_info.ii_Concurrent = shared.isconcurrent;
    let mut part = Scanned::default();
    part.reltuples = execindexing::table_index_build_scan_parallel(
        mcx,
        heap,
        index,
        &mut index_info,
        progress,
        &shared.scan,
        |_index_rel, tid, values, isnull, tuple_is_alive| {
            match &mut spool2 {
                Some(dead) if !tuple_is_alive => {
                    part.havedead = true;
                    dead.putindextuplevalues(*tid, values, isnull)?;
                }
                _ => sortstate.putindextuplevalues(*tid, values, isnull)?,
            }
            part.indtuples += 1.0;
            Ok(())
        },
    )?;

    if progress {
        pgstat_progress_update_param(
            PROGRESS_CREATEIDX_SUBPHASE,
            PROGRESS_BTREE_PHASE_PERFORMSORT_1,
        );
    }
    sortstate.finish_part()?;
    if let Some(s2) = spool2.as_mut() {
        if progress {
            pgstat_progress_update_param(
                PROGRESS_CREATEIDX_SUBPHASE,
                PROGRESS_BTREE_PHASE_PERFORMSORT_2,
            );
        }
        s2.performsort()?;
    }

    part.brokenhotchain = index_info.ii_BrokenHotChain;
    shared.finished(part);
    Ok(())
}
