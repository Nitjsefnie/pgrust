//! AT_AddIndex
use super::*;

pub(super) fn ATExecAddIndex<'mcx>(
    mcx: Mcx<'mcx>,
    wqueue: &mut [AlteredTableInfo<'mcx>],
    tabidx: usize,
    rel: &Relation<'mcx>,
    cmd: &AlterTableCmd<'mcx>,
    is_rebuild: bool,
) -> PgResult<()> {
    let stmt_node = cmd.def.expect("AT_AddIndex IndexStmt");
    let old_number = stmt_node
        .as_variant::<types_nodes::rawnodes::IndexStmt>()
        .expect("IndexStmt")
        .oldNumber;
    // a column table's parts that phase 3 writes anew (a collation) cannot be read before it, and the rewrite builds every
    // index; a partitioned table's partitions go alike
    if wqueue[tabidx].rewrite == 0 {
        let tree =
            match rel.rd_rel.relkind == types_rel::RELKIND_PARTITIONED_TABLE && wqueue.len() > 1 {
                true => pg_inherits::find_all_inheritors(mcx, rel.rd_id, NoLock)?
                    .iter()
                    .copied()
                    .collect(),
                false => std::collections::HashSet::from([rel.rd_id]),
            };
        let mut anew = false;
        for tab in wqueue.iter().filter(|t| tree.contains(&t.relid)) {
            let part = table::table_open(mcx, tab.relid, NoLock)?;
            let verdict = tableam::pgrc_columns_verdict(&part, &tab.old_desc);
            part.close(NoLock)?;
            anew |= matches!(verdict?, tableam::PgrcColumnsVerdict::Rewrite);
        }
        if anew {
            wqueue
                .iter_mut()
                .filter(|t| tree.contains(&t.relid))
                .for_each(|t| t.rewrite |= AT_REWRITE_COLUMN_REWRITE);
        }
    }
    let skip_build = wqueue[tabidx].rewrite > 0 || old_number != 0;
    indexcmds_seams::define_index_for_alter::call(
        mcx, rel.rd_id, stmt_node, is_rebuild, skip_build,
    )?;
    Ok(())
}
