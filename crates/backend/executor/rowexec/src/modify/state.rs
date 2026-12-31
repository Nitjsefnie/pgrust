//! What a `ModifyTable` keeps between its rows (ModifyTableState, ResultRelInfo).

use std::rc::Rc;

use ::execexpr::ExprState;
use ::execpartition::PartitionTupleRouting;
use ::executils::{EStateData, EcxtId, EpqRowMarkFetch, EpqSubs, ExecSlotId};
use ::mcx::{Mcx, PgBox, PgVec};
use ::nodemodifytable::{CheckExpr, GeneratedExpr, VirtualNnExpr};
use ::tableam_vocab::{
    LockTupleMode, LockWaitPolicy, TM_FailureData, TM_Result, TUPLE_LOCK_FLAG_FIND_LAST_VERSION,
};
use ::types_core::Oid;
use ::types_error::PgResult;
use ::types_nodes::bitmapset::Bitmapset;
use ::types_nodes::nodes_enums::CmdType;
use ::types_nodes::parsenodes::WCOKind;
use ::types_nodes::plannodes::ModifyTable;
use ::types_rel::Relation;
use ::types_storage::lock::InplaceUpdateTupleLock;
use ::types_trigger::TriggerDesc;
use ::types_tuple::itemptr::ItemPointerData;

use super::project::UpdateProjection;
use crate::epq::EpqState;
use crate::procnode::PlanStateNode;

pub type State<'mcx> = Option<PgBox<'mcx, ExprState<'mcx>>>;

/// A result relation: one of the plan's, the named root apart from them, or a routed partition.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum RelId {
    Plan(usize),
    Root,
    Leaf(usize),
}

/// The old row of a write: a table's by its address, a view's or a foreign table's whole.
#[derive(Clone, Copy)]
pub enum Target<'mcx> {
    Tid(ItemPointerData),
    Whole(Whole<'mcx>),
    /// A foreign table's, where nothing but its wrapper needs it.
    Absent,
}

impl Target<'_> {
    pub fn tid(&self) -> ItemPointerData {
        match self {
            Target::Tid(tid) => *tid,
            _ => unreachable!(
                "a view's row is written by its triggers alone, a foreign one by its wrapper"
            ),
        }
    }
}

/// The plan's `wholerow` column, readable until the plan's next row.
#[derive(Clone, Copy)]
pub struct Whole<'mcx> {
    image: *const u8,
    len: u32,
    table: Oid,
    of: core::marker::PhantomData<&'mcx ()>,
}

impl<'mcx> Whole<'mcx> {
    /// # Safety
    /// `value` is a live composite value, and stays it for as long as the row is used. `table`: 0 for a view, whose
    /// triggers see no table's id.
    pub unsafe fn new(mcx: Mcx<'mcx>, value: ::datum::Datum, table: Oid) -> PgResult<Self> {
        // SAFETY: as above.
        let header = unsafe { ::exectuples::datum_get_heap_tuple_header(mcx, value)? };
        Ok(Whole {
            image: header.cast(),
            // SAFETY: an aligned live header.
            len: unsafe { (*header).datum_length() },
            table,
            of: core::marker::PhantomData,
        })
    }

    /// `ExecForceStoreHeapTuple`.
    pub fn store(&self, estate: &mut EStateData<'mcx>, slot: ExecSlotId) -> PgResult<()> {
        let mcx = estate.es_query_cxt;
        let mut nowhere = ItemPointerData::default();
        ::types_tuple::itemptr::ItemPointerSetInvalid(&mut nowhere);
        // SAFETY: a live image of `len` bytes (`new`).
        let tuple = unsafe {
            ::types_tuple::HeapTupleData::from_raw_parts(self.image, self.len, nowhere, self.table)
        };
        ::exectuples::exec_force_store_heap_tuple(tuple, estate.slot_mut(slot), mcx)
    }
}

