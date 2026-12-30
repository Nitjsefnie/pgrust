//! The read/write conflicts' records (predicate.c's RWConflictPool).

use super::*;

#[track_caller]
#[cold]
fn rw_conflict_pool_exhausted(potential: bool) -> Box<PgError> {
    let msg = if potential {
        "not enough elements in RWConflictPool to record a potential read/write conflict"
    } else {
        "not enough elements in RWConflictPool to record a read/write conflict"
    };
    Box::new(
        PgError::error(msg)
            .with_sqlstate(ERRCODE_OUT_OF_MEMORY)
            .with_hint(
            "You might need to run fewer transactions at a time or increase \"max_connections\".",
        ),
    )
}

// A record on no list: one that was released, else a fresh one off the array's end.
pub(super) unsafe fn take_rw_conflict(potential: bool) -> PgResult<RWConflict> {
    let pool = shared().rw_pool;
    if !dlist_is_empty(&raw const (*pool).availableList) {
        let node = dlist_pop_head_node(&raw mut (*pool).availableList);
        return Ok(dlist_container!(RWConflictData, outLink, node));
    }
    // SerializableXactHashLock is held exclusively, as for the list.
    let left = shared().rw_fresh.load(Relaxed);
    if left == 0 {
        return Err(rw_conflict_pool_exhausted(potential));
    }
    shared().rw_fresh.store(left - 1, Relaxed);
    Ok((*pool).element.add(left as usize - 1))
}

/// A released conflict record is taken again before one whose page nobody has touched.
#[cfg(test)]
#[test]
fn a_released_conflict_record_goes_before_a_fresh_one() {
    crate::tests::become_backend();
    let (_gate, _base) = crate::tests::exclusive();
    assert_eq!(test_rw_conflict_reuse(), 0);
}

/// Takes a conflict record, gives it back, takes records until it comes again: how many fresh ones that needed.
#[cfg(test)]
fn test_rw_conflict_reuse() -> i64 {
    // SAFETY: the test holds the gate every user of the pool takes.
    unsafe {
        let list = &raw mut (*shared().rw_pool).availableList;
        let first = take_rw_conflict(false).unwrap();
        dlist_push_tail(list, &raw mut (*first).outLink);
        let before = shared().rw_fresh.load(Relaxed);
        let mut taken = Vec::new();
        while taken.last() != Some(&first) {
            taken.push(take_rw_conflict(false).unwrap());
        }
        for c in taken {
            dlist_push_tail(list, &raw mut (*c).outLink);
        }
        before - shared().rw_fresh.load(Relaxed)
    }
}
