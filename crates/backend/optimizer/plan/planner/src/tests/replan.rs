use gravity_entry_seams::Fit;

use super::join::join_query_rels;
use super::*;

/// A plan the engine refuses is planned again under other settings, the cheapest admitted one is the statement's, and the
/// settings are back after; none admitted, the first stands. One without a recheck gives way unless that costs far more.
#[test]
fn a_refused_plan_is_planned_again() {
    use std::cell::Cell;
    // on this thread the engine refuses 1: merge joins, 2: nested loops too, 3: every plan; it rechecks
    // no merge join at 4, and refuses hash joins too at 5; 6: every join but a nested loop
    thread_local!(static REFUSES: Cell<u8> = const { Cell::new(0) });
    thread_local!(static ASKED: Cell<usize> = const { Cell::new(0) });
    let _guc = super::GUC_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let cx = cx();
    let mcx = cx.mcx();
    if !guc_tables::vars::work_mem.installed() {
        init_small::init_seams();
    }
    if !xact_seams::is_in_parallel_mode::is_installed() {
        xact_seams::is_in_parallel_mode::set(|| false);
    }
    if !scalar_seams::parse_bool::is_installed() {
        scalar_seams::parse_bool::set(|v| match v {
            "on" | "true" | "yes" => Some(true),
            "off" | "false" | "no" => Some(false),
            _ => None,
        });
    }
    if !guc_tables::vars::enable_mergejoin.installed() {
        crate::gucs::install();
    }
    guc::initialize_guc_options().unwrap();
    miscinit::SetUserIdAndSecContext(10, 0);
    gravity_entry_seams::note_replanned::set(|_| {});
    gravity_entry_seams::plan_fit::set(|p, _| {
        ASKED.set(ASKED.get() + 1);
        let (level, top) = (REFUSES.get(), p.planTree.unwrap());
        let merge = top.as_merge_join().is_some();
        Ok(match level {
            4 | 5 if merge => Fit::Unrechecked,
            4 => Fit::Served,
            5 if top.as_hash_join().is_some() => Fit::Refused,
            1 | 2 if merge => Fit::Refused,
            2 if top.as_nest_loop().is_some() => Fit::Refused,
            6 if top.as_nest_loop().is_none() => Fit::Refused,
            3 => Fit::Refused,
            _ => Fit::Served,
        })
    });
    REFUSES.set(1);
    let plan = || {
        let q = leak_q(mcx, join_query_rels(mcx, JT3, JT4));
        planner_seams::planner::call(
            mcx,
            q,
            "SELECT * FROM jt3, jt4 WHERE jt3.a = jt4.a",
            CURSOR_OPT_PARALLEL_OK,
            ParamListHandle::NULL,
        )
        .unwrap()
        .planTree
        .unwrap()
    };
    let p = plan();
    assert!(
        p.as_hash_join().is_some(),
        "the cheapest plan without a merge join, not {:?} at {}",
        p.node_tag(),
        p.as_plan().unwrap().total_cost
    );
    assert!(
        crate::gucs::enable_mergejoin() && crate::gucs::right_semi(),
        "the settings held only while it planned"
    );
    ASKED.set(0);
    assert!(plan().as_hash_join().is_some());
    assert_eq!(
        ASKED.get(),
        2,
        "the first plan, then the one known to be taken"
    );
    // the join under a subquery that is the query's only relation
    let q = leak_q(
        mcx,
        super::setops::wrap_subquery(mcx, join_query_rels(mcx, JT3, JT4), "s"),
    );
    let p = planner_seams::planner::call(
        mcx,
        q,
        "SELECT x FROM (SELECT * FROM jt3, jt4 WHERE jt3.a = jt4.a) s",
        CURSOR_OPT_PARALLEL_OK,
        ParamListHandle::NULL,
    )
    .unwrap()
    .planTree
    .unwrap();
    assert!(
        p.as_hash_join().is_some(),
        "a subquery's plan is planned again too, not {:?}",
        p.node_tag()
    );
    // the session has switched off the one join the engine takes
    let hash = |v| {
        guc::set_config_option(
            "enable_hashjoin",
            Some(v),
            types_guc::PGC_USERSET,
            types_guc::PGC_S_SESSION,
            guc::GUC_ACTION_SET,
            true,
            types_error::ERROR,
            false,
        )
        .unwrap()
    };
    REFUSES.set(2);
    hash("off");
    let p = plan();
    hash("on");
    assert!(
        p.as_hash_join().is_some(),
        "every method back on but the merge join, not {:?}",
        p.node_tag()
    );
    crate::replan::found::forget();
    REFUSES.set(3);
    assert!(
        plan().as_merge_join().is_some(),
        "none admitted: the first plan"
    );
    crate::replan::found::forget();
    REFUSES.set(4);
    assert!(
        plan().as_hash_join().is_some(),
        "a plan that rechecks its rows"
    );
    crate::replan::found::forget();
    // without hash joins one of the plans tried is the nested loop
    hash("off");
    REFUSES.set(5);
    assert!(
        plan().as_merge_join().is_some(),
        "a nested loop over both tables costs too much"
    );
    crate::replan::found::forget();
    REFUSES.set(6);
    assert!(
        plan().as_merge_join().is_some(),
        "run by rows, the first plan ends before that nested loop"
    );
    hash("on");
    REFUSES.set(0);
}

/// A session that has not planned the query yet takes over how another's search ended.
#[test]
fn a_search_serves_every_session() {
    use crate::replan::found;
    let _guc = super::GUC_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let from_another = |key, fit, cost| {
        std::thread::spawn(move || found::recall(key, fit, cost))
            .join()
            .unwrap()
    };
    found::keep(7, Fit::Refused, 10.0, None);
    found::keep(8, Fit::Refused, 10.0, Some(3));
    assert_eq!(from_another(7, Fit::Refused, 10.0), Some(None));
    assert_eq!(from_another(8, Fit::Refused, 12.0), Some(Some(3)));
    assert_eq!(from_another(8, Fit::Unrechecked, 10.0), None);
    assert_eq!(from_another(8, Fit::Refused, 30.0), None);
    // searched again after its uses, twice as many each time the end is the same
    let uses = || {
        (0..)
            .take_while(|_| found::recall(9, Fit::Refused, 1.0).is_some())
            .count()
    };
    for (set, n) in [(None, 32), (None, 64), (Some(1), 32)] {
        found::keep(9, Fit::Refused, 1.0, set);
        assert_eq!(uses(), n);
    }
    found::forget();
}
