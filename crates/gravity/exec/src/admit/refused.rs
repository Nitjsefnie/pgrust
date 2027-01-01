//! Refusals of kept plans: the next execution is not lowered again.
use crate::inputs::genp::{self, Genp};
use crate::{Backend, Verdict};
use gravity_hosts::ops::scan::am_rows::Roads;
use gravity_program::{Handle, PlanKey};
use types_error::PgResult;
use types_nodes::plannodes::PlannedStmt;
use types_portal::ParamListHandle;

/// What a refused admission read: LIMIT values, scan estimates, parameters without a value.
pub struct Read {
    pub folded: Box<[(i32, i64)]>,
    pub octaves: Box<[i8]>,
    pub deferred: Box<[i32]>,
}

impl Read {
    fn holds(&self, pstmt: &'static PlannedStmt<'static>, params: ParamListHandle) -> bool {
        if *deferred_ids(params) != *self.deferred {
            return false;
        }
        if !self.folded.is_empty() {
            let now = super::extern_ints(params);
            if !self.folded.iter().all(|f| now.contains(f)) {
                return false;
            }
        }
        if self.octaves.is_empty() {
            return true;
        }
        let g = Genp {
            sites: genp::sites(pstmt),
            ..Genp::default()
        };
        g.now(params).is_ok_and(|o| o == self.octaves)
    }
}

/// Met twice, a refusal holds for every execution (`read` is `None`).
pub struct Kept {
    key: PlanKey,
    partial: bool,
    why: String,
    read: Option<Read>,
}

pub struct Refusals {
    pub(crate) kept: memledger::ChargedVec<Kept>,
    pub read: Option<Read>,
    shapes: memledger::ChargedVec<Shape>,
    /// The front key of the admission refused last and what it read, until `keep_shape` takes it.
    pub(super) front: Option<(u128, gravity_deps::Deps)>,
    /// The running admission's run in plan order is the bounded one, which refuses more than the whole one.
    bounded: bool,
    /// Both runs refused; see `bounded`.
    twice: bool,
    /// The running admission's statement may run by rows, so a refusal kept for its shape answers it.
    pub(super) by_rows: bool,
}

impl Refusals {
    pub(crate) fn new() -> Self {
        Refusals {
            kept: memledger::ChargedVec::new(Some(crate::BACKEND_OWNER), memledger::Kind::Region),
            read: None,
            shapes: memledger::ChargedVec::new(Some(crate::BACKEND_OWNER), memledger::Kind::Region),
            front: None,
            bounded: false,
            twice: false,
            by_rows: false,
        }
    }

    pub(crate) fn forget(&mut self) {
        self.kept.clear();
        self.shapes.clear();
    }

    /// What a refused run read. The run in plan order has no front key: its reads join the first run's.
    pub(super) fn refused_front(&mut self, front: Option<u128>, reads: gravity_deps::Deps) {
        match (front, &mut self.front) {
            (Some(f), _) => self.front = Some((f, reads)),
            (None, Some(first)) => {
                first.1.absorb(&reads);
                self.twice = true;
            }
            (None, None) => {}
        }
    }

    pub(crate) fn clear(&mut self) {
        self.forget();
        (self.read, self.front, self.by_rows) = (None, None, false);
    }
}

const OFF_REFUSALS: usize = 16;

const MOST: usize = 64;

impl Backend {
    /// D2908: the entry's refusal with its reason (`off_refusal`); never over a verdict bind wrote.
    pub fn remember_off_refusal(&mut self, key: PlanKey, why: &str) {
        self.remember_entry_refusal(key);
        self.off_refusals.with_vec(|v| v.retain(|(k, _)| *k != key));
        if self.memo.probe(key) != Some(Verdict::EntryRefused) {
            return;
        }
        if self.off_refusals.len() >= OFF_REFUSALS {
            self.off_refusals.with_vec(|v| drop(v.remove(0)));
        }
        let _ = self.off_refusals.push((key, why.to_string())); // alloc: Cold
    }

    pub fn keep_refusal(&mut self, key: PlanKey, partial: bool, why: &str) {
        let Some(read) = self.refused.read.take() else {
            return;
        };
        let mut read = Some(read);
        self.refused.kept.with_vec(|v| {
            if let Some(i) = v.iter().position(|k| k.key == key && k.partial == partial) {
                if v.remove(i).why == why {
                    read = None;
                }
            } else if v.len() >= MOST {
                v.remove(0);
            }
        });
        let why = why.to_string(); // alloc: Cold
        let _ = self.refused.kept.push(Kept {
            key,
            partial,
            why,
            read,
        }); // alloc: Cold
    }

    pub fn kept_refusal(
        &self,
        key: PlanKey,
        partial: bool,
        pstmt: &'static PlannedStmt<'static>,
        params: ParamListHandle,
    ) -> Option<&str> {
        let k = self
            .refused
            .kept
            .iter()
            .find(|k| k.key == key && k.partial == partial)?;
        k.read
            .as_ref()
            .is_none_or(|r| r.holds(pstmt, params))
            .then_some(k.why.as_str())
    }

