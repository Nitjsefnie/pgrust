//! Re-plan and retry: a plan Gravity refuses, or a write's without a recheck (`Fit::Unrechecked`), is planned again
//! under other planner settings, and the cheapest plan it admits is the statement's. At the planner's one entry, so
//! every road that plans takes it, a write as well as a read: nothing has run yet, and any plan of a query is an
//! answer PostgreSQL could give (the order of rows without an ORDER BY too).

#[path = "replan_found.rs"]
pub(crate) mod found;

use gravity_entry_seams::Fit;
use mcx::Mcx;
use types_error::PgResult;
use types_nodes::parsenodes::{Query, RTEKind};
use types_nodes::plannodes::{Plan, PlannedStmt};
use types_nodes::{Node, NodeTag};
use types_portal::ParamListHandle;
use types_relscan::IndexAmKind;

/// The settings the other plans are made under: `(defaults, settings)`, `defaults` first turning every plan-method switch
/// back on (`METHODS`). Each steers the planner away from a node family whose shapes the lowering may refuse. `RIGHT_SEMI`
/// is no setting of the server's: the planner proposes no right semi join, whose rows carry its probe side's columns only
/// in some places (a write's or a row lock's junk among them); the plain semi join is always proposed beside it.
type Set = (bool, &'static [(&'static str, &'static str)]);

const SETTINGS: &[Set] = &[
    (false, &[(RIGHT_SEMI, "off")]),
    (false, &[(RIGHT_SEMI, "off"), ("enable_nestloop", "off")]),
    (false, &[("enable_material", "off")]),
    (false, &[("enable_memoize", "off")]),
    (false, &[("enable_hashjoin", "off")]),
    (false, &[("enable_mergejoin", "off")]),
    (false, &[("enable_nestloop", "off")]),
    (false, &[("enable_hashagg", "off")]),
    (false, &[("max_parallel_workers_per_gather", "0")]),
    (false, &[("enable_material", "off"), ("enable_memoize", "off")]),
    (false, &[("enable_hashagg", "off"), ("enable_material", "off")]),
    (false, &[("enable_indexscan", "off"), ("enable_indexonlyscan", "off"), ("enable_bitmapscan", "off")]),
    (false, &[("enable_hashjoin", "off"), ("enable_indexscan", "off"), ("enable_indexonlyscan", "off"), ("enable_bitmapscan", "off")]),
    (true, &[]),
    (true, &[("enable_hashagg", "off")]),
    (true, &[("enable_material", "off"), ("enable_memoize", "off")]),
    (true, &[("enable_nestloop", "off")]),
    (true, &[("enable_mergejoin", "off")]),
];

const RIGHT_SEMI: &str = "right semi joins";

/// How many times the cost of a write's plan without a recheck one with it may have.
const RECHECK_WORTH: f64 = 5.0;

/// How many times the cost of a refused plan, which runs by rows (1.5 to 4.4 times the instructions), a compiled one
/// may have.
const COMPILED_WORTH: f64 = 3.0;

/// Right semi joins proposed again when it drops, an error's way out included.
struct Proposed;

impl Drop for Proposed {
    fn drop(&mut self) {
        crate::gucs::set_right_semi(true);
    }
}

/// The plan-method switches a `defaults` entry turns back on.
const METHODS: &[&str] = &[
    "enable_seqscan",
    "enable_indexscan",
    "enable_indexonlyscan",
    "enable_bitmapscan",
    "enable_tidscan",
    "enable_sort",
    "enable_incremental_sort",
    "enable_hashagg",
    "enable_material",
    "enable_memoize",
    "enable_nestloop",
    "enable_mergejoin",
    "enable_hashjoin",
];

/// Whether another plan of `q` could differ in what the lowering refuses: a query over one relation with no grouping,
/// window, set operation, subquery or CTE is planned once and pays nothing here.
fn may_differ(q: &Query<'_>) -> bool {
    let subquery = q.rtable.iter().any(|r| r.as_range_tbl_entry().is_some_and(|r| r.rtekind == RTEKind::RTE_SUBQUERY));
    q.rtable.len() > 1 || subquery || q.hasWindowFuncs || q.hasSubLinks || q.setOperations.is_some() || !q.groupClause.is_nil() || !q.cteList.is_nil()
}

pub(crate) fn cost(p: &PlannedStmt<'_>) -> f64 {
    p.planTree.and_then(|t| t.as_plan().map(|p| p.total_cost)).unwrap_or(f64::INFINITY)
}

/// The planner's entry (`planner_seams::planner`).
pub(crate) fn plan<'mcx>(mcx: Mcx<'mcx>, parse: &'mcx mut Query<'mcx>, query_string: &str, cursor_options: i32, bound_params: ParamListHandle) -> PgResult<PlannedStmt<'mcx>> {
    // the planner scribbles on its Query: the copy other plans are made from is taken first
    let spare = if gravity_entry_seams::plan_fit::is_installed() && may_differ(parse) { Some(copyfuncs::copy_query(mcx, parse)?) } else { None };
    let first = crate::planner(mcx, parse, query_string, cursor_options, bound_params)?;
    let Some(q) = spare else { return Ok(first) };
    match gravity_entry_seams::plan_fit::call(&first, bound_params)? {
        Fit::Served => Ok(first),
        _ if approximate(&first)? => Ok(first),
        fit => again(mcx, &q, first, fit, query_string, cursor_options, bound_params),
    }
}

