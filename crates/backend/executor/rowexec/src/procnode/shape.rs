//! The expression context and the result type of a node (execUtils.c, execTuples.c).

use super::*;

impl<'mcx> PlanStateNode<'mcx> {
    #[inline]
    /// The node's place among the EXPLAIN ANALYZE counts.
    pub fn instr_idx(&self) -> Option<u32> {
        match self {
            PlanStateNode::Instrumented(w) => Some(w.instr_idx),
            _ => None,
        }
    }

    pub fn ps_expr_context(&self) -> Option<EcxtId> {
        match self {
            // None: the wrapper defers to inner's rescan/reset (execami arm).
            PlanStateNode::Instrumented(_) => None,
            PlanStateNode::Result(rs) => rs.ps.ps_ExprContext,
            PlanStateNode::ProjectSet(ps) => ps.ps.ps_ExprContext,
            PlanStateNode::SeqScan(ss) => Some(ss.ss.ps_ExprContext),
            PlanStateNode::SampleScan(ss) => Some(ss.ss.ps_ExprContext),
            PlanStateNode::TidScan(ts) => Some(ts.ss.ps_ExprContext),
            PlanStateNode::TidRangeScan(ts) => Some(ts.ss.ps_ExprContext),
            PlanStateNode::FunctionScan(fs) => Some(fs.ss.ps_ExprContext),
            PlanStateNode::ValuesScan(vs) => Some(vs.ss.ps_ExprContext),
            PlanStateNode::ForeignScan(fs) => Some(fs.state.ss.ps_ExprContext),
            PlanStateNode::TableFuncScan(ts) => Some(ts.ss.ps_ExprContext),
            PlanStateNode::CteScan(cs) => Some(cs.ss.ps_ExprContext),
            PlanStateNode::IndexScan(is) => Some(is.ss.ps_ExprContext),
            PlanStateNode::IndexOnlyScan(ios) => Some(ios.ss.ps_ExprContext),
            PlanStateNode::Agg(aps) => Some(aps.agg.ps_ExprContext),
            // C sorts have no ExprContext.
            PlanStateNode::Sort(_) => None,
            // Divergence: this port's presorted-key equality runs in an
            // ExprState, which needs a resettable per-tuple context.
            PlanStateNode::IncrementalSort(s) => Some(s.state.ps_ExprContext),
            PlanStateNode::Material(_) => None,
            PlanStateNode::Memoize(m) => Some(m.state.ps_ExprContext),
            PlanStateNode::Unique(u) => Some(u.state.ps_ExprContext),
            PlanStateNode::Group(g) => Some(g.state.ps_ExprContext),
            PlanStateNode::Limit(l) => Some(l.state.ps_ExprContext),
            PlanStateNode::LockRows(_) => None,
            // its own, reset for each row
            PlanStateNode::ModifyTable(_) => None,
            PlanStateNode::NestLoop(nl) => Some(nl.state.ps_ExprContext),
            PlanStateNode::HashJoin(hj) => Some(hj.state.ps_ExprContext),
            PlanStateNode::MergeJoin(mj) => Some(mj.state.ps_ExprContext),
            PlanStateNode::WindowAgg(w) => Some(w.state.ps_ExprContext),
            PlanStateNode::BitmapHeapScan(b) => Some(b.scan.ss.ps_ExprContext),
            // C's ExecInitAppend/ExecInitMergeAppend assign no ExprContext.
            PlanStateNode::Append(_) => None,
            PlanStateNode::MergeAppend(_) => None,
            PlanStateNode::SubqueryScan(s) => Some(s.ss.ps_ExprContext),
            PlanStateNode::SetOp(s) => Some(s.state.ps_ExprContext),
            // Divergence: C's RU has no ExprContext, only the tempContext here.
            PlanStateNode::RecursiveUnion(ru) => ru.state.ps_ExprContext,
            PlanStateNode::WorkTableScan(wts) => Some(wts.ss.ps_ExprContext),
            PlanStateNode::NamedTuplestoreScan(nts) => Some(nts.ss.ps_ExprContext),
            PlanStateNode::Gather(g) => g.state.ps.ps_ExprContext,
            PlanStateNode::BitmapIndexScan(_)
            | PlanStateNode::BitmapAnd(_)
            | PlanStateNode::BitmapOr(_) => None,
        }
    }

