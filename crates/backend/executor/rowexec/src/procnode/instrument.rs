//! What EXPLAIN reads of a run plan (execProcnode.c, explain.c).

use super::*;

// Per-node state EXPLAIN reads off the live PlanState tree, as C does.
pub enum InstrExtra {
    Storage(::types_core::instrument::TuplestoreInstrumentation),
    Bitmap(::types_core::instrument::BitmapHeapScanInstrumentation),
    Memoize(::types_core::instrument::MemoizeInstrumentation),
    IndexSearches(u64),
    /// Gather/GatherMerge nworkers_launched (EXPLAIN's Workers Launched).
    WorkersLaunched(i32),
    /// MERGE mt_merge_inserted/updated/deleted (EXPLAIN's Tuples: line).
    MergeCounts([f64; 3]),
}

/// ANALYZE wraps every node, so only Instrumented arms can match the id.
pub fn planstate_instr_extra<'mcx>(
    node: &mut PlanStateNode<'mcx>,
    estate: &mut EStateData<'mcx>,
    plan_node_id: u32,
) -> Option<InstrExtra> {
    macro_rules! walk {
        ($($child:expr),+) => {{
            $(if let Some(x) = planstate_instr_extra($child, estate, plan_node_id) {
                return Some(x);
            })+
            None
        }};
    }
    match node {
        PlanStateNode::Instrumented(w) => {
            let w = &mut **w;
            if w.instr_idx == plan_node_id {
                instr_extra_of(&mut w.inner, estate)
            } else {
                planstate_instr_extra(&mut w.inner, estate, plan_node_id)
            }
        }
        PlanStateNode::Agg(aps) => walk!(&mut aps.outer),
        PlanStateNode::ProjectSet(ps) => walk!(&mut ps.outer),
        PlanStateNode::WindowAgg(w) => walk!(&mut w.outer),
        PlanStateNode::Sort(s) => walk!(&mut *s.outer),
        PlanStateNode::IncrementalSort(s) => walk!(&mut s.outer),
        PlanStateNode::Material(m) => walk!(&mut *m.outer),
        PlanStateNode::Memoize(m) => walk!(&mut *m.outer),
        PlanStateNode::Unique(u) => walk!(&mut u.outer),
        PlanStateNode::Group(g) => walk!(&mut g.outer),
        PlanStateNode::Limit(l) => walk!(&mut *l.outer),
        PlanStateNode::NestLoop(nl) => walk!(&mut *nl.outer, &mut *nl.inner),
        PlanStateNode::MergeJoin(mj) => walk!(&mut *mj.outer, &mut *mj.inner),
        PlanStateNode::HashJoin(hj) => {
            let hj = &mut **hj;
            walk!(&mut *hj.outer, &mut *hj.hash.child)
        }
        PlanStateNode::BitmapHeapScan(b) => walk!(&mut b.bitmapqual),
        PlanStateNode::BitmapAnd(bc) | PlanStateNode::BitmapOr(bc) => {
            for sub in bc.substates.iter_mut() {
                if let Some(x) = planstate_instr_extra(sub, estate, plan_node_id) {
                    return Some(x);
                }
            }
            None
        }
        PlanStateNode::Append(a) => {
            for sub in a.substates.iter_mut() {
                if let Some(x) = planstate_instr_extra(sub, estate, plan_node_id) {
                    return Some(x);
                }
            }
            None
        }
        PlanStateNode::MergeAppend(m) => {
            for sub in m.substates.iter_mut() {
                if let Some(x) = planstate_instr_extra(sub, estate, plan_node_id) {
                    return Some(x);
                }
            }
            None
        }
        PlanStateNode::SubqueryScan(s) => walk!(&mut *s.subplan),
        PlanStateNode::Gather(g) => walk!(&mut *g.outer),
        PlanStateNode::SetOp(s) => walk!(&mut s.outer, &mut s.inner),
        PlanStateNode::RecursiveUnion(ru) => {
            let ru = &mut **ru;
            walk!(&mut ru.outer, &mut ru.inner)
        }
        PlanStateNode::LockRows(l) => walk!(&mut *l.outer),
        PlanStateNode::ModifyTable(m) => walk!(&mut m.subplan),
        // Result's outer child is optional (gating Result has one).
        PlanStateNode::Result(r) => match r.outer.as_mut() {
            Some(o) => walk!(&mut **o),
            None => None,
        },
        // A pushed-down foreign join's EPQ outer subplan.
        PlanStateNode::ForeignScan(fs) => match fs.outer.as_mut() {
            Some(o) => walk!(&mut **o),
            None => None,
        },
        PlanStateNode::WorkTableScan(_)
        | PlanStateNode::NamedTuplestoreScan(_)
        | PlanStateNode::SeqScan(_)
        | PlanStateNode::SampleScan(_)
        | PlanStateNode::FunctionScan(_)
        | PlanStateNode::TableFuncScan(_)
        | PlanStateNode::ValuesScan(_)
        | PlanStateNode::CteScan(_)
        | PlanStateNode::IndexScan(_)
        | PlanStateNode::TidScan(_)
        | PlanStateNode::TidRangeScan(_)
        | PlanStateNode::IndexOnlyScan(_)
        | PlanStateNode::BitmapIndexScan(_) => None,
    }
}

