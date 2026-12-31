//! An Agg's end and rescan, and what its functions ask.

use super::*;

pub fn exec_end_agg(node: &mut AggStateData<'_>) {
    node.qual = None;
    if let Some(ph) = node.perhash.as_mut() {
        hashagg_reset_spill_state(ph, node.plan.numGroups as f64);
    }
    if let Some(gs) = node.gsets.as_mut() {
        gsets::end_grouping_sets(gs);
    }
    node.perhash = None;
    node.persort = None;
    node.gsets = None;
    node.pertrans_sort.clear();
    for pa in node.peragg.iter_mut() {
        pa.finalfn = None;
    }
    node.proj.release_frames();
    for et in node
        .evaltrans
        .iter_mut()
        .chain(node.evaltrans_spill.iter_mut())
    {
        et.release_frames();
    }
    node.ps_ResultTupleDesc = None;
    // AggRegisterCallback: before the outer child ends
    reset_node(node);
}

fn reset_node(node: &mut AggStateData<'_>) {
    // SAFETY: sole access to the node.
    unsafe { node.agg_node.as_mut() }.reset();
}

/// `ExecReScanAgg` of AGG_PLAIN.
pub fn exec_rescan_agg_chg<'mcx>(node: &mut AggStateData<'mcx>, _estate: &mut EStateData<'mcx>) {
    let numgroups = node.plan.numGroups as f64;
    node.agg_done = false;
    for ps in node.pertrans_sort.iter_mut() {
        for st in ps.sortstates.iter_mut() {
            if let Some(sort) = st.take() {
                sort.end();
            }
        }
        ps.haslast = false;
        ps.last_single = NullableDatum::null();
    }
    if let Some(gs) = node.gsets.as_mut() {
        gsets::rescan_grouping_sets(gs).expect("grouping-sets rescan");
        reset_node(node);
        return;
    }
    if let Some(ph) = node.perhash.as_mut() {
        ph.table_filled = false;
        ph.hashiter = 0;
        ph.hash_ngroups_current = 0;
        hashagg_reset_spill_state(ph, numgroups);
        ph.spill.ever_spilled = false;
        ph.spill.mode = false;
        ph.hashtable.reset();
        ph.table_ctx.reset();
    }
    if let Some(ps) = node.persort.as_mut() {
        ps.have_pending = false;
    }
    reset_node(node);
}

pub fn exec_rescan_agg<'mcx>(
    node: &mut AggStateData<'mcx>,
    _estate: &mut EStateData<'mcx>,
) -> bool {
    let numgroups = node.plan.numGroups as f64;
    node.agg_done = false;
    for ps in node.pertrans_sort.iter_mut() {
        for st in ps.sortstates.iter_mut() {
            if let Some(sort) = st.take() {
                sort.end();
            }
        }
        ps.haslast = false;
        ps.last_single = NullableDatum::null();
    }
    if let Some(gs) = node.gsets.as_mut() {
        if gsets::rescan_hash_reuse(gs) {
            return false;
        }
        gsets::rescan_grouping_sets(gs).expect("grouping-sets rescan");
        reset_node(node);
        return true;
    }
    if let Some(ph) = node.perhash.as_mut() {
        if !ph.spill.ever_spilled {
            ph.hashiter = 0;
            return false;
        }
        ph.table_filled = false;
        ph.hashiter = 0;
        ph.hash_ngroups_current = 0;
        hashagg_reset_spill_state(ph, numgroups);
        ph.spill.ever_spilled = false;
        ph.spill.mode = false;
        ph.hashtable.reset();
        ph.table_ctx.reset();
        reset_node(node);
        return true;
    }
    if let Some(ps) = node.persort.as_mut() {
        ps.have_pending = false;
    }
    reset_node(node);
    true
}

/// `AggGetAggref`.
///
/// # Safety
/// `fcinfo.context`, if set, points at a live node outliving `'a`.
pub unsafe fn agg_get_aggref<'a>(
    fcinfo: &::types_fmgr::FunctionCallInfoBaseData,
) -> Option<&'a Aggref<'a>> {
    // SAFETY: caller contract.
    let node = unsafe { fcinfo.agg_state_node() }?;
    let (p, _) = node.current_agg()?;
    // SAFETY: only `&Aggref`s are stored.
    Some(unsafe { p.cast::<Aggref<'a>>().as_ref() })
}

/// `AggStateIsShared`.
///
/// # Safety
/// As [`agg_get_aggref`].
pub unsafe fn agg_state_is_shared(fcinfo: &::types_fmgr::FunctionCallInfoBaseData) -> bool {
    // SAFETY: caller contract.
    match unsafe { fcinfo.agg_state_node() } {
        Some(node) => node.current_agg().is_none_or(|(_, shared)| shared),
        None => true,
    }
}

/// `AggRegisterCallback`.
///
/// # Safety
/// As [`agg_get_aggref`], and `func` may be called with `arg`.
pub unsafe fn agg_register_callback(
    fcinfo: &::types_fmgr::FunctionCallInfoBaseData,
    func: unsafe fn(*mut ()),
    arg: *mut (),
) -> PgResult<()> {
    // SAFETY: caller contract.
    match unsafe { fcinfo.agg_state_node() } {
        Some(node) => {
            // SAFETY: caller contract.
            unsafe { node.register_shutdown_callback(func, arg) };
            Ok(())
        }
        None => Err(Box::new(PgError::error(
            "aggregate function cannot register a callback in this context",
        ))),
    }
}
