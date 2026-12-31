//! nodeModifyTable.c, without foreign tables.

mod checks;
mod columns;
mod conflict;
mod cross;
mod delete;
mod errors;
mod init;
mod init_merge;
mod insert;
mod leaf;
mod merge;
mod project;
mod returning;
mod row;
mod row_triggers;
mod state;
mod stmt_triggers;
mod update;

pub use init::init;
pub use row::next;
pub use state::{end, ModifyNode};
