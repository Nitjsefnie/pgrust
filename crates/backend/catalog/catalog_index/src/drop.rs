// index_drop / IndexGetRelation (index.c).
use mcx::Mcx;
use types_core::{InvalidOid, InvalidTransactionId, Oid, INDEX_RELATION_ID};
use types_error::{PgResult, ERRCODE_FEATURE_NOT_SUPPORTED};
use types_rel::{
    AccessExclusiveLock, LockRelId, NoLock, Relation, RelationData, RowExclusiveLock,
    ShareUpdateExclusiveLock,
};
use types_storage::lock::LOCKTAG;

use crate::{err, getattr, oid_scankey, IndexRelidIndexId, IndexStateFlagsAction};

const IndexIndrelidIndexId: Oid = 2678;
const Anum_pg_index_indexrelid: usize = 1;
const Anum_pg_index_indrelid: usize = 2;
const Anum_pg_index_indexprs: i32 = 20;

// IndexGetRelation: pg_index.indrelid for the index.
pub fn IndexGetRelation<'mcx>(mcx: Mcx<'mcx>, indexId: Oid, missing_ok: bool) -> PgResult<Oid> {
    let rel = table::table_open(mcx, INDEX_RELATION_ID, types_rel::AccessShareLock)?;
    let key = oid_scankey(Anum_pg_index_indexrelid, indexId);
    let mut scan = genam::systable_beginscan(mcx, &rel, IndexRelidIndexId, true, None, &[key])?;
    let result = match genam::systable_getnext(mcx, &mut scan)? {
        Some(tup) => getattr(tup, Anum_pg_index_indrelid, rel.descr()).as_oid(),
        None if missing_ok => InvalidOid,
        None => return Err(crate::index_lookup_failed(indexId)),
    };
    genam::systable_endscan(mcx, scan)?;
    rel.close(types_rel::AccessShareLock)?;
    Ok(result)
}

pub fn index_drop<'mcx>(
    mcx: Mcx<'mcx>,
    indexId: Oid,
    concurrent: bool,
    concurrent_lock_mode: bool,
) -> PgResult<()> {
    debug_assert!(
        lsyscache::get_rel_persistence(indexId)? != types_core::RELPERSISTENCE_TEMP as i8
            || (!concurrent && !concurrent_lock_mode)
    );
    let lockmode = if concurrent || concurrent_lock_mode {
        ShareUpdateExclusiveLock
    } else {
        AccessExclusiveLock
    };

    let heapId = IndexGetRelation(mcx, indexId, false)?;
    let mut userHeapRelation = table::table_open(mcx, heapId, lockmode)?;

    // C cannot drop an index whose access method it cannot load, nor its table. Nothing below needs the access method,
    // so a plain DROP goes on; CONCURRENTLY gets index_open's error.
    if !concurrent && amapi::index_am_is_missing(lsyscache::get_rel_relam(indexId)?)? {
        lmgr::LockRelationOid(indexId, lockmode)?;
        let index = relcache::build::index_desc_without_access_method(indexId)?
            .ok_or_else(|| crate::index_lookup_failed(indexId))?;
        drop_storage_and_stats(&index)?;
        return drop_catalog_rows(mcx, indexId, userHeapRelation, None);
    }

    let mut userIndexRelation = indexam::index_open(mcx, indexId, lockmode)?;

    catalog_heap::CheckTableNotInUse(&userIndexRelation, "DROP INDEX")?;

    let mut session_relids = None;
    if concurrent {
        if xact::GetTopTransactionIdIfAny() != InvalidTransactionId {
            return Err(err(
                "DROP INDEX CONCURRENTLY must be first action in transaction".into(),
                ERRCODE_FEATURE_NOT_SUPPORTED,
            ));
        }

        crate::index_set_state_flags(mcx, indexId, IndexStateFlagsAction::DropClearValid)?;

        inval::invalidate::CacheInvalidateRelcache(&userHeapRelation)?;

        let heaprelid = userHeapRelation.rd_lockInfo.lockRelId;
        let heaplocktag = [LOCKTAG::relation(heaprelid.dbId, heaprelid.relId)];
        let indexrelid = userIndexRelation.rd_lockInfo.lockRelId;

        userHeapRelation.close(NoLock)?;
        indexam::index_close(userIndexRelation, NoLock)?;

        lmgr::LockRelationIdForSession(&heaprelid, ShareUpdateExclusiveLock)?;
        lmgr::LockRelationIdForSession(&indexrelid, ShareUpdateExclusiveLock)?;
        session_relids = Some((heaprelid, indexrelid));

        snapmgr::PopActiveSnapshot()?;
        xact::CommitTransactionCommand()?;
        xact::StartTransactionCommand()?;

        lmgr::WaitForLockersMultiple(mcx, &heaplocktag, AccessExclusiveLock, true)?;

        let snapshot = snapmgr::GetTransactionSnapshot()?;
        snapmgr::PushActiveSnapshot(&snapshot)?;
        crate::index_concurrently_set_dead(mcx, heapId, indexId)?;
        snapmgr::PopActiveSnapshot()?;

        xact::CommitTransactionCommand()?;
        xact::StartTransactionCommand()?;

        lmgr::WaitForLockersMultiple(mcx, &heaplocktag, AccessExclusiveLock, true)?;

        userHeapRelation = table::table_open(mcx, heapId, ShareUpdateExclusiveLock)?;
        userIndexRelation = indexam::index_open(mcx, indexId, AccessExclusiveLock)?;
    } else {
        predicate_seams::transfer_predicate_locks_to_heap_relation::call(&userIndexRelation)?;
    }

    drop_storage_and_stats(&userIndexRelation)?;

    indexam::index_close(userIndexRelation, NoLock)?;
    drop_catalog_rows(mcx, indexId, userHeapRelation, session_relids)
}

