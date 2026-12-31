//! Plan nodes no compiled program runs: a Foreign Scan, a write into a foreign table and a Custom Scan. The check comes
//! before the graph admission, so such a plan is never lowered. The plan reader names what it holds
//! (`gravity_decompose::removed::find`): a foreign partition the planner pruned is in no plan node, and the statement is
//! served. What reads or writes a foreign table is refused, and the statement runs by rows (entry rows.rs), its EXPLAIN
//! too; a Custom Scan ends the statement in 0A000, as no executor here has one.
use gravity_decompose::removed::Removed;
use types_error::{PgError, PgResult, ERRCODE_FEATURE_NOT_SUPPORTED};

use super::PlannedStmt;

/// The refusal's Custom Scan: message, detail and hint.
const CUSTOM: [&str; 3] = [
    "custom scans are not supported in this release",
    "The plan holds a Custom Scan node.",
    "A Custom Scan comes from an extension's planner hook; disable the extension that adds it for this statement.",
];

/// The refusal of a plan that holds a foreign table, or the 0A000 of one that holds a Custom Scan; then its result
/// relations' table AMs' own refusal, then the refusal of a table AM that samples no rows under a TABLESAMPLE.
pub fn check<'p>(pstmt: &'p PlannedStmt<'p>) -> PgResult<()> {
    match gravity_decompose::removed::find(pstmt) {
        None => {
            crate::ops::modifytable::statement::admit_ams(pstmt)?;
            if crate::admit::is_explain_only() {
                return Ok(());
            }
            gravity_hosts::ops::scan::tid_sample::admit_samples(pstmt)
        }
        Some(r) => Err(error(r)),
    }
}

fn error(r: Removed) -> Box<PgError> {
    match r {
        Removed::Foreign => crate::runner::refused("a foreign table"),
        Removed::CustomScan => Box::new(PgError::error(CUSTOM[0]).with_sqlstate(ERRCODE_FEATURE_NOT_SUPPORTED).with_detail(CUSTOM[1]).with_hint(CUSTOM[2])), // alloc: Cold
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A foreign table's plan falls to rows, a Custom Scan's ends the statement.
    #[test]
    fn a_foreign_table_falls_to_rows_and_a_custom_scan_does_not() {
        assert!(crate::runner::walled(&error(Removed::Foreign)));
        let e = error(Removed::CustomScan);
        assert!(!crate::runner::walled(&e));
        assert_eq!((e.sqlstate(), e.message(), e.hint()), (ERRCODE_FEATURE_NOT_SUPPORTED, CUSTOM[0], Some(CUSTOM[2])));
    }
}
