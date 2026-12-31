mod nodes;
mod shape;
pub use nodes::*;
mod children;
pub(crate) use children::*;
mod arms;
pub(crate) use arms::*;
mod init_join;
pub(crate) use init_join::*;
mod init_scan;
pub(crate) use init_scan::*;
mod init_upper;
pub(crate) use init_upper::*;
mod append;
pub(crate) use append::*;
mod instrument;
pub use instrument::*;
mod close;
pub use close::*;
mod bitmap;
pub use bitmap::*;

use std::rc::Rc;

use ::execexpr::{EvalSlots, ExprState};
use ::executils::{EStateData, EcxtId, ExecSlotId};
use ::mcx::{Mcx, PgBox};
use ::types_error::{PgError, PgResult, ERRCODE_FEATURE_NOT_SUPPORTED};
use ::types_nodes::node_tree::Node;
use ::types_nodes::plannodes::Plan;
use ::types_nodes::NodeTag;
use ::types_slot::{SlotData, TupleSlotKind};
use ::types_tuple::TupleDescData;

use crate::nodeprojectset::{
    exec_end_project_set, exec_init_project_set, exec_project_set, ProjectSetState,
};
use crate::noderesult::{exec_end_result, exec_init_result, exec_result, ResultState};

pub struct PlanStateBase<'mcx> {
    pub plan: &'mcx Plan<'mcx>,
    pub ps_ExprContext: Option<EcxtId>,
    // 'static, not 'mcx: result descriptors are Rc-shared with the QueryDesc
    // (C aliases the same pointer as queryDesc->tupDesc).
    pub ps_ResultTupleDesc: Option<Rc<TupleDescData<'static>>>,
    pub ps_ResultTupleSlot: Option<ExecSlotId>,
    pub ps_ProjInfo: Option<PgBox<'mcx, ExprState<'mcx>>>,
    pub qual: Option<PgBox<'mcx, ExprState<'mcx>>>,
}

// C's ExecProcNodeInstr pointer swap: instrumented trees wrap every node at
// init, so uninstrumented dispatch carries no per-tuple flag test.
pub struct InstrumentedNode<'mcx> {
    pub inner: PlanStateNode<'mcx>,
    pub instr_idx: u32,
    /// plan_ids of the node's initPlan SubPlans (the cells C's
    /// planstate_tree_walker reaches through `initPlan`).
    pub init_plan_ids: ::mcx::PgVec<'mcx, u32>,
}

