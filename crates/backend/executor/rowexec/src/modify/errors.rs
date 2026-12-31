//! The errors of nodeModifyTable.c, trigger.c and execMain.c a write raises by itself.

use ::tableam_vocab::TM_Result;
use ::types_core::CommandId;
use ::types_error::*;
use ::types_nodes::nodes_enums::CmdType;
use ::types_rel::Relation;

pub type Raise = Box<PgError>;

fn raise(e: PgError) -> Raise {
    Box::new(e)
}

#[cold]
pub fn internal(what: impl Into<String>) -> Raise {
    raise(PgError::error(what))
}

#[cold]
pub fn status(of: &str, result: TM_Result) -> Raise {
    internal(format!("{of} status: {}", result as u32))
}

#[cold]
pub fn concurrent(what: &str) -> Raise {
    raise(
        PgError::error(format!(
            "could not serialize access due to concurrent {what}"
        ))
        .with_sqlstate(ERRCODE_T_R_SERIALIZATION_FAILURE),
    )
}

#[cold]
pub fn by_own_trigger(what: &str) -> Raise {
    raise(
        PgError::error(format!(
            "tuple to be {what} was already modified by an operation triggered by the current command"
        ))
        .with_sqlstate(ERRCODE_TRIGGERED_DATA_CHANGE_VIOLATION)
        .with_hint("Consider using an AFTER trigger instead of a BEFORE trigger to propagate changes to other rows."),
    )
}

#[cold]
pub fn second_time(command: &str, hint: &str) -> Raise {
    raise(
        PgError::error(format!("{command} command cannot affect row a second time"))
            .with_sqlstate(ERRCODE_CARDINALITY_VIOLATION)
            .with_hint(hint),
    )
}

/// `TM_SelfModified` in a MERGE.
#[cold]
pub fn merge_self_modified(tmfd: &::tableam_vocab::TM_FailureData, cid: CommandId) -> Raise {
    if tmfd.cmax != cid {
        by_own_trigger("updated or deleted")
    } else if ::xact::TransactionIdIsCurrentTransactionId(tmfd.xmax) {
        second_time(
            "MERGE",
            "Ensure that not more than one source row matches any one target row.",
        )
    } else {
        internal("attempted to update or delete invisible tuple")
    }
}

#[cold]
pub fn plan_mismatch(detail: impl Into<String>) -> Raise {
    raise(
        PgError::error("table row type and query-specified row type do not match")
            .with_sqlstate(ERRCODE_DATATYPE_MISMATCH)
            .with_detail(detail),
    )
}

#[cold]
pub fn moved_on_conflict() -> Raise {
    raise(
        PgError::error("invalid ON UPDATE specification")
            .with_sqlstate(ERRCODE_FEATURE_NOT_SUPPORTED)
            .with_detail(
                "The result tuple would appear in a different partition than the original tuple.",
            ),
    )
}

#[cold]
pub fn key_on_ancestor(ancestor: &str, root: &str) -> Raise {
    raise(
        PgError::error("cannot move tuple across partitions when a non-root ancestor of the source partition is directly referenced in a foreign key")
            .with_sqlstate(ERRCODE_FEATURE_NOT_SUPPORTED)
            .with_detail(format!(
                "A foreign key points to ancestor \"{ancestor}\" but not the root ancestor \"{root}\"."
            ))
            .with_hint(format!(
                "Consider defining the foreign key on table \"{root}\"."
            )),
    )
}

#[cold]
pub fn statement_trigger_value() -> Raise {
    raise(
        PgError::error("BEFORE STATEMENT trigger cannot return a value")
            .with_sqlstate(ERRCODE_E_R_I_E_TRIGGER_PROTOCOL_VIOLATED),
    )
}

#[cold]
pub fn cannot_change(what: &str, rel: &Relation<'_>) -> Raise {
    raise(
        PgError::error(format!("cannot change {what} \"{}\"", rel.name()))
            .with_sqlstate(ERRCODE_WRONG_OBJECT_TYPE),
    )
}

/// `error_view_not_updatable`, of a view that lost its INSTEAD OF trigger after the plan was made.
#[cold]
pub fn view_without_trigger(rel: &Relation<'_>, command: CmdType, merge: bool) -> Raise {
    let (does, doing, on) = match command {
        CmdType::CMD_INSERT => ("insert into", "inserting into", "INSERT"),
        CmdType::CMD_UPDATE => ("update", "updating", "UPDATE"),
        _ => ("delete from", "deleting from", "DELETE"),
    };
    let hint = if merge {
        format!("To enable {doing} the view using MERGE, provide an INSTEAD OF {on} trigger.")
    } else {
        format!("To enable {doing} the view, provide an INSTEAD OF {on} trigger or an unconditional ON {on} DO INSTEAD rule.")
    };
    raise(
        PgError::error(format!("cannot {does} view \"{}\"", rel.name()))
            .with_sqlstate(ERRCODE_OBJECT_NOT_IN_PREREQUISITE_STATE)
            .with_hint(hint),
    )
}

/// `ExecWithCheckOptions`, but for a view's own check of a new row.
#[cold]
pub fn check_option(check: &super::state::Check<'_>) -> Raise {
    use ::types_nodes::parsenodes::WCOKind::*;
    let name = check.relname;
    let (row, using) = match check.kind {
        WCO_VIEW_CONFLICT_CHECK => {
            return raise(
                PgError::error(format!(
                    "conflicting row is not visible through view \"{name}\""
                ))
                .with_sqlstate(ERRCODE_OBJECT_NOT_IN_PREREQUISITE_STATE),
            )
        }
        WCO_RLS_MERGE_UPDATE_CHECK | WCO_RLS_MERGE_DELETE_CHECK => {
            ("target", " (USING expression)")
        }
        WCO_RLS_CONFLICT_CHECK => ("new", " (USING expression)"),
        _ => ("new", ""),
    };
    let policy = check.polname.map_or(String::new(), |p| format!(" \"{p}\""));
    raise(
        PgError::error(format!(
            "{row} row violates row-level security policy{policy}{using} for table \"{name}\""
        ))
        .with_sqlstate(ERRCODE_INSUFFICIENT_PRIVILEGE),
    )
}
