//! Which of a statement's forms (as written, decorrelated, unnested, a union of grouping sets) had the cheapest plan: a
//! short statement sent again is planned in that form alone. Each form costs as much planning as the statement as written,
//! which for a statement over a few rows is more than its run.

use core::cell::Cell;
use core::hash::{Hash, Hasher};

use mcx::Mcx;
use types_error::{errcode_to_category, PgError, PgResult, ERRCODE_DATA_EXCEPTION};
use types_nodes::as_written::AsWritten;
use types_nodes::parsenodes::Query;
use types_nodes::plannodes::PlannedStmt;
use types_portal::ParamListHandle;

use crate::replan::{cost, found};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Form {
    Written,
    Decorrelated,
    Unnested,
    Restricted,
    Union,
}

/// Uses of one comparison of the forms.
const USES: u8 = 32;
const PLACES: usize = 64;

/// The plan cost up to which planning weighs: above it every form is planned each time.
const SHORT: f64 = 1000.0;

#[derive(Clone, Copy, Debug)]
struct Kept {
    key: u64,
    /// The catalogs and statistics the forms were compared under: any change this session takes in moves it.
    views: gravity_deps::Opaque,
    form: Form,
    cost: f64,
    /// What the plan as written lets a cursor do, which the form alone does not tell.
    cursor: AsWritten,
    uses: u8,
}

thread_local! {
    static KEPT: [Cell<Option<Kept>>; PLACES] = const { [const { Cell::new(None) }; PLACES] };
}

/// The other forms of `parse`.
#[derive(Default)]
pub(crate) struct Others<'mcx> {
    pub decorrelated: Option<&'mcx mut Query<'mcx>>,
    pub unnested: Option<&'mcx mut Query<'mcx>>,
    pub restricted: Option<&'mcx mut Query<'mcx>>,
    pub union: Option<&'mcx mut Query<'mcx>>,
}

impl<'mcx> Others<'mcx> {
    pub(crate) fn of(mcx: Mcx<'mcx>, parse: &Query<'mcx>) -> PgResult<Self> {
        let decorrelated = crate::decorrelate::alternative(mcx, parse)?;
        let (unnested, restricted) = crate::unnest::alternatives(mcx, parse)?;
        let union = crate::groupingsets_union::alternative(mcx, parse)?;
        Ok(Others {
            decorrelated,
            unnested,
            restricted,
            union,
        })
    }

    pub(crate) fn any(&self) -> bool {
        self.decorrelated.is_some()
            || self.unnested.is_some()
            || self.restricted.is_some()
            || self.union.is_some()
    }
}

/// `parse` and its other forms; `only`: `parse` in that form, `None` if it has no such form (now).
pub(crate) fn forms<'mcx>(
    mcx: Mcx<'mcx>,
    parse: &'mcx mut Query<'mcx>,
    only: Option<Form>,
) -> PgResult<Option<(&'mcx mut Query<'mcx>, Others<'mcx>)>> {
    let Some(form) = only.filter(|f| *f != Form::Written) else {
        let others = if only.is_none() {
            Others::of(mcx, parse)?
        } else {
            Others::default()
        };
        return Ok(Some((parse, others)));
    };
    let parse = match form {
        Form::Written => None,
        Form::Decorrelated => crate::decorrelate::alternative(mcx, parse)?,
        Form::Unnested => crate::unnest::alternatives(mcx, parse)?.0,
        Form::Restricted => crate::unnest::alternatives(mcx, parse)?.1,
        Form::Union => crate::groupingsets_union::alternative(mcx, parse)?,
    };
    Ok(parse.map(|q| (q, Others::default())))
}

/// The plan of the form kept for the statement, or the cheapest of all its forms'.
pub fn standard_planner<'mcx>(
    mcx: Mcx<'mcx>,
    parse: &'mcx mut Query<'mcx>,
    query_string: &str,
    cursor_options: i32,
    bound_params: ParamListHandle,
) -> PgResult<PlannedStmt<'mcx>> {
    // what a cursor can do is read from its own plan as written
    let cursor = cursor_options & types_portal::CURSOR_OPT_FAST_PLAN != 0;
    let key = (!cursor && may_have_others(parse)).then(|| key(parse, query_string, cursor_options));
    let views = gravity_deps::Opaque::now();
    if let Some(kept) = key.and_then(|k| recall(k, views)) {
        let copy = mcx::leak_in(mcx::alloc_in(mcx, copyfuncs::copy_query(mcx, parse)?)?);
        match crate::plan_forms(mcx, copy, cursor_options, bound_params, Some(kept.form)) {
            Ok(Some((mut plan, _))) if near(cost(&plan), kept.cost) => {
                plan.asWritten = kept.cursor;
                return Ok(plan);
            }
            Err(e) if kept.form == Form::Written || !data_exception(&e) => return Err(e),
            _ => {}
        }
    }
    let (plan, form) = crate::plan_forms(mcx, parse, cursor_options, bound_params, None)?
        .expect("a statement has its form as written");
    if let (Some(key), Some(form)) = (key, form) {
        keep(Kept {
            key,
            views,
            form,
            cost: cost(&plan),
            cursor: plan.asWritten,
            uses: 0,
        });
    }
    Ok(plan)
}

