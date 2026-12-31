// nodeWindowAgg.c.
#![allow(non_snake_case)]

mod eval;
use eval::*;
mod exec;
pub use exec::*;
mod default_frame;
mod frame;
mod framed;
mod functions;
mod partition;
mod peragg;
mod position;
use peragg::*;
mod init;
pub use init::*;
mod errors;
use errors::*;

use std::ptr::NonNull;
use std::rc::Rc;

use ::datum::{Datum, NullableDatum};
use ::execexpr::{
    exec_build_grouping_equal, exec_eval_expr, exec_init_qual, exec_project, exec_qual,
    exec_qual_outcome, expr_type, AggBind, AggPerGroup, AggTransSpec, EvalSlots, ExprState,
    QualOutcome, SuspendKind, WinBind,
};
use ::executils::{EStateData, EcxtId, ExecSlotId};
use ::mcx::{vec_with_capacity_in, MemoryContext, PgBox, PgVec};
use ::tuplestore::Tuplestore;
use ::types_core::catalog::PROCEDURE_RELATION_ID;
use ::types_core::Oid;
use ::types_error::{PgError, PgResult};
use ::types_fmgr::{AggStateNode, FmNodePtr, FmgrInfo, LocalFcinfo};
use ::types_nodes::list::NodeList;
use ::types_nodes::node_tree::Node;
use ::types_nodes::plannodes::WindowAgg;
use ::types_nodes::primnodes::WindowFunc;
use ::types_nodes::rawnodes::{
    FRAMEOPTION_DEFAULTS, FRAMEOPTION_END_CURRENT_ROW, FRAMEOPTION_END_OFFSET,
    FRAMEOPTION_END_OFFSET_PRECEDING, FRAMEOPTION_END_UNBOUNDED_FOLLOWING,
    FRAMEOPTION_EXCLUDE_CURRENT_ROW, FRAMEOPTION_EXCLUDE_GROUP, FRAMEOPTION_EXCLUDE_TIES,
    FRAMEOPTION_EXCLUSION, FRAMEOPTION_GROUPS, FRAMEOPTION_RANGE, FRAMEOPTION_ROWS,
    FRAMEOPTION_START_CURRENT_ROW, FRAMEOPTION_START_OFFSET, FRAMEOPTION_START_OFFSET_PRECEDING,
    FRAMEOPTION_START_UNBOUNDED_PRECEDING,
};
use ::types_nodes::NodeTag;
use ::types_slot::{SlotData, TupleSlotKind, EXEC_FLAG_BACKWARD, EXEC_FLAG_MARK};
use ::types_tuple::TupleDescData;

pub fn init_seams() {}

const ACL_EXECUTE: u64 = 1 << 7;
const ACLCHECK_OK: i32 = 0;
const AGGKIND_NORMAL: i8 = b'n' as i8;
const AGGMODIFY_READ_ONLY: i8 = b'r' as i8;

const F_WINDOW_ROW_NUMBER: Oid = 3100;
const F_WINDOW_RANK: Oid = 3101;
const F_WINDOW_DENSE_RANK: Oid = 3102;
const F_WINDOW_PERCENT_RANK: Oid = 3103;
const F_WINDOW_CUME_DIST: Oid = 3104;
const F_WINDOW_NTILE: Oid = 3105;
const F_WINDOW_LAG: Oid = 3106;
const F_WINDOW_LAG_WITH_OFFSET: Oid = 3107;
const F_WINDOW_LAG_WITH_OFFSET_AND_DEFAULT: Oid = 3108;
const F_WINDOW_LEAD: Oid = 3109;
const F_WINDOW_LEAD_WITH_OFFSET: Oid = 3110;
const F_WINDOW_LEAD_WITH_OFFSET_AND_DEFAULT: Oid = 3111;
const F_WINDOW_FIRST_VALUE: Oid = 3112;
const F_WINDOW_LAST_VALUE: Oid = 3113;
const F_WINDOW_NTH_VALUE: Oid = 3114;

const F_INT2_AVG_ACCUM: Oid = 1962;
const F_INT4_AVG_ACCUM: Oid = 1963;
const F_INT2_AVG_ACCUM_INV: Oid = 3570;
const F_INT4_AVG_ACCUM_INV: Oid = 3571;
const F_INT2INT4_SUM: Oid = 3572;

const WIN_SMALL_FCINFO: usize = 4;

