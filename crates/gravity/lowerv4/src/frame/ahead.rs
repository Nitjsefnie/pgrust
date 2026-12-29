//! When graph pipeline `k` runs before any row can leave the statement, so that a run in plan order can
//! answer its error.
use mcx::{CollectIn, PgVec};

use crate::frame::px::feeds;
use crate::graph::Gx;

impl Gx<'_, '_> {
    /// Graph pipeline `k` runs whole, once, before any row leaves: no emitting pipeline comes before it, it feeds no set
    /// run on demand, and a WITH query's set or a rerun set only where that runs so too.
    pub fn ahead_of_rows(&self, k: usize) -> bool {
        crate::stack_check();
        use gravity_decompose::ops::shared::subplan::SubForm;
        let (gx, ps) = (self, self.pipelines());
        let init = |q: usize| gx.graph.init_plans.iter().any(|i| i.pipeline as usize == q);
        let emits =
            |q: usize| !matches!(gx.end_kind(q), crate::graph::EndKind::Breaker(_)) && !init(q);
        let hashed = (0..ps.len()).flat_map(move |q| {
            ps[q].ops.iter().filter_map(move |op| match op {
                gravity_decompose::Op::SubPlan(d) => match d.form {
                    SubForm::Hashed { slot } => gx.life_of(q, slot).map(|l| l.0 as usize),
                    _ => None,
                },
                _ => None,
            })
        });
        let key = crate::memo::key_of(&gx.graph.pipelines);
        let first = crate::memo::read(key, |m| m.first_emit).map(|x| {
            x.unwrap_or_else(|| {
                let first = (0..ps.len()).find(|&q| emits(q)).map(|q| q as u32);
                crate::memo::write(key, |m| m.first_emit = Some(first));
                first
            })
        });
        let emits_by = |r: usize| match first {
            Some(f) => f.is_some_and(|f| f as usize <= r),
            None => (0..=r).any(emits),
        };
        let sets: PgVec<'_, usize> = match crate::memo::read(key, |m| m.ahead_sets.clone()) {
            Some(Some(s)) => s.iter().map(|&q| q as usize).collect_in(self.mcx),
            kept => {
                let s: PgVec<'_, usize> = gx
                    .graph
                    .init_plans
                    .iter()
                    .map(|i| i.pipeline as usize)
                    .chain(hashed)
                    .collect_in(self.mcx);
                if kept.is_some() {
                    let s: std::rc::Rc<[u32]> = s.iter().map(|&q| q as u32).collect(); // alloc: Program
                    crate::memo::write(key, |m| m.ahead_sets = Some(s));
                }
                s
            }
        };
        let ahead = |r: usize| {
            r + 1 < ps.len()
                && !emits_by(r)
                && !gx
                    .graph
                    .reruns
                    .iter()
                    .any(|x| x.pipelines.iter().any(|&p| p as usize == r))
                && !sets.iter().any(|&q| feeds(gx, q, r))
        };
        let inner = |q: usize| {
            ps.inners().iter().any(|(_, p)| {
                p.desc
                    .consumes_from
                    .contains(&gravity_program::LifeId(q as u16))
            })
        };
        let pulled = |q: usize| {
            gx.cte_write(q)
                && !inner(q)
                && (0..ps.len())
                    .filter(|&r| r != q && crate::ops::shared::cte_reads::reads(gx, r).contains(&q))
                    .all(ahead)
        };
        k + 1 < ps.len()
            && !emits_by(k)
            && (!gx
                .graph
                .reruns
                .iter()
                .any(|r| r.pipelines.iter().any(|&p| p as usize == k))
                || self.kept_ahead(k))
            && !sets.iter().any(|&q| feeds(gx, q, k) && !pulled(q))
    }

    /// Every rerun set holding `k` runs its members once, and its owner comes after `k` and before any row leaves.
    fn kept_ahead(&self, k: usize) -> bool {
        let gx = self;
        gx.graph
            .reruns
            .iter()
            .enumerate()
            .filter(|(_, r)| r.pipelines.contains(&(k as u16)))
            .all(|(i, r)| {
                crate::rerun::sets::kept_whole(gx, r)
                    && crate::rerun::sets::set_owner(gx, i)
                        .is_some_and(|o| o > k && self.ahead_of_rows(o))
            })
    }
}