/// show_foreignscan_info's drive: find the ForeignScanState by plan_node_id
/// (plain EXPLAIN has no Instrumented wrappers, so the match reads the
/// state's plan) and run the provider's explain callback on it.
/// None = no such node in this tree.
pub fn planstate_foreign_explain<'mcx>(
    node: &mut PlanStateNode<'mcx>,
    estate: &mut EStateData<'mcx>,
    plan_node_id: i32,
    flags: ::types_nodes::FdwExplainFlags,
    emit: &mut dyn FnMut(&str, ::types_nodes::FdwExplainProp<'_>) -> PgResult<()>,
) -> Option<PgResult<()>> {
    macro_rules! walk {
        ($($child:expr),+) => {{
            $(if let Some(x) = planstate_foreign_explain($child, estate, plan_node_id, flags, emit) {
                return Some(x);
            })+
            None
        }};
    }
    match node {
        PlanStateNode::ForeignScan(fs) => {
            let fs = &mut **fs;
            if fs.state.plan.scan.plan.plan_node_id == plan_node_id {
                Some(::nodeforeignscan::explain_foreign_scan(
                    &mut fs.state,
                    estate,
                    flags,
                    emit,
                ))
            } else {
                match fs.outer.as_deref_mut() {
                    Some(o) => planstate_foreign_explain(o, estate, plan_node_id, flags, emit),
                    None => None,
                }
            }
        }
        PlanStateNode::Instrumented(w) => {
            planstate_foreign_explain(&mut w.inner, estate, plan_node_id, flags, emit)
        }
        PlanStateNode::Agg(aps) => walk!(&mut aps.outer),
        PlanStateNode::ProjectSet(ps) => walk!(&mut ps.outer),
        PlanStateNode::WindowAgg(w) => walk!(&mut w.outer),
        PlanStateNode::Sort(s) => walk!(&mut *s.outer),
        PlanStateNode::IncrementalSort(s) => walk!(&mut s.outer),
        PlanStateNode::Material(m) => walk!(&mut *m.outer),
        PlanStateNode::Memoize(m) => walk!(&mut *m.outer),
        PlanStateNode::Unique(u) => walk!(&mut u.outer),
        PlanStateNode::Group(g) => walk!(&mut g.outer),
        PlanStateNode::Limit(l) => walk!(&mut *l.outer),
        PlanStateNode::NestLoop(nl) => walk!(&mut *nl.outer, &mut *nl.inner),
        PlanStateNode::MergeJoin(mj) => walk!(&mut *mj.outer, &mut *mj.inner),
        PlanStateNode::HashJoin(hj) => {
            let hj = &mut **hj;
            walk!(&mut *hj.outer, &mut *hj.hash.child)
        }
        PlanStateNode::BitmapHeapScan(b) => walk!(&mut b.bitmapqual),
        PlanStateNode::BitmapAnd(bc) | PlanStateNode::BitmapOr(bc) => {
            for sub in bc.substates.iter_mut() {
                if let Some(x) = planstate_foreign_explain(sub, estate, plan_node_id, flags, emit) {
                    return Some(x);
                }
            }
            None
        }
        PlanStateNode::Append(a) => {
            for sub in a.substates.iter_mut() {
                if let Some(x) = planstate_foreign_explain(sub, estate, plan_node_id, flags, emit) {
                    return Some(x);
                }
            }
            None
        }
        PlanStateNode::MergeAppend(m) => {
            for sub in m.substates.iter_mut() {
                if let Some(x) = planstate_foreign_explain(sub, estate, plan_node_id, flags, emit) {
                    return Some(x);
                }
            }
            None
        }
        PlanStateNode::SubqueryScan(s) => walk!(&mut *s.subplan),
        PlanStateNode::Gather(g) => walk!(&mut *g.outer),
        PlanStateNode::SetOp(s) => walk!(&mut s.outer, &mut s.inner),
        PlanStateNode::RecursiveUnion(ru) => {
            let ru = &mut **ru;
            walk!(&mut ru.outer, &mut ru.inner)
        }
        PlanStateNode::LockRows(l) => walk!(&mut *l.outer),
        PlanStateNode::ModifyTable(m) => walk!(&mut m.subplan),
        // Result's outer child is optional (gating Result has one), and a
        // pseudoconstant qual on a foreign table plans Result->ForeignScan.
        PlanStateNode::Result(r) => match r.outer.as_mut() {
            Some(o) => walk!(&mut **o),
            None => None,
        },
        PlanStateNode::WorkTableScan(_)
        | PlanStateNode::NamedTuplestoreScan(_)
        | PlanStateNode::SeqScan(_)
        | PlanStateNode::SampleScan(_)
        | PlanStateNode::FunctionScan(_)
        | PlanStateNode::TableFuncScan(_)
        | PlanStateNode::ValuesScan(_)
        | PlanStateNode::CteScan(_)
        | PlanStateNode::IndexScan(_)
        | PlanStateNode::TidScan(_)
        | PlanStateNode::TidRangeScan(_)
        | PlanStateNode::IndexOnlyScan(_)
        | PlanStateNode::BitmapIndexScan(_) => None,
    }
}

