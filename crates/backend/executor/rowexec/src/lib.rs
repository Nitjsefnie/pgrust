//! The row executor: PostgreSQL's executor nodes, one row at a time, serial.
#![allow(non_snake_case)]

mod counts;
mod epq;
mod execami;
mod execasync;
mod execmain;
mod gather;
mod modify;
mod nodeprojectset;
mod noderesult;
mod nodesubplan;
mod position;
pub mod procnode;

pub(crate) use ::execmain::{exec_clean_type_from_tl, exec_type_from_tl};
pub use execmain::{runs, start, Request, RowRun};
pub(crate) use procnode::PlanStateNode;

pub(crate) fn cfi() -> ::types_error::PgResult<()> {
    if ::init_small::globals::InterruptPending() {
        ::postgres_seams::check_for_interrupts::call()?;
    }
    Ok(())
}