pub enum PlanStateNode<'mcx> {
    Result(ResultState<'mcx>),
    ProjectSet(PgBox<'mcx, ProjectSetState<'mcx>>),
    SeqScan(::nodeseqscan::SeqScanState<'mcx>),
    SampleScan(PgBox<'mcx, ::nodesamplescan::SampleScanState<'mcx>>),
    FunctionScan(PgBox<'mcx, ::nodefunctionscan::FunctionScanState<'mcx>>),
    ValuesScan(PgBox<'mcx, ::nodevaluesscan::ValuesScanState<'mcx>>),
    TableFuncScan(PgBox<'mcx, ::nodetablefuncscan::TableFuncScanState<'mcx>>),
    CteScan(PgBox<'mcx, ::nodectescan::CteScanState<'mcx>>),
    IndexScan(::nodeindexscan::IndexScanState<'mcx>),
    TidScan(::nodetidscan::TidScanState<'mcx>),
    TidRangeScan(::nodetidrangescan::TidRangeScanState<'mcx>),
    IndexOnlyScan(PgBox<'mcx, ::nodeindexonlyscan::IndexOnlyScanState<'mcx>>),
    Agg(PgBox<'mcx, AggPlanState<'mcx>>),
    Sort(SortNode<'mcx>),
    IncrementalSort(PgBox<'mcx, IncrementalSortNode<'mcx>>),
    Material(PgBox<'mcx, MaterialNode<'mcx>>),
    Unique(PgBox<'mcx, UniqueNode<'mcx>>),
    Group(PgBox<'mcx, GroupNode<'mcx>>),
    Limit(LimitNode<'mcx>),
    LockRows(PgBox<'mcx, LockRowsNode<'mcx>>),
    ModifyTable(PgBox<'mcx, crate::modify::ModifyNode<'mcx>>),
    BitmapHeapScan(PgBox<'mcx, BitmapHeapPlanState<'mcx>>),
    BitmapIndexScan(::nodebitmapindexscan::BitmapIndexScanState<'mcx>),
    BitmapAnd(PgBox<'mcx, BitmapCombineState<'mcx>>),
    BitmapOr(PgBox<'mcx, BitmapCombineState<'mcx>>),
    NestLoop(NestLoopNode<'mcx>),
    HashJoin(PgBox<'mcx, HashJoinNode<'mcx>>),
    MergeJoin(PgBox<'mcx, MergeJoinNode<'mcx>>),
    WindowAgg(PgBox<'mcx, WindowAggNode<'mcx>>),
    Append(PgBox<'mcx, AppendNode<'mcx>>),
    MergeAppend(PgBox<'mcx, MergeAppendNode<'mcx>>),
    SubqueryScan(PgBox<'mcx, SubqueryScanNode<'mcx>>),
    SetOp(PgBox<'mcx, SetOpNode<'mcx>>),
    Memoize(PgBox<'mcx, MemoizeNode<'mcx>>),
    RecursiveUnion(PgBox<'mcx, RecursiveUnionNode<'mcx>>),
    WorkTableScan(PgBox<'mcx, ::nodeworktablescan::WorkTableScanState<'mcx>>),
    NamedTuplestoreScan(PgBox<'mcx, ::nodenamedtuplestorescan::NamedTuplestoreScanState<'mcx>>),
    Gather(PgBox<'mcx, GatherNode<'mcx>>),
    ForeignScan(PgBox<'mcx, ForeignScanNode<'mcx>>),
    // Last variant: existing discriminants keep their values, so the
    // uninstrumented jump-table dispatch compiles unchanged.
    Instrumented(PgBox<'mcx, InstrumentedNode<'mcx>>),
}

// Init-time tree node touched by &mut per tuple; rule-9 budget covers the per-row carriers inside.
const _: () = assert!(core::mem::size_of::<PlanStateNode<'static>>() <= 1024);

macro_rules! unported_nodes {
    ($tag:expr, { $($t:ident => $file:literal),+ $(,)? }) => {
        match $tag {
            $(NodeTag::$t => {
                return Err(Box::new(
                    PgError::error(concat!(
                        "plan node ", stringify!($t), " (", $file, ") is not yet implemented"
                    ))
                    .with_sqlstate(ERRCODE_FEATURE_NOT_SUPPORTED),
                ))
            })+
            other => types_error::elog_error!("ExecInitNode: unrecognized node type: {other:?}"),
        }
    };
}

/// `ExecInitNode` (execProcnode.c).
pub fn exec_init_node<'mcx>(
    node: Option<Node<'mcx>>,
    estate: &mut EStateData<'mcx>,
    eflags: i32,
) -> PgResult<Option<PlanStateNode<'mcx>>> {
    let Some(node) = node else {
        return Ok(None);
    };

    // C: check_stack_depth() (ExecInitNode, execProcnode.c) — bounds
    // user-code recursion (plpgsql/SQL-function/trigger re-entry via SPI).
    stack_depth_core::check_stack_depth()?;

    let result = match node.node_tag() {
        NodeTag::T_Result => {
            stack_depth_core::with_own_frame(|| init_result(node, estate, eflags))?
        }
        NodeTag::T_ProjectSet => {
            stack_depth_core::with_own_frame(|| init_project_set(node, estate, eflags))?
        }
        NodeTag::T_SeqScan => {
            stack_depth_core::with_own_frame(|| init_seq_scan(node, estate, eflags))?
        }
        NodeTag::T_SampleScan => {
            stack_depth_core::with_own_frame(|| init_sample_scan(node, estate, eflags))?
        }
        NodeTag::T_FunctionScan => {
            stack_depth_core::with_own_frame(|| init_function_scan(node, estate, eflags))?
        }
        NodeTag::T_TableFuncScan => {
            stack_depth_core::with_own_frame(|| init_table_func_scan(node, estate))?
        }
        NodeTag::T_ValuesScan => {
            stack_depth_core::with_own_frame(|| init_values_scan(node, estate))?
        }
        NodeTag::T_ForeignScan => {
            stack_depth_core::with_own_frame(|| init_foreign_scan(node, estate, eflags))?
        }
        NodeTag::T_CteScan => {
            stack_depth_core::with_own_frame(|| init_cte_scan(node, estate, eflags))?
        }
        NodeTag::T_IndexScan => {
            stack_depth_core::with_own_frame(|| init_index_scan(node, estate, eflags))?
        }
        NodeTag::T_TidScan => {
            stack_depth_core::with_own_frame(|| init_tid_scan(node, estate, eflags))?
        }
        NodeTag::T_TidRangeScan => {
            stack_depth_core::with_own_frame(|| init_tid_range_scan(node, estate, eflags))?
        }
        NodeTag::T_IndexOnlyScan => {
            stack_depth_core::with_own_frame(|| init_index_only_scan(node, estate, eflags))?
        }
        NodeTag::T_BitmapHeapScan => {
            stack_depth_core::with_own_frame(|| init_bitmap_heap_scan(node, estate, eflags))?
        }
        NodeTag::T_BitmapIndexScan => {
            stack_depth_core::with_own_frame(|| init_bitmap_index_scan(node, estate, eflags))?
        }
        NodeTag::T_BitmapAnd => {
            stack_depth_core::with_own_frame(|| init_bitmap_and(node, estate, eflags))?
        }
        NodeTag::T_BitmapOr => {
            stack_depth_core::with_own_frame(|| init_bitmap_or(node, estate, eflags))?
        }
        NodeTag::T_Material => {
            stack_depth_core::with_own_frame(|| init_material(node, estate, eflags))?
        }
        NodeTag::T_Memoize => {
            stack_depth_core::with_own_frame(|| init_memoize(node, estate, eflags))?
        }
        NodeTag::T_Sort => stack_depth_core::with_own_frame(|| init_sort(node, estate, eflags))?,
        NodeTag::T_IncrementalSort => {
            stack_depth_core::with_own_frame(|| init_incremental_sort(node, estate, eflags))?
        }
        NodeTag::T_Unique => {
            stack_depth_core::with_own_frame(|| init_unique(node, estate, eflags))?
        }
        NodeTag::T_Group => stack_depth_core::with_own_frame(|| init_group(node, estate, eflags))?,
        NodeTag::T_Limit => stack_depth_core::with_own_frame(|| init_limit(node, estate, eflags))?,
        NodeTag::T_LockRows => {
            stack_depth_core::with_own_frame(|| init_lock_rows(node, estate, eflags))?
        }
        NodeTag::T_ModifyTable => {
            stack_depth_core::with_own_frame(|| init_modify_table(node, estate, eflags))?
        }
        NodeTag::T_Agg => stack_depth_core::with_own_frame(|| init_agg(node, estate, eflags))?,
        NodeTag::T_WindowAgg => {
            stack_depth_core::with_own_frame(|| init_window_agg(node, estate, eflags))?
        }
        NodeTag::T_NestLoop => {
            stack_depth_core::with_own_frame(|| init_nest_loop(node, estate, eflags))?
        }
        NodeTag::T_HashJoin => {
            stack_depth_core::with_own_frame(|| init_hash_join(node, estate, eflags))?
        }
        NodeTag::T_MergeJoin => {
            stack_depth_core::with_own_frame(|| init_merge_join(node, estate, eflags))?
        }
        NodeTag::T_Append => {
            stack_depth_core::with_own_frame(|| init_append(node, estate, eflags))?
        }
        NodeTag::T_MergeAppend => {
            stack_depth_core::with_own_frame(|| init_merge_append(node, estate, eflags))?
        }
        NodeTag::T_SubqueryScan => {
            stack_depth_core::with_own_frame(|| init_subquery_scan(node, estate, eflags))?
        }
        NodeTag::T_SetOp => stack_depth_core::with_own_frame(|| init_set_op(node, estate, eflags))?,
        NodeTag::T_RecursiveUnion => {
            stack_depth_core::with_own_frame(|| init_recursive_union(node, estate, eflags))?
        }
        NodeTag::T_WorkTableScan => {
            stack_depth_core::with_own_frame(|| init_work_table_scan(node, estate, eflags))?
        }
        NodeTag::T_NamedTuplestoreScan => {
            stack_depth_core::with_own_frame(|| init_named_tuplestore_scan(node, estate, eflags))?
        }
        NodeTag::T_Gather | NodeTag::T_GatherMerge => {
            stack_depth_core::with_own_frame(|| -> PgResult<PlanStateNode<'mcx>> {
                let mcx = estate.es_query_cxt;
                let plan = node.as_plan().unwrap();
                let outer = exec_init_node(plan.lefttree, estate, eflags)?
                    .expect("a Gather has an outer plan");
                let state = crate::gather::exec_init_gather(node, estate, &outer)?;
                let outer = ::mcx::alloc_in(mcx, outer)?;
                Ok(PlanStateNode::Gather(::mcx::alloc_in(
                    mcx,
                    GatherNode { state, outer },
                )?))
            })?
        }
        tag => unported_nodes!(tag, {
            T_CustomScan => "nodeCustom.c",
            T_Hash => "nodeHash.c",
        }),
    };
    for sp_node in &node.as_plan().expect("plan-tree node").initPlan {
        let sp = sp_node.as_sub_plan().expect("initPlan cell is a SubPlan");
        crate::nodesubplan::exec_init_sub_plan(sp, estate)?;
    }
    if estate.es_instrument != 0 {
        return Ok(Some(instrument_node(result, node, estate)?));
    }
    Ok(Some(result))
}

fn instrument_node<'mcx>(
    mut inner: PlanStateNode<'mcx>,
    node: Node<'mcx>,
    estate: &mut EStateData<'mcx>,
) -> PgResult<PlanStateNode<'mcx>> {
    let id = node.as_plan().expect("plan-tree node").plan_node_id;
    let idx = usize::try_from(id).expect("plan_node_id is non-negative");
    if estate.es_instrumentation.len() <= idx {
        let grow = idx + 1 - estate.es_instrumentation.len();
        estate
            .es_instrumentation
            .try_reserve(grow)
            .map_err(|_| estate.es_query_cxt.oom(grow))?;
        ::mcx::pgvec_resize(
            &mut estate.es_instrumentation,
            idx + 1,
            ::types_core::instrument::Instrumentation::default(),
        )?;
    }
    ::instrument::instr_init(&mut estate.es_instrumentation[idx], estate.es_instrument);
    estate.es_instrumentation[idx].async_mode =
        node.as_plan().expect("plan-tree node").async_capable;
    // InstrCountFiltered1/2 target for the scan driver.
    if let Some(ss) = scan_state_of(&mut inner) {
        ss.instr_idx = Some(idx as u32);
    }
    // InstrCountFiltered1 target for the Agg HAVING qual (nodeAgg.c).
    if let PlanStateNode::Agg(aps) = &mut inner {
        aps.agg.instr_idx = Some(idx as u32);
    }
    // InstrCountFiltered1 targets for the Group HAVING qual (nodeGroup.c) and
    // the top-window qual (nodeWindowAgg.c).
    match &mut inner {
        PlanStateNode::Group(g) => g.state.instr_idx = Some(idx as u32),
        PlanStateNode::WindowAgg(w) => w.state.instr_idx = Some(idx as u32),
        PlanStateNode::ModifyTable(m) => m.instr = Some(idx as u32),
        _ => {}
    }
    let mut init_plan_ids = ::mcx::PgVec::new_in(estate.es_query_cxt);
    for sp_node in &node.as_plan().expect("plan-tree node").initPlan {
        let sp = sp_node.as_sub_plan().expect("initPlan cell is a SubPlan");
        init_plan_ids.push(sp.plan_id as u32);
    }
    Ok(PlanStateNode::Instrumented(::mcx::alloc_in(
        estate.es_query_cxt,
        InstrumentedNode {
            inner,
            instr_idx: idx as u32,
            init_plan_ids,
        },
    )?))
}

fn scan_state_of<'a, 'mcx>(
    node: &'a mut PlanStateNode<'mcx>,
) -> Option<&'a mut ::execscan::ScanState<'mcx>> {
    match node {
        PlanStateNode::SeqScan(ss) => Some(&mut ss.ss),
        PlanStateNode::SampleScan(ss) => Some(&mut ss.ss),
        PlanStateNode::FunctionScan(fs) => Some(&mut fs.ss),
        PlanStateNode::ValuesScan(vs) => Some(&mut vs.ss),
        PlanStateNode::ForeignScan(fs) => Some(&mut fs.state.ss),
        PlanStateNode::TableFuncScan(ts) => Some(&mut ts.ss),
        PlanStateNode::CteScan(cs) => Some(&mut cs.ss),
        PlanStateNode::WorkTableScan(wts) => Some(&mut wts.ss),
        PlanStateNode::NamedTuplestoreScan(nts) => Some(&mut nts.ss),
        PlanStateNode::SubqueryScan(s) => Some(&mut s.ss),
        PlanStateNode::IndexScan(is) => Some(&mut is.ss),
        PlanStateNode::TidScan(ts) => Some(&mut ts.ss),
        PlanStateNode::TidRangeScan(ts) => Some(&mut ts.ss),
        PlanStateNode::IndexOnlyScan(ios) => Some(&mut ios.ss),
        PlanStateNode::BitmapHeapScan(b) => Some(&mut b.scan.ss),
        _ => None,
    }
}

/// `ExecProcNode`: one match over the closed node set. Every arm is an
/// `#[inline(never)]` helper: inner nodes recurse here per row, and one
/// inlined arm grows every recursion's frame to the union of all arms
/// (fullscan gate profile: 11 saved pairs + 1.4KB frame per fetched tuple).
pub fn exec_proc_node<'mcx>(
    node: &mut PlanStateNode<'mcx>,
    estate: &mut EStateData<'mcx>,
) -> PgResult<Option<ExecSlotId>> {
    // P8 census, default OFF (Instrumented ticks via its inner recursion).
    match node {
        PlanStateNode::Instrumented(w) => exec_proc_node_instr(w, estate),
        PlanStateNode::Result(rs) => result_arm(rs, estate),
        PlanStateNode::ProjectSet(ps) => project_set_arm(ps, estate),
        PlanStateNode::SeqScan(ss) => seq_scan_arm(ss, estate),
        PlanStateNode::SampleScan(ss) => sample_scan_arm(ss, estate),
        PlanStateNode::FunctionScan(fs) => function_scan_arm(fs, estate),
        PlanStateNode::ValuesScan(vs) => values_scan_arm(vs, estate),
        PlanStateNode::ForeignScan(fs) => foreign_scan_arm(fs, estate),
        PlanStateNode::TableFuncScan(ts) => table_func_scan_arm(ts, estate),
        PlanStateNode::CteScan(cs) => cte_scan_arm(cs, estate),
        PlanStateNode::IndexScan(is) => index_scan_arm(is, estate),
        PlanStateNode::TidScan(ts) => tid_scan_arm(ts, estate),
        PlanStateNode::TidRangeScan(ts) => tid_range_scan_arm(ts, estate),
        PlanStateNode::IndexOnlyScan(ios) => index_only_scan_arm(ios, estate),
        PlanStateNode::Agg(aps) => agg_arm(aps, estate),
        PlanStateNode::WindowAgg(w) => window_agg_arm(w, estate),
        PlanStateNode::Sort(s) => sort_arm(s, estate),
        PlanStateNode::IncrementalSort(s) => incremental_sort_arm(s, estate),
        PlanStateNode::Material(m) => material_arm(m, estate),
        PlanStateNode::Memoize(m) => memoize_arm(m, estate),
        PlanStateNode::Unique(u) => unique_arm(u, estate),
        PlanStateNode::Group(g) => group_arm(g, estate),
        PlanStateNode::Limit(l) => limit_arm(l, estate),
        PlanStateNode::LockRows(l) => lockrows_arm(l, estate),
        PlanStateNode::ModifyTable(m) => modify_table_arm(m, estate),
        PlanStateNode::BitmapHeapScan(b) => bitmap_heap_scan_arm(b, estate),
        // nodeBitmapIndexscan.c:41 / nodeBitmapAnd.c:44 / nodeBitmapOr.c:45:
        // the pro-forma ExecProcNode stubs are elog(ERROR), never a panic.
        PlanStateNode::BitmapIndexScan(_) => Err(no_exec_proc_node_convention("BitmapIndexScan")),
        PlanStateNode::BitmapAnd(_) => Err(no_exec_proc_node_convention("BitmapAnd")),
        PlanStateNode::BitmapOr(_) => Err(no_exec_proc_node_convention("BitmapOr")),
        PlanStateNode::Append(a) => append_arm(a, estate),
        PlanStateNode::MergeAppend(m) => merge_append_arm(m, estate),
        PlanStateNode::SubqueryScan(s) => subquery_scan_arm(s, estate),
        PlanStateNode::SetOp(s) => set_op_arm(s, estate),
        PlanStateNode::RecursiveUnion(ru) => recursive_union_arm(ru, estate),
        PlanStateNode::WorkTableScan(wts) => work_table_scan_arm(wts, estate),
        PlanStateNode::NamedTuplestoreScan(nts) => named_tuplestore_scan_arm(nts, estate),
        PlanStateNode::NestLoop(nl) => nest_loop_arm(nl, estate),
        PlanStateNode::HashJoin(hj) => hash_join_arm(hj, estate),
        PlanStateNode::MergeJoin(mj) => merge_join_arm(mj, estate),
        PlanStateNode::Gather(g) => gather_arm(g, estate),
    }
}

// ExprContext slot triple + result slot as disjoint &mut borrows of es_tupleTable.
pub(crate) fn with_eval_slots<'mcx, R>(
    estate: &mut EStateData<'mcx>,
    ecxt: EcxtId,
    result: Option<ExecSlotId>,
    f: impl FnOnce(&mut EvalSlots<'_, 'mcx>, Option<&mut SlotData<'mcx>>, Mcx<'mcx>) -> PgResult<R>,
) -> PgResult<R> {
    with_eval_slots_outer(estate, ecxt, result, None, f)
}

/// [`with_eval_slots`] with the Outer slot overridden by the owning node's
/// explicit row (SubplanEvalHook contract: the override lives OUTSIDE
/// es_tupleTable, so it aliases none of the table-derived borrows).
pub(crate) fn with_eval_slots_outer<'mcx, R>(
    estate: &mut EStateData<'mcx>,
    ecxt: EcxtId,
    result: Option<ExecSlotId>,
    outer_override: Option<&mut SlotData<'mcx>>,
    f: impl FnOnce(&mut EvalSlots<'_, 'mcx>, Option<&mut SlotData<'mcx>>, Mcx<'mcx>) -> PgResult<R>,
) -> PgResult<R> {
    let mcx = estate.es_query_cxt;
    let (scan, inner, mut outer) = {
        let e = estate.ecxt(ecxt);
        (e.ecxt_scantuple, e.ecxt_innertuple, e.ecxt_outertuple)
    };
    if outer_override.is_some() {
        outer = None;
    }
    let table: &mut [SlotData<'mcx>] = &mut estate.es_tupleTable;
    let ids = [scan, inner, outer, result];
    for (i, id) in ids.iter().enumerate() {
        if let Some(a) = id {
            assert!((a.0 as usize) < table.len(), "slot id out of range");
            for later in &ids[i + 1..] {
                assert!(Some(*a) != *later, "aliased slot ids in expression eval");
            }
        }
    }
    let base = table.as_mut_ptr();
    // SAFETY: indices bounds-checked and pairwise-distinct above, so the four
    // derived &mut are disjoint elements of one live slice.
    let get = |id: Option<ExecSlotId>| id.map(|i| unsafe { &mut *base.add(i.0 as usize) });
    let mut slots = EvalSlots {
        scan: get(scan),
        inner: get(inner),
        outer: match outer_override {
            Some(o) => Some(o),
            None => get(outer),
        },
    };
    f(&mut slots, get(result), mcx)
}

// Exempt fields: released by release_owned/the per-node end fns before
// standard_executor_end forgets the bundle (Drop stays the abort path).
::mcx::forget_safe_struct!(
    PlanStateBase<'_> { plan, ps_ExprContext, ps_ResultTupleSlot;
        ps_ResultTupleDesc, ps_ProjInfo, qual },
    InstrumentedNode<'_> { inner, instr_idx, init_plan_ids },
    BitmapHeapPlanState<'_> { scan, bitmapqual },
    BitmapCombineState<'_> { substates },
    AggPlanState<'_> { agg, outer },
    WindowAggNode<'_> { state, outer },
    MaterialNode<'_> { state, outer },
    ForeignScanNode<'_> { state, outer },
    MemoizeNode<'_> { state, outer, outer_chg },
    SortNode<'_> { state, outer; outer_desc },
    IncrementalSortNode<'_> { state, outer },
    AppendNode<'_> { state, substates, subplan_origin, pending_chg },
    MergeAppendNode<'_> { state, substates, subplan_origin },
    SubqueryScanNode<'_> { ss, subplan },
    SetOpNode<'_> { state, outer, inner, outer_chg, inner_chg },
    RecursiveUnionNode<'_> { state, outer, inner },
    LockRowsNode<'_> { state, outer, epq },
    LimitNode<'_> { state, outer },
    UniqueNode<'_> { state, outer },
    GroupNode<'_> { state, outer },
    NestLoopNode<'_> { state, outer, inner },
    HashSubNode<'_> { state, child },
    HashJoinNode<'_> { state, outer, hash },
    MergeJoinNode<'_> { state, outer, inner },
    GatherNode<'_> { state, outer },
);
::mcx::forget_safe_enum!(
    PlanStateNode<'_> {
        Result(x), SeqScan(x), SampleScan(x), FunctionScan(x), TableFuncScan(x), ValuesScan(x),
        ForeignScan(x), CteScan(x),
        IndexScan(x), TidScan(x), TidRangeScan(x), IndexOnlyScan(x), Agg(x), Sort(x), Material(x),
        IncrementalSort(x), Unique(x), Group(x), Limit(x), BitmapHeapScan(x),
        BitmapIndexScan(x), Append(x), MergeAppend(x), SubqueryScan(x), SetOp(x), LockRows(x), ModifyTable(x),
        BitmapAnd(x), BitmapOr(x), NestLoop(x), HashJoin(x),
        MergeJoin(x), WindowAgg(x), ProjectSet(x), Memoize(x),
        RecursiveUnion(x), WorkTableScan(x), NamedTuplestoreScan(x),
        Gather(x), Instrumented(x),
    },
);
