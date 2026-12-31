//! What EXPLAIN ANALYZE prints of an execution by rows, by plan node.

use ::types_core::instrument::{
    AggregateInstrumentation, HashInstrumentation, IncrementalSortInfo, Instrumentation,
    TuplesortInstrumentation,
};

use crate::execmain::RowRun;
use crate::procnode::{
    planstate_foreign_explain, planstate_instr_extra, InstrExtra, PlanStateNode,
};
use ::executils::EStateData;
use ::types_error::PgResult;
use ::types_nodes::{FdwExplainFlags, FdwExplainProp};

fn of<K: PartialEq + Copy, T: Copy>(counts: &[(K, T)], node: K) -> Option<T> {
    counts
        .iter()
        .find_map(|(id, x)| (*id == node).then_some(*x))
}

impl RowRun {
    pub fn instrument(&mut self, node: i32) -> Option<Instrumentation> {
        self.exec.with_mut(|data| {
            let i = data
                .estate
                .es_instrumentation
                .get_mut(usize::try_from(node).ok()?)?;
            // ExplainNode ends the running loop before it reads
            ::instrument::instr_end_loop(i);
            Some(*i)
        })
    }

    pub fn agg(&mut self, node: i32) -> Option<AggregateInstrumentation> {
        self.exec
            .with_mut(|data| of(&data.estate.es_agg_instrumentation, node))
    }

    pub fn hash(&mut self, node: i32) -> Option<HashInstrumentation> {
        self.exec
            .with_mut(|data| of(&data.estate.es_hash_instrumentation, node))
    }

    pub fn sort(&mut self, node: i32) -> Option<TuplesortInstrumentation> {
        self.exec
            .with_mut(|data| of(&data.estate.es_sort_instrumentation, node))
    }

    pub fn incremental_sort(&mut self, node: i32) -> Option<IncrementalSortInfo> {
        self.exec
            .with_mut(|data| of(&data.estate.es_incsort_instrumentation, node))
    }

    /// The node's own state, in the plan's tree or a subplan's.
    pub fn extra(&mut self, node: i32) -> Option<InstrExtra> {
        let id = u32::try_from(node).ok()?;
        self.trees(|ps, estate| planstate_instr_extra(ps, estate, id))
    }

    /// The lines the wrapper of the Foreign Scan `node` prints of it.
    pub fn foreign_explain(
        &mut self,
        node: i32,
        flags: FdwExplainFlags,
        emit: &mut dyn FnMut(&str, FdwExplainProp<'_>) -> PgResult<()>,
    ) -> PgResult<()> {
        self.trees(|ps, estate| planstate_foreign_explain(ps, estate, node, flags, emit))
            .unwrap_or(Ok(()))
    }

    /// The rows an INSERT into the foreign table `rti` sends at once.
    pub fn batch_size(&mut self, rti: u32) -> Option<i32> {
        self.exec
            .with_mut(|data| of(&data.estate.es_fdw_batch_sizes, rti))
    }

    /// What `f` finds first in the plan's tree, then in each subplan's.
    fn trees<R>(
        &mut self,
        mut f: impl for<'m> FnMut(&mut PlanStateNode<'m>, &mut EStateData<'m>) -> Option<R>,
    ) -> Option<R> {
        self.exec.with_mut(|data| {
            let estate = &mut data.estate;
            if let Some(x) = data.planstate.as_mut().and_then(|ps| f(ps, estate)) {
                return Some(x);
            }
            (0..estate.es_subplanstates.len()).find_map(|i| {
                let cell = estate.es_subplanstates[i];
                // SAFETY: init_plan made this cell in the execution's arena; no subplan runs while EXPLAIN reads.
                let sub = unsafe { &mut *cell.0.cast::<Option<PlanStateNode<'_>>>().as_ptr() };
                f(sub.as_mut()?, estate)
            })
        })
    }
}