    pub(crate) fn forget_refusals(&mut self, h: Handle) {
        self.refused
            .kept
            .with_vec(|v| v.retain(|k| k.key.handle != h));
    }
}

/// A refusal kept for every plan of its front key: a statement sent again with other constants is not lowered again. What the
/// key leaves out (estimates, sizes, images) may let a later one of them fit, so it is asked again after `span` uses, which
/// double each time the answer is the same.
pub struct Shape {
    front: u128,
    bounded: Option<bool>,
    left: u16,
    span: u16,
    why: super::Refused,
    reads: gravity_deps::Held,
}

const SPAN: u16 = 32;
const LONGEST_SPAN: u16 = 4096;

impl Backend {
    pub(super) fn shape_refused(&mut self, front: u128) -> Option<super::Refused> {
        let bounded = self.refused.bounded;
        self.refused.shapes.with_vec(|v| {
            let i = v
                .iter()
                .position(|s| s.front == front && s.bounded.is_none_or(|b| b == bounded))?;
            if !v[i].reads.stands() {
                v.remove(i);
                return None;
            }
            v[i].left = v[i].left.checked_sub(1)?;
            v[i].reads.replay();
            Some(v[i].why.clone()) // alloc: Cold
        })
    }

    /// The refusal of the whole admission: `refused_front`'s plan did not fit in plan order either.
    pub(crate) fn keep_shape(&mut self, why: super::Refused) -> super::Refused {
        let Some((front, reads)) = self.refused.front.take().filter(|f| !f.1.lagged()) else {
            return why;
        };
        let bounded = self.refused.twice.then_some(self.refused.bounded);
        self.refused.shapes.with_vec(|v| {
            let old = v
                .iter()
                .position(|s| s.front == front && s.bounded == bounded)
                .map(|i| v.remove(i));
            if v.len() >= MOST {
                v.remove(0);
            }
            let span = old.map_or(SPAN, |s| (s.span * 2).min(LONGEST_SPAN));
            v.push(Shape {
                front,
                bounded,
                left: span,
                span,
                why: why.clone(),
                reads: gravity_deps::Held::of(reads),
            }); // alloc: Cold
        });
        why
    }

    pub(crate) fn begin_admission(&mut self, bounded: bool) {
        self.admissions += 1;
        (self.refused.front, self.refused.twice) = (None, false);
        self.refused.bounded = bounded;
    }
}

/// Not kept: a plan whose roads are asked at each execution, the address-space refusal.
pub(super) fn keep(
    b: &mut Backend,
    key: Option<PlanKey>,
    pstmt: &'static PlannedStmt<'static>,
    why: &str,
) {
    let Some(key) = key.filter(|_| b.refused.read.is_some()) else {
        return;
    };
    if why.contains(crate::GRAPH_ARENA_REFUSAL) || Roads::asks(pstmt).unwrap_or(true) {
        return;
    }
    b.keep_refusal(key, super::entry::partial_reader(pstmt), why);
}

pub(super) fn kept(
    b: &mut Backend,
    key: Option<PlanKey>,
    pstmt: &'static PlannedStmt<'static>,
    params: ParamListHandle,
) -> Option<String> {
    let why = b
        .kept_refusal(key?, super::entry::partial_reader(pstmt), pstmt, params)?
        .to_string(); // alloc: Cold
    b.note_fallthrough("memo: refused plan");
    Some(why)
}

/// A Bind's admission; `rows`: the plan, if it may run by rows.
pub(crate) fn bound(
    b: &mut Backend,
    key: PlanKey,
    rows: Option<&'static PlannedStmt<'static>>,
    params: ParamListHandle,
    admit: impl FnOnce(&mut Backend) -> PgResult<Option<usize>>,
) -> PgResult<Option<usize>> {
    let Some(pstmt) = rows else { return admit(b) };
    if kept(b, Some(key), pstmt, params).is_some() {
        return Ok(None);
    }
    b.refused.read = None;
    match admit(b) {
        Err(e) if crate::runner::refusal_of(&e).is_some() => {
            keep(
                b,
                Some(key),
                pstmt,
                crate::runner::refusal_of(&e).unwrap_or_default(),
            );
            Ok(None)
        }
        bound => bound,
    }
}

/// D2834: the parameters (1-based) a PL list leaves to evaluation time (types_portal `defers_to_evaluation`).
pub(super) fn deferred_ids(params: ParamListHandle) -> Vec<i32> {
    if params.is_null() || !types_portal::params::defers_to_evaluation(params) {
        return Vec::new(); // alloc: Program
    }
    types_portal::params::with(params, |ps| {
        ps.iter()
            .enumerate()
            .filter(|(_, p)| p.pflags & types_portal::params::PARAM_FLAG_CONST == 0)
            .map(|(i, _)| i as i32 + 1)
            .collect()
    }) // alloc: Program
}