pub struct Check<'mcx> {
    pub kind: WCOKind,
    pub relname: &'mcx str,
    pub polname: Option<&'mcx str>,
    pub qual: State<'mcx>,
}

pub struct ConflictSet<'mcx> {
    pub existing: ExecSlotId,
    pub new: ExecSlotId,
    pub set: UpdateProjection<'mcx>,
    pub only: State<'mcx>,
}

pub struct Action<'mcx> {
    pub command: CmdType,
    pub when: State<'mcx>,
    pub insert: State<'mcx>,
    pub update: Option<UpdateProjection<'mcx>>,
}

/// A result relation's MERGE actions (`ri_MergeActions`) and join condition.
pub struct Actions<'mcx> {
    pub matched: PgVec<'mcx, Action<'mcx>>,
    pub by_source: PgVec<'mcx, Action<'mcx>>,
    pub by_target: PgVec<'mcx, Action<'mcx>>,
    pub join: State<'mcx>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Match {
    Matched,
    BySource,
    ByTarget,
}

impl<'mcx> Actions<'mcx> {
    pub fn list(&mut self, of: Match) -> &mut PgVec<'mcx, Action<'mcx>> {
        match of {
            Match::Matched => &mut self.matched,
            Match::BySource => &mut self.by_source,
            Match::ByTarget => &mut self.by_target,
        }
    }
}

/// `ResultRelInfo`.
pub struct ResultRel<'mcx> {
    pub rel: Relation<'mcx>,
    /// Its range table index, 0 for a routed partition.
    pub rti: u32,
    /// Its place among the relations EXPLAIN ANALYZE counts triggers of.
    pub opened: usize,
    /// `ri_RootResultRelInfo` is set.
    pub child: bool,
    /// `ri_needLockTagTuple`.
    pub tuple_lock: bool,
    /// The plan's junk column that names the old row.
    pub rowid: i16,
    pub projected: bool,
    pub old: Option<ExecSlotId>,
    pub new: Option<ExecSlotId>,
    pub insert: State<'mcx>,
    pub update: Option<UpdateProjection<'mcx>>,
    pub list: usize,
    pub returning: State<'mcx>,
    pub returning_slot: Option<ExecSlotId>,
    pub nulls: Option<ExecSlotId>,
    pub trigger_old: Option<ExecSlotId>,
    pub routed: Option<ExecSlotId>,
    pub indexes: Option<::execindexing::ResultRelIndexState<'mcx>>,
    pub checks: Option<PgVec<'mcx, CheckExpr<'mcx>>>,
    pub virtual_nn: Option<PgVec<'mcx, VirtualNnExpr<'mcx>>>,
    pub generated: Option<PgVec<'mcx, GeneratedExpr<'mcx>>>,
    pub generated_update: Option<PgVec<'mcx, GeneratedExpr<'mcx>>>,
    pub partition_check: State<'mcx>,
    pub options: PgVec<'mcx, Check<'mcx>>,
    pub trigdesc: Option<Rc<TriggerDesc<'static>>>,
    pub fmgr: ::trigger::TriggerFmgrCache,
    pub when: ::trigger::TriggerWhenCache<'mcx>,
    pub updated: Option<Bitmapset<'mcx>>,
    /// The maps to and from the root's row type, once asked for; `None` within: the same type.
    pub to_root: Option<Option<PgVec<'mcx, i16>>>,
    pub from_root: Option<Option<PgVec<'mcx, i16>>>,
    pub arbiters: PgVec<'mcx, Oid>,
    pub conflict: Option<ConflictSet<'mcx>>,
    pub actions: Option<Actions<'mcx>>,
    pub foreign: Option<super::foreign::Foreign>,
    /// `ri_usesFdwDirectModify`: its Foreign Scan writes the rows and hands on what RETURNING reads.
    pub direct: bool,
}