#[derive(Clone, Copy, PartialEq)]
enum WfKind {
    RowNumber,
    Rank,
    DenseRank,
    PercentRank,
    CumeDist,
    Ntile,
    LeadLag {
        forward: bool,
        withoffset: bool,
        withdefault: bool,
    },
    FirstValue,
    LastValue,
    NthValue,
    // Any other WINDOW function (PL/SQL-language, or an internal one without a ported kernel):
    // called through fmgr like C, with the WindowFunc's inputcollid.
    Generic {
        collation: Oid,
    },
    PlainAgg {
        aggno: u16,
    },
}

// C WindowStatePerFuncData + the WindowObject position fields.
struct PerFuncData<'mcx> {
    kind: WfKind,
    wfuncno: u16,
    readptr: i32,
    markptr: i32,
    markpos: i64,
    rank: i64,
    ntile: i32,
    rows_per_bucket: i64,
    boundary: i64,
    remainder: i64,
    arg1_stable: bool,
    argstates: PgVec<'mcx, PgBox<'mcx, ExprState<'mcx>>>,
    // WfKind::Generic only: C's perfuncstate->flinfo (fmgr_info_cxt).
    flinfo: Option<FmgrInfo>,
    resulttype_len: i16,
    resulttype_byval: bool,
}

// Int8TransTypeData (numeric.c): the {count,sum} pair C wraps in an int8[2] ArrayType.
#[derive(Clone, Copy, Default)]
struct Int8TransState {
    count: i64,
    sum: i64,
}

struct DefaultFinal {
    finalfn: Option<FmgrInfo>,
    num_final_args: u16,
    agg_collation: Oid,
    resulttype_len: i16,
    resulttype_byval: bool,
    trans_typlen: i16,
}

enum AggKernel {
    Generic {
        transfn: FmgrInfo,
    },
    MovingByVal {
        transfn: FmgrInfo,
        invtransfn: FmgrInfo,
    },
    MovingIntSum {
        int2: bool,
    },
}

struct PerAggData<'mcx> {
    wfuncno: u16,
    num_arguments: i16,
    win_collation: Oid,
    kernel: AggKernel,
    fn_strict: bool,
    has_inverse: bool,
    finalfn: Option<FmgrInfo>,
    num_final_args: u16,
    resulttype_len: i16,
    resulttype_byval: bool,
    trans_typlen: i16,
    trans_byval: bool,
    agg_state: NonNull<AggStateNode>,
    private_ctx: bool,
    argstates: PgVec<'mcx, PgBox<'mcx, ExprState<'mcx>>>,
    filterstate: Option<PgBox<'mcx, ExprState<'mcx>>>,
    init_value: NullableDatum,
    trans_value: NullableDatum,
    trans_count: i64,
    int_sum: Int8TransState,
    result_value: NullableDatum,
    restart: bool,
}

#[derive(Clone, Copy, PartialEq)]
enum WaStatus {
    Run,
    PassThrough,
    PassThroughStrict,
    Done,
}

pub struct WindowAggStateData<'mcx> {
    plan: &'mcx WindowAgg<'mcx>,
    frameOptions: i32,
    default_frame: bool,
    // InstrCountFiltered1 slot for the top-level qual (nodeWindowAgg.c:2467).
    pub instr_idx: Option<u32>,
    pub ps_ExprContext: EcxtId,
    tmpcontext: EcxtId,
    pub ps_ResultTupleDesc: Option<Rc<TupleDescData<'static>>>,
    pub ps_ResultTupleSlot: ExecSlotId,
    proj: PgBox<'mcx, ExprState<'mcx>>,
    part_eq: Option<PgBox<'mcx, ExprState<'mcx>>>,
    ord_eq: Option<PgBox<'mcx, ExprState<'mcx>>>,
    buffer: Option<Tuplestore>,
    scan_slot: SlotData<'mcx>,
    first_part_slot: SlotData<'mcx>,
    first_part_mcx: ::mcx::Mcx<'mcx>,
    first_part_valid: bool,
    agg_row_slot: SlotData<'mcx>,
    agg_row_valid: bool,
    temp_slot_1: SlotData<'mcx>,
    temp_slot_2: SlotData<'mcx>,
    framehead_slot: SlotData<'mcx>,
    frametail_slot: SlotData<'mcx>,
    perfunc: PgVec<'mcx, PerFuncData<'mcx>>,
    evaltrans: Option<PgBox<'mcx, ExprState<'mcx>>>,
    trans_init: PgVec<'mcx, NullableDatum>,
    trans_typlen: PgVec<'mcx, i16>,
    trans_byval: PgVec<'mcx, bool>,
    default_final: PgVec<'mcx, DefaultFinal>,
    agg_node: Option<NonNull<AggStateNode>>,
    /// The by-reference results of the last row the aggregates were finished for.
    saved_results: NonNull<AggStateNode>,
    _pergroup: PgVec<'mcx, AggPerGroup>,
    pergroup_base: NonNull<AggPerGroup>,
    peragg_wfuncno: PgVec<'mcx, u16>,
    peragg: PgVec<'mcx, PerAggData<'mcx>>,
    agg_saved: PgVec<'mcx, NullableDatum>,
    agg_readptr: i32,
    agg_markptr: i32,
    agg_markpos: i64,
    agg_mark_active: bool,
    agg_values_base: NonNull<Datum>,
    agg_nulls_base: NonNull<bool>,
    numaggs: usize,
    currentpos: i64,
    frameheadpos: i64,
    frametailpos: i64,
    framehead_valid: bool,
    frametail_valid: bool,
    framehead_ptr: i32,
    frametail_ptr: i32,
    currentgroup: i64,
    frameheadgroup: i64,
    frametailgroup: i64,
    groupheadpos: i64,
    grouptailpos: i64,
    grouptail_valid: bool,
    grouptail_ptr: i32,
    aggregatedbase: i64,
    aggregatedupto: i64,
    spooled_rows: i64,
    start_offset_state: Option<PgBox<'mcx, ExprState<'mcx>>>,
    end_offset_state: Option<PgBox<'mcx, ExprState<'mcx>>>,
    start_offset_value: Datum,
    end_offset_value: Datum,
    start_offset_typlen: i16,
    start_offset_byval: bool,
    end_offset_typlen: i16,
    end_offset_byval: bool,
    start_in_range: Option<FmgrInfo>,
    end_in_range: Option<FmgrInfo>,
    runcondition: Option<PgBox<'mcx, ExprState<'mcx>>>,
    qual: Option<PgBox<'mcx, ExprState<'mcx>>>,
    use_pass_through: bool,
    top_window: bool,
    all_first: bool,
    partition_spooled: bool,
    more_partitions: bool,
    next_partition: bool,
    status: WaStatus,
}

