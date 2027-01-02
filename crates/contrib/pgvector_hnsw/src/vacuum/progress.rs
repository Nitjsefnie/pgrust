use types_core::ForkNumber;
use types_error::{ErrorLocation, PgResult, DEBUG1};
use types_rel::Relation;

/// UpdateProgress: how far a vacuum is, for who listens at DEBUG1.
pub struct Progress {
    am: &'static str,
    every: u64,
    /// The blocks of the index, the meta page read already; none where nobody listens.
    blocks: Option<u64>,
    read: u64,
}

impl Progress {
    pub fn new(index: &Relation<'_>, am: &'static str, every: u64) -> PgResult<Progress> {
        let blocks = match elog::message_level_is_interesting(DEBUG1) {
            true => Some(bufmgr::RelationGetNumberOfBlocksInFork(
                index,
                ForkNumber::MAIN_FORKNUM,
            )?),
            false => None,
        };
        Ok(Progress {
            am,
            every,
            blocks: blocks.map(u64::from),
            read: 1,
        })
    }

    pub fn block_done(&mut self) -> PgResult<()> {
        let Some(blocks) = self.blocks else {
            return Ok(());
        };
        self.read += 1;
        if self.read != blocks && (!self.read.is_multiple_of(self.every) || self.read > blocks) {
            return Ok(());
        }
        let share = 100.0 * self.read as f64 / blocks as f64;
        elog::ereport(DEBUG1)
            .errmsg(format!("{} vacuum progress: {share:.1}%", self.am))
            .finish(ErrorLocation::new(
                file!(),
                line!() as i32,
                "UpdateProgress",
            ))
    }
}
