use super::*;
use tableam_vocab::HEAP_TABLE_AM_OID;
use types_core::ForkNumber;

/// Whether `fk_rel` is a heap without a block, which has no row to check, and the query would name no schema its user may
/// not look into, an error over no row too. A column store's main fork is always empty.
pub(crate) fn no_row(
    pk_rel: &Relation<'_>,
    fk_rel: &Relation<'_>,
    riinfo: &RiConstraintInfo,
) -> PgResult<bool> {
    if fk_rel.rd_rel.relam != HEAP_TABLE_AM_OID
        || tableam::table_relation_size(fk_rel, ForkNumber::MAIN_FORKNUM)? != 0
        || riinfo.pf_eq_oprs[..riinfo.nkeys]
            .iter()
            .any(|&o| o >= types_core::FirstNormalObjectId)
    {
        return Ok(false);
    }
    let userid = miscinit::GetUserId();
    for schema in [pk_rel.rd_rel.relnamespace, fk_rel.rd_rel.relnamespace] {
        let class = types_core::catalog::NAMESPACE_RELATION_ID;
        let usage = types_nodes::parsenodes::ACL_USAGE;
        if aclchk_seams::object_aclcheck::call(class, schema, userid, usage)? != ACLCHECK_OK {
            return Ok(false);
        }
    }
    Ok(true)
}

// ExecCheckOneRelPerms over an RTE whose selectedCols are the key columns:
// table-level SELECT, else SELECT on every key column.
fn select_ok(rel: &Relation<'_>, attnums: &[i16], userid: Oid) -> PgResult<bool> {
    let select = types_nodes::parsenodes::ACL_SELECT;
    if aclchk_seams::pg_class_aclcheck_ext::call(rel.rd_id, userid, select)?.0 == ACLCHECK_OK {
        return Ok(true);
    }
    for &attnum in attnums {
        if aclchk_seams::pg_attribute_aclcheck::call(rel.rd_id, attnum, userid, select)?
            != ACLCHECK_OK
        {
            return Ok(false);
        }
    }
    Ok(true)
}

pub(crate) fn allowed(
    pk_rel: &Relation<'_>,
    fk_rel: &Relation<'_>,
    riinfo: &RiConstraintInfo,
) -> PgResult<bool> {
    let userid = miscinit::GetUserId();
    if !select_ok(pk_rel, &riinfo.pk_attnums[..riinfo.nkeys], userid)? {
        return Ok(false);
    }
    if !select_ok(fk_rel, &riinfo.fk_attnums[..riinfo.nkeys], userid)? {
        return Ok(false);
    }
    if aclchk_seams::has_bypassrls_privilege::call(userid)? {
        return Ok(true);
    }
    let pk_owner =
        aclchk_seams::object_ownercheck::call(RELATION_RELATION_ID, pk_rel.rd_id, userid)?;
    let fk_owner =
        aclchk_seams::object_ownercheck::call(RELATION_RELATION_ID, fk_rel.rd_id, userid)?;
    if ri_rls_owner_blocks(
        false,
        pk_rel.rd_rel.relrowsecurity,
        pk_owner,
        fk_rel.rd_rel.relrowsecurity,
        fk_owner,
    ) {
        return Ok(false);
    }
    Ok(true)
}

pub(crate) fn ri_rls_owner_blocks(
    bypassrls: bool,
    pk_rls: bool,
    pk_owner: bool,
    fk_rls: bool,
    fk_owner: bool,
) -> bool {
    !bypassrls && ((pk_rls && !pk_owner) || (fk_rls && !fk_owner))
}