// upstream 2a03f21daf59 (18.6): Protect some fixed-size arrays that have FUNC_MAX_ARGS elements.
// initialize_peragg's guard: a stored parse tree may carry more.
fn check_window_agg_arity(wfunc: &WindowFunc<'_>) -> PgResult<()> {
    if wfunc.args.len() > ::types_core::FUNC_MAX_ARGS - 1 {
        return Err(too_many_window_agg_arguments());
    }
    Ok(())
}

// initialize_peragg (nodeWindowAgg.c:2952): "decision forced by safety".
fn safety_forced_moving_agg(fnoid: Oid) -> PgResult<bool> {
    Ok(
        syscache_seams::lookup_pg_aggregate_shape::call(fnoid)?.is_some_and(|shape| {
            shape.aggminvtransfn != 0
                && shape.aggmfinalmodify == AGGMODIFY_READ_ONLY
                && shape.aggfinalmodify != AGGMODIFY_READ_ONLY
        }),
    )
}

// initialize_peragg (nodeWindowAgg.c:3002-3026): EXECUTE check on one
// component function (transfn / invtransfn / finalfn), run as the aggregate
// owner (pg_proc.proowner), then InvokeFunctionExecuteHook (objectaccess.h:213).
fn component_fn_aclcheck(mcx: ::mcx::Mcx<'_>, fnoid: Oid, agg_owner: Oid) -> PgResult<()> {
    let aclresult =
        aclchk_seams::object_aclcheck::call(PROCEDURE_RELATION_ID, fnoid, agg_owner, ACL_EXECUTE)?;
    if aclresult != ACLCHECK_OK {
        let name = lsyscache::get_func_name(mcx, fnoid)?;
        aclchk_seams::aclcheck_error::call(
            aclresult,
            ::types_nodes::parsenodes::ObjectType::OBJECT_FUNCTION as i32,
            name.as_ref().map(|n| n.as_str()).unwrap_or(""),
        )?;
    }
    ::objectaccess::InvokeFunctionExecuteHook(fnoid)?;
    Ok(())
}

#[track_caller]
/// C's elog(ERROR, ..): a state no valid plan reaches.
#[cold]
#[inline(never)]
fn internal(message: impl Into<String>) -> Box<PgError> {
    Box::new(PgError::error(message.into()))
}

fn end_of_tuplestore() -> Box<PgError> {
    internal("unexpected end of tuplestore")
}

