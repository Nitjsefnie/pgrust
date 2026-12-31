use ::types_relscan::{IndexScanDescData, IndexScanOpaque};

/// The next row is already judged: asking for it calls no support function.
pub fn index_next_in_hand(scan: &IndexScanDescData<'_>) -> bool {
    match &scan.opaque {
        IndexScanOpaque::Btree(_) => true,
        IndexScanOpaque::Gist(so) if scan.numberOfOrderBys > 0 => {
            let heap = so.queue.first().and_then(|i| i.heap.as_ref());
            heap.is_some_and(|h| !h.recheck && !h.recheck_distances)
        }
        IndexScanOpaque::Gist(so) => so.pageData[..so.nPageData]
            .get(so.curPageData)
            .is_some_and(|i| !i.recheck),
        IndexScanOpaque::Spgist(so) => {
            so.iPtr < so.nPtrs
                && !so.recheck[so.iPtr]
                && (so.numberOfOrderBys == 0 || !so.recheckDistances[so.iPtr])
        }
        _ => false,
    }
}
