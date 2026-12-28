//! `ValidStamp`: is a plan still simply valid?
use super::*;

thread_local! {
    // ValidStamp's default is below it.
    static VALIDITY_EPOCH: core::cell::Cell<u64> = const { core::cell::Cell::new(1) };
}

// What CachedPlanIsSimplyValid reads: every change moves VALIDITY_EPOCH.
pub(crate) struct Tracked<T>(pub(crate) T);

impl<T: Copy + PartialEq> Tracked<T> {
    pub(crate) fn set(&mut self, v: T) {
        if self.0 != v {
            self.0 = v;
            VALIDITY_EPOCH.with(|e| e.set(e.get() + 1));
        }
    }
}

impl<T> core::ops::Deref for Tracked<T> {
    type Target = T;
    #[inline]
    fn deref(&self) -> &T {
        &self.0
    }
}

pub(crate) fn take_gplan(src: &mut CachedPlanSource) -> Option<CachedPlanHandle> {
    let gplan = *src.gplan;
    src.gplan.set(None);
    gplan
}

/// While current, a plan found simply valid still is.
#[derive(Clone, Copy, Default)]
pub struct ValidStamp {
    epoch: u64,
    path: u64,
}

impl ValidStamp {
    #[inline]
    pub fn is_current(&self) -> bool {
        self.epoch == VALIDITY_EPOCH.with(core::cell::Cell::get)
            && catalog_namespace::SettledSearchPathGeneration() == Some(self.path)
    }
}

#[inline]
pub fn CachedPlanIsSimplyValidStamped(
    h: CachedPlanSourceHandle,
    cplan: CachedPlanHandle,
    stamp: &mut ValidStamp,
) -> PgResult<bool> {
    if stamp.is_current() {
        debug_assert!(matches!(CachedPlanIsSimplyValid(h, cplan), Ok(true)));
        return Ok(true);
    }
    // Before the check, which may accept an invalidation.
    let path = catalog_namespace::ActiveSearchPathGeneration()?;
    let epoch = VALIDITY_EPOCH.with(core::cell::Cell::get);
    let valid = CachedPlanIsSimplyValid(h, cplan)?;
    if valid {
        *stamp = ValidStamp { epoch, path };
    }
    Ok(valid)
}

#[derive(Clone, Copy)]
pub struct SourceExecInfo {
    pub fixed_result: bool,
    pub num_params: usize,
    pub query_string: &'static str,
    pub commandTag: CommandTag,
}

pub fn CachedPlanSourceExecInfo(h: CachedPlanSourceHandle) -> SourceExecInfo {
    with_source(h, |src| SourceExecInfo {
        fixed_result: src.fixed_result,
        num_params: src.param_types.len(),
        query_string: src.query_string,
        commandTag: src.commandTag,
    })
}

#[cfg(test)]
mod tests;
