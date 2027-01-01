use std::panic::{catch_unwind, resume_unwind, AssertUnwindSafe};

use types_core::Oid;
use types_nodes::parsenodes::Query;

use super::{
    ctx_mcx, ctx_ref, leak_ctx, reclaim_ctx, with_source, CachedPlanSourceHandle, Mcx,
    MemoryContext, PgResult, PgVec, SearchPathMatcher,
};

/// `run`'s result; where a refused memory request unwinds out of it, `give_back` runs first: what C's resource owners
/// and context tree release at the abort is held here by nothing else.
pub fn or_give_back<T>(run: impl FnOnce() -> T, give_back: impl FnOnce()) -> T {
    // unwind-ok: resumed below; a drop guard would free mid-unwind, where a refusal aborts
    catch_unwind(AssertUnwindSafe(run)).unwrap_or_else(|payload| {
        give_back();
        resume_unwind(payload)
    })
}

// C copyObjects a finished query or plan tree into a fresh context; analysis
// here runs in the query arena, and arenas grow by doubling blocks, so a large
// arena is recopied into a context sized to its tree.
const COMPACT_MIN_BYTES: usize = 64 * 1024;
// From here on a tree kept for the session is copied once, as C copies every
// one, and the copy kept where its blocks take a fifth less.
const COPY_KEPT_MIN_BYTES: usize = 16 * 1024;

pub(super) fn compact_into<T>(
    old: *mut MemoryContext,
    name: &'static str,
    kept: bool,
    copy: impl Fn(Mcx<'static>) -> PgResult<T>,
) -> PgResult<Option<(*mut MemoryContext, T)>> {
    let footprint = ctx_ref(old).stats().arena_footprint;
    let from = if kept {
        COPY_KEPT_MIN_BYTES
    } else {
        COMPACT_MIN_BYTES
    };
    if footprint < from {
        return Ok(None);
    }
    let probe = leak_ctx(name);
    if footprint < COMPACT_MIN_BYTES {
        let copied = or_give_back(|| copy(ctx_mcx(probe)), || reclaim_ctx(probe));
        if copied.is_ok()
            && ctx_ref(probe).stats().arena_footprint.saturating_mul(5) / 4 < footprint
        {
            return copied.map(|c| Some((probe, c)));
        }
        let failed = copied.map(drop);
        reclaim_ctx(probe);
        return failed.map(|()| None);
    }
    let measured = or_give_back(|| copy(ctx_mcx(probe)), || reclaim_ctx(probe)).map(|first| {
        let st = ctx_ref(probe).stats();
        let used = st.arena_footprint.saturating_sub(st.free_bytes);
        drop(first);
        used
    });
    reclaim_ctx(probe);
    let used = measured?;
    if used.saturating_mul(5) / 4 >= footprint {
        return Ok(None);
    }
    let exact = Box::into_raw(Box::new(MemoryContext::new_sized(
        name,
        used + used / 8 + 2048,
    )));
    match or_give_back(|| copy(ctx_mcx(exact)), || reclaim_ctx(exact)) {
        Ok(v) => Ok(Some((exact, v))),
        Err(e) => {
            reclaim_ctx(exact);
            Err(e)
        }
    }
}

struct QueryArenaCopy {
    query_list: &'static [Query<'static>],
    relation_oids: &'static [Oid],
    inval_items: &'static [(i32, u32)],
    search_path: Option<SearchPathMatcher<'static>>,
}

