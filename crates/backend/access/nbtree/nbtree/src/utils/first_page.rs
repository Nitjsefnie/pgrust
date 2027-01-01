use super::*;

/// No key ends the scan on its first page: its bounds start at `offnum` for `bt_set_startikey`.
pub(crate) fn bt_reads_to_the_end(
    so: &BTScanOpaqueData<'_>,
    dir: ScanDirection,
    pstate: &mut BtReadPageState<'_>,
    offnum: OffsetNumber,
) -> bool {
    let ends = if ScanDirectionIsForward(dir) {
        SK_BT_REQFWD
    } else {
        SK_BT_REQBKWD
    };
    if so.numArrayKeys != 0
        || so.keyData[..so.numberOfKeys as usize]
            .iter()
            .any(|k| k.sk_flags & ends != 0 && k.sk_flags & SK_ISNULL == 0)
    {
        return false;
    }
    if ScanDirectionIsForward(dir) {
        pstate.minoff = offnum.max(pstate.minoff)
    } else {
        pstate.maxoff = offnum.min(pstate.maxoff)
    }
    pstate.minoff < pstate.maxoff
}
