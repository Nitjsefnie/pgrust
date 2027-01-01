//! BEFORE and INSTEAD OF row triggers of UPDATE and DELETE (trigger.c).

use core::ptr::NonNull;

use mcx::Mcx;
use types_error::PgResult;
use types_nodes::Bitmapset;
use types_rel::Relation;
use types_slot::SlotData;
use types_trigger::*;
use types_trigger_call::TriggerData;
use types_tuple::itemptr::ItemPointerData;
use types_tuple::HeapTupleData;

use crate::exec::{check_modified_virtual_generated, ExecCallTriggerFunc};
use crate::{TriggerEnabled, TriggerFmgrCache, TriggerWhenEval};

type RawTuple = (*const u8, u32, ItemPointerData, types_core::Oid);

/// `ExecFetchSlotHeapTuple` as raw parts, and the copy they point into where the slot holds no tuple.
fn fetch_raw<'mcx, 'r>(
    mcx: Mcx<'mcx>,
    row_mcx: Mcx<'r>,
    slot: &mut SlotData<'mcx>,
) -> PgResult<(RawTuple, Option<heaptuple::HeapTuple<'r>>)> {
    Ok(
        match exectuples::exec_fetch_slot_heap_tuple(slot, true, mcx, row_mcx)? {
            exectuples::FetchedHeapTuple::Slot(t) => {
                ((t.header_ptr(), t.t_len, t.t_self, t.t_tableOid), None)
            }
            exectuples::FetchedHeapTuple::Copied(t) => {
                ((t.header_ptr(), t.t_len, t.t_self, t.t_tableOid), Some(t))
            }
        },
    )
}

/// `ExecForceStoreHeapTuple`, by a copy in `row_mcx` where the slot makes none.
pub(crate) fn store_returned_tuple<'mcx>(
    mcx: Mcx<'mcx>,
    row_mcx: Mcx<'_>,
    rel: &Relation<'mcx>,
    returned: &HeapTupleData<'_>,
    slot: &mut SlotData<'mcx>,
) -> PgResult<()> {
    let nulled = check_modified_virtual_generated(row_mcx, rel, returned)?;
    let returned = nulled.as_ref().map_or(returned, |t| t.as_tuple());
    // SAFETY: the returned tuple is a live image of `t_len` bytes.
    let of = |p| unsafe {
        HeapTupleData::from_raw_parts(p, returned.t_len, returned.t_self, returned.t_tableOid)
    };
    if matches!(slot, SlotData::BufferHeap(_)) {
        return exectuples::exec_force_store_heap_tuple(of(returned.header_ptr()), slot, mcx);
    }
    // SAFETY: as above.
    let img =
        unsafe { core::slice::from_raw_parts(returned.header_ptr(), returned.t_len as usize) };
    let mut buf = mcx::vec_with_capacity_in(row_mcx, img.len())?;
    mcx::vec_append_bytes(&mut buf, img).map_err(|_| row_mcx.oom(img.len()))?;
    let ptr = buf.as_ptr();
    core::mem::forget(buf);
    exectuples::exec_force_store_heap_tuple(of(ptr), slot, mcx)
}

fn wanted(event: i16, instead: bool) -> (i16, u32) {
    let (timing, when) = match instead {
        true => (TRIGGER_TYPE_INSTEAD, TRIGGER_EVENT_INSTEAD),
        false => (TRIGGER_TYPE_BEFORE, TRIGGER_EVENT_BEFORE),
    };
    (TRIGGER_TYPE_ROW | timing | event, TRIGGER_EVENT_ROW | when)
}

fn is_wanted(t: &Trigger<'_>, event: i16, wanted: i16) -> bool {
    t.tgtype & (TRIGGER_TYPE_LEVEL_MASK | TRIGGER_TYPE_TIMING_MASK | event) == wanted
        && TriggerEnabled(t)
}

