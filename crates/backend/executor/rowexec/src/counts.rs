//! What EXPLAIN ANALYZE prints of an execution by rows, by plan node.

use ::types_core::instrument::{
    AggregateInstrumentation, HashInstrumentation, IncrementalSortInfo, Instrumentation,
    TuplesortInstrumentation,
};

use crate::execmain::RowRun;
use crate::procnode::{planstate_instr_extra, InstrExtra, PlanStateNode};

fn of<T: Copy>(counts: &[(i32, T)], node: i32) -> Option<T> {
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
        self.exec.with_mut(|data| {
            let estate = &mut data.estate;
            if let Some(x) = data
                .planstate
                .as_mut()
                .and_then(|ps| planstate_instr_extra(ps, estate, id))
            {
                return Some(x);
            }
            (0..estate.es_subplanstates.len()).find_map(|i| {
                let cell = estate.es_subplanstates[i];
                // SAFETY: init_plan made this cell in the execution's arena; no subplan runs while EXPLAIN reads.
                let sub = unsafe { &mut *cell.0.cast::<Option<PlanStateNode<'_>>>().as_ptr() };
                planstate_instr_extra(sub.as_mut()?, estate, id)
            })
        })
    }
}