/// The children of `n` but its inner side.
fn below<'a>(n: Node<'a>, p: &'a Plan<'a>) -> impl Iterator<Item = Node<'a>> {
    let arms = n.as_append().map(|a| &a.appendplans).or_else(|| n.as_merge_append().map(|a| &a.mergeplans));
    p.lefttree.into_iter().chain(n.as_subquery_scan().and_then(|s| s.subplan)).chain(arms.into_iter().flat_map(|l| l.iter()))
}

/// Whether `p` walks a pgvector index by distance. Such a walk finds near rows, not the nearest, and no NULL: another
/// plan's rows are others, so the one the settings chose stands.
fn approximate(p: &PlannedStmt<'_>) -> PgResult<bool> {
    fn walks(n: Node<'_>) -> PgResult<bool> {
        let Some(p) = n.as_plan() else { return Ok(false) };
        if let Some(s) = n.as_index_scan().filter(|s| !s.indexorderby.is_nil()) {
            let am = IndexAmKind::from_relam(lsyscache::get_rel_relam(s.indexid)?);
            if matches!(am, IndexAmKind::Hnsw | IndexAmKind::Ivfflat) {
                return Ok(true);
            }
        }
        for c in below(n, p).chain(p.righttree) {
            if walks(c)? {
                return Ok(true);
            }
        }
        Ok(false)
    }
    for t in p.planTree.into_iter().chain(p.subplans.iter().flatten()) {
        if walks(t)? {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Whether a nested loop in `n` runs a volatile call again for each outer row (`inner`: `n` is below one's inner side). How
/// often such a call runs is part of what the statement does: a plan that repeats one the first plan runs once is no plan of it.
fn repeats_volatile(n: Node<'_>, inner: bool) -> PgResult<bool> {
    let Some(p) = n.as_plan() else { return Ok(false) };
    // what keeps its rows over a rescan runs the calls below it once
    let keeps = matches!(n.node_tag(), NodeTag::T_Material | NodeTag::T_Sort | NodeTag::T_Hash | NodeTag::T_CteScan | NodeTag::T_FunctionScan | NodeTag::T_TableFuncScan)
        || n.as_agg().is_some_and(|a| a.aggstrategy == types_pathnodes::AGG_HASHED);
    let inner = inner && !keeps;
    if inner {
        for e in p.targetlist.iter().chain(p.qual.iter()) {
            if clauses::contain_volatile_functions(e)? {
                return Ok(true);
            }
        }
    }
    for (c, inner) in below(n, p).map(|c| (c, inner)).chain(p.righttree.map(|c| (c, inner || n.node_tag() == NodeTag::T_NestLoop))) {
        if repeats_volatile(c, inner)? {
            return Ok(true);
        }
    }
    Ok(false)
}

/// The cheapest admitted plan of `q` under `SETTINGS`, with a recheck if `RECHECK_WORTH` allows it; `first` when none is
/// better, so a refused statement ends in its first refusal. A query planned again and again is searched for once in a while
/// alone (`found`).
#[cold]
#[inline(never)]
fn again<'mcx>(mcx: Mcx<'mcx>, q: &Query<'mcx>, first: PlannedStmt<'mcx>, fit: Fit, query_string: &str, cursor_options: i32, bound_params: ParamListHandle) -> PgResult<PlannedStmt<'mcx>> {
    let key = crate::one_form::key(q, query_string, cursor_options);
    let under = |set| under(mcx, q, set, query_string, cursor_options, bound_params);
    let repeated = repeats(&first)?;
    if let Some(set) = found::recall(key, fit, cost(&first)) {
        let Some(at) = set else { return Ok(first) };
        let plan = under(&SETTINGS[at])?;
        let fits = match gravity_entry_seams::plan_fit::call(&plan, bound_params)? {
            Fit::Served => true,
            Fit::Unrechecked => fit == Fit::Refused,
            Fit::Refused => false,
        };
        if fits && cost(&plan) <= limit(fit, &first) && (repeated || !repeats(&plan)?) {
            return Ok(taken(plan, &SETTINGS[at]));
        }
    }
    let mut plans = Vec::new(); // alloc: Cold
    for (at, set) in SETTINGS.iter().enumerate() {
        plans.push((under(set)?, at));
    }
    plans.sort_by(|a, b| cost(&a.0).total_cmp(&cost(&b.0)));
    // a setting that changed nothing gives a plan again: the same cost, not asked twice
    let mut asked = vec![cost(&first)]; // alloc: Cold
    let mut limit = limit(fit, &first);
    let mut best = None;
    for (plan, at) in plans {
        if cost(&plan) > limit {
            break;
        }
        if asked.contains(&cost(&plan)) || !repeated && repeats(&plan)? {
            continue;
        }
        asked.push(cost(&plan)); // alloc: Cold
        match gravity_entry_seams::plan_fit::call(&plan, bound_params)? {
            Fit::Refused => {}
            Fit::Unrechecked if best.is_some() || fit == Fit::Unrechecked => {}
            Fit::Unrechecked => {
                limit = limit.min(cost(&plan) * RECHECK_WORTH);
                best = Some((plan, at));
            }
            Fit::Served => {
                best = Some((plan, at));
                break;
            }
        }
    }
    found::keep(key, fit, cost(&first), best.as_ref().map(|b| b.1));
    Ok(match best {
        Some((plan, at)) => taken(plan, &SETTINGS[at]),
        None => first,
    })
}

/// The cost a plan may have in place of `first`.
fn limit(fit: Fit, first: &PlannedStmt<'_>) -> f64 {
    cost(first) * if fit == Fit::Unrechecked { RECHECK_WORTH } else { COMPILED_WORTH }
}

/// Whether some tree of `p` runs a volatile call again for each outer row.
fn repeats(p: &PlannedStmt<'_>) -> PgResult<bool> {
    for t in p.planTree.into_iter().chain(p.subplans.iter().flatten()) {
        if repeats_volatile(t, false)? {
            return Ok(true);
        }
    }
    Ok(false)
}

/// `q` planned under `set`, the settings back after.
fn under<'mcx>(mcx: Mcx<'mcx>, q: &Query<'mcx>, set: &Set, query_string: &str, cursor_options: i32, bound_params: ParamListHandle) -> PgResult<PlannedStmt<'mcx>> {
    let input = mcx::leak_in(mcx::alloc_in(mcx, copyfuncs::copy_query(mcx, q)?)?);
    let nest = guc::NewGUCNestLevel();
    let proposed = Proposed;
    let entered = (|| -> PgResult<()> {
        let on = METHODS.iter().filter(|_| set.0).map(|&n| (n, "on"));
        for (name, value) in on.chain(set.1.iter().copied()) {
            if name == RIGHT_SEMI {
                crate::gucs::set_right_semi(false);
                continue;
            }
            guc::set_config_option(name, Some(value), types_guc::PGC_USERSET, types_guc::PGC_S_SESSION, guc::GUC_ACTION_SAVE, true, types_error::ERROR, false)?;
        }
        Ok(())
    })();
    let planned = entered.and_then(|()| crate::standard_planner(mcx, input, query_string, cursor_options, bound_params));
    drop(proposed);
    guc::AtEOXact_GUC(false, nest);
    planned
}

/// `plan`, the statement's, made under `set`.
fn taken<'mcx>(plan: PlannedStmt<'mcx>, set: &Set) -> PlannedStmt<'mcx> {
    let mut named: Vec<String> = set.1.iter().map(|(n, v)| format!("{n}={v}")).collect(); // alloc: Cold
    if set.0 {
        named.insert(0, "plan methods at their defaults".to_string()); // alloc: Cold
    }
    gravity_entry_seams::note_replanned::call(&named.join(" "));
    backend_status_seams::pgstat_report_plan_id::call(plan.planId, false);
    plan
}