/// `ModifyTableContext`.
pub struct Row {
    pub plan: ExecSlotId,
    /// The row a move to another partition deleted, for RETURNING (`cpDeletedSlot`).
    pub deleted: Option<ExecSlotId>,
    pub tmfd: TM_FailureData,
}

pub struct ModifyNode<'mcx> {
    pub plan: &'mcx ModifyTable<'mcx>,
    pub subplan: PlanStateNode<'mcx>,
    pub(super) epq: EpqState<'mcx>,
    pub(super) epq_subs: Option<EpqSubs<'mcx>>,
    pub(super) row_marks: PgVec<'mcx, (u32, EpqRowMarkFetch)>,
    pub(super) rels: PgVec<'mcx, ResultRel<'mcx>>,
    pub(super) root: Option<ResultRel<'mcx>>,
    pub(super) leaves: PgVec<'mcx, ResultRel<'mcx>>,
    /// Each partition routed to, by the router's number: its place in `leaves`, or the plan's own relation.
    pub(super) routes: PgVec<'mcx, Option<RelId>>,
    pub(super) router: Option<PgBox<'mcx, PartitionTupleRouting<'mcx>>>,
    pub(super) last: usize,
    pub(super) last_oid: Oid,
    pub(super) oid_column: i16,
    pub(super) started: bool,
    pub(super) done: bool,
    pub(super) ecxt: Option<EcxtId>,
    pub(super) returning_slot: Option<ExecSlotId>,
    pub(super) root_slot: Option<ExecSlotId>,
    pub(super) capture: Option<::trigger::TransitionCaptureState>,
    pub(super) conflict_capture: Option<::trigger::TransitionCaptureState>,
    pub(super) action: Option<CmdType>,
    pub(super) subcommands: Subcommands,
    pub(super) pending: Option<ExecSlotId>,
    pub(super) no_source: Option<ExecSlotId>,
    pub(super) any: ::tableam_vocab::Snapshot<'mcx>,
    pub(super) named: Bitmapset<'mcx>,
    pub instr: Option<u32>,
    pub merged: Merged,
}

#[derive(Clone, Copy, Default)]
pub struct Subcommands {
    pub insert: bool,
    pub update: bool,
    pub delete: bool,
    pub by_source: bool,
}

#[derive(Clone, Copy, Default)]
pub struct Merged {
    pub inserted: f64,
    pub updated: f64,
    pub deleted: f64,
}

