//! The current row of a cursor run by rows, which WHERE CURRENT OF names (execCurrent.c).

use ::execscan::ScanState;
use ::executils::EStateData;
use ::types_core::Oid;
use ::types_slot::SlotData;
use ::types_tuple::itemptr::ItemPointerGetBlockNumberNoCheck;
use ::types_tuple::ItemPointerData;

use crate::execmain::RowRun;
use crate::procnode::PlanStateNode;

/// A row's table and its tid, `block << 16 | offset`; 0 where the row has none.
pub type Position = (Oid, u64);

fn pack(tid: &ItemPointerData) -> u64 {
    (u64::from(ItemPointerGetBlockNumberNoCheck(tid)) << 16) | u64::from(tid.ip_posid)
}

impl RowRun {
    /// The row that `search_plan_tree`'s scan stands on, in the input of an Append that gave the last row.
    pub fn position(&mut self) -> Option<Position> {
        if self.last.is_some() {
            return self.last;
        }
        self.exec
            .with_mut(|data| scanned(data.planstate.as_ref()?, &data.estate))
    }

    /// The row of `table` locked last.
    pub fn locked(&mut self, table: Oid) -> Option<ItemPointerData> {
        self.exec.with_mut(|data| {
            let marks = data.estate.es_rowmarks.iter().flatten();
            marks
                .filter(|m| m.relid == table && m.markType.requires_row_share_lock())
                .map(|m| m.curCtid)
                .next()
        })
    }
}

/// The position in the last two columns of a row (`Request::identity`).
pub(crate) fn carried(slot: &mut SlotData<'_>) -> Option<Position> {
    let n = slot.base().tts_tupleDescriptor.as_ref()?.natts;
    let (mut no_tid, mut no_rel) = (false, false);
    let tid = ::exectuples::slot_getattr(slot, n - 1, &mut no_tid);
    let rel = ::exectuples::slot_getattr(slot, n, &mut no_rel);
    if no_tid || no_rel {
        return None;
    }
    // SAFETY: a tid column's datum points at the slot's ItemPointerData.
    let tid = unsafe { *(tid.as_usize() as *const ItemPointerData) };
    Some((rel.as_oid(), pack(&tid)))
}

pub(crate) fn scanned<'mcx>(
    node: &PlanStateNode<'mcx>,
    estate: &EStateData<'mcx>,
) -> Option<Position> {
    let of = |ss: &ScanState<'mcx>| {
        let slot = estate.slot(ss.ss_ScanTupleSlot).base();
        (!slot.is_empty()).then_some((ss.ss_currentRelation.as_ref()?.rd_id, pack(&slot.tts_tid)))
    };
    match node {
        PlanStateNode::Instrumented(n) => scanned(&n.inner, estate),
        PlanStateNode::SeqScan(s) => of(&s.ss),
        PlanStateNode::SampleScan(s) => of(&s.ss),
        PlanStateNode::IndexScan(s) => of(&s.ss),
        PlanStateNode::TidScan(s) => of(&s.ss),
        PlanStateNode::TidRangeScan(s) => of(&s.ss),
        PlanStateNode::BitmapHeapScan(s) => of(&s.scan.ss),
        PlanStateNode::IndexOnlyScan(s) => of(&s.ss).map(|(rel, _)| {
            (
                rel,
                s.ioss_ScanDesc
                    .as_deref()
                    .map_or(0, |d| pack(&d.xs_heaptid)),
            )
        }),
        PlanStateNode::Append(a) => a.substates.iter().find_map(|c| scanned(c, estate)),
        PlanStateNode::Result(r) => scanned(r.outer.as_deref()?, estate),
        PlanStateNode::Limit(l) => scanned(&l.outer, estate),
        PlanStateNode::SubqueryScan(s) => scanned(&s.subplan, estate),
        _ => None,
    }
}
