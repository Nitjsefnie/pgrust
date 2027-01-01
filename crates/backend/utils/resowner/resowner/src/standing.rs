//! The owners that outlive what they own: a thread's standing one and an auxiliary process's.
use types_error::PgResult;
use types_resowner::{
    ResourceOwner, RESOURCE_RELEASE_AFTER_LOCKS, RESOURCE_RELEASE_BEFORE_LOCKS,
    RESOURCE_RELEASE_LOCKS,
};

use crate::{with_arena, AuxProcessResourceOwner, ResourceOwnerRelease, STANDING_OWNER};

pub fn SetStandingResourceOwner(owner: ResourceOwner) {
    STANDING_OWNER.with(|c| c.set(owner));
}

pub fn ReleaseAuxProcessResources(is_commit: bool) -> PgResult<()> {
    release_and_keep(AuxProcessResourceOwner(), is_commit)
}

/// What the thread's standing owner still holds, released as an abort releases it; the owner stays.
pub fn ReleaseStandingResources() -> PgResult<()> {
    match STANDING_OWNER.with(|c| c.get()) {
        owner if owner.is_null() => Ok(()),
        owner => release_and_keep(owner, false),
    }
}

fn release_and_keep(owner: ResourceOwner, is_commit: bool) -> PgResult<()> {
    debug_assert!(!owner.is_null());
    ResourceOwnerRelease(owner, RESOURCE_RELEASE_BEFORE_LOCKS, is_commit, true)?;
    ResourceOwnerRelease(owner, RESOURCE_RELEASE_LOCKS, is_commit, true)?;
    ResourceOwnerRelease(owner, RESOURCE_RELEASE_AFTER_LOCKS, is_commit, true)?;
    with_arena(|a| {
        let d = a.data_mut(owner);
        d.releasing = false;
        d.sorted = false;
    });
    Ok(())
}
