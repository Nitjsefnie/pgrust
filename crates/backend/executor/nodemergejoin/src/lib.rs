// nodeMergejoin.c INNER/LEFT/RIGHT/SEMI/ANTI/RIGHT_ANTI/FULL MJ_* state
// machine (clauseless FULL included); the MergeJoinInner trait carries
// ExecMarkPos/ExecRestrPos. RIGHT_SEMI has no merge-join arm in C either
// (joinpath.c refuses it); parallel merge is loud.
#![allow(non_snake_case)]

use std::rc::Rc;

use ::datum::Datum;
use ::execexpr::{
    exec_build_projection_info_subplans, exec_init_expr_subplans, exec_init_qual_subplans,
    exec_project_prearmed, exec_qual, EvalSlots, ExprState,
};
use ::executils::{EStateData, EcxtId, ExecSlotId, RetainedTupleCtx};
use ::mcx::PgBox;
use ::tuplesort::{apply_sort_comparator_in, SortSupport};
use ::types_error::{PgError, PgResult, ERRCODE_FEATURE_NOT_SUPPORTED};
use ::types_nodes::plannodes::MergeJoin;
use ::types_nodes::JoinType;
use ::types_slot::{TupleSlotKind, EXEC_FLAG_BACKWARD, EXEC_FLAG_MARK, EXEC_FLAG_REWIND};
use ::types_tuple::TupleDescData;

pub fn init_seams() {}

mod eval;
use eval::*;
mod init;
pub use init::*;
#[cfg(test)]
mod tests;

const EXEC_MJ_INITIALIZE_OUTER: u8 = 1;
const EXEC_MJ_INITIALIZE_INNER: u8 = 2;
const EXEC_MJ_JOINTUPLES: u8 = 3;
const EXEC_MJ_NEXTOUTER: u8 = 4;
const EXEC_MJ_TESTOUTER: u8 = 5;
const EXEC_MJ_NEXTINNER: u8 = 6;
const EXEC_MJ_SKIP_TEST: u8 = 7;
const EXEC_MJ_SKIPOUTER_ADVANCE: u8 = 8;
const EXEC_MJ_SKIPINNER_ADVANCE: u8 = 9;
const EXEC_MJ_ENDOUTER: u8 = 10;
const EXEC_MJ_ENDINNER: u8 = 11;

#[derive(Clone, Copy, PartialEq, Eq)]
enum MJEvalResult {
    Matchable,
    NonMatchable,
    EndOfJoin,
}

#[derive(Clone, Copy)]
enum Qual {
    Join,
    Other,
}

#[inline(always)]
fn cfi() -> PgResult<()> {
    if init_small::globals::InterruptPending() {
        return postgres_seams::check_for_interrupts::call();
    }
    Ok(())
}