fn drop_storage_and_stats(index: &RelationData<'_>) -> PgResult<()> {
    if types_rel::RELKIND_HAS_STORAGE(index.rd_rel.relkind) {
        catalog_storage::RelationDropStorage(index)?;
    }
    pgstat::relation::pgstat_drop_relation(
        index.rd_id,
        index.rd_rel.relisshared,
        index.pgstat_enabled.get(),
    );
    Ok(())
}

// index_drop's second half: the relcache entry, the catalog rows, the heap's invalidation and the session locks.
fn drop_catalog_rows<'mcx>(
    mcx: Mcx<'mcx>,
    indexId: Oid,
    userHeapRelation: Relation<'mcx>,
    session_relids: Option<(LockRelId, LockRelId)>,
) -> PgResult<()> {
    relcache::invalidate::RelationForgetRelation(indexId)?;

    let snapshot = snapmgr::GetTransactionSnapshot()?;
    snapmgr::PushActiveSnapshot(&snapshot)?;

    let hasexprs;
    {
        let indexRelation = table::table_open(mcx, INDEX_RELATION_ID, RowExclusiveLock)?;
        let key = oid_scankey(Anum_pg_index_indexrelid, indexId);
        let mut scan =
            genam::systable_beginscan(mcx, &indexRelation, IndexRelidIndexId, true, None, &[key])?;
        let Some(tup) = genam::systable_getnext(mcx, &mut scan)? else {
            return Err(crate::index_lookup_failed(indexId));
        };
        let mut isnull = false;
        // SAFETY: indexprs under pg_index's descriptor; null test only.
        unsafe {
            types_tuple::heap_getattr(
                tup,
                Anum_pg_index_indexprs,
                indexRelation.descr(),
                &mut isnull,
            )
        };
        hasexprs = !isnull;
        let tid = tup.t_self;
        catalog_indexing::CatalogTupleDelete(&indexRelation, &tid)?;
        genam::systable_endscan(mcx, scan)?;
        indexRelation.close(RowExclusiveLock)?;
    }

    snapmgr::PopActiveSnapshot()?;

    if hasexprs {
        catalog_heap::RemoveStatistics(mcx, indexId, 0)?;
    }

    catalog_heap::DeleteAttributeTuples(mcx, indexId)?;
    catalog_heap::DeleteRelationTuple(mcx, indexId)?;

    pg_inherits::DeleteInheritsTuple(mcx, indexId, InvalidOid, false, None)?;

    inval::invalidate::CacheInvalidateRelcache(&userHeapRelation)?;

    userHeapRelation.close(NoLock)?;

    if let Some((heaprelid, indexrelid)) = session_relids {
        lmgr::UnlockRelationIdForSession(&heaprelid, ShareUpdateExclusiveLock)?;
        lmgr::UnlockRelationIdForSession(&indexrelid, ShareUpdateExclusiveLock)?;
    }
    Ok(())
}

const _: () = assert!(IndexIndrelidIndexId == 2678);
