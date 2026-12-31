use mcx::MemoryContext;
use types_error::{PgResult, WARNING};

/// Gives the database's access method its own handler, whatever release made it.
pub(super) fn own() -> PgResult<()> {
    xact::StartTransactionCommand()?;
    let ctx = MemoryContext::new("pgrc access method");
    match commands_amcmds::take_own_handler(ctx.mcx()) {
        Ok(()) => xact::CommitTransactionCommand(),
        Err(e) => {
            xact::AbortCurrentTransaction()?;
            elog::elog(
                WARNING,
                format!(
                    "pgrcolumnar: the access method keeps the heap's handler: {}",
                    e.message()
                ),
            )
        }
    }
}
