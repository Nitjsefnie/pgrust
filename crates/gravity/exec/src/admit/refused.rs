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
        let Some(read) = self.refused_read.take() else {
            return;
        };
        let mut read = Some(read);
        self.refusals.with_vec(|v| {
            if let Some(i) = v.iter().position(|k| k.key == key && k.partial == partial) {
                if v.remove(i).why == why {
                    read = None;
                }
            } else if v.len() >= MOST {
                v.remove(0);
            }
        });
        let why = why.to_string(); // alloc: Cold
        let _ = self.refusals.push(Kept {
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
            .refusals
            .iter()
            .find(|k| k.key == key && k.partial == partial)?;
        k.read
            .as_ref()
            .is_none_or(|r| r.holds(pstmt, params))
            .then_some(k.why.as_str())
    }

    pub(crate) fn forget_refusals(&mut self, h: Handle) {
        self.refusals.with_vec(|v| v.retain(|k| k.key.handle != h));
    }
}

/// Not kept: a plan whose roads are asked at each execution, the address-space refusal.
pub(super) fn keep(
    b: &mut Backend,
    key: Option<PlanKey>,
    pstmt: &'static PlannedStmt<'static>,
    why: &str,
) {
    let Some(key) = key.filter(|_| b.refused_read.is_some()) else {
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
    b.refused_read = None;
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
