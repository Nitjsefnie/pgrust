//! A claim's standing owner at the claim's end: parked, and after a failed claim emptied first.
use std::cell::Cell;

use types_error::PgResult;
use types_resowner::ResourceOwner;

use super::{ClaimState, DISPLACED};

thread_local! {
    static FAILED: Cell<bool> = const { Cell::new(false) };
}

/// The running claim ends by an error: what it still holds (the pages of a combined read) goes back at its end.
pub fn claim_failed() {
    FAILED.with(|f| f.set(true));
}

/// D3401: the standing owner `arm_once` made current, parked at the claim's end, the owner it displaced put back.
pub(super) struct StandingOwner;

impl ClaimState for StandingOwner {
    const NAME: &'static str = "standing_owner";
    const STATICS: &'static [&'static str] = &[
        "gravity/hosts/src/worker_arm.rs\tOWNER",
        "gravity/hosts/src/worker_arm.rs\tDISPLACED",
        "gravity/hosts/src/worker_arm/standing.rs\tFAILED",
        "backend/utils/resowner/resowner/src/lib.rs\tCURRENT_OWNER",
    ];
    type Lead = ();
    type Armed = Restore;
    fn capture() {}
    fn arm(_: &()) -> PgResult<Restore> {
        Ok(Restore(DISPLACED.with(Cell::take)))
    }
}

/// D3401: puts back the owner `arm_once` displaced for a claim; a nested claim displaced none.
pub(super) struct Restore(Option<ResourceOwner>);

impl Drop for Restore {
    fn drop(&mut self) {
        if let Some(prev) = self.0 {
            if FAILED.with(Cell::take) {
                if let Err(e) = resowner::ReleaseStandingResources() {
                    elog::emit_error_report_for(&types_error::PgError::warning(e.message()));
                }
            }
            resowner::SetCurrentResourceOwner(prev);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::claim_failed;
    use crate::worker_arm::{arm_once, arm_owner, SessionCarry};

    #[test]
    fn a_failed_claims_end_releases_what_it_left() {
        use types_resowner::{
            ResourceOwnerDesc, RELEASE_PRIO_BUFFER_PINS, RESOURCE_RELEASE_BEFORE_LOCKS,
        };
        static RELEASED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        static DESC: ResourceOwnerDesc = ResourceOwnerDesc {
            name: "left behind",
            release_phase: RESOURCE_RELEASE_BEFORE_LOCKS,
            release_priority: RELEASE_PRIO_BUFFER_PINS,
            ReleaseResource: |_| {
                RELEASED.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            },
            DebugPrint: None,
        };
        let released = || RELEASED.load(std::sync::atomic::Ordering::Relaxed);
        let carry = SessionCarry::capture();
        std::thread::spawn(move || {
            let claim = |f: &dyn Fn()| {
                arm_once(arm_owner).unwrap();
                let _carried = carry.arm().unwrap();
                f();
            };
            let hold = |v: u64| {
                let owner = resowner::CurrentResourceOwner();
                resowner::ResourceOwnerEnlarge(owner).unwrap();
                resowner::ResourceOwnerRemember(owner, datum::Datum::from_u64(v), &DESC).unwrap();
            };
            claim(&|| hold(1));
            assert_eq!(released(), 0);
            claim(&|| {
                hold(2);
                claim(&|| claim_failed());
                assert_eq!(released(), 0, "the outer claim runs on");
            });
            assert_eq!((released(), resowner::ResourceOwnerStateIssue()), (2, None));
            claim(&|| hold(3));
            assert_eq!(released(), 2, "one failure, one release");
        })
        .join()
        .unwrap();
    }
}
