//! What nbtsort.c, hnswbuild.c and ivfbuild.c each repeat around a parallel index build. Workers are threads
//! (docs/parallel-query-design.md): the shm_toc entries are the fields of one `Arc`, and the leader waits on its latch
//! instead of a condition variable.

use std::any::Any;
use std::sync::Arc;

use mcx::{Mcx, MemoryContext};
use pgsync::{lock, Mutex};
use tableam::ParallelTableScanDescShared;
use types_core::instrument::{BufferUsage, WalUsage};
use types_core::{Oid, ProcNumber};
use types_error::PgResult;
use types_rel::lock::{AccessExclusiveLock, RowExclusiveLock, ShareLock, ShareUpdateExclusiveLock};
use types_rel::Relation;
use types_storage::waiteventset::{WL_EXIT_ON_PM_DEATH, WL_LATCH_SET, WL_TIMEOUT};

// PG_WAIT_IPC + the ParallelCreateIndexScan row of wait_event_names.txt.
const WAIT_EVENT_PARALLEL_CREATE_INDEX_SCAN: u32 = 0x0800_0000 + 39;

// Bounds a lost wakeup.
const LEADER_RECHECK_MS: i64 = 1000;

/// What all participants read, `state` being the access method's own.
pub struct Shared<T> {
    heaprelid: Oid,
    indexrelid: Oid,
    pub isconcurrent: bool,
    queryid: i64,
    query_text: Option<String>,
    leader_proc: ProcNumber,
    done: Mutex<(i32, Scanned)>,
    pub scan: ParallelTableScanDescShared,
    usage: Mutex<Vec<(BufferUsage, WalUsage)>>,
    pub state: T,
}

/// What the scan of one participant, or of all, found.
#[derive(Clone, Copy, Default)]
pub struct Scanned {
    pub reltuples: f64,
    pub indtuples: f64,
    pub havedead: bool,
    pub brokenhotchain: bool,
}

impl<T> Shared<T> {
    /// A participant is through with its part.
    pub fn finished(&self, part: Scanned) {
        {
            let (participants, all) = &mut *lock(&self.done);
            *participants += 1;
            all.reltuples += part.reltuples;
            all.indtuples += part.indtuples;
            all.havedead |= part.havedead;
            all.brokenhotchain |= part.brokenhotchain;
        }
        latch::set_latch(&lmgr_proc::GetPGProcByNumber(self.leader_proc).procLatch);
    }
}

/// The leader's handle on a parallel build in progress.
pub struct Leader<T> {
    pcxt: parallel::ParallelContextId,
    pub workers: i32,
    pub shared: Arc<Shared<T>>,
    snapshot: Option<snapmgr::Snapshot>,
}

fn give_up(pcxt: parallel::ParallelContextId, snapshot: &Option<snapmgr::Snapshot>) {
    if snapshot.is_some() {
        snapmgr::UnregisterSnapshot(snapshot.as_ref());
    }
    let _ = parallel::DestroyParallelContext(pcxt);
    xact::ExitParallelMode();
}