pub(super) fn deferred_held(params: ParamListHandle, held: &[i32]) -> bool {
    types_portal::params::with(params, |ps| {
        ps.iter()
            .enumerate()
            .filter(|(_, p)| p.pflags & types_portal::params::PARAM_FLAG_CONST == 0)
            .all(|(i, _)| held.contains(&(i as i32 + 1)))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use gravity_program::Generation;

    fn key(handle: u64) -> PlanKey {
        PlanKey {
            handle: Handle(handle),
            generation: Generation(7),
        }
    }

    #[test]
    fn a_shape_is_asked_again_after_its_span_and_when_its_reads_move() {
        let why = |what: &str| crate::admit::Refused {
            stage: "lower",
            what: what.to_string(), // alloc: Cold
        };
        let r: u32 = 0xFFFF_E3C6;
        let _ = gravity_deps::recording(|| gravity_deps::note_rel(r)); // this thread's view is there
        let mut b = Backend::new_for_test();
        let keep = |b: &mut Backend, front| {
            b.refused.front = Some((
                front,
                gravity_deps::recording(|| gravity_deps::note_rel(r)).1,
            ));
            b.keep_shape(why("a"));
        };
        let uses = |b: &mut Backend, front| {
            (0..1000)
                .take_while(|_| b.shape_refused(front).is_some())
                .count()
        };
        assert_eq!(uses(&mut b, 1), 0);
        b.keep_shape(why("a"));
        assert_eq!(uses(&mut b, 1), 0, "a refusal without a front key");
        keep(&mut b, 1);
        assert_eq!(
            b.shape_refused(1).map(|w| w.to_string()).as_deref(), // alloc: Cold
            Some("graph: lower: a")
        );
        assert_eq!(uses(&mut b, 2), 0, "another shape");
        assert_eq!(uses(&mut b, 1), 31);
        keep(&mut b, 1);
        assert_eq!(uses(&mut b, 1), 64, "the same answer holds twice as long");
        for front in 10..=10 + MOST as u128 {
            keep(&mut b, front);
        }
        assert_eq!(
            (uses(&mut b, 10), uses(&mut b, 11)),
            (0, 32),
            "the oldest is given up"
        );
        let (_, replayed) = gravity_deps::recording(|| b.shape_refused(12));
        assert!(
            !replayed.is_empty(),
            "the asker reads what the refusal read"
        );
        l2cache::invalidate_key(l2cache::Domain::Rel(r), l2cache::rel_key(r, 0));
        assert_eq!(uses(&mut b, 12), 0, "the relation changed");
    }

    #[test]
    fn a_shape_refused_twice_is_kept_for_the_runs_that_refused_it() {
        let (r, again): (u32, u32) = (0xFFFF_E3C7, 0xFFFF_E3C8);
        let read = |r: u32| gravity_deps::recording(|| gravity_deps::note_rel(r)).1;
        let _ = (read(r), read(again)); // this thread's view is there
        let mut b = Backend::new_for_test();
        b.begin_admission(true);
        b.refused.refused_front(Some(1), read(r));
        b.refused.refused_front(None, read(again));
        b.keep_shape(crate::admit::Refused {
            stage: "lower",
            what: String::new(), // alloc: Cold
        });
        assert!(b.shape_refused(1).is_some());
        b.begin_admission(false);
        assert!(b.shape_refused(1).is_none(), "the whole run may fit");
        b.begin_admission(true);
        assert!(b.shape_refused(1).is_some());
        l2cache::invalidate_key(l2cache::Domain::Rel(again), l2cache::rel_key(again, 0));
        assert!(
            b.shape_refused(1).is_none(),
            "what the second run read changed"
        );
    }

    /// Another session's commit this thread has not taken in: a refusal read behind it holds until the thread's views move.
    #[test]
    fn a_refusal_read_behind_another_sessions_commit_holds_until_it_is_taken_in() {
        let r: u32 = 0xFFFF_E3C5;
        let read = || gravity_deps::recording(|| gravity_deps::note_rel(r)).1;
        let _ = read(); // this thread's view is there before the commit
        std::thread::spawn(move || {
            l2cache::invalidate_key(l2cache::Domain::Rel(r), l2cache::rel_key(r, 0))
        })
        .join()
        .unwrap();
        assert!(read().lagged());
        let mut b = Backend::new_for_test();
        let mut refused = |began: u64| {
            b.remember_refusal(key(5));
            b.note_refused_reads(&read(), began);
            b.follow_refusals();
            b.lookup(key(5))
        };
        assert_eq!(
            refused(l2cache::view_moves().wrapping_sub(1)),
            None,
            "the views moved while it was made"
        );
        assert_eq!(refused(l2cache::view_moves()), Some(Verdict::Refused));
        assert!(l2cache::sync_view(l2cache::Domain::Rel(r)));
        b.follow_refusals();
        assert_eq!(b.lookup(key(5)), None, "the commit is taken in");
    }
}