pub trait MergeJoinOuter<'mcx> {
    fn exec_proc(&mut self, estate: &mut EStateData<'mcx>) -> PgResult<Option<ExecSlotId>>;
    fn rescan(&mut self, estate: &mut EStateData<'mcx>) -> PgResult<()>;
}

pub trait MergeJoinInner<'mcx> {
    fn exec_proc(&mut self, estate: &mut EStateData<'mcx>) -> PgResult<Option<ExecSlotId>>;
    fn rescan(&mut self, estate: &mut EStateData<'mcx>) -> PgResult<()>;
    fn mark_pos(&mut self, estate: &mut EStateData<'mcx>) -> PgResult<()>;
    fn restr_pos(&mut self, estate: &mut EStateData<'mcx>) -> PgResult<()>;
}

struct MergeJoinClause<'mcx> {
    lexpr: PgBox<'mcx, ExprState<'mcx>>,
    rexpr: PgBox<'mcx, ExprState<'mcx>>,
    ldatum: Datum,
    rdatum: Datum,
    lisnull: bool,
    risnull: bool,
    ssup: SortSupport,
}

pub struct MergeJoinState<'mcx> {
    pub plan: &'mcx MergeJoin<'mcx>,
    pub ps_ExprContext: EcxtId,
    mj_OuterEContext: EcxtId,
    mj_InnerEContext: EcxtId,
    pub ps_ResultTupleDesc: Option<Rc<TupleDescData<'static>>>,
    pub ps_ResultTupleSlot: ExecSlotId,
    proj: PgBox<'mcx, ExprState<'mcx>>,
    joinqual: Option<PgBox<'mcx, ExprState<'mcx>>>,
    otherqual: Option<PgBox<'mcx, ExprState<'mcx>>>,
    clauses: ::mcx::PgVec<'mcx, MergeJoinClause<'mcx>>,
    mj_JoinState: u8,
    mj_SkipMarkRestore: bool,
    mj_ExtraMarks: bool,
    js_single_match: bool,
    mj_ConstFalseJoin: bool,
    mj_FillOuter: bool,
    mj_FillInner: bool,
    mj_NullInnerTupleSlot: Option<ExecSlotId>,
    mj_NullOuterTupleSlot: Option<ExecSlotId>,
    mj_MatchedOuter: bool,
    mj_MatchedInner: bool,
    mj_OuterTupleSlot: Option<ExecSlotId>,
    mj_InnerTupleSlot: Option<ExecSlotId>,
    mj_MarkedTupleSlot: ExecSlotId,
    // The marked slot's image lives here, one at a time (C: the slot's
    // tts_mcxt, pfreed by the next MarkInnerTuple; the query context is Bump).
    mj_MarkedCtx: RetainedTupleCtx,
    // InstrCountFiltered1/2 slot for this join node (nodeMergejoin.c).
    js_instr: Option<u32>,
}

/// `ExecMergeJoin`, INNER/LEFT/RIGHT/SEMI/ANTI/FULL.
pub fn exec_merge_join<'mcx, O, I>(
    node: &mut MergeJoinState<'mcx>,
    outer: &mut O,
    inner: &mut I,
    estate: &mut EStateData<'mcx>,
) -> PgResult<Option<ExecSlotId>>
where
    O: MergeJoinOuter<'mcx>,
    I: MergeJoinInner<'mcx>,
{
    cfi()?;
    estate.reset_expr_context(node.ps_ExprContext);

    loop {
        match node.mj_JoinState {
            EXEC_MJ_INITIALIZE_OUTER => {
                node.mj_OuterTupleSlot = outer.exec_proc(estate)?;
                match eval_outer_values(node, estate)? {
                    MJEvalResult::Matchable => node.mj_JoinState = EXEC_MJ_INITIALIZE_INNER,
                    MJEvalResult::NonMatchable => {
                        // Fetch next outer; a fill-outer join emits this one.
                        if node.mj_FillOuter {
                            if let Some(r) = mj_fill_outer(node, estate)? {
                                return Ok(Some(r));
                            }
                        }
                    }
                    MJEvalResult::EndOfJoin => {
                        if node.mj_FillInner {
                            // C: no inner tuple has been fetched yet, so
                            // MatchedInner=true forces ENDOUTER to advance
                            // the inner scan before null-filling.
                            node.mj_JoinState = EXEC_MJ_ENDOUTER;
                            node.mj_MatchedInner = true;
                        } else {
                            return Ok(None);
                        }
                    }
                }
            }
            EXEC_MJ_INITIALIZE_INNER => {
                node.mj_InnerTupleSlot = inner.exec_proc(estate)?;
                match eval_inner_values(node, estate, node.mj_InnerTupleSlot)? {
                    MJEvalResult::Matchable => node.mj_JoinState = EXEC_MJ_SKIP_TEST,
                    MJEvalResult::NonMatchable => {
                        if node.mj_ExtraMarks {
                            inner.mark_pos(estate)?;
                        }
                        // Fetch next inner; a fill-inner join emits this one.
                        if node.mj_FillInner {
                            if let Some(r) = mj_fill_inner(node, estate)? {
                                return Ok(Some(r));
                            }
                        }
                    }
                    MJEvalResult::EndOfJoin => {
                        if node.mj_FillOuter {
                            // C: MatchedOuter=false makes ENDINNER emit the
                            // just-fetched outer before advancing.
                            node.mj_JoinState = EXEC_MJ_ENDINNER;
                            node.mj_MatchedOuter = false;
                        } else {
                            return Ok(None);
                        }
                    }
                }
            }
            EXEC_MJ_SKIP_TEST => {
                let cmp = mj_compare(node, estate);
                if cmp == 0 {
                    if !node.mj_SkipMarkRestore {
                        inner.mark_pos(estate)?;
                    }
                    mark_inner_tuple(node, estate)?;
                    node.mj_JoinState = EXEC_MJ_JOINTUPLES;
                } else if cmp < 0 {
                    node.mj_JoinState = EXEC_MJ_SKIPOUTER_ADVANCE;
                } else {
                    node.mj_JoinState = EXEC_MJ_SKIPINNER_ADVANCE;
                }
            }
            EXEC_MJ_SKIPOUTER_ADVANCE => {
                if node.mj_FillOuter && !node.mj_MatchedOuter {
                    node.mj_MatchedOuter = true;
                    if let Some(r) = mj_fill_outer(node, estate)? {
                        return Ok(Some(r));
                    }
                }
                node.mj_OuterTupleSlot = outer.exec_proc(estate)?;
                node.mj_MatchedOuter = false;
                match eval_outer_values(node, estate)? {
                    MJEvalResult::Matchable => node.mj_JoinState = EXEC_MJ_SKIP_TEST,
                    MJEvalResult::NonMatchable => {}
                    MJEvalResult::EndOfJoin => {
                        if node.mj_FillInner && node.mj_InnerTupleSlot.is_some() {
                            node.mj_JoinState = EXEC_MJ_ENDOUTER;
                        } else {
                            return Ok(None);
                        }
                    }
                }
            }
            EXEC_MJ_SKIPINNER_ADVANCE => {
                if node.mj_FillInner && !node.mj_MatchedInner {
                    node.mj_MatchedInner = true;
                    if let Some(r) = mj_fill_inner(node, estate)? {
                        return Ok(Some(r));
                    }
                }
                if node.mj_ExtraMarks {
                    inner.mark_pos(estate)?;
                }
                node.mj_InnerTupleSlot = inner.exec_proc(estate)?;
                node.mj_MatchedInner = false;
                match eval_inner_values(node, estate, node.mj_InnerTupleSlot)? {
                    MJEvalResult::Matchable => node.mj_JoinState = EXEC_MJ_SKIP_TEST,
                    MJEvalResult::NonMatchable => {}
                    MJEvalResult::EndOfJoin => {
                        if node.mj_FillOuter && node.mj_OuterTupleSlot.is_some() {
                            node.mj_JoinState = EXEC_MJ_ENDINNER;
                        } else {
                            return Ok(None);
                        }
                    }
                }
            }
            EXEC_MJ_JOINTUPLES => {
                node.mj_JoinState = EXEC_MJ_NEXTINNER;
                let matched = !node.mj_ConstFalseJoin && eval_qual(node, estate, Qual::Join)?;
                if matched {
                    node.mj_MatchedOuter = true;
                    node.mj_MatchedInner = true;
                    // An antijoin never returns a matched tuple.
                    if node.plan.join.jointype == JoinType::JOIN_ANTI {
                        node.mj_JoinState = EXEC_MJ_NEXTOUTER;
                        estate.reset_expr_context(node.ps_ExprContext);
                        continue;
                    }
                    if node.js_single_match {
                        node.mj_JoinState = EXEC_MJ_NEXTOUTER;
                    }
                    // A right-antijoin never returns a matched tuple; unless
                    // inner_unique, stay on this outer tuple and keep
                    // scanning the inner side for matches.
                    if node.plan.join.jointype == JoinType::JOIN_RIGHT_ANTI {
                        estate.reset_expr_context(node.ps_ExprContext);
                        continue;
                    }
                    if eval_qual(node, estate, Qual::Other)? {
                        return Ok(Some(project_result(node, estate)?));
                    }
                    estate.instr_count_filtered2(node.js_instr);
                } else {
                    estate.instr_count_filtered1(node.js_instr);
                }
                estate.reset_expr_context(node.ps_ExprContext);
            }
            EXEC_MJ_NEXTINNER => {
                if node.mj_FillInner && !node.mj_MatchedInner {
                    node.mj_MatchedInner = true;
                    if let Some(r) = mj_fill_inner(node, estate)? {
                        return Ok(Some(r));
                    }
                }
                // NB: no ExtraMarks here -- we may still restore to the mark.
                node.mj_InnerTupleSlot = inner.exec_proc(estate)?;
                node.mj_MatchedInner = false;
                match eval_inner_values(node, estate, node.mj_InnerTupleSlot)? {
                    MJEvalResult::Matchable => {
                        let cmp = mj_compare(node, estate);
                        if cmp == 0 {
                            node.mj_JoinState = EXEC_MJ_JOINTUPLES;
                        } else if cmp < 0 {
                            node.mj_JoinState = EXEC_MJ_NEXTOUTER;
                        } else {
                            // nodeMergejoin.c:902 — ERROR, not panic (§2.1).
                            return Err(mergejoin_out_of_order());
                        }
                    }
                    MJEvalResult::NonMatchable => node.mj_JoinState = EXEC_MJ_NEXTOUTER,
                    MJEvalResult::EndOfJoin => {
                        node.mj_InnerTupleSlot = None;
                        node.mj_JoinState = EXEC_MJ_NEXTOUTER;
                    }
                }
            }
            EXEC_MJ_NEXTOUTER => {
                if node.mj_FillOuter && !node.mj_MatchedOuter {
                    node.mj_MatchedOuter = true;
                    if let Some(r) = mj_fill_outer(node, estate)? {
                        return Ok(Some(r));
                    }
                }
                node.mj_OuterTupleSlot = outer.exec_proc(estate)?;
                node.mj_MatchedOuter = false;
                match eval_outer_values(node, estate)? {
                    MJEvalResult::Matchable => node.mj_JoinState = EXEC_MJ_TESTOUTER,
                    MJEvalResult::NonMatchable => {}
                    MJEvalResult::EndOfJoin => {
                        if node.mj_FillInner && node.mj_InnerTupleSlot.is_some() {
                            node.mj_JoinState = EXEC_MJ_ENDOUTER;
                        } else {
                            return Ok(None);
                        }
                    }
                }
            }
            EXEC_MJ_TESTOUTER => {
                let marked = Some(node.mj_MarkedTupleSlot);
                eval_inner_values(node, estate, marked)?;
                let cmp = mj_compare(node, estate);
                if cmp == 0 {
                    if !node.mj_SkipMarkRestore {
                        inner.restr_pos(estate)?;
                        // ExecRestrPos gives no slot back: the marked slot
                        // stands in for the current inner, as C.
                        node.mj_InnerTupleSlot = Some(node.mj_MarkedTupleSlot);
                    }
                    node.mj_JoinState = EXEC_MJ_JOINTUPLES;
                } else if cmp > 0 {
                    match eval_inner_values(node, estate, node.mj_InnerTupleSlot)? {
                        MJEvalResult::Matchable => node.mj_JoinState = EXEC_MJ_SKIP_TEST,
                        MJEvalResult::NonMatchable => node.mj_JoinState = EXEC_MJ_SKIPINNER_ADVANCE,
                        MJEvalResult::EndOfJoin => {
                            if node.mj_FillOuter {
                                node.mj_JoinState = EXEC_MJ_ENDINNER;
                            } else {
                                return Ok(None);
                            }
                        }
                    }
                } else {
                    // nodeMergejoin.c:1145 — ERROR, not panic (§2.1).
                    return Err(mergejoin_out_of_order());
                }
            }
            // EXEC_MJ_ENDOUTER: outer exhausted; null-fill remaining inners.
            EXEC_MJ_ENDOUTER => {
                debug_assert!(node.mj_FillInner);
                if !node.mj_MatchedInner {
                    node.mj_MatchedInner = true;
                    if let Some(r) = mj_fill_inner(node, estate)? {
                        return Ok(Some(r));
                    }
                }
                if node.mj_ExtraMarks {
                    inner.mark_pos(estate)?;
                }
                node.mj_InnerTupleSlot = inner.exec_proc(estate)?;
                node.mj_MatchedInner = false;
                if node.mj_InnerTupleSlot.is_none() {
                    return Ok(None);
                }
            }
            // EXEC_MJ_ENDINNER: inner exhausted; null-fill remaining outers.
            EXEC_MJ_ENDINNER => {
                debug_assert!(node.mj_FillOuter);
                if !node.mj_MatchedOuter {
                    node.mj_MatchedOuter = true;
                    if let Some(r) = mj_fill_outer(node, estate)? {
                        return Ok(Some(r));
                    }
                }
                node.mj_OuterTupleSlot = outer.exec_proc(estate)?;
                node.mj_MatchedOuter = false;
                if node.mj_OuterTupleSlot.is_none() {
                    return Ok(None);
                }
            }
            other => {
                panic!("ExecMergeJoin (nodeMergejoin.c): unrecognized state {other}")
            }
        }
    }
}

/// `ExecEndMergeJoin`: children ended by the caller.
pub fn exec_end_merge_join(node: &mut MergeJoinState<'_>) {
    node.joinqual = None;
    node.otherqual = None;
    node.clauses.clear();
    node.proj.release_frames();
    node.ps_ResultTupleDesc = None;
}

/// `ExecReScanMergeJoin` node-local half; the caller rescans both children.
pub fn exec_rescan_merge_join<'mcx>(
    node: &mut MergeJoinState<'mcx>,
    estate: &mut EStateData<'mcx>,
) {
    node.mj_MarkedCtx
        .clear_slot(estate.slot_mut(node.mj_MarkedTupleSlot));
    node.mj_JoinState = EXEC_MJ_INITIALIZE_OUTER;
    node.mj_MatchedOuter = false;
    node.mj_MatchedInner = false;
    node.mj_OuterTupleSlot = None;
    node.mj_InnerTupleSlot = None;
}

// Exempt: all released in exec_end_merge_join; SortSupport no-drop, proven below.
const _: () = assert!(!core::mem::needs_drop::<SortSupport>());
mcx::forget_safe_struct!(
    MergeJoinClause<'_> { ldatum, rdatum, lisnull, risnull;
        lexpr, rexpr, ssup },
    MergeJoinState<'_> { plan, ps_ExprContext, mj_OuterEContext,
        mj_InnerEContext, ps_ResultTupleSlot, mj_JoinState,
        mj_SkipMarkRestore, mj_ExtraMarks, js_single_match, mj_ConstFalseJoin, mj_FillOuter,
        mj_FillInner, mj_NullInnerTupleSlot, mj_NullOuterTupleSlot,
        mj_MatchedOuter, mj_MatchedInner, mj_OuterTupleSlot,
        mj_InnerTupleSlot, mj_MarkedTupleSlot, mj_MarkedCtx, js_instr;
        ps_ResultTupleDesc, proj, joinqual, otherqual, clauses },
);
