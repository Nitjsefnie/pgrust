use super::*;
use crate::tests::{install, make_role_source, make_saved_source, push_snapshot};

#[test]
fn a_valid_stamp_ends_with_every_invalidation() {
    install();
    push_snapshot();
    if !guc_tables::vars::namespace_search_path.installed() {
        catalog_namespace::init_seams();
    }
    let stamped = |with_rel: bool, rls: Option<bool>| {
        let h = rls.map_or_else(
            || make_saved_source(with_rel),
            |rls| make_role_source(rls, !rls),
        );
        let p = GetCachedPlan(h, ParamListHandle::NULL, None, QueryEnvHandle::NULL).unwrap();
        let mut stamp = ValidStamp::default();
        assert!(!stamp.is_current());
        assert!(CachedPlanIsSimplyValidStamped(h, p, &mut stamp).unwrap() && stamp.is_current());
        (h, p, stamp)
    };
    type Change = (bool, Option<bool>, fn(CachedPlanSourceHandle));
    let changes: [Change; 7] = [
        (true, None, |_| {
            PlanCacheRelCallback(Datum::from_oid(InvalidOid), InvalidOid)
        }),
        (false, None, |_| ResetPlanCache()),
        (false, None, invalidate_source),
        (false, None, ReleaseGenericPlan),
        (false, None, |_| catalog_namespace::assign_search_path(None)),
        (false, Some(true), |_| {
            PlanCacheRoleCallback(Datum::from_oid(InvalidOid), AUTHOID, 0)
        }),
        (false, Some(false), |_| {
            PlanCacheRoleCallback(Datum::from_oid(InvalidOid), AUTHOID, 0)
        }),
    ];
    for (i, (with_rel, rls, change)) in changes.into_iter().enumerate() {
        let (h, p, mut stamp) = stamped(with_rel, rls);
        change(h);
        assert!(!stamp.is_current(), "change {i}");
        let valid = CachedPlanIsSimplyValidStamped(h, p, &mut stamp).unwrap();
        assert_eq!((valid, stamp.is_current()), (i == 4, i == 4), "change {i}");
        ReleaseCachedPlan(p);
        DropCachedPlan(h);
    }
}