/// Planning a rewritten form evaluated a constant the statement as written does not: the form is out, the statement is not.
pub(crate) fn data_exception(e: &PgError) -> bool {
    errcode_to_category(e.sqlstate()) == ERRCODE_DATA_EXCEPTION
}

fn may_have_others(parse: &Query<'_>) -> bool {
    crate::decorrelate::any_sublinks(parse) || crate::groupingsets_union::any_grouping_sets(parse)
}

fn near(a: f64, b: f64) -> bool {
    a <= b * 2.0 && b <= a * 2.0
}

fn place(key: u64) -> usize {
    key as usize % PLACES
}

fn recall(key: u64, views: gravity_deps::Opaque) -> Option<Kept> {
    KEPT.with(|all| {
        let at = &all[place(key)];
        let k = at
            .get()
            .filter(|k| k.key == key && k.views == views && k.uses < USES)?;
        at.set(Some(Kept {
            uses: k.uses + 1,
            ..k
        }));
        Some(k)
    })
}

fn keep(k: Kept) {
    if k.cost <= SHORT {
        KEPT.with(|all| all[place(k.key)].set(Some(k)));
    }
}

/// The statement without its constants, its database and tables (one text names others under another search path) and the
/// settings a comparison of plans reads.
pub(crate) fn key(parse: &Query<'_>, query_string: &str, cursor_options: i32) -> u64 {
    use crate::gucs::*;
    let mut h = std::hash::DefaultHasher::new();
    let database = init_small::globals::MyDatabaseId();
    (found::key(parse, query_string), cursor_options, database).hash(&mut h);
    for rte in parse.rtable.iter().filter_map(|n| n.as_range_tbl_entry()) {
        rte.relid.hash(&mut h);
    }
    [
        enable_seqscan(),
        enable_tidscan(),
        enable_indexscan(),
        enable_indexonlyscan(),
        enable_bitmapscan(),
        enable_hashagg(),
        enable_sort(),
        enable_nestloop(),
        enable_hashjoin(),
        enable_mergejoin(),
        enable_material(),
        enable_memoize(),
        enable_incremental_sort(),
        enable_partitionwise_join(),
        enable_partitionwise_aggregate(),
        right_semi(),
    ]
    .hash(&mut h);
    [
        seq_page_cost(),
        random_page_cost(),
        cpu_tuple_cost(),
        cpu_index_tuple_cost(),
        cpu_operator_cost(),
    ]
    .map(f64::to_bits)
    .hash(&mut h);
    (
        effective_cache_size(),
        from_collapse_limit(),
        join_collapse_limit(),
        gravity_groupingsets_rewrite(),
    )
        .hash(&mut h);
    (
        ::costsize::exec_sizing::get_hash_memory_limit(),
        guc_tables::backing::pgrust_gravity_unnest(),
    )
        .hash(&mut h);
    h.finish()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kept(key: u64, cost: f64) -> Kept {
        Kept {
            key,
            views: gravity_deps::Opaque::now(),
            form: Form::Unnested,
            cost,
            cursor: AsWritten::default(),
            uses: 0,
        }
    }

    #[test]
    fn a_form_is_compared_again_after_its_uses() {
        keep(kept(7, 10.0));
        let now = gravity_deps::Opaque::now();
        for _ in 0..USES {
            assert_eq!(recall(7, now).map(|k| k.form), Some(Form::Unnested));
        }
        assert!(recall(7, now).is_none());
    }

    #[test]
    fn a_form_is_another_statements_or_another_catalogs_no_more() {
        keep(kept(8, 10.0));
        let now = gravity_deps::Opaque::now();
        assert!(recall(8 + PLACES as u64, now).is_none());
        assert!(recall(8, gravity_deps::Opaque::NONE).is_none());
        assert!(recall(8, now).is_some());
    }

    #[test]
    fn a_long_statement_keeps_no_form() {
        keep(kept(9, SHORT * 1.5));
        assert!(recall(9, gravity_deps::Opaque::now()).is_none());
    }

    #[test]
    fn a_cost_is_near_within_twice() {
        assert!(near(10.0, 20.0) && near(20.0, 10.0));
        assert!(!near(10.0, 20.1) && !near(20.1, 10.0));
    }
}