// At SaveCachedPlan, and at a named statement's re-analysis: analysis callers
// are done with the arena and no plan references it (live_plans == 0).
pub(super) fn compact_query_arena(h: CachedPlanSourceHandle) -> PgResult<()> {
    let (query_ctx, live_plans, query_list, relation_oids, inval_items, named) =
        with_source(h, |src| {
            (
                src.query_ctx,
                src.live_plans,
                src.query_list,
                src.relation_oids,
                src.inval_items,
                src.is_named,
            )
        });
    if live_plans != 0 || query_ctx.is_null() {
        return Ok(());
    }
    let matcher = with_source(h, |src| src.search_path.take());
    let copied = compact_into(query_ctx, "CachedPlanQuery", named, |m| {
        let mut v: PgVec<'static, Query<'static>> = PgVec::new_in(m);
        v.try_reserve_exact(query_list.len())
            .map_err(|_| m.oom(query_list.len()))?;
        for q in query_list {
            v.push(copyfuncs::copy_query(m, q)?);
        }
        Ok(QueryArenaCopy {
            query_list: mcx::vec_borrow_in(m, v)?,
            relation_oids: mcx::slice_borrow_in(m, relation_oids)?,
            inval_items: mcx::slice_borrow_in(m, inval_items)?,
            search_path: match matcher.as_ref() {
                Some(sp) => Some(catalog_namespace::CopySearchPathMatcher(m, sp)?),
                None => None,
            },
        })
    });
    match copied {
        Ok(Some((compacted, c))) => {
            drop(matcher);
            with_source(h, |src| {
                src.query_ctx = compacted;
                src.query_list = c.query_list;
                src.relation_oids = c.relation_oids;
                src.inval_items = c.inval_items;
                src.search_path = c.search_path;
            });
            reclaim_ctx(query_ctx);
            Ok(())
        }
        Ok(None) => {
            with_source(h, |src| src.search_path = matcher);
            Ok(())
        }
        Err(e) => {
            with_source(h, |src| src.search_path = matcher);
            Err(e)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::{install, push_snapshot, select_query, select_raw, test_mcx};
    use crate::*;

    #[test]
    fn what_an_unwind_leaves_is_given_back_before_it_goes_on() {
        let given = core::cell::Cell::new(0);
        let give = || given.set(given.get() + 1);
        assert_eq!(or_give_back(|| 7, give), 7);
        assert_eq!(given.get(), 0, "a result keeps it");
        let unwound = catch_unwind(AssertUnwindSafe(|| {
            or_give_back(|| resume_unwind(Box::new(5)), give)
        }));
        assert_eq!(
            (
                given.get(),
                *unwound.unwrap_err().downcast::<i32>().unwrap()
            ),
            (1, 5)
        );
    }

    // A statement prepared under a name keeps a copy of its tree, not the arena analysis worked in: at the PREPARE and after
    // each re-analysis. Any other source keeps the arena until it is large.
    #[test]
    fn a_named_statement_keeps_no_analysis_arena() {
        install();
        push_snapshot();
        fn reanalyze(
            _h: CachedPlanSourceHandle,
            qmcx: mcx::Mcx<'static>,
            _raw: &'static RawStmt<'static>,
            _query_string: &'static str,
            _param_types: &'static [Oid],
            _env: QueryEnvHandle,
            _arg: i32,
        ) -> PgResult<PgVec<'static, Query<'static>>> {
            Ok(analyzed_in(qmcx))
        }
        fn analyzed_in(qmcx: mcx::Mcx<'static>) -> PgVec<'static, Query<'static>> {
            let _left: &'static mut [u8] = mcx::vec_with_capacity_in::<u8>(qmcx, 24 * 1024)
                .unwrap()
                .leak();
            let mut qlist = PgVec::new_in(qmcx);
            qlist.push(select_query(qmcx, false));
            qlist
        }
        let held = |save: fn(CachedPlanSourceHandle) -> PgResult<()>| {
            let raw = select_raw(test_mcx());
            let h = CreateCachedPlan(Some(&raw), "SELECT 1", CommandTag::SELECT).unwrap();
            SetCachedPlanReanalyze(h, reanalyze, 0);
            CompleteCachedPlan(
                h,
                analyzed_in(SourceQueryMcx(h)),
                &[],
                types_portal::CURSOR_OPT_PARALLEL_OK,
                true,
            )
            .unwrap();
            save(h).unwrap();
            let bytes = || SourceQueryMcx(h).context().stats_tree().arena_footprint;
            let saved = bytes();
            PlanCacheSysCallback(Datum::from_oid(InvalidOid), NAMESPACEOID, 0);
            let p = GetCachedPlan(h, ParamListHandle::NULL, None, QueryEnvHandle::NULL).unwrap();
            let again = bytes();
            ReleaseCachedPlan(p);
            assert_eq!(SourceQueryList(h)[0].targetList.len(), 1);
            DropCachedPlan(h);
            (saved, again)
        };
        let (saved, again) = held(SaveNamedCachedPlan);
        assert!(
            saved <= 4096 && again <= 4096,
            "a named statement holds {saved}, then {again} bytes"
        );
        let (saved, again) = held(SaveCachedPlan);
        assert!(
            saved > 24 * 1024 && again > 24 * 1024,
            "one copy spared: {saved}, then {again} bytes"
        );
    }
}