impl<'mcx> ModifyNode<'mcx> {
    pub(super) fn r(&self, id: RelId) -> &ResultRel<'mcx> {
        match id {
            RelId::Plan(i) => &self.rels[i],
            RelId::Root => self.root.as_ref().unwrap_or(&self.rels[0]),
            RelId::Leaf(i) => &self.leaves[i],
        }
    }

    pub(super) fn r_mut(&mut self, id: RelId) -> &mut ResultRel<'mcx> {
        match id {
            RelId::Plan(i) => &mut self.rels[i],
            RelId::Root => self.root.as_mut().unwrap_or(&mut self.rels[0]),
            RelId::Leaf(i) => &mut self.leaves[i],
        }
    }

    pub(super) fn every(&mut self) -> impl Iterator<Item = &mut ResultRel<'mcx>> {
        let own = self.rels.iter_mut().chain(self.root.iter_mut());
        own.chain(self.leaves.iter_mut())
    }

    pub(super) fn rel(&self, id: RelId) -> Relation<'mcx> {
        self.r(id).rel.alias()
    }

    /// `resultRelInfo == rootResultRelInfo`.
    pub(super) fn is_target(&self, id: RelId) -> bool {
        id == RelId::Root || (self.root.is_none() && id == RelId::Plan(0))
    }

    pub(super) fn on_conflict_update(&self) -> bool {
        self.plan.onConflictAction == ::types_nodes::OnConflictAction::ONCONFLICT_UPDATE as u32
    }

    /// The rows written now belong to an UPDATE that moves them.
    pub(super) fn moves(&self) -> bool {
        match self.plan.operation {
            CmdType::CMD_UPDATE => true,
            CmdType::CMD_MERGE => self.action == Some(CmdType::CMD_UPDATE),
            _ => false,
        }
    }

    pub(super) fn expr_context(&mut self, estate: &mut EStateData<'mcx>) -> EcxtId {
        *self
            .ecxt
            .get_or_insert_with(|| estate.exec_assign_expr_context())
    }

    /// `table_tuple_fetch_row_version` of any version.
    pub(super) fn fetch(
        &self,
        estate: &mut EStateData<'mcx>,
        id: RelId,
        tid: ItemPointerData,
        slot: ExecSlotId,
        failure: &str,
    ) -> PgResult<()> {
        let (rel, mcx) = (&self.r(id).rel, estate.es_query_cxt);
        let slot = estate.slot_mut(slot);
        match ::tableam::table_tuple_fetch_row_version(mcx, rel, &tid, &self.any, slot)? {
            true => Ok(()),
            false => Err(super::errors::internal(failure)),
        }
    }

    /// `table_tuple_lock` of a row, into `slot`; with `follow`, of its newest version, whose address `tid` becomes.
    pub(super) fn lock(
        &self,
        estate: &mut EStateData<'mcx>,
        id: RelId,
        tid: &mut ItemPointerData,
        slot: ExecSlotId,
        mode: LockTupleMode,
        follow: bool,
    ) -> PgResult<(TM_Result, TM_FailureData)> {
        let (rel, mcx, cid) = (&self.r(id).rel, estate.es_query_cxt, estate.es_output_cid);
        let flags = if follow {
            TUPLE_LOCK_FLAG_FIND_LAST_VERSION
        } else {
            0
        };
        let mut tmfd = TM_FailureData::default();
        let row = &mut estate.es_tupleTable[slot.0 as usize];
        let result = ::tableam::table_tuple_lock(
            mcx,
            rel,
            tid,
            &estate.es_snapshot,
            row,
            cid,
            mode,
            LockWaitPolicy::LockWaitBlock,
            flags,
            &mut tmfd,
        )?;
        if result == TM_Result::TM_Ok && tmfd.traversed {
            *tid = row.base().tts_tid;
        }
        Ok((result, tmfd))
    }

    /// `LockTuple` or `UnlockTuple` with `InplaceUpdateTupleLock`, of a catalog VACUUM and others update in place.
    pub(super) fn guard(&self, id: RelId, tid: ItemPointerData, lock: bool) -> PgResult<()> {
        let r = self.r(id);
        match (r.tuple_lock, lock) {
            (false, _) => Ok(()),
            (_, true) => ::lmgr::LockTuple(&r.rel, &tid, InplaceUpdateTupleLock),
            (_, false) => ::lmgr::UnlockTuple(&r.rel, &tid, InplaceUpdateTupleLock),
        }
    }

    /// `EvalPlanQual` on the newest version of a row of `id`, in `input`.
    pub(super) fn recheck(
        &mut self,
        estate: &mut EStateData<'mcx>,
        id: RelId,
        input: ExecSlotId,
    ) -> PgResult<Option<ExecSlotId>> {
        self.epq.result_rti = self.r(id).rti;
        crate::epq::eval_plan_qual(&mut self.epq, &mut self.epq_subs, estate, input)
    }

    /// `EvalPlanQualSetSlot`, and the state of a recheck with it (EvalPlanQualStart): every result relation blocked.
    pub(super) fn set_recheck_row(&mut self, estate: &EStateData<'mcx>, plan: ExecSlotId) {
        let first = self.rels[0].rti;
        if self.epq_subs.is_none() {
            let (mcx, n) = (estate.es_query_cxt, estate.epq_rtsize());
            let subs = ::executils::ensure_epq_subs(&mut self.epq_subs, mcx, n, first);
            for r in self.rels.iter() {
                subs.relsubs_blocked[(r.rti - 1) as usize] = true;
                subs.relsubs_done[(r.rti - 1) as usize] = true;
            }
            for &(rti, fetch) in self.row_marks.iter() {
                subs.relsubs_rowmark[(rti - 1) as usize] = Some(fetch);
            }
        }
        self.epq_subs.as_mut().expect("made above").origslot = Some(plan);
    }

    /// `EvalPlanQualSlot`.
    pub(super) fn recheck_slot(&mut self, estate: &mut EStateData<'mcx>, id: RelId) -> ExecSlotId {
        let at = (self.r(id).rti - 1) as usize;
        let subs = self.epq_subs.as_mut().expect("a row was set");
        if let Some(slot) = subs.relsubs_slot[at] {
            return slot;
        }
        let slot = table_slot(estate, &self.r(id).rel);
        self.epq_subs.as_mut().expect("a row was set").relsubs_slot[at] = Some(slot);
        slot
    }
}