    /// `ExecGetResultType` (execUtils.c). Scan nodes don't retain a desc when
    /// projection is elided, so the root type is rebuilt from the targetlist
    /// (C's ExecInitResultTypeTL desc, same content).
    pub fn exec_get_result_type(&self, plan: &Plan<'mcx>) -> PgResult<Rc<TupleDescData<'static>>> {
        match self {
            PlanStateNode::Instrumented(w) => w.inner.exec_get_result_type(plan),
            PlanStateNode::Result(rs) => Ok(rs
                .ps
                .ps_ResultTupleDesc
                .clone()
                .expect("ResultState without a result type")),
            PlanStateNode::ProjectSet(ps) => Ok(ps
                .ps
                .ps_ResultTupleDesc
                .clone()
                .expect("ProjectSetState without a result type")),
            PlanStateNode::SeqScan(_)
            | PlanStateNode::SampleScan(_)
            | PlanStateNode::FunctionScan(_)
            | PlanStateNode::TableFuncScan(_)
            | PlanStateNode::ValuesScan(_)
            | PlanStateNode::ForeignScan(_)
            | PlanStateNode::CteScan(_)
            | PlanStateNode::IndexScan(_)
            | PlanStateNode::IndexOnlyScan(_)
            | PlanStateNode::TidScan(_)
            | PlanStateNode::TidRangeScan(_)
            | PlanStateNode::Limit(_)
            | PlanStateNode::LockRows(_)
            | PlanStateNode::ModifyTable(_)
            | PlanStateNode::BitmapHeapScan(_)
            | PlanStateNode::Append(_)
            | PlanStateNode::MergeAppend(_)
            | PlanStateNode::SubqueryScan(_)
            | PlanStateNode::RecursiveUnion(_)
            | PlanStateNode::WorkTableScan(_)
            | PlanStateNode::NamedTuplestoreScan(_) => crate::exec_type_from_tl(&plan.targetlist),
            PlanStateNode::Agg(aps) => Ok(aps
                .agg
                .ps_ResultTupleDesc
                .clone()
                .expect("agg already ended")),
            PlanStateNode::Sort(s) => Ok(::nodesort::sort_result_type(&s.state)),
            PlanStateNode::IncrementalSort(s) => Ok(s
                .state
                .ps_ResultTupleDesc
                .clone()
                .expect("incremental sort already ended")),
            PlanStateNode::Material(m) => Ok(m
                .state
                .ps_ResultTupleDesc
                .clone()
                .expect("material already ended")),
            PlanStateNode::Unique(u) => Ok(u
                .state
                .ps_ResultTupleDesc
                .clone()
                .expect("unique already ended")),
            PlanStateNode::Group(g) => Ok(g
                .state
                .ps_ResultTupleDesc
                .clone()
                .expect("group already ended")),
            PlanStateNode::NestLoop(nl) => Ok(nl
                .state
                .ps_ResultTupleDesc
                .clone()
                .expect("nest loop already ended")),
            PlanStateNode::HashJoin(hj) => Ok(hj
                .state
                .ps_ResultTupleDesc
                .clone()
                .expect("hash join already ended")),
            PlanStateNode::MergeJoin(mj) => Ok(mj
                .state
                .ps_ResultTupleDesc
                .clone()
                .expect("merge join already ended")),
            PlanStateNode::WindowAgg(w) => Ok(w
                .state
                .ps_ResultTupleDesc
                .clone()
                .expect("window agg already ended")),
            PlanStateNode::SetOp(s) => Ok(s
                .state
                .ps_ResultTupleDesc
                .clone()
                .expect("set op already ended")),
            PlanStateNode::Gather(g) => Ok(g
                .state
                .ps
                .ps_ResultTupleDesc
                .clone()
                .expect("gather already ended")),
            PlanStateNode::Memoize(m) => Ok(m
                .state
                .ps_ResultTupleDesc
                .clone()
                .expect("memoize already ended")),
            PlanStateNode::BitmapIndexScan(_)
            | PlanStateNode::BitmapAnd(_)
            | PlanStateNode::BitmapOr(_) => {
                panic!("ExecGetResultType on a bitmap-producing node")
            }
        }
    }
}
