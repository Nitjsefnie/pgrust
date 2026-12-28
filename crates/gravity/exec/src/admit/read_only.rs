use super::*;

/// `ExecCheckXactReadOnly`: a relation asked for more than SELECT refuses the statement unless it is temporary.
pub fn prevent_write_if_read_only(
    pstmt: &PlannedStmt<'_>,
    cmd: gravity_program::Cmd,
    mcx: Mcx<'_>,
) -> PgResult<()> {
    if !xact::XactReadOnly() {
        return Ok(());
    }
    for pi in pstmt
        .permInfos
        .iter()
        .filter_map(|n| n.as_rte_permission_info())
    {
        if pi.requiredPerms & !types_nodes::parsenodes::ACL_SELECT == 0 {
            continue;
        }
        let rel = table::table_open(mcx, pi.relid, NoLock)?;
        let temp = rel.uses_local_buffers();
        rel.close(NoLock)?;
        if !temp {
            return xact::PreventCommandIfReadOnly(command_name(pstmt, cmd));
        }
    }
    Ok(())
}

fn command_name(pstmt: &PlannedStmt<'_>, cmd: gravity_program::Cmd) -> &'static str {
    use types_nodes::nodes_enums::{CmdType, LockClauseStrength::*};
    if pstmt.commandType != CmdType::CMD_SELECT {
        return cmd.tag();
    }
    match pstmt
        .rowMarks
        .iter()
        .next()
        .and_then(|n| n.as_plan_row_mark())
        .map(|r| r.strength)
    {
        Some(LCS_FORKEYSHARE) => "SELECT FOR KEY SHARE",
        Some(LCS_FORSHARE) => "SELECT FOR SHARE",
        Some(LCS_FORNOKEYUPDATE) => "SELECT FOR NO KEY UPDATE",
        Some(LCS_FORUPDATE) => "SELECT FOR UPDATE",
        _ => "SELECT",
    }
}