impl<T: Send + Sync + 'static> Leader<T> {
    /// Launches up to `request` workers on `entry`, whose body is [`worker`]. None when none started.
    pub fn begin(
        heap: &Relation<'_>,
        index: &Relation<'_>,
        isconcurrent: bool,
        request: i32,
        entry: (&'static str, parallel::ParallelWorkerEntry),
        state: impl FnOnce() -> PgResult<T>,
    ) -> PgResult<Option<Leader<T>>> {
        debug_assert!(request > 0);
        parallel::register_parallel_worker_entrypoint(entry.0, entry.1);
        xact::EnterParallelMode();
        let pcxt = match parallel::CreateParallelContext("postgres", entry.0, request) {
            Ok(p) => p,
            Err(e) => {
                xact::ExitParallelMode();
                return Err(e);
            }
        };
        // A normal build checks visibility itself; a concurrent one indexes what one MVCC snapshot sees.
        let snapshot = if isconcurrent {
            let snap = snapmgr::GetTransactionSnapshot()?;
            snapmgr::RegisterSnapshot(Some(&snap))?
        } else {
            None
        };
        let setup = || -> PgResult<Arc<Shared<T>>> {
            parallel::InitializeParallelDSM(pcxt)?;
            let mut scan = ParallelTableScanDescShared::default();
            tableam::table_parallelscan_initialize(heap, &mut scan, &snapshot)?;
            let usage = (BufferUsage::default(), WalUsage::default());
            let workers = parallel::nworkers(pcxt).max(0) as usize;
            Ok(Arc::new(Shared {
                heaprelid: heap.rd_id,
                indexrelid: index.rd_id,
                isconcurrent,
                queryid: backend_status::pgstat_get_my_query_id(),
                query_text: elog::with_debug_query_string(|q| q.map(str::to_owned)),
                leader_proc: init_small::globals::MyProcNumber(),
                done: Mutex::default(),
                scan,
                usage: Mutex::new(mcx::std_vec_from_elem("access", usage, workers)?),
                state: state()?,
            }))
        };
        let shared = match setup() {
            Ok(s) => s,
            Err(e) => {
                give_up(pcxt, &snapshot);
                return Err(e);
            }
        };
        parallel::set_private(pcxt, Arc::clone(&shared) as Arc<dyn Any + Send + Sync>);
        parallel::LaunchParallelWorkers(pcxt)?;
        let workers = parallel::nworkers_launched(pcxt);
        let leader = Leader {
            pcxt,
            workers,
            shared,
            snapshot,
        };
        if workers == 0 {
            leader.end()?;
            return Ok(None);
        }
        Ok(Some(leader))
    }

    /// Waits until every participant, the leader included, has finished.
    pub fn wait(&self) -> PgResult<Scanned> {
        // A worker that failed to start must not hang the leader.
        parallel::WaitForParallelWorkersToAttach(self.pcxt)?;
        let latch = init_small::globals::MyLatch().expect("index build leader without MyLatch");
        loop {
            let (participants, all) = *lock(&self.shared.done);
            if participants == self.workers + 1 {
                return Ok(all);
            }
            latch::WaitLatch(
                Some(latch),
                WL_LATCH_SET | WL_TIMEOUT | WL_EXIT_ON_PM_DEATH,
                LEADER_RECHECK_MS,
                WAIT_EVENT_PARALLEL_CREATE_INDEX_SCAN,
            )?;
            latch::ResetLatch(latch);
            postgres_seams::check_for_interrupts::call()?;
        }
    }

    /// Waits for the workers' end and leaves parallel mode.
    pub fn end(self) -> PgResult<()> {
        parallel::WaitForParallelWorkersToFinish(self.pcxt)?;
        for (buf, wal) in lock(&self.shared.usage)
            .iter()
            .take(self.workers.max(0) as usize)
        {
            instrument::instr_accum_parallel_query(buf, wal);
        }
        if self.snapshot.is_some() {
            snapmgr::UnregisterSnapshot(self.snapshot.as_ref());
        }
        parallel::DestroyParallelContext(self.pcxt)?;
        xact::ExitParallelMode();
        Ok(())
    }
}

/// A launched worker's job, of which `build` is its part.
pub fn worker<T: Send + Sync + 'static>(
    pshared: &parallel::ParallelShared,
    build: impl for<'m> FnOnce(Mcx<'m>, &Relation<'m>, &Relation<'m>, &Shared<T>) -> PgResult<()>,
) -> PgResult<()> {
    let shared = pshared
        .private()
        .expect("index build worker without shared state");
    let shared = shared
        .downcast::<Shared<T>>()
        .expect("another build's shared state");

    let _debug_query = shared
        .query_text
        .as_deref()
        .map(elog::debug_query_string_scope);
    backend_status::pgstat_report_activity(
        backend_status::BackendState::STATE_RUNNING,
        shared.query_text.as_deref(),
    );
    // The lock modes index.c already holds in the leader.
    let (heap_lock, index_lock) = if shared.isconcurrent {
        (ShareUpdateExclusiveLock, RowExclusiveLock)
    } else {
        (ShareLock, AccessExclusiveLock)
    };
    backend_status::pgstat_report_query_id(shared.queryid, false);

    let ctx = MemoryContext::new("parallel index build worker");
    let heap = table::table_open(ctx.mcx(), shared.heaprelid, heap_lock)?;
    let index = indexam::index_open(ctx.mcx(), shared.indexrelid, index_lock)?;
    let before = instrument::instr_start_parallel_query();
    build(ctx.mcx(), &heap, &index, &shared)?;
    let me = parallel::ParallelWorkerNumber().max(0) as usize;
    if let Some(slot) = lock(&shared.usage).get_mut(me) {
        *slot = instrument::instr_end_parallel_query(&before);
    }
    indexam::index_close(index, index_lock)?;
    table::table_close(heap, heap_lock)
}