/// `ExecBRDeleteTriggers`, or with `instead` `ExecIRDeleteTriggers`, on the row in `old`.
#[allow(clippy::too_many_arguments)]
pub fn delete_row_triggers<'mcx>(
    mcx: Mcx<'mcx>,
    row_mcx: Mcx<'_>,
    rel: &Relation<'mcx>,
    trigdesc: &TriggerDesc<'static>,
    fmgr: &mut TriggerFmgrCache,
    when: &mut TriggerWhenEval<'_, 'mcx>,
    old: &mut SlotData<'mcx>,
    instead: bool,
) -> PgResult<bool> {
    let (tgtype, event) = wanted(TRIGGER_TYPE_DELETE, instead);
    let event = event | TRIGGER_EVENT_DELETE;
    let ((img, len, tid, oid), _owned) = fetch_raw(mcx, row_mcx, old)?;
    for (i, trigger) in trigdesc.triggers.iter().enumerate() {
        if !is_wanted(trigger, TRIGGER_TYPE_DELETE, tgtype)
            || !when.check(i, trigger, rel, event, Some(old), None)?
        {
            continue;
        }
        // SAFETY: a materialized image; the slot is not written while this handle lives.
        let mut tuple = unsafe { HeapTupleData::from_raw_parts(img, len, tid, oid) };
        let tuple = NonNull::from(&mut tuple);
        let mut data = TriggerData::from_raw(event, rel, Some(tuple), None, trigger);
        if ExecCallTriggerFunc(row_mcx, &mut data, fmgr.get(i, trigger.tgfoid)?, None)?.is_none() {
            return Ok(false);
        }
    }
    Ok(true)
}

/// `ExecBRUpdateTriggers`, or with `instead` `ExecIRUpdateTriggers`: a row a trigger returns replaces the one in `new`.
/// `updated` is `ExecGetAllUpdatedCols`.
#[allow(clippy::too_many_arguments)]
pub fn update_row_triggers<'mcx>(
    mcx: Mcx<'mcx>,
    row_mcx: Mcx<'_>,
    rel: &Relation<'mcx>,
    trigdesc: &TriggerDesc<'static>,
    fmgr: &mut TriggerFmgrCache,
    when: &mut TriggerWhenEval<'_, 'mcx>,
    old: &mut SlotData<'mcx>,
    new: &mut SlotData<'mcx>,
    updated: Option<&Bitmapset<'mcx>>,
    instead: bool,
) -> PgResult<bool> {
    let (tgtype, event) = wanted(TRIGGER_TYPE_UPDATE, instead);
    let event = event | TRIGGER_EVENT_UPDATE;
    let ((img, len, tid, oid), _owned) = fetch_raw(mcx, row_mcx, old)?;
    let mut fetched = None;
    for (i, trigger) in trigdesc.triggers.iter().enumerate() {
        if !is_wanted(trigger, TRIGGER_TYPE_UPDATE, tgtype)
            || !when.check(i, trigger, rel, event, Some(old), Some(new))?
        {
            continue;
        }
        if fetched.is_none() {
            fetched = Some(fetch_raw(mcx, row_mcx, new)?);
        }
        let (nimg, nlen, ntid, noid) = fetched.as_ref().expect("fetched above").0;
        // SAFETY: materialized images; the slots are not written while these handles live.
        let mut tuple = unsafe { HeapTupleData::from_raw_parts(img, len, tid, oid) };
        // SAFETY: as above.
        let mut newer = unsafe { HeapTupleData::from_raw_parts(nimg, nlen, ntid, noid) };
        let (tuple, newer) = (NonNull::from(&mut tuple), NonNull::from(&mut newer));
        let mut data = TriggerData::from_raw(event, rel, Some(tuple), Some(newer), trigger);
        data.tg_updatedcols = updated.map_or(0, |b| core::ptr::from_ref(b) as usize);
        match ExecCallTriggerFunc(row_mcx, &mut data, fmgr.get(i, trigger.tgfoid)?, None)? {
            None => return Ok(false),
            Some(p) if p == newer => {}
            Some(p) => {
                // SAFETY: the trigger's row, live in the context of the call.
                store_returned_tuple(mcx, row_mcx, rel, unsafe { p.as_ref() }, new)?;
                fetched = None;
            }
        }
    }
    Ok(true)
}
