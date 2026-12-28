use types_error::PgResult;

// The ResourceOwnerCreate/Release/Delete choreography of xact.c, one seam per
// C site cluster; the owner unit realizes these over its RAII owner values
// (commit() consumes / Drop aborts — docs/no-drop.md).

seam_core::seam!(
    // CurrentResourceOwner (resowner global); NULL-token when none is set.
    pub fn current_resource_owner() -> types_resowner::ResourceOwner
);

seam_core::seam!(
    pub fn set_current_resource_owner(owner: types_resowner::ResourceOwner)
);

/// Puts CurrentResourceOwner back on every way out. A refused memory request
/// unwinds where C's longjmp ran no cleanup below its handler: what the frames
/// above hold (pins, snapshots, relation references) is released on the way, and
/// must be under the owner they took it for.
#[must_use]
pub struct OwnerGuard {
    back: types_resowner::ResourceOwner,
    set: fn(types_resowner::ResourceOwner),
}

impl OwnerGuard {
    pub fn new(back: types_resowner::ResourceOwner, set: fn(types_resowner::ResourceOwner)) -> OwnerGuard {
        OwnerGuard { back, set }
    }
}

impl Drop for OwnerGuard {
    fn drop(&mut self) {
        (self.set)(self.back);
    }
}

/// The current owner, put back when the guard drops.
pub fn keep_owner() -> OwnerGuard {
    OwnerGuard::new(current_resource_owner::call(), |o| set_current_resource_owner::call(o))
}

/// `body` with `owner` as CurrentResourceOwner.
pub fn under_owner<R>(owner: types_resowner::ResourceOwner, body: impl FnOnce() -> R) -> R {
    let _back = keep_owner();
    set_current_resource_owner::call(owner);
    body()
}

seam_core::seam!(
    pub fn top_transaction_resource_owner() -> types_resowner::ResourceOwner
);

seam_core::seam!(
    pub fn resource_owner_enlarge(owner: types_resowner::ResourceOwner) -> PgResult<()>
);

seam_core::seam!(
    // ResourceOwnerRememberSnapshot (snapmgr.c wrapper over ResourceOwnerRemember).
    pub fn resource_owner_remember_snapshot(
        owner: types_resowner::ResourceOwner,
        snapshot: std::rc::Rc<types_snapshot::SnapshotData<'static>>,
    )
);

seam_core::seam!(
    pub fn resource_owner_forget_snapshot(
        owner: types_resowner::ResourceOwner,
        snapshot: std::rc::Rc<types_snapshot::SnapshotData<'static>>,
    )
);


seam_core::seam!(
    // ResourceOwnerRemember over a caller-supplied desc (fd.c's File kind);
    // caller must have done resource_owner_enlarge first.
    pub fn resource_owner_remember(
        owner: types_resowner::ResourceOwner,
        value: datum::Datum,
        kind: &'static types_resowner::ResourceOwnerDesc,
    ) -> PgResult<()>
);

seam_core::seam!(
    pub fn resource_owner_forget(
        owner: types_resowner::ResourceOwner,
        value: datum::Datum,
        kind: &'static types_resowner::ResourceOwnerDesc,
    ) -> PgResult<()>
);