// A droppy MemoryContext pinned in the no-drop query arena.
fn make_owned_context<'mcx>(
    mcx: ::mcx::Mcx<'mcx>,
    ctx: MemoryContext,
) -> PgResult<::mcx::Mcx<'mcx>> {
    let layout = core::alloc::Layout::new::<MemoryContext>();
    let raw = ::mcx::Allocator::allocate(&mcx, layout).map_err(|_| mcx.oom(layout.size()))?;
    let p: NonNull<MemoryContext> = raw.cast();
    // SAFETY: fresh allocation of the exact layout.
    unsafe { p.write(ctx) };
    mcx.context()
        .register_reset_callback(move || unsafe { core::ptr::drop_in_place(p.as_ptr()) });
    // SAFETY: the context lives in the query arena for 'mcx.
    Ok(unsafe { p.as_ref() }.mcx())
}

fn make_agg_state_node<'mcx>(
    mcx: ::mcx::Mcx<'mcx>,
    ctx: MemoryContext,
) -> PgResult<NonNull<AggStateNode>> {
    let layout = core::alloc::Layout::new::<AggStateNode>();
    let raw = ::mcx::Allocator::allocate(&mcx, layout).map_err(|_| mcx.oom(layout.size()))?;
    let p: NonNull<AggStateNode> = raw.cast();
    // SAFETY: fresh allocation of the exact layout.
    unsafe { p.write(AggStateNode::new(ctx)) };
    // The node's MemoryContext is droppy inside a no-drop arena: the query
    // context's reset callback is its destructor (docs/no-drop.md guard rule).
    // SAFETY: fires exactly once, before the arena bytes are reclaimed.
    mcx.context()
        .register_reset_callback(move || unsafe { core::ptr::drop_in_place(p.as_ptr()) });
    Ok(p)
}

// datumCopy (datum.c) for by-ref frame offsets.
fn datum_copy<'mcx>(mcx: ::mcx::Mcx<'mcx>, value: Datum, typlen: i16) -> PgResult<Datum> {
    if (value.as_usize() as *const u8).is_null() {
        return Ok(Datum::null());
    }
    // SAFETY: non-null by-ref datum readable for its full size.
    unsafe { ::execexpr::agg_datum_copy(mcx, value, typlen) }
}

#[derive(Clone, Copy, PartialEq)]
enum WhichSlot {
    AggRow,
    Temp1,
    Temp2,
}

#[derive(Clone, Copy, PartialEq)]
enum SeekType {
    Current,
    Head,
    Tail,
}

mcx::forget_safe_nodrop!(WfKind, Int8TransState, WaStatus);

// Exempt: all released in exec_end_window_agg (argstates cleared, offset/ in_range/eq ExprStates
// and FmgrInfos taken, buffer ended, slot descs cleared).
mcx::forget_safe_struct!(
    PerFuncData<'_> { kind, wfuncno, readptr, markptr, markpos, rank, ntile,
        rows_per_bucket, boundary, remainder, arg1_stable, resulttype_len, resulttype_byval;
        argstates, flinfo },
    PerAggData<'_> { wfuncno, num_arguments, win_collation, fn_strict,
        has_inverse, num_final_args, resulttype_len, resulttype_byval,
        trans_typlen, trans_byval, agg_state, private_ctx, init_value,
        trans_value, trans_count, int_sum, result_value, restart;
        argstates, filterstate, kernel, finalfn },
    WindowAggStateData<'_> { plan, frameOptions, default_frame, instr_idx,
        ps_ExprContext, tmpcontext,
        ps_ResultTupleSlot, first_part_valid, first_part_mcx, agg_row_valid, perfunc, peragg,
        trans_init, trans_typlen, trans_byval, agg_node, saved_results, _pergroup, pergroup_base,
        peragg_wfuncno, agg_saved,
        agg_readptr, agg_markptr, agg_markpos, agg_mark_active,
        agg_values_base, agg_nulls_base, numaggs, currentpos, frameheadpos,
        frametailpos, framehead_valid, frametail_valid, framehead_ptr,
        frametail_ptr, currentgroup, frameheadgroup, frametailgroup,
        groupheadpos, grouptailpos, grouptail_valid, grouptail_ptr,
        aggregatedbase, aggregatedupto, spooled_rows,
        start_offset_value, end_offset_value, start_offset_typlen,
        start_offset_byval, end_offset_typlen, end_offset_byval,
        use_pass_through, top_window, all_first,
        partition_spooled, more_partitions, next_partition, status;
        ps_ResultTupleDesc, proj, part_eq, ord_eq, buffer, scan_slot,
        first_part_slot, agg_row_slot, temp_slot_1, temp_slot_2,
        framehead_slot, frametail_slot, evaltrans, start_offset_state,
        end_offset_state, start_in_range, end_in_range, runcondition, qual,
        default_final },
);

fn leadlag_relpos(offset: i32, forward: bool) -> i64 {
    i64::from(if forward {
        offset
    } else {
        offset.wrapping_neg()
    })
}
