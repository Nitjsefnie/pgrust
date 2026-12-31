//! nodeSeqscan.c, serial: a plan marked parallel_aware reads its whole table here, as PostgreSQL's does without workers.
#![allow(non_snake_case)]

use ::execscan::{exec_scan_epq, exec_scan_extended, ScanNode, ScanState};
use ::executils::{EStateData, ExecSlotId};
use ::mcx::{Mcx, PgVec};
use ::tableam::{
    table_beginscan, table_endscan, table_rescan, table_scan_getnextslot, table_slot_callbacks,
};
use ::types_error::PgResult;
use ::types_nodes::plannodes::SeqScan;

pub struct SeqScanState<'mcx> {
    pub ss: ScanState<'mcx>,
    plan: &'mcx SeqScan<'mcx>,
    epq: bool,
}

impl<'mcx> ScanNode<'mcx> for SeqScanState<'mcx> {
    #[inline(always)]
    fn ss_mut(&mut self) -> &mut ScanState<'mcx> {
        &mut self.ss
    }

    /// `SeqRecheck`: no access-method condition to check again.
    fn epq_recheck(&mut self, _estate: &mut EStateData<'mcx>, _slot: ExecSlotId) -> PgResult<bool> {
        Ok(true)
    }

    /// `SeqNext`.
    fn scan_next(&mut self, estate: &mut EStateData<'mcx>) -> PgResult<bool> {
        let mcx = estate.es_query_cxt;
        if self.ss.ss_currentScanDesc.is_none() {
            let rel = self
                .ss
                .ss_currentRelation
                .as_ref()
                .expect("a sequential scan has a relation");
            let mut desc =
                table_beginscan(mcx, rel, estate.es_snapshot.clone(), 0, PgVec::new_in(mcx))?;
            // a column store reads the columns the plan needs
            if let Some(cols) = self.plan.cb_scan_cols.as_ref() {
                let mut needed: PgVec<'mcx, bool> =
                    ::mcx::vec_from_elem_in(mcx, false, rel.rd_att.natts as usize);
                let mut x = cols.next_member(-1);
                while x >= 0 {
                    if let Some(n) = needed.get_mut((x as usize).wrapping_sub(1)) {
                        *n = true;
                    }
                    x = cols.next_member(x);
                }
                ::tableam::table_scan_set_needed_attrs(&mut desc, &needed)?;
            }
            self.ss.ss_currentScanDesc = Some(desc);
        }
        let desc = self.ss.ss_currentScanDesc.as_mut().expect("just begun");
        table_scan_getnextslot(
            mcx,
            desc,
            estate.es_direction,
            estate.slot_mut(self.ss.ss_ScanTupleSlot),
        )
    }
}

pub fn exec_init_seq_scan<'mcx>(
    mcx: Mcx<'mcx>,
    node: &'mcx SeqScan<'mcx>,
    estate: &mut EStateData<'mcx>,
    eflags: i32,
) -> PgResult<SeqScanState<'mcx>> {
    let rel = estate.exec_open_scan_relation(node.scan.scanrelid, eflags)?;
    let ps_ExprContext = estate.exec_assign_expr_context();
    let ss_ScanTupleSlot =
        estate.exec_init_extra_tuple_slot(Some(rel.rd_att.clone()), table_slot_callbacks(&rel));
    let mut ss = ScanState {
        qual: None,
        ps_ProjInfo: None,
        ps_ExprContext,
        scanrelid: node.scan.scanrelid,
        ss_currentRelation: Some(rel),
        ss_currentScanDesc: None,
        ss_ScanTupleSlot,
        instr_idx: None,
    };
    ::execscan::exec_assign_scan_projection_info(mcx, estate, &mut ss, &node.scan.plan.targetlist)?;
    let params = estate.param_bind();
    ss.qual = ::executils::with_subplan_compile_env(estate, |env| {
        ::execexpr::exec_init_qual_subplans(mcx, &node.scan.plan.qual, params, env)
    })?;
    Ok(SeqScanState {
        ss,
        plan: node,
        epq: estate.es_epq_active,
    })
}

pub fn exec_seq_scan<'mcx>(
    node: &mut SeqScanState<'mcx>,
    estate: &mut EStateData<'mcx>,
) -> PgResult<Option<ExecSlotId>> {
    if node.epq {
        return exec_scan_epq(node, estate);
    }
    match (node.ss.qual.is_some(), node.ss.ps_ProjInfo.is_some()) {
        (false, false) => exec_scan_extended::<_, false, false>(node, estate),
        (true, false) => exec_scan_extended::<_, true, false>(node, estate),
        (false, true) => exec_scan_extended::<_, false, true>(node, estate),
        (true, true) => exec_scan_extended::<_, true, true>(node, estate),
    }
}

pub fn exec_end_seq_scan(node: &mut SeqScanState<'_>) -> PgResult<()> {
    match node.ss.ss_currentScanDesc.take() {
        Some(desc) => table_endscan(desc),
        None => Ok(()),
    }
}

pub fn exec_rescan_seq_scan<'mcx>(
    node: &mut SeqScanState<'mcx>,
    estate: &mut EStateData<'mcx>,
) -> PgResult<()> {
    let mcx = estate.es_query_cxt;
    if let Some(desc) = node.ss.ss_currentScanDesc.as_mut() {
        table_rescan(mcx, desc, None)?;
    }
    ::execscan::exec_scan_rescan(&mut node.ss, estate);
    Ok(())
}

::mcx::forget_safe_struct!(SeqScanState<'_> { ss, plan, epq });
