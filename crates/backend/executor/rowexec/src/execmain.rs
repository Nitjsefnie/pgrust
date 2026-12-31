//! One statement's execution by rows (execMain.c): start, run, rewind, finish, end.

mod init;
use init::*;

use std::rc::Rc;

use ::executils::EStateData;
use ::mcx::{McxOwned, MemoryContext};
use ::tcop_dest::DestReceiver;
use ::types_core::CommandId;
use ::types_error::{PgError, PgResult};
use ::types_nodes::nodes_enums::CmdType;
use ::types_nodes::plannodes::PlannedStmt;
use ::types_portal::{ParamListHandle, QueryEnvHandle};
use ::types_scan::sdir::ScanDirection;
use ::types_slot::{SlotData, EXEC_FLAG_BACKWARD, EXEC_FLAG_EXPLAIN_ONLY, EXEC_FLAG_SKIP_TRIGGERS};
use ::types_tuple::TupleDescData;

use crate::position::Position;
use crate::procnode::{
    exec_end_node, exec_init_node, exec_proc_node, exec_shutdown_node, PlanStateNode,
};

type Snapshot = ::execmain_seams::Snapshot;

pub struct ExecData<'mcx> {
    pub estate: EStateData<'mcx>,
    pub planstate: Option<PlanStateNode<'mcx>>,
}

