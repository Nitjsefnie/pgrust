//! Joins that copy the steps past them.
use gravity_decompose::join::JoinDesc;
use gravity_decompose::ops::shared::subplan::{SubForm, SubPlanDesc};
use gravity_decompose::{Op, PipelineNode};
use gravity_program::Cmd;
use types_nodes::jointype::JoinType;

use crate::graph::Gx;

impl Gx<'_, '_> {
    /// NULL-filling joins: each lowers the steps past it once more.
    pub(crate) fn fills_share(&self, k: usize) -> bool {
        self.stacks(
            k,
            gravity_program::cost::compile::FILL_SHARE_MIN_PROBES,
            |op| {
                matches!(
                    op,
                    Op::Join(
                        JoinDesc::Nest {
                            jointype: JoinType::JOIN_LEFT,
                            ..
                        } | JoinDesc::Probe {
                            jointype: JoinType::JOIN_LEFT | JoinType::JOIN_FULL,
                            ..
                        },
                    )
                )
            },
        )
    }

    /// Memoizes: each hands rows on at a miss and at a hit.
    pub(crate) fn memos_share(&self, k: usize) -> bool {
        self.stacks(k, 2, |op| matches!(op, Op::Join(JoinDesc::Memo { .. })))
    }

    /// Whether `k`'s chain, its inners included, holds `n` of `which`; no MERGE.
    fn stacks(&self, k: usize, n: usize, which: fn(&Op<'_>) -> bool) -> bool {
        fn count(p: &PipelineNode<'_>, which: fn(&Op<'_>) -> bool) -> usize {
            crate::stack_check();
            p.ops
                .iter()
                .map(|op| {
                    usize::from(which(op))
                        + match op {
                            Op::Join(JoinDesc::Nest { inner, .. })
                            | Op::SubPlan(SubPlanDesc {
                                form: SubForm::Nested { inner },
                                ..
                            }) => count(inner, which),
                            _ => 0,
                        }
                })
                .sum()
        }
        let ps = self.pipelines();
        let mut root = k;
        while let Some(o) = ps.owner_of(root) {
            root = o;
        }
        count(&ps[root], which) >= n
            && !ps.iter().any(|p| {
                p.ops
                    .iter()
                    .any(|op| matches!(op, Op::Write(w) if w.cmd == Cmd::Merge))
            })
    }
}