/// `table_slot_create` on the executor's tuple table.
pub(super) fn table_slot<'mcx>(estate: &mut EStateData<'mcx>, rel: &Relation<'mcx>) -> ExecSlotId {
    let kind = ::tableam::table_slot_callbacks(rel);
    estate.exec_init_extra_tuple_slot(Some(rel.rd_att.clone()), kind)
}

pub(super) fn two<'a, 'mcx>(
    estate: &'a mut EStateData<'mcx>,
    a: ExecSlotId,
    b: ExecSlotId,
) -> [&'a mut ::types_slot::SlotData<'mcx>; 2] {
    estate
        .es_tupleTable
        .get_disjoint_mut([a.0 as usize, b.0 as usize])
        .expect("two slots")
}

pub(super) fn clear<'mcx>(estate: &mut EStateData<'mcx>, slot: ExecSlotId) {
    let mcx = estate.es_query_cxt;
    ::exectuples::exec_clear_tuple(estate.slot_mut(slot), mcx);
}

/// The context of the row under way, reset before the next (`GetPerTupleMemoryContext`).
pub(super) fn row_mcx<'mcx>(estate: &mut EStateData<'mcx>) -> Mcx<'mcx> {
    let context = core::ptr::NonNull::from(estate.get_per_tuple_memory().context());
    // SAFETY: the context is boxed in the estate and lives as long as the query; what is made in it is not kept past
    // the row.
    unsafe { context.as_ref() }.mcx()
}

pub fn end<'mcx>(mt: &mut ModifyNode<'mcx>, estate: &mut EStateData<'mcx>) -> PgResult<()> {
    for r in mt.every() {
        if let Some(indexes) = r.indexes.take() {
            ::execindexing::ExecCloseIndices(indexes)?;
        }
        super::foreign::end(r, estate)?;
    }
    mt.rels.clear();
    mt.leaves.clear();
    (mt.root, mt.router, mt.any) = (None, None, None);
    crate::epq::eval_plan_qual_end(&mut mt.epq, &mut mt.epq_subs, estate)?;
    crate::procnode::exec_end_node(&mut mt.subplan, estate)
}

// The relations and all they hold are dropped by `end`.
::mcx::forget_safe_struct!(ModifyNode<'_> {
    plan, subplan, epq, last, last_oid, oid_column, started, done, instr;
    epq_subs, row_marks, rels, root, leaves, routes, router, ecxt, returning_slot, root_slot, capture, conflict_capture,
    action, subcommands, pending, no_source, any, named, merged
});

pub(super) fn interrupts() -> PgResult<()> {
    ::postgres_seams::check_for_interrupts::call()
}

pub(super) fn materialize<'mcx>(estate: &mut EStateData<'mcx>, slot: ExecSlotId) -> PgResult<()> {
    let mcx = estate.es_query_cxt;
    ::exectuples::exec_materialize_slot(estate.slot_mut(slot), mcx)
}
