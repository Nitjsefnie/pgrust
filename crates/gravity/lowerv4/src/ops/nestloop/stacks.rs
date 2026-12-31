//! Whether the joins that copy the steps past them stack up, so that they lower those once instead.
use gravity_decompose::join::JoinDesc;
use gravity_decompose::ops::shared::subplan::{SubForm, SubPlanDesc};
use gravity_decompose::{Op, PipelineNode};
use gravity_program::Cmd;
use types_nodes::jointype::JoinType;

use crate::graph::Gx;

impl Gx<'_, '_> {
    /// D3553 (B) / D3776: pipeline `k` stacks `FILL_SHARE_MIN_PROBES` NULL-filling joins or more (LEFT nests, LEFT / FULL
    /// hash probes), each of which would lower the steps after it once more for its NULL-extended row (2^n copies). D3818: a
    /// statement that writes or locks rows shares too: the shared block keeps the inner row in reach of the EvalPlanQual
    /// redo with its NULL-extended flag as a run-time value (`Filled::At`), and the redo lowers its rest once past each
    /// LEFT join (epq_ir.rs `run_on`). Not a MERGE: its NOT MATCHED row is a LEFT join's NULL-extended one, and its
    /// MATCHED recheck reads the nest's outer row, which a fill does not hold (`FirstOuter::reaches`).
    /// D3810: counted over the whole lowered chain of `k`'s graph pipeline, its embedded inners at every depth included: a
    /// nest whose inner is itself a join (PG's bushy plan of stacked LEFT JOINs, Hibernate's eager fetch) runs the inner's
    /// fills inside the outer's continuation, so the copies multiply across the levels as down one pipeline.
    pub(crate) fn fills_share(&self, k: usize) -> bool {
        self.stacks(k, gravity_program::cost::compile::FILL_SHARE_MIN_PROBES, |op| match op {
            Op::Join(JoinDesc::Nest { jointype: JoinType::JOIN_LEFT, .. } | JoinDesc::Probe { jointype: JoinType::JOIN_LEFT | JoinType::JOIN_FULL, .. }) => true,
            _ => false,
        })
    }

    /// Pipeline `k` stacks two Memoizes or more, counted as `fills_share` counts: each hands rows on at two places (a miss's
    /// and a hit's), and a LEFT nest over it at a third, so the nests over them lower the steps past them once.
    pub(crate) fn memos_share(&self, k: usize) -> bool {
        self.stacks(k, 2, |op| matches!(op, Op::Join(JoinDesc::Memo { .. })))
    }

    /// Whether `k`'s whole lowered chain holds `n` ops of `which` or more, in a statement that is no MERGE.
    fn stacks(&self, k: usize, n: usize, which: fn(&Op<'_>) -> bool) -> bool {
        fn count(p: &PipelineNode<'_>, which: fn(&Op<'_>) -> bool) -> usize {
            crate::stack_check();
            p.ops.iter().map(|op| usize::from(which(op)) + match op {
                Op::Join(JoinDesc::Nest { inner, .. }) | Op::SubPlan(SubPlanDesc { form: SubForm::Nested { inner }, .. }) => count(inner, which),
                _ => 0,
            }).sum()
        }
        let ps = self.pipelines();
        let mut root = k;
        while let Some(o) = ps.owner_of(root) {
            root = o;
        }
        count(&ps[root], which) >= n && !ps.iter().any(|p| p.ops.iter().any(|op| matches!(op, Op::Write(w) if w.cmd == Cmd::Merge)))
    }
}
