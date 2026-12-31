//! The columnar tables' access method has a handler of its own, which this server never calls: a PostgreSQL that opens the
//! data finds no function behind it and raises an error, where it would read a heap's as an empty heap.

use cache_syscache::cacheinfo::{AMNAME, PROCNAMEARGSNSP};
use cache_syscache::{GetSysCacheOid, SearchSysCacheCopy, SysCacheKey};
use datum::Datum;
use mcx::Mcx;
use pg_depend::{DependencyType, ObjectAddress};
use pg_proc::{
    INTERNALlanguageId, ProcedureCreateArgs, PROKIND_FUNCTION, PROPARALLEL_SAFE,
    PROVOLATILE_VOLATILE,
};
use types_core::catalog::{BOOTSTRAP_SUPERUSERID, PG_CATALOG_NAMESPACE};
use types_core::{InvalidOid, Oid, INTERNALOID};
use types_error::PgResult;
use types_nodes::NodeList;

use super::*;

const NAME: &str = "pgrcolumnar";
const HANDLER: &str = "pgrcolumnar_handler";
const Anum_pg_am_amhandler: i32 = 3;

/// Whether the statement names the own handler, as a dump does on a server that has not made it yet.
pub(super) fn named(amname: &str, amtype: u8, handler: &NodeList<'_>) -> bool {
    let last = handler.iter().last().and_then(|n| n.as_string());
    amname == NAME && amtype == AMTYPE_TABLE && last.is_some_and(|s| s.sval == HANDLER)
}

pub(super) fn handler_of(mcx: Mcx<'_>, amname: &str, amtype: u8, found: Oid) -> PgResult<Oid> {
    match amname == NAME && amtype == AMTYPE_TABLE {
        true => own(mcx),
        false => Ok(found),
    }
}

/// `pg_catalog.pgrcolumnar_handler`, made where the database has none.
pub(super) fn own(mcx: Mcx<'_>) -> PgResult<Oid> {
    let args = INTERNALOID.to_ne_bytes();
    let found = GetSysCacheOid(
        PROCNAMEARGSNSP,
        1,
        SysCacheKey::Str(HANDLER),
        SysCacheKey::Bytes(&args),
        SysCacheKey::Value(Datum::from_oid(PG_CATALOG_NAMESPACE)),
        SysCacheKey::UNUSED,
    )?;
    if OidIsValid(found) {
        return Ok(found);
    }
    let made = pg_proc::ProcedureCreate(
        mcx,
        &ProcedureCreateArgs {
            procedureName: HANDLER,
            procNamespace: PG_CATALOG_NAMESPACE,
            replace: false,
            returnsSet: false,
            returnType: TABLE_AM_HANDLEROID,
            proowner: BOOTSTRAP_SUPERUSERID,
            languageObjectId: INTERNALlanguageId,
            // its validator looks for a built-in function of the name
            languageValidator: InvalidOid,
            prosrc: HANDLER,
            probin: None,
            prosqlbody: None,
            prokind: PROKIND_FUNCTION,
            security_definer: false,
            isLeakProof: false,
            isStrict: true,
            volatility: PROVOLATILE_VOLATILE,
            parallel: PROPARALLEL_SAFE,
            parameterTypes: &[INTERNALOID],
            allParameterTypes: None,
            parameterModes: None,
            parameterNames: None,
            proconfig: None,
            procost: 1.0,
            prorows: 0.0,
            prosupport: InvalidOid,
            parameterDefaults: None,
            numDefaults: 0,
        },
    )?;
    xact::CommandCounterIncrement()?;
    Ok(made.objectId)
}

/// The access method of a database whose row an earlier release wrote with the heap's handler gets its own.
pub fn take_own_handler(mcx: Mcx<'_>) -> PgResult<()> {
    let (name, none) = (SysCacheKey::Str(NAME), SysCacheKey::UNUSED);
    let Some(old) = SearchSysCacheCopy(mcx, AMNAME, name, none, none, none)? else {
        return Ok(());
    };
    let rel = table::table_open(mcx, AccessMethodRelationId, types_rel::RowExclusiveLock)?;
    let of = |at| {
        let mut null = false;
        // SAFETY: a column of pg_am's own row, and none of them is null.
        unsafe { types_tuple::heap_getattr(&old, at, rel.descr(), &mut null) }.as_oid()
    };
    if of(Anum_pg_am_amhandler) == F_HEAP_TABLEAM_HANDLER {
        let handler = own(mcx)?;
        let mut values = [Datum::null(); Natts_pg_am];
        let mut replace = [false; Natts_pg_am];
        values[(Anum_pg_am_amhandler - 1) as usize] = Datum::from_oid(handler);
        replace[(Anum_pg_am_amhandler - 1) as usize] = true;
        let nulls = [false; Natts_pg_am];
        let mut new =
            heaptuple::heap_modify_tuple(mcx, &old, rel.descr(), &values, &nulls, &replace)?;
        catalog_indexing::CatalogTupleUpdate(mcx, &rel, &old.t_self, &mut new)?;
        let myself = ObjectAddress::set(AccessMethodRelationId, of(Anum_pg_am_oid));
        let on = ObjectAddress::set(PROCEDURE_RELATION_ID, handler);
        pg_depend::recordDependencyOn(mcx, &myself, &on, DependencyType::Normal)?;
    }
    rel.close(types_rel::RowExclusiveLock)
}