pub(crate) fn instr_extra_of<'mcx>(
    inner: &mut PlanStateNode<'mcx>,
    estate: &mut EStateData<'mcx>,
) -> Option<InstrExtra> {
    match inner {
        PlanStateNode::Material(m) => {
            ::nodematerial::storage_stats(&mut m.state).map(InstrExtra::Storage)
        }
        PlanStateNode::WindowAgg(w) => {
            ::nodewindowagg::storage_stats(&mut w.state).map(InstrExtra::Storage)
        }
        PlanStateNode::CteScan(cs) => {
            ::nodectescan::storage_stats(cs, estate).map(InstrExtra::Storage)
        }
        PlanStateNode::TableFuncScan(ts) => {
            ::nodetablefuncscan::storage_stats(ts).map(InstrExtra::Storage)
        }
        // show_recursive_union_info (explain.c:3561-3575): the storage type
        // of whichever of the two tuplestores used more, the size their sum.
        PlanStateNode::RecursiveUnion(ru) => {
            let param = ru.state.plan.wtParam as usize;
            estate.worktable_shared_slot(param).as_mut().map(|shared| {
                let temp = shared.working_table.get_stats();
                let mut max = shared.intermediate_table.get_stats();
                if temp.max_space > max.max_space {
                    max.space_type = temp.space_type;
                }
                max.max_space += temp.max_space;
                InstrExtra::Storage(max)
            })
        }
        PlanStateNode::Memoize(m) => {
            Some(InstrExtra::Memoize(::nodememoize::memoize_stats(&m.state)))
        }
        PlanStateNode::BitmapHeapScan(b) => Some(InstrExtra::Bitmap(
            ::types_core::instrument::BitmapHeapScanInstrumentation {
                exact_pages: b.scan.stats_exact_pages,
                lossy_pages: b.scan.stats_lossy_pages,
            },
        )),
        PlanStateNode::IndexScan(is) => Some(InstrExtra::IndexSearches(
            is.iss_ScanDesc.as_deref().map_or(0, |sd| sd.xs_nsearches),
        )),
        PlanStateNode::IndexOnlyScan(ios) => Some(InstrExtra::IndexSearches(
            ios.ioss_ScanDesc.as_deref().map_or(0, |sd| sd.xs_nsearches),
        )),
        PlanStateNode::BitmapIndexScan(biss) => Some(InstrExtra::IndexSearches(
            biss.biss_ScanDesc
                .as_deref()
                .map_or(0, |sd| sd.xs_nsearches),
        )),
        PlanStateNode::Gather(_) => Some(InstrExtra::WorkersLaunched(0)),
        PlanStateNode::ModifyTable(m) => Some(InstrExtra::MergeCounts([
            m.merged.inserted,
            m.merged.updated,
            m.merged.deleted,
        ])),
        _ => None,
    }
}
