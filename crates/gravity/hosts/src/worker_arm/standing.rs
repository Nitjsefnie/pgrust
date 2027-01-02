//! A claim's standing owner at the claim's end: parked, and after a failed claim emptied first.
use std::cell::Cell;

use init_small::globals;
use types_error::PgResult;
use types_resowner::ResourceOwner;

use super::{ClaimState, DISPLACED};

thread_local! {
    static FAILED: Cell<bool> = const { Cell::new(false) };
}

/// The running claim ends by an error: what it still holds (locks on pages, the pages of a combined read) goes back at
/// its end.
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
        Ok(Restore(
            DISPLACED.with(Cell::take),
            (
                globals::InterruptHoldoffCount(),
                globals::QueryCancelHoldoffCount(),
            ),
        ))
    }
}

/// D3401: puts back the owner `arm_once` displaced for a claim; a nested claim displaced none.
/// With it the interrupt holdoffs of the claim's start.
pub(super) struct Restore(Option<ResourceOwner>, (u32, u32));

impl Drop for Restore {
    fn drop(&mut self) {
        if let Some(prev) = self.0 {
            if FAILED.with(Cell::take) {
                // as C's abort does: the locks before the pages they lie on, and no interrupt held off any more
                for released in [
                    lwlock::LWLockReleaseAll(),
                    resowner::ReleaseStandingResources(),
                ] {
                    if let Err(e) = released {
                        elog::emit_error_report_for(&types_error::PgError::warning(e.message()));
                    }
                }
                globals::SetInterruptHoldoffCount(self.1 .0);
                globals::SetQueryCancelHoldoffCount(self.1 .1);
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

    #[test]
    fn a_failed_claims_end_gives_back_its_locks_and_takes_interrupts_again() {
        use init_small::globals::InterruptHoldoffCount;
        static LOCK: lwlock::LWLockPadded = lwlock::LWLockPadded::new_unlocked(1);
        let carry = SessionCarry::capture();
        let claim = move |fails: bool| {
            arm_once(arm_owner).unwrap();
            let _carried = carry.arm().unwrap();
            lwlock::LWLockAcquire(&LOCK.lock, lwlock::LW_SHARED, 1).unwrap();
            if fails {
                claim_failed();
            } else {
                lwlock::LWLockRelease(&LOCK.lock).unwrap();
            }
        };
        std::thread::spawn(move || {
            for fails in [true, false, true] {
                claim(fails);
                assert_eq!(
                    (lwlock::LWLockHoldsAny(), InterruptHoldoffCount()),
                    (false, 0)
                );
            }
        })
        .join()
        .unwrap();
    }
}