::mcx::bind!(pub ExecTy => ExecData<'mcx>);

::mcx::forget_safe_struct!(ExecData<'_> { estate, planstate });

impl Drop for ExecData<'_> {
    fn drop(&mut self) {
        for i in 0..self.estate.es_subplanstates.len() {
            let cell = self.estate.es_subplanstates[i];
            // SAFETY: init_plan created this arena cell.
            let slot = unsafe { &mut *cell.0.cast::<Option<PlanStateNode<'_>>>().as_ptr() };
            drop(slot.take());
        }
        while let Some((p, dropper)) = self.estate.es_subplan_expr_states.pop() {
            // SAFETY: registered by exec_init_sub_plan_expr; dropped once here.
            unsafe { dropper(p) };
        }
        self.estate.es_subplan_param_indexed = 0;
        self.estate.es_subplan_param_index.clear();
    }
}

/// What a statement's execution is started from. The plan, the text, the parameters and the environment outlive it.
pub struct Request {
    pub pstmt: &'static PlannedStmt<'static>,
    pub source: &'static str,
    pub snapshot: Option<Snapshot>,
    pub crosscheck: Option<Snapshot>,
    pub params: ParamListHandle,
    pub query_env: QueryEnvHandle,
    pub instrument: i32,
    /// The plan's root ends in two junk columns, the ctid and the tableoid of the row WHERE CURRENT OF names.
    pub identity: bool,
}

/// The execution between its start and its end; dropped on an error, it frees what it holds.
pub struct RowRun {
    pub(crate) exec: McxOwned<ExecTy>,
    pstmt: &'static PlannedStmt<'static>,
    tup_desc: Rc<TupleDescData<'static>>,
    triggers: bool,
    identity: bool,
    pub(crate) last: Option<Position>,
}

/// Whether this executor may run the plan.
pub fn runs(pstmt: &PlannedStmt<'_>) -> bool {
    use CmdType::*;
    matches!(
        pstmt.commandType,
        CMD_SELECT | CMD_INSERT | CMD_UPDATE | CMD_DELETE | CMD_MERGE
    )
}

/// `standard_ExecutorStart`, of a plan `runs` allows.
pub fn start(req: Request, mut eflags: i32) -> PgResult<RowRun> {
    let pstmt = req.pstmt;
    let explain = eflags & EXEC_FLAG_EXPLAIN_ONLY != 0;
    if !explain && (::guc_tables::vars::XactReadOnly.read() || ::xact::IsInParallelMode()) {
        exec_check_xact_read_only(pstmt)?;
    }
    let mut output_cid: CommandId = 0;
    match pstmt.commandType {
        CmdType::CMD_SELECT => {
            if !pstmt.rowMarks.is_nil() || pstmt.hasModifyingCTE {
                output_cid = ::xact::GetCurrentCommandId(true)?;
            }
            if !pstmt.hasModifyingCTE {
                eflags |= EXEC_FLAG_SKIP_TRIGGERS;
            }
        }
        CmdType::CMD_INSERT | CmdType::CMD_DELETE | CmdType::CMD_UPDATE | CmdType::CMD_MERGE => {
            output_cid = ::xact::GetCurrentCommandId(true)?;
        }
        other => return Err(unrecognized_operation(other)),
    }
    let triggers = !explain && eflags & EXEC_FLAG_SKIP_TRIGGERS == 0;
    let snapshot = ::snapmgr::RegisterSnapshot(req.snapshot.as_ref())?;
    let crosscheck = ::snapmgr::RegisterSnapshot(req.crosscheck.as_ref())?;
    if triggers {
        ::trigger::AfterTriggerBeginQuery();
    }
    let mut exec =
        McxOwned::<ExecTy>::try_new(MemoryContext::new_wholesale("ExecutorState"), |mcx| {
            Ok(ExecData {
                estate: EStateData::new_in(mcx),
                planstate: None,
            })
        })?;
    let tup_desc = exec.with_mut_mcx(|mcx, data| {
        // SAFETY: the plan is read only and outlives the execution (`Request`).
        let pstmt = unsafe { shorten_pstmt(pstmt) };
        let es = &mut data.estate;
        if !req.params.is_null() {
            // SAFETY: the registered list outlives the execution (`Request`).
            es.es_param_list_info = Some(unsafe { ::types_portal::params::resolve(req.params) });
            es.es_param_fetch = ::types_portal::params::fetch_hook(req.params);
        }
        let n = pstmt.paramExecTypes.len();
        es.es_param_exec_vals
            .try_reserve_exact(n)
            .map_err(|_| mcx.oom(n))?;
        es.es_param_exec_vals.extend(core::iter::repeat_n(
            ::types_portal::params::ParamExecData::EMPTY,
            n,
        ));
        es.es_param_subplans
            .try_reserve_exact(n)
            .map_err(|_| mcx.oom(n))?;
        es.es_param_subplans.extend(core::iter::repeat_n(None, n));
        if !req.query_env.is_null() {
            // SAFETY: the registrant keeps the environment alive across the execution.
            es.es_queryEnv = Some(unsafe { ::queryenvironment::hold::resolve(req.query_env) });
        }
        es.es_sourceText = Some(req.source);
        es.es_output_cid = output_cid;
        es.es_snapshot = snapshot;
        es.es_crosscheck_snapshot = crosscheck;
        es.es_top_eflags = eflags;
        es.es_instrument = req.instrument;
        init_plan(data, pstmt, pstmt.commandType, eflags)
    })?;
    Ok(RowRun {
        exec,
        pstmt,
        tup_desc,
        triggers,
        identity: req.identity,
        last: None,
    })
}

impl RowRun {
    pub fn tup_desc(&self) -> &Rc<TupleDescData<'static>> {
        &self.tup_desc
    }

    /// The relations its writes opened, in order: each one's range table index and id.
    pub fn opened(&mut self) -> Vec<(u32, ::types_core::Oid)> {
        self.exec.with_mut(|ExecData { estate, .. }| {
            let opened = estate.es_opened_result_relations.iter();
            let rtis = opened.map(|r| r.ri_RangeTableIndex);
            rtis.map(|i| (i, estate.exec_rt_fetch(i).relid)).collect() // alloc: Cold
        })
    }

    /// The rows of the last run, or a write's.
    pub fn processed(&mut self) -> u64 {
        self.exec.with_mut(|data| data.estate.es_processed)
    }

    /// `standard_ExecutorRun`.
    pub fn run<'m>(
        &mut self,
        direction: ScanDirection,
        count: u64,
        dest: &mut DestReceiver<'m>,
        started: bool,
    ) -> PgResult<()> {
        let operation = self.pstmt.commandType;
        let send = operation == CmdType::CMD_SELECT || self.pstmt.hasReturning;
        let desc = self.tup_desc.clone();
        let last = self.identity.then_some(&mut self.last);
        self.exec.with_mut(|data| {
            data.estate.es_processed = 0;
            if send && !started {
                dest.startup(operation as i32, &desc)?;
            }
            if !::types_scan::sdir::ScanDirectionIsNoMovement(direction) {
                execute_plan(data, operation, send, count, direction, dest, last)?;
            }
            data.estate.es_total_processed += data.estate.es_processed;
            if send {
                dest.shutdown()?;
            }
            Ok(())
        })
    }

    /// `ExecutorRewind`.
    pub fn rewind(&mut self) -> PgResult<()> {
        self.exec.with_mut(|ExecData { estate, planstate }| {
            crate::execami::exec_re_scan(planstate.as_mut().expect("started"), estate)
        })
    }

    /// `standard_ExecutorFinish`: the writes of WITH queries nobody read to their end, then the AFTER triggers.
    pub fn finish(&mut self) -> PgResult<()> {
        self.exec.with_mut(|data| {
            exec_postprocess_plan(&mut data.estate)?;
            data.estate.es_finished = true;
            Ok::<(), Box<PgError>>(())
        })?;
        if core::mem::take(&mut self.triggers) {
            let rels: Vec<::trigger::TrigTargetDesc> = self
                .exec
                .with_mut(|data| data.estate.es_trig_result_descs.iter().cloned().collect()); // alloc: Cold
            ::trigger::AfterTriggerEndQuery(None, &rels)?;
        }
        Ok(())
    }

    /// `standard_ExecutorEnd`.
    pub fn end(mut self) -> PgResult<()> {
        self.exec
            .with_mut(|ExecData { estate, planstate }| -> PgResult<()> {
                if let Some(ps) = planstate.as_mut() {
                    exec_end_node(ps, estate)?;
                }
                for i in 0..estate.es_subplanstates.len() {
                    let cell = estate.es_subplanstates[i];
                    // SAFETY: init_plan made this cell; no subplan runs during the end.
                    let slot = unsafe { &mut *cell.0.cast::<Option<PlanStateNode<'_>>>().as_ptr() };
                    if let Some(mut ps) = slot.take() {
                        exec_end_node(&mut ps, estate)?;
                    }
                }
                while let Some((p, dropper)) = estate.es_subplan_expr_states.pop() {
                    // SAFETY: registered by exec_init_sub_plan_expr; dropped once here.
                    unsafe { dropper(p) };
                }
                estate.es_subplan_param_indexed = 0;
                estate.es_subplan_param_index.clear();
                estate.exec_reset_tuple_table(false);
                estate.exec_close_result_relations();
                estate.exec_close_range_table_relations()?;
                ::snapmgr::UnregisterSnapshot(estate.es_snapshot.take().as_ref());
                ::snapmgr::UnregisterSnapshot(estate.es_crosscheck_snapshot.take().as_ref());
                estate.teardown();
                debug_assert!(estate.owners_released());
                Ok(())
            })
    }
}

/// `ExecutePlan`. Always serial: a Gather below runs its plan itself.
fn execute_plan<'m, 'mcx>(
    data: &mut ExecData<'mcx>,
    operation: CmdType,
    send: bool,
    count: u64,
    direction: ScanDirection,
    dest: &mut DestReceiver<'m>,
    mut last: Option<&mut Option<Position>>,
) -> PgResult<()> {
    let ExecData { estate, planstate } = data;
    let planstate = planstate.as_mut().expect("started");
    estate.es_direction = direction;
    estate.es_use_parallel_mode = false;
    let sidecar = dest.tuplestore_capture_sidecar();
    let mut n: u64 = 0;
    loop {
        estate.reset_per_tuple_expr_context();
        let Some(mut slot_id) = exec_proc_node(planstate, estate)? else {
            break;
        };
        if let Some(last) = last.as_deref_mut() {
            *last = crate::position::carried(estate.slot_mut(slot_id));
        }
        if estate.es_junkFilter.is_some() {
            slot_id = execjunk::exec_filter_junk(estate, slot_id);
        }
        if send {
            let slot = estate.slot_mut(slot_id);
            // SAFETY: the receiver copies the values out during the call and keeps no borrow of the slot.
            let slot: &mut SlotData<'m> =
                unsafe { &mut *(slot as *mut SlotData<'mcx>).cast::<SlotData<'m>>() };
            if !dest.receive_slot(slot)? {
                break;
            }
            if let Some(store) = sidecar {
                let at = match last.as_deref() {
                    Some(last) => *last,
                    None => crate::position::scanned(planstate, estate),
                };
                let (rel, tid) = at.unwrap_or((0, 0));
                ::tuplestore::hold::tidstore_put(store, rel, tid)?;
            }
        }
        if operation == CmdType::CMD_SELECT {
            estate.es_processed += 1;
        }
        n += 1;
        if n == count {
            break;
        }
    }
    if estate.es_top_eflags & EXEC_FLAG_BACKWARD == 0 {
        exec_shutdown_node(planstate, estate)?;
    }
    Ok(())
}

/// # Safety
/// The plan must outlive `'mcx`; it is only read.
unsafe fn shorten_pstmt<'mcx>(p: &'static PlannedStmt<'static>) -> &'mcx PlannedStmt<'mcx> {
    unsafe { &*(p as *const PlannedStmt<'static>).cast::<PlannedStmt<'mcx>>() }
}

fn unrecognized_operation(operation: CmdType) -> Box<PgError> {
    Box::new(PgError::error(format!(
        "unrecognized operation code: {}",
        operation as i32
    )))
}
