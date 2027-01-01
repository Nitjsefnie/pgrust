use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;

use gravity_abi::{Datum, MorselRange, ScanPos};
use gravity_program::{Parallel, PlanKey, Program};

use crate::binding::Binding;
use crate::mem::grant::{Grant, Reservation};
use crate::node::{Call, Derive, Node, NodeState, Ret};
use crate::park::Park;
use crate::sink::{BorrowedBatch, Flow, Merge, Partial, Sink};
use crate::source::Source;
use crate::{Error, Result};

mod raw;
pub use raw::current_or;

pub(crate) mod post;
pub use post::{turn as post_turn, POST_TURN};
pub mod record;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExecState {
    Ready,
    Running,
    Done,
    Failed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    Suspended { out_full: bool },
    Recheck { site: u8 },
    /// Stopped at its outer-first probe's first row; its lazy build `pipeline` runs now (`Entry::build_wait`), then
    /// the same call resumes.
    BuildWait { pipeline: usize },
    Done,
}

/// A recheck's surviving row. `byref` datums point into `region`, which owns copies of their images: the node's out
/// region they were pushed in is reused once the recheck releases it.
pub struct RowBuf<'a> {
    pub values: &'a mut [Datum],
    pub isnull: &'a mut [u8],
    pub region: &'a mut Vec<u8>,
    /// Per column (`i % len`, as `relocate` reads it).
    pub byref: &'a [bool],
}

/// A MERGE recheck's second surviving row, ExecMerge's pending NOT MATCHED row: a MATCHED row whose recheck no longer
/// joins runs the NOT MATCHED BY SOURCE action and then the source row's NOT MATCHED one, each returning its row.
/// `got`: it came.
#[derive(Default)]
pub struct Pending {
    pub values: Vec<Datum>,
    pub isnull: Vec<u8>,
    pub region: Vec<u8>,
    pub got: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Recheck {
    Pass,
    Skip,
}

/// Whether the phases are timed (two clock reads per statement, about 0.1 µs): only while `PGRUST_GRAVITY_PHASES`
/// prints them.
pub static TIMED: AtomicBool = AtomicBool::new(false);

/// The statement end's parts in microseconds, while `TIMED`: 0 the leader's slot regions to the depot, 1 the leader's
/// grow chunks and spills, 2 the workers' regions, 3 the Node's remove, 4 its reset up to the spill table, 5 the spill
/// table's files dropped, 6 the rest of the reset, 7 the worker slots to the depot and the release log, 8 the park (or
/// the teardown).
pub static END_US: [AtomicU64; 9] = [const { AtomicU64::new(0) }; 9];

/// Adds the time since the last lap to `END_US[i]`; no clock read unless `TIMED` started `t`.
pub(crate) fn end_lap(t: &mut Option<u64>, i: usize) {
    if let Some(t0) = t {
        let now = pg_clock::mono_ns();
        END_US[i].fetch_add(now.saturating_sub(*t0) / 1000, Ordering::Relaxed);
        *t = Some(now);
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct EntryStats {
    pub built: u64,
    pub reused: u64,
    pub ended_ok: u64,
    pub ended_failed: u64,
    pub rechecks: u64,
    /// Microseconds `open_section` spent building worker slots (a parked Node has them) and binding the workers'
    /// hosts: a session's first section open apart from the section proper.
    pub provision_us: u64,
    pub bind_us: u64,
    /// The slots' zeroing and rewind inside `open_section`; the Node build and the leader's bind inside `start`.
    pub zero_us: u64,
    pub build_us: u64,
    pub apply_us: u64,
    /// Nodes parked under a plan key and dropped at a take by another registry than their builder.
    pub other_admission: u64,
}

pub struct Exec {
    /// Boxed: an execution moves between the park, `start` and its caller several times per statement.
    node: Box<Node>,
    key: Option<PlanKey>,
    state: ExecState,
    calls: u64,
    next_pipeline: usize,
    binding_id: *const (),
    /// The slot depot's salt (the database and the recipes' identity); `None` keeps the worker slots with the Node.
    slot_salt: Option<u64>,
    /// The grant and reservation the Node draws from; declared after `node`, so it drops after it.
    lease: std::rc::Rc<Reservation>,
    /// The pipelines run as if no claim reached them (bit p = pipeline p < 64; `run_empty`).
    empty: u64,
    /// The same past pipeline 63 (word w bit b = pipeline 64 (w + 1) + b), sized at the start by the program.
    empty_past: Box<[u64]>,
    /// The pipelines among them an empty product named, each with the pipeline that made it.
    empty_by: Vec<(u16, u16)>,
    /// The pipelines fed into a lazy build that ran in its wait as if no claim reached them.
    fed_empty: Vec<u16>,
    /// The next `run_pipeline` re-enters the call a `BuildWait` stopped (a producer's too: its calls are batches
    /// otherwise).
    resume_next: bool,
    /// The pipeline whose call an out-of-order run holds, `NO_OWNER` outside one. `defer_fed` passes it by: it keeps
    /// its members' slots for the statement and reads none of their rows.
    nest_owner: usize,
    /// The end of the pipelines the innermost nested run (or run ahead) runs itself, `usize::MAX` outside one:
    /// `defer_fed` holds no error for a build past it. A WITH query pulled inside a build's own run feeds that build
    /// too: its feeder's error, held for the running build, would let the pull go on over slots the hold had freed.
    nest_end: usize,
    /// The rerun members an Init asked ahead of its place stepped past (`Entry::step_early`).
    early: Vec<u16>,
}

fn end_of(members: &[u16]) -> usize {
    members.last().map_or(0, |&m| m as usize + 1)
}

const NO_OWNER: usize = usize::MAX;

impl Exec {
    pub fn state(&self) -> ExecState {
        self.state
    }

    /// The Node is torn down at `Entry::end`, never parked: the run ends at another statement level than the one whose
    /// park it came from.
    pub(crate) fn forget_key(&mut self) {
        self.key = None;
    }

    pub fn grant(&self) -> Grant {
        self.lease.grant
    }

    pub fn reservation(&self) -> &Reservation {
        &self.lease
    }

    /// Shared: a hold beside a mutable borrow of the execution.
    pub fn lease(&self) -> std::rc::Rc<Reservation> {
        self.lease.clone()
    }

    pub fn set_slot_salt(&mut self, salt: Option<u64>) {
        self.slot_salt = salt;
    }

    pub fn slot_salt(&self) -> Option<u64> {
        self.slot_salt
    }

    pub(crate) fn mark_opened(&mut self, pipeline: usize) {
        self.node.mark_opened(pipeline);
    }

    pub(crate) fn set_state(&mut self, s: ExecState) {
        self.state = s;
    }

    pub fn next_pipeline(&self) -> usize {
        self.next_pipeline
    }

    /// The producers in `mask` (bit p = pipeline p < 64) run as if no claim reached them, as ExecHashJoin returns at
    /// an empty build before its outer child is fetched: their errors and effects never happen, the finish is that of
    /// a relation with every granule pruned. One already run or without a driving site is left alone; an emit with a
    /// driving site is never opened nor called. For a protocol's `after_pipeline`.
    pub fn run_empty(&mut self, mask: u64) {
        self.empty |= mask & !ran_of(self.next_pipeline, 0);
    }

    /// `run_empty` over a set of any width (word w bit b = pipeline 64 w + b). A bit past the program's pipelines is
    /// dropped.
    pub fn run_empty_words(&mut self, mask: &[u64]) {
        let Some((&first, past)) = mask.split_first() else { return };
        self.run_empty(first);
        let next = self.next_pipeline;
        for (w, (e, &m)) in self.empty_past.iter_mut().zip(past).enumerate() {
            *e |= m & !ran_of(next, 64 * (w + 1));
        }
    }

    /// `run_empty_words` after pipeline `by` ended with nothing in its product. A rerun set keeps what some members
    /// made at its first run (as PostgreSQL keeps a Sort no changed param reaches); one that ran empty made nothing to
    /// keep (`unfilled`).
    pub fn run_empty_after(&mut self, by: usize, mask: &[u64]) {
        self.run_empty_words(mask);
        for (w, &m) in mask.iter().enumerate() {
            for p in (0..64).filter(|b| m >> b & 1 != 0).map(|b| 64 * w + b) {
                let e = (p as u16, by as u16);
                if p > by && self.runs_empty(p) && !self.empty_by.contains(&e) {
                    self.empty_by.push(e); // alloc: Exec
                }
            }
        }
    }

    /// The members among `ran` (program order) that the set's next run, of `again` alone, has to fill all the same:
    /// those that ran empty after members of `again` only, and those that share a slot with one. A member that ran
    /// empty after a kept one stays empty: PostgreSQL never reads that side either.
    pub fn unfilled(&self, ran: &[u16], again: &[u16]) -> Vec<u16> {
        let mut out: Vec<u16> = Vec::new(); // alloc: Exec
        if self.empty_by.is_empty() {
            return out;
        }
        for &m in ran {
            let mut by = self.empty_by.iter().filter(|e| e.0 == m).map(|e| e.1).peekable();
            if by.peek().is_some() && by.all(|b| again.contains(&b) || out.contains(&b)) {
                out.push(m); // alloc: Exec
            }
        }
        let slot = |m: u16| self.node.program().pipelines.get(m as usize).and_then(|p| p.produces());
        let mates: Vec<u16> = ran.iter().copied().filter(|m| !out.contains(m) && slot(*m).is_some() && out.iter().any(|&o| slot(o) == slot(*m))).collect(); // alloc: Exec
        out.extend(mates); // alloc: Exec
        out
    }

    /// Undoes an earlier run's `run_empty`.
    fn unmask(&mut self, p: usize) {
        self.empty_by.retain(|e| e.0 as usize != p);
        match p.checked_sub(64) {
            None => self.empty &= !(1u64 << p),
            Some(q) => {
                if let Some(e) = self.empty_past.get_mut(q / 64) {
                    *e &= !(1u64 << (q % 64));
                }
            }
        }
    }

    /// Member `m` runs again with its claims, and so does what its earlier empty product alone named. Such a pipeline
    /// may not have run yet (a lazy build outside the set whose probe is a member): the row that waits for it later
    /// has to find its rows.
    fn runs_again(&mut self, m: usize) {
        self.unmask(m);
        while let Some(i) = self.empty_by.iter().position(|e| e.1 as usize == m) {
            let p = self.empty_by.swap_remove(i).0;
            if !self.empty_by.iter().any(|e| e.0 == p) {
                self.unmask(p as usize);
            }
        }
    }

    /// Pipeline `p`, fed into a lazy build, ran in an earlier wait and nothing reset it since: its product stands, as
    /// a Sort's does in PostgreSQL's rescan. Run again, it would fill the region its reader has laid out (or fold its
    /// rows in twice). One that ran empty for that run's outer row alone runs now, its slot reset, and with it the
    /// other arms of its slot.
    fn fed_before(&mut self, p: usize) -> bool {
        if self.node.is_opened(p) {
            let program = self.node.program().clone();
            let slot = program.pipelines[p].produces();
            let mate = |m: u16| program.pipelines[m as usize].produces() == slot;
            match slot {
                Some(s) if self.fed_empty.iter().any(|&m| mate(m) && !self.runs_empty(m as usize)) => {
                    self.fed_empty.retain(|&m| !mate(m));
                    self.node.keep_member(s);
                    self.node.reset_in_place(s);
                }
                _ => return true,
            }
        }
        if self.runs_empty(p) {
            self.fed_empty.push(p as u16); // alloc: Exec
        }
        false
    }

    /// Taken without a raise.
    pub fn held_error(&self) -> Option<Error> {
        self.node.spill.held()
    }

    /// A pipeline without a driving site (a reader of a CTE's pulled store, a VALUES, an emit) is opened and ends at
    /// its first call without its program, pulling no store.
    pub fn runs_empty(&self, p: usize) -> bool {
        match p.checked_sub(64) {
            None => self.empty >> p & 1 != 0,
            Some(q) => self.empty_past.get(q / 64).is_some_and(|e| e >> (q % 64) & 1 != 0),
        }
    }

    pub(crate) fn advance_pipeline(&mut self) {
        self.next_pipeline += 1;
    }

    pub fn node_mut(&mut self) -> &mut Node {
        &mut self.node
    }

    pub fn calls(&self) -> u64 {
        self.calls
    }

    pub fn node(&self) -> &Node {
        &self.node
    }

    pub fn recheck_pos(&self) -> ScanPos {
        self.node.recheck_pos()
    }
}

/// The bits of pipelines `base..base + 64` that ran before `next`.
fn ran_of(next: usize, base: usize) -> u64 {
    match next.saturating_sub(base) {
        r if r >= 64 => u64::MAX,
        r => (1u64 << r) - 1,
    }
}

/// One word per 64 pipelines past the 64th, none up to 64.
fn past_words(n: usize) -> Box<[u64]> {
    vec![0u64; n.saturating_sub(1) / 64].into_boxed_slice() // alloc: Exec
}

struct Capture<'o> {
    out: RowBuf<'o>,
    got: bool,
    /// A MERGE recheck's second row; the recheck stops once it has both
    pending: Option<&'o mut Pending>,
}

impl Sink for Capture<'_> {
    fn push(&mut self, batch: BorrowedBatch<'_>) -> Result<Flow> {
        let first = !self.got;
        if batch.rows > 0 && !self.got {
            let (v, n) = batch.row(0);
            self.out.values[..v.len()].copy_from_slice(v);
            self.out.isnull[..n.len()].copy_from_slice(n);
            // the node reuses its region at its release
            self.out.region.clear();
            self.out.region.extend_from_slice(batch.region); // alloc: Cold
            crate::pull::relocate(&mut self.out.values[..v.len()], &self.out.isnull[..n.len()], self.out.byref, (batch.region.as_ptr() as u64, batch.region.len()), self.out.region.as_ptr());
            self.got = true;
        }
        // no buffer: stop at the first row
        let byref = self.out.byref;
        let Some(p) = self.pending.as_deref_mut() else { return Ok(Flow::Stop) };
        let r = usize::from(first && batch.rows > 0);
        if r < batch.rows && self.got && !p.got {
            let (v, n) = batch.row(r);
            p.values.clear();
            p.values.extend_from_slice(v); // alloc: Cold
            p.isnull.clear();
            p.isnull.extend_from_slice(n); // alloc: Cold
            p.region.clear();
            p.region.extend_from_slice(batch.region); // alloc: Cold
            crate::pull::relocate(&mut p.values[..], &p.isnull[..], byref, (batch.region.as_ptr() as u64, batch.region.len()), p.region.as_ptr());
            p.got = true;
        }
        Ok(if p.got { Flow::Stop } else { Flow::Continue })
    }
}

/// First call of pipeline `p`: its share of the grant, its open. Out of line, so that the run's frame (on every nested
/// statement's stack path) does not hold the share.
#[inline(never)]
fn open_first(exec: &mut Exec, p: usize) -> Result<()> {
    let split = exec.node.share(p, exec.grant(), 1);
    if let Err(e) = exec.node.open_pipeline(p, split.breaker, split.images.bytes) {
        exec.state = ExecState::Failed;
        return Err(e);
    }
    exec.node.mark_opened(p);
    crate::ahead_trace::first_run(exec.node.program(), p); // construct C2 (b)
    Ok(())
}

/// The producer with `lazy_for == q` of pipeline `q`'s `consumed`-th slot.
fn lazy_build(program: &Program, q: usize, consumed: u8) -> Result<usize> {
    let slot = program.pipelines[q].consumes.get(consumed as usize).copied();
    let b = (0..q).rev().find(|&b| program.pipelines[b].lazy_for as usize == q && program.pipelines[b].produces() == slot && slot.is_some());
    // a later reader of a lazy build's slot (a streamed write's later arm) waits on it when no earlier reader ran it
    let b = b.or_else(|| slot.and_then(|s| program.producer_of_slot(q, s)).filter(|&b| program.pipelines[b].lazy_for >= 0 && (program.pipelines[b].lazy_for as usize) < q));
    b.ok_or_else(|| Error::BadReturn(gravity_abi::status::build_wait(consumed)))
}

/// Pipeline `p` runs in lazy build `b`'s wait for `q`: `b` itself, or a producer deferred with it (`lazy_for` `q`,
/// read by `b` or by another such producer), never another probe's lazy build in `q`. A streamed union's earlier arms
/// (`run_mate`) and a settled union's earlier feeds (`feed_mate`) count too: the slot names only the last one as its
/// producer.
fn fed_lazy(program: &Program, p: usize, b: usize, q: usize) -> bool {
    stack_depth_core::check_stack_depth_or_panic();
    p == b || program.pipelines[p].lazy_for as usize == q && (p + 1..=b).any(|m| (program.producers_of(m).any(|x| x == p) || run_mate(program, p, m) || feed_mate(program, p, m)) && fed_lazy(program, m, b, q))
}

/// Pipeline `m` is the settled union's feed after its feed `p` (`ProtoKind::Feeds`): each appends to the record the
/// union's emit reads, whose slot names the last feed alone. Read from the edge, never inferred from an unread slot:
/// inside an InitPlan every slot lives to the InitPlan's end.
fn feed_mate(program: &Program, p: usize, m: usize) -> bool {
    program.v4.as_deref().is_some_and(|v4| v4.protos.iter().any(|x| x.kind == gravity_program::protos::ProtoKind::Feeds && x.pipeline as usize == m && x.peer as usize == p))
}

/// Pipeline `p` is an earlier arm of the run of arms holding `m`: consecutive pipelines producing one slot as one
/// production.
fn run_mate(program: &Program, p: usize, m: usize) -> bool {
    let Some(s) = program.pipelines[p].produces() else { return false };
    let run = |a: &gravity_program::protos::Proto| a.pipeline as usize..a.pipeline as usize + a.arg as usize;
    p < m && program.pipelines[m].produces() == Some(s) && program.v4.as_deref().is_some_and(|v4| v4.protos.iter().any(|a| a.kind == gravity_program::protos::ProtoKind::Arms && a.slot == s && run(a).contains(&p) && run(a).contains(&m)))
}

/// The rows the outer call left in the out block, set aside while a nested run's members run. A member's end flushes
/// the out block: the outer call's rows would go mid-row and the call run past a pull's cap (a cursor's FETCH n), its
/// VOLATILE members called again. No member ends in the out block: rows left there are a Bug. With them
/// `Node::mark_sites`'.
struct OutRows(i64, i64, Vec<ScanPos>);

/// An out-of-order run the leader makes from inside one of its pipeline calls: a host in the call runs `members`
/// (program order, width 1) nested, and the call goes on after it. Published by the runner while it runs the program.
pub trait OnDemand {
    fn run_members(&mut self, members: &[u16]) -> Result<()>;
    /// A rerun set's `members` run again, as PostgreSQL re-executes a subplan on chgParam: each kept slot reset in
    /// place, then `run_members`.
    fn rerun_members(&mut self, _members: &[u16]) -> Result<()> {
        Err(Error::Refused("gravity: Bug: a rerun through a frame that runs none (M8 RT-2e)".into()))
    }
    /// `rerun_members` whose kept members fill again: an enclosing owner changed a param their fill reads.
    fn refill_members(&mut self, _members: &[u16]) -> Result<()> {
        Err(Error::Refused("gravity: Bug: a refill through a frame that runs none (D4120)".into()))
    }
    /// After a rerun set's run: `Exec::unfilled`.
    fn unfilled(&mut self, _ran: &[u16], _again: &[u16]) -> Vec<u16> {
        Vec::new() // alloc: Exec
    }
    /// A pulled set's `members` (the last one the pulled pipeline, PostgreSQL's CTE plan under CteScanNext) run on
    /// until the last one stops after the rows its host's budget word allows, or ends. `budget` is the protocol's; the
    /// driver never reads it.
    fn pull_members(&mut self, _members: &[u16], _budget: u64) -> Result<Pulled> {
        Err(Error::Refused("gravity: Bug: a pull through a frame that pulls none (M8 RT-2f)".into()))
    }
    /// A pulled set's `members` re-armed by a rerun set's run (ExecReScanCteScan): the next pull starts the set again.
    fn rearm_pulled(&mut self, _members: &[u16]) -> Result<()> {
        Err(Error::Refused("gravity: Bug: a pulled set re-armed through a frame that pulls none (setop_rec-0043)".into()))
    }
    /// `reader` (the next pipeline, not opened yet) is about to start. When it runs on workers the Init's `members`
    /// run now, at their own widths, and the answer is true: PostgreSQL's Gather evaluates its `initParam` before
    /// launching workers. On the leader alone its first read runs them nested (false).
    fn prerun_members(&mut self, _reader: usize, _members: &[u16]) -> Result<bool> {
        Ok(false)
    }
    /// The main plan ended, before the statement-end drain of the pulled sets (ExecutorRun before
    /// ExecPostprocessPlan): the statement's own writers queue their AFTER STATEMENT events.
    fn end_main(&mut self) -> Result<()> {
        Ok(())
    }
}

/// What a pull did: `Stopped` after its budget (a later pull resumes it), or ran to the pipeline's end.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pulled {
    Stopped,
    Done,
}

/// Alive while it is published.
pub type Frame = core::ptr::NonNull<dyn OnDemand>;

/// The execution the innermost runner call works on, raw. A nested run re-enters through it, never through its frame's
/// own pointers: each write it makes has to derive from every `&mut` live across the call.
#[derive(Clone, Copy)]
pub struct Current {
    pub entry: *mut Entry,
    pub exec: *mut Exec,
    pub binding: *mut Binding<'static>,
}

/// The runner's slot, outside everything a frame holds `&mut` to.
pub type CurrentCell = core::cell::Cell<Option<Current>>;

/// Puts the execution before a call's own back on every exit, an unwind included.
struct PutBack(*const CurrentCell, Option<Current>);

pub struct Entry {
    park: Park,
    pub(crate) stats: EntryStats,
    /// The pipeline whose run last stopped on a recheck, the one `recheck` runs on its second node.
    recheck_pipeline: usize,
    /// The release-log generation this park has applied.
    released_seen: u64,
    /// The running runner's slot; null outside a run.
    current: *const CurrentCell,
    /// The statement (held weakly, so that no later one's admission takes its address) whose rechecks reached a marked
    /// probe, and the stopped pipelines whose last called recheck set its record (bit p = pipeline p): that join's
    /// `hj_OuterNotEmpty`, which ExecReScanHashJoin keeps across one statement's rechecks.
    epq_outer: Option<(std::rc::Weak<Reservation>, u64)>,
    /// The counter region of the node whose run last stopped on a recheck (null for a plain program): `recheck` adds
    /// to it the counts the statement keeps.
    recheck_instr: *mut u64,
    /// The hosted lanes in use on that node: the recheck's node takes the one below.
    recheck_lane: u16,
    /// An earlier recheck of the statement set the stopped pipeline's epq record, so PostgreSQL's join builds first in
    /// this one.
    rerun_seen: bool,
    /// EXPLAIN ANALYZE's record of one program's run.
    record: Option<Box<record::Record>>,
    /// The running statement's sinks that sent a row (exec `DestSink::counted`).
    pub sent: Option<std::rc::Rc<std::cell::Cell<u64>>>,
}

/// A tier-0 program's tier, decided at an execution's start and never changed inside it. The first execution
/// interprets when every pipeline runs serial and predicts at most the cap's rows; any other compiles first. A compile
/// that fails interprets this execution and every later one, never the statement's error; what PostgreSQL would raise
/// too (out of memory, a cancel) unwinds out of it.
fn settle_tier(program: &Program, widths: Widths<'_>) {
    if !gravity_program::code::TIER0_LIVE.load(Ordering::Relaxed) {
        return;
    }
    let mut pending: Option<(bool, u64, u64)> = None;
    for i in 0..program.pipelines.len() {
        if let Some(t) = program.code_of(i).tier0().filter(|t| !t.settled()) {
            let (first, cap, bound) = pending.unwrap_or((true, u64::MAX, 0));
            pending = Some((first && t.runs() == 0, cap.min(t.cap()), bound.max(t.bound())));
        }
    }
    let Some((first, cap, bound)) = pending else { return };
    // held to the statement's bound: a relation's counted line pointers, under the 10-block guess for a never-analyzed
    // one
    let interpret = first && program.pipelines.iter().enumerate().all(|(i, p)| widths.serial(i, p) && p.predicted_rows.min(bound) <= cap);
    for i in 0..program.pipelines.len() {
        if let Some(t) = program.code_of(i).tier0() {
            if interpret || !t.promote() {
                t.note_run();
            }
        }
    }
}

/// The widths an execution runs its pipelines at, as tier 0's settle reads them: a pipeline run on the leader alone is
/// serial whatever the lowerer declared.
#[derive(Clone, Copy, Debug)]
pub enum Widths<'w> {
    /// Unknown here: serial only when declared `Parallel::Ineligible`.
    Declared,
    Serial,
    /// Per pipeline (0 = the leader alone); past the slice, `Declared`.
    Planned(&'w [u16]),
}

impl Widths<'_> {
    fn serial(&self, i: usize, p: &gravity_program::Pipeline) -> bool {
        let declared = matches!(p.parallel, Parallel::Ineligible { .. });
        match *self {
            Widths::Declared => declared,
            Widths::Serial => true,
            Widths::Planned(w) => w.get(i).map_or(declared, |&w| w == 0),
        }
    }
}

impl Entry {
    pub fn new(park_capacity: usize) -> Entry {
        Entry { park: Park::new(park_capacity), stats: EntryStats::default(), recheck_pipeline: 0, released_seen: crate::slots::park_released_current(), current: core::ptr::null(), epq_outer: None, recheck_instr: core::ptr::null_mut(), recheck_lane: 0, rerun_seen: false, record: None, sent: None }
    }

    /// Back to what `new` makes, its park's slots kept for the next statement level; its parked Nodes drop first.
    pub fn empty(&mut self) {
        let Entry { park, stats, recheck_pipeline, released_seen, current, epq_outer, recheck_instr, recheck_lane, rerun_seen, record, sent: _ } = self;
        park.clear();
        *stats = EntryStats::default();
        *recheck_pipeline = 0;
        *released_seen = crate::slots::park_released_current();
        *current = core::ptr::null();
        *epq_outer = None;
        *recheck_instr = core::ptr::null_mut();
        *recheck_lane = 0;
        *rerun_seen = false;
        *record = None;
    }

    /// Each slot holds its Node inline, parked or not.
    pub fn park_slot_bytes(&self) -> usize {
        self.park.slot_bytes()
    }

    /// `f` (a runner's run) with `cell` the slot this entry's calls publish their execution in; the one before is put
    /// back on every exit, an unwind included. Inlined: a nested statement's stack path holds no frame for it.
    #[inline(always)]
    pub fn with_current_slot<R>(&mut self, cell: &CurrentCell, f: impl FnOnce(&mut Entry) -> R) -> R {
        struct Back<'e>(&'e mut Entry, *const CurrentCell);
        impl Drop for Back<'_> {
            fn drop(&mut self) {
                self.0.current = self.1;
            }
        }
        let before = core::mem::replace(&mut self.current, cell);
        let mut back = Back(self, before);
        let _order = crate::ahead_trace::scope(crate::ahead_trace::Origin::Order);
        f(&mut *back.0)
    }

    /// True only inside a run.
    pub fn has_current_slot(&self) -> bool {
        !self.current.is_null()
    }

    pub fn park(&mut self) -> &mut Park {
        &mut self.park
    }

    pub fn stats(&self) -> EntryStats {
        self.stats
    }

    /// Applies the releases recorded since this park last looked: any thread's relcache callback records them and
    /// never touches the park, which the entry owns here.
    fn release_recorded(&mut self) {
        if let Some(record) = crate::slots::park_released_since(&mut self.released_seen) {
            let mut doomed: Vec<Box<dyn core::any::Any>> = Vec::new(); // alloc: Cold
            self.park.release_recorded(&record, &mut doomed);
            drop(doomed);
        }
    }

    fn acquire(&mut self, key: Option<PlanKey>, program: &Arc<Program>, derive: &mut dyn Derive) -> Result<Box<Node>> {
        self.release_recorded();
        let parked = match key.and_then(|k| self.park.take(k, program.key)) {
            // the same `Arc`: a content key names a program's shape, not the catalog state it was lowered under, in
            // which a program filed again under the key differs
            Some(n) if !Arc::ptr_eq(n.program(), program) => {
                self.stats.other_admission += 1;
                fires::fire("park.other_program");
                n.teardown();
                None
            }
            // a registry with other host state than the Node's image names builds its own
            Some(n) if derive.owner().is_some_and(|o| !n.runs_over(&o)) => {
                self.stats.other_admission += 1;
                n.teardown();
                None
            }
            // a plan key's Node serves only the registry it was built from: its sources may hold closures over that
            // admission (a bitmap's recheck reads its extern parameters, freed with it)
            Some(n) if key.is_some_and(|k| !k.is_content()) && n.builder != derive.identity() => {
                self.stats.other_admission += 1;
                fires::fire("park.other_admission");
                n.teardown();
                None
            }
            // a content key's Node from a registry with other counter cells (EXPLAIN ANALYZE of the literal statement,
            // then of EXECUTE) would count its heap fetches into the builder's: "Heap Fetches: 0"
            Some(n) if n.builder != derive.identity() && n.cells != derive.cells() => {
                self.stats.other_admission += 1;
                fires::fire("park.content_other_cells");
                n.teardown();
                None
            }
            // a content key's Node holds nothing else of its builder: `park_key` refuses the recipes that would, and
            // `Node::apply` rebinds every host per start
            Some(n) if n.builder != derive.identity() => {
                fires::fire("park.content_other_admission");
                Some(n)
            }
            p => p,
        };
        Ok(match parked {
            Some(n) => {
                self.stats.reused += 1;
                n
            }
            None => {
                self.stats.built += 1;
                let t0 = TIMED.load(Ordering::Relaxed).then(std::time::Instant::now);
                let n = Box::new(Node::try_build(program.clone(), derive)?); // alloc: Exec
                if let Some(t0) = t0 {
                    self.stats.build_us += t0.elapsed().as_micros() as u64;
                }
                n
            }
        })
    }

    fn release(&mut self, key: Option<PlanKey>, mut node: Box<Node>) {
        node.cool_workers();
        node.arena_census();
        // the statement's unspent reservation stays out of the depot's park budget while its regions park
        let room = node.stmt_room();
        node.set_stmt(core::ptr::null());
        let mut t = TIMED.load(Ordering::Relaxed).then(pg_clock::mono_ns);
        crate::park::REGIONS.parking_beside(room, || node.settle_regions(&mut t));
        if node.state() == NodeState::Bound {
            node.remove();
        }
        end_lap(&mut t, 3);
        node.reset_timed(&mut t);
        node.release_workers();
        if mempolicy::keep::kept_parked() {
            node.settle_kept();
        }
        self.release_recorded();
        end_lap(&mut t, 7);
        match key {
            Some(k) => {
                node.keep = node.keep.take().filter(|_| !k.is_content());
                self.park.put(k, node);
            }
            None => node.teardown(),
        }
        end_lap(&mut t, 8);
    }

    /// `lease`: the runner's `admit_grant`; `Reservation::unadmitted` outside the pool.
    pub fn start(&mut self, key: Option<PlanKey>, program: &Arc<Program>, derive: &mut dyn Derive, binding: &mut Binding<'_>, lease: std::rc::Rc<Reservation>) -> Result<Exec> {
        self.start_at(key, program, derive, binding, lease, Widths::Declared)
    }

    pub fn start_at(&mut self, key: Option<PlanKey>, program: &Arc<Program>, derive: &mut dyn Derive, binding: &mut Binding<'_>, lease: std::rc::Rc<Reservation>, widths: Widths<'_>) -> Result<Exec> {
        settle_tier(program, widths);
        let mut node = self.acquire(key, program, derive)?;
        node.set_stmt(&*lease);
        let t0 = TIMED.load(Ordering::Relaxed).then(std::time::Instant::now);
        let applied = node.apply(binding);
        if let Some(t0) = t0 {
            self.stats.apply_us += t0.elapsed().as_micros() as u64;
        }
        if let Err(e) = applied {
            self.release(key, node);
            return Err(e);
        }
        let empty_past = past_words(program.pipelines.len());
        Ok(Exec { node, key, state: ExecState::Ready, calls: 0, next_pipeline: 0, binding_id: binding as *const Binding<'_> as *const (), slot_salt: None, lease, empty: 0, empty_by: Vec::new(), fed_empty: Vec::new(), empty_past, resume_next: false, nest_owner: NO_OWNER, nest_end: usize::MAX, early: Vec::new() }) // alloc: Exec
    }

    pub fn run(&mut self, exec: &mut Exec, binding: &mut Binding<'_>, call: Call) -> Result<Step> {
        loop {
            let (p, last) = (exec.next_pipeline, exec.next_pipeline + 1 >= exec.node.program().pipelines.len());
            let step = self.run_pipeline(exec, binding, call).inspect_err(|e| {
                crate::note_unsupported(Some(p), e, false);
                crate::note_ahead(exec.node.program(), p, e);
            })?;
            if last || step != Step::Done {
                return Ok(step);
            }
        }
    }

    pub fn run_pipeline(&mut self, exec: &mut Exec, binding: &mut Binding<'_>, call: Call) -> Result<Step> {
        self.run_pipeline_at(exec, binding, call).map_err(|e| pool_refused(exec.reservation(), e))
    }

    fn run_pipeline_at(&mut self, exec: &mut Exec, binding: &mut Binding<'_>, call: Call) -> Result<Step> {
        assert!(matches!(exec.state, ExecState::Ready | ExecState::Running), "run on a {:?} exec", exec.state);
        assert!(core::ptr::eq(exec.binding_id, binding as *const Binding<'_> as *const ()), "run with a binding other than start's");
        let n = exec.node.program().pipelines.len();
        let out_rows = exec.node.program().layout.out_rows;
        let p = exec.next_pipeline;
        let last = p + 1 >= n;
        // every pipeline that ends in the sink is an emit (a UNION ALL's arms), the last one included
        let emit = crate::pull::is_emit(exec.node.program(), p);
        let first = !exec.node.is_opened(p);
        exec.calls += 1;
        // an emit marked to run empty before it opened ends unopened: the slots it was the last reader of are freed as
        // at any end
        if emit && first && exec.runs_empty(p) && exec.node.program().pipelines[p].driving_site >= 0 {
            exec.node.free_after(p);
            exec.next_pipeline += 1;
            exec.state = if last { ExecState::Done } else { ExecState::Running };
            return Ok(Step::Done);
        }
        // before the open reads the regions it consumes
        if let Err(e) = exec.node.give_back_sorts() {
            exec.state = ExecState::Failed;
            return Err(e);
        }
        if first {
            open_first(exec, p)?;
        }
        // an emit's first call is a batch (the caller's `call` resumes the arm before it); a producer runs whole
        // batches
        let resumed = core::mem::take(&mut exec.resume_next);
        let call = if resumed { Call::resume(if emit { call.out_cap } else { out_rows }) } else if !emit { Call::batch(out_rows) } else if first { Call::batch(call.out_cap) } else { call };
        // a site-less pipeline masked by `run_empty` ends at its first call, its program never called; once opened it
        // runs on (a mask set mid-run is no longer that run's)
        let empty = first && exec.runs_empty(p);
        let (this, xp, bp): (*mut Entry, *mut Exec, *mut Binding<'_>) = (self, exec, binding);
        let called = if empty {
            Ok(Ret::Done)
        } else {
            raw::call_pipeline_published(this, xp, bp, p, call)
        };
        let r = called.and_then(|ret| {
            if gravity_abi::ctx::abort_set(binding.abort_flag) {
                return Err(Error::Cancelled);
            }
            // legal for an emit, or for a pipeline whose resume word says it is emitting over a finished breaker
            let resumable = emit || gravity_abi::ctx::resume::resumable(raw::resume_of(exec.node.ctx()));
            match ret {
                Ret::Done => Ok(Step::Done),
                Ret::Suspended { out_full } if resumable => Ok(Step::Suspended { out_full }),
                Ret::Suspended { .. } => Err(Error::BadReturn(gravity_abi::status::SUSPEND)),
                Ret::BuildWait { consumed } => lazy_build(exec.node.program(), p, consumed).map(|b| Step::BuildWait { pipeline: b }),
                // run_parallel's emit arm and the producers resume it too
                Ret::Recheck { site } => {
                    self.recheck_pipeline = p;
                    self.recheck_instr = exec.node.instr_ptr();
                    self.recheck_lane = exec.node.lane_depth();
                    Ok(Step::Recheck { site })
                }
            }
        });
        let r = match r {
            Ok(Step::Done) => exec.node.end_production(p).map(|()| Step::Done),
            other => other,
        };
        exec.state = match &r {
            Ok(Step::Done) => {
                exec.node.ended_site_words(p);
                exec.node.free_after(p);
                exec.next_pipeline += 1;
                if last {
                    ExecState::Done
                } else {
                    ExecState::Running
                }
            }
            Ok(_) => ExecState::Running,
            Err(_) => ExecState::Failed,
        };
        r
    }

    /// A producer at width 1, one claim at a time on the leader (a serial source: one `ALL` claim). `Suspended`: the
    /// sink said stop. The caller ends the pipeline with `end_claims`.
    pub fn run_claim(&mut self, exec: &mut Exec, binding: &mut Binding<'_>, claim: MorselRange) -> Result<Step> {
        self.claim_at(exec, binding, claim, false)
    }

    /// The claim a `BuildWait` stopped, re-entered at its row after the lazy build ran.
    pub fn resume_claim(&mut self, exec: &mut Exec, binding: &mut Binding<'_>, claim: MorselRange) -> Result<Step> {
        self.claim_at(exec, binding, claim, true)
    }

    fn claim_at(&mut self, exec: &mut Exec, binding: &mut Binding<'_>, claim: MorselRange, resume: bool) -> Result<Step> {
        exec.resume_next = false;
        assert!(matches!(exec.state, ExecState::Ready | ExecState::Running), "run on a {:?} exec", exec.state);
        assert!(core::ptr::eq(exec.binding_id, binding as *const Binding<'_> as *const ()), "run with a binding other than start's");
        let p = exec.next_pipeline;
        exec.calls += 1;
        // a claim after the run's first opens the pipeline again but is no new EXPLAIN ANALYZE loop
        let later = exec.node.is_opened(p) && !resume;
        // a revoke asked since the last claim gives back the finished sorts no reader has begun, before this
        // pipeline's open reads the regions it consumes
        if let Err(e) = exec.node.give_back_sorts() {
            exec.state = ExecState::Failed;
            return Err(e);
        }
        if !exec.node.is_opened(p) {
            let split = exec.node.share(p, exec.grant(), 1);
            if let Err(e) = exec.node.open_pipeline(p, split.breaker, split.images.bytes) {
                exec.state = ExecState::Failed;
                return Err(e);
            }
            exec.node.mark_opened(p);
            crate::ahead_trace::first_run(exec.node.program(), p); // construct C2 (b)
        }
        // a revoke asked since the leader's last service cuts the region this claim fills
        exec.node.revoke_home();
        exec.node.later_claim = later;
        let (this, xp, bp): (*mut Entry, *mut Exec, *mut Binding<'_>) = (self, exec, binding);
        let called = raw::call_claim_published(this, xp, bp, p, claim, resume);
        let r = called.and_then(|ret| {
            if gravity_abi::ctx::abort_set(binding.abort_flag) {
                return Err(Error::Cancelled);
            }
            match ret {
                Ret::Done => Ok(Step::Done),
                Ret::Suspended { out_full } => Ok(Step::Suspended { out_full }),
                Ret::BuildWait { consumed } => lazy_build(exec.node.program(), p, consumed).map(|b| Step::BuildWait { pipeline: b }),
                // lowerv4 marks.rs refuses a rechecking producer by name
                Ret::Recheck { site } => {
                    self.recheck_pipeline = p;
                    self.recheck_instr = exec.node.instr_ptr();
                    self.recheck_lane = exec.node.lane_depth();
                    Err(Error::Recheck(site))
                }
            }
        });
        exec.state = match &r {
            Ok(_) => ExecState::Running,
            Err(_) => ExecState::Failed,
        };
        r
    }

    /// Steps past a lazy build and its producers (`Pipeline::lazy_for`: PostgreSQL's outer-first hash join fetches the
    /// outer's first row before it builds). The build's slot opens zeroed and pending, so that its probe opens over
    /// it; it runs only when that probe stops with `BuildWait`. `true`: stepped past.
    pub fn skip_lazy(&mut self, exec: &mut Exec) -> Result<bool> {
        let p = exec.next_pipeline;
        let program = exec.node.program();
        let Some(q) = program.pipelines.get(p).and_then(|x| usize::try_from(x.lazy_for).ok()) else { return Ok(false) };
        if program.pipelines[p].produces().is_some_and(|s| program.producer_of_slot(q, s) == Some(p)) {
            let split = exec.node.share(p, exec.grant(), 1);
            if let Err(e) = exec.node.open_pending(p, split.breaker, split.images.bytes) {
                exec.state = ExecState::Failed;
                return Err(e);
            }
        }
        exec.next_pipeline += 1;
        exec.state = ExecState::Running;
        Ok(true)
    }

    /// Pipeline `q` (the next one) stopped on `BuildWait` for lazy build `b`: `q`'s attachment is held, `b` runs out
    /// of order by the caller's producer arm, then `q` is re-attached (the build's region read after its grows) for
    /// the caller's resume. The producers fed into `b` run first, in program order, each but once unless reset since;
    /// a lazy build of theirs waits in turn. A failed or cancelled build releases `q`'s holds and fails the execution.
    pub fn build_wait(&mut self, exec: &mut Exec, binding: &mut Binding<'_>, b: usize, run: &mut dyn FnMut(&mut Entry, &mut Exec, &mut Binding<'_>, usize) -> Result<()>) -> Result<()> {
        let q = exec.next_pipeline;
        // a later reader may wait on it too (`lazy_build`)
        let q0 = exec.node.program().pipelines[b].lazy_for as usize;
        debug_assert!(q0 <= q, "a build wait for a later pipeline's lazy build");
        let program = exec.node.program().clone();
        let _demand = crate::ahead_trace::demand(crate::ahead_trace::Origin::BuildWait, &program, b);
        let r = self.out_of_order(exec, binding, b + 1, &mut (0..q).filter(|&p| fed_lazy(&program, p, b, q0)), &mut |e, x, bd, p| if p != b && x.fed_before(p) { Ok(()) } else { run(e, x, bd, p) });
        match r {
            Ok(()) => {
                exec.node.built_pending(b);
                exec.state = ExecState::Running;
                exec.resume_next = true;
                Ok(())
            }
            Err(e) => {
                exec.node.release_hosts();
                exec.state = ExecState::Failed;
                Err(e)
            }
        }
    }

    /// Holds the next pipeline `q`, runs each of `pipelines` by the caller's producer arm, a cancel checked after
    /// each, then re-attaches `q`, Ok or Err. The run has a hosted lane of its own; `q` is its owner
    /// (`Exec::nest_owner`). A pipeline a hold passed is stepped past, none at `end` or later.
    fn out_of_order(&mut self, exec: &mut Exec, binding: &mut Binding<'_>, end: usize, pipelines: &mut dyn Iterator<Item = usize>, run: &mut dyn FnMut(&mut Entry, &mut Exec, &mut Binding<'_>, usize) -> Result<()>) -> Result<()> {
        let q = exec.next_pipeline;
        // so that the outer row's pending results stay whole
        let outer = exec.node.nested_lane()?;
        let h = exec.node.is_opened(q).then(|| exec.node.hold(q));
        exec.state = ExecState::Running;
        let owner = core::mem::replace(&mut exec.nest_owner, q);
        let end = core::mem::replace(&mut exec.nest_end, end);
        let mut r = Ok(());
        let mut passed = 0;
        for p in pipelines {
            if p < passed {
                continue;
            }
            exec.next_pipeline = p;
            r = run(self, exec, binding, p).and_then(|()| if gravity_abi::ctx::abort_set(binding.abort_flag) { Err(Error::Cancelled) } else { Ok(()) });
            if r.is_err() {
                break;
            }
            if exec.next_pipeline > p + 1 {
                passed = exec.next_pipeline;
            }
        }
        (exec.nest_owner, exec.nest_end) = (owner, end);
        if let Some(h) = h {
            let back = exec.node.reattach(q, h);
            r = r.and(back);
        }
        exec.node.outer_lane(outer);
        exec.next_pipeline = q;
        r
    }

    /// An Init's `members` run nested inside the leader's call of `q`, which is still on the stack: `out_of_order`
    /// with what `hold` does not keep saved around it (the call's flags and out cap, its rows in the out block, the
    /// execution's resume and state), and the node's nested count up, so that a member's stopped claim releases no pin
    /// `q`'s row still reads. An error is `q`'s host's to raise. Each member's slot is one no other pipeline holds, so
    /// its opens and frees touch nothing `q` reads.
    pub fn run_nested(&mut self, exec: &mut Exec, binding: &mut Binding<'_>, members: &[u16], run: &mut dyn FnMut(&mut Entry, &mut Exec, &mut Binding<'_>, usize) -> Result<()>) -> Result<()> {
        // an Init's members run once per execution: a lazy build of a member probe opens pending before it
        let _demand = crate::ahead_trace::demand(crate::ahead_trace::Origin::Nested, exec.node.program(), members.last().map_or(usize::MAX, |&m| m as usize));
        let ahead = exec.node.ahead;
        if members.last().is_some_and(|&m| usize::from(m) > exec.next_pipeline) {
            exec.node.ahead = ahead.min(exec.next_pipeline);
        }
        let r = self.run_nested_with(exec, binding, members, Some(&|p: &Program, m: u16| u16::try_from(p.pipelines[m as usize].lazy_for).ok().filter(|q| members.contains(q))), run);
        exec.node.ahead = ahead;
        r
    }

    /// `lazy_of`: the member probe a member is the lazy build of.
    fn run_nested_with(&mut self, exec: &mut Exec, binding: &mut Binding<'_>, members: &[u16], lazy_of: Option<&dyn Fn(&Program, u16) -> Option<u16>>, run: &mut dyn FnMut(&mut Entry, &mut Exec, &mut Binding<'_>, usize) -> Result<()>) -> Result<()> {
        exec.node.rerun_without_reset(members)?;
        // a member that is a member probe's lazy build, or fed into it, runs only at the probe's first row:
        // PostgreSQL's rescan of a LEFT / ANTI hash join fetches the outer's first row before it builds, every time.
        // Its slot is pending before the probe opens the Arc is cloned (two atomic counts per nested run) only when a
        // member is a lazy build here
        let lazy_in = |p: &Program, m: u16| lazy_of.is_some_and(|f| f(p, m).is_some());
        let program = (lazy_of.is_some() && members.iter().any(|&m| lazy_in(exec.node.program(), m))).then(|| exec.node.program().clone());
        let lazy = |m: &u16| program.as_deref().is_some_and(|p| lazy_in(p, *m));
        if let Some(program) = program.as_deref() {
            for &b in members.iter().filter(|&m| lazy_in(program, *m)) {
                let Some(q) = lazy_of.and_then(|f| f(program, b)) else { continue };
                let (b, q) = (b as usize, q as usize);
                if program.pipelines[b].produces().is_some_and(|s| program.producer_of_slot(q, s) == Some(b)) {
                    let split = exec.node.share(b, exec.grant(), 1);
                    exec.node.open_pending(b, split.breaker, split.images.bytes)?;
                }
            }
        }
        let (nest, resume_next, state) = (exec.node.nest(), exec.resume_next, exec.state);
        let rows = OutRows::hold(exec);
        let r = self.out_of_order(exec, binding, end_of(members), &mut members.iter().filter(|&m| !lazy(m)).map(|&m| m as usize), run);
        let back = rows.put_back(exec);
        exec.node.unnest(nest);
        (exec.resume_next, exec.state) = (resume_next, state);
        r.and(back)
    }

    /// An Init's `members` run ahead of the next pipeline `q`, its reader: `q` is not opened and no call is on the
    /// stack, so they run as any producer does, at their widths. A cancel is checked after each; `q` is next again
    /// after it, Ok or Err.
    pub fn run_ahead(&mut self, exec: &mut Exec, binding: &mut Binding<'_>, members: &[u16], run: &mut dyn FnMut(&mut Entry, &mut Exec, &mut Binding<'_>, usize) -> Result<()>) -> Result<()> {
        let q = exec.next_pipeline;
        if exec.node.is_opened(q) {
            return Err(Error::Refused(format!("gravity: Bug: an Init run ahead of pipeline {q}, already opened (D1035 step 2)").into())); // alloc: Cold
        }
        exec.node.rerun_without_reset(members)?;
        let (resume_next, state) = (exec.resume_next, exec.state);
        exec.state = ExecState::Running;
        let _ahead = crate::ahead_trace::scope(crate::ahead_trace::Origin::Ahead);
        let end = core::mem::replace(&mut exec.nest_end, end_of(members));
        let mut r = Ok(());
        let mut passed = 0;
        for &m in members {
            // a build a hold passed with its feeders
            if (m as usize) < passed {
                continue;
            }
            exec.next_pipeline = m as usize;
            r = run(self, exec, binding, m as usize).and_then(|()| if gravity_abi::ctx::abort_set(binding.abort_flag) { Err(Error::Cancelled) } else { Ok(()) });
            if r.is_err() {
                break;
            }
            passed = exec.next_pipeline;
        }
        exec.nest_end = end;
        exec.next_pipeline = q;
        (exec.resume_next, exec.state) = (resume_next, state);
        r
    }

    /// `members` of one runner the program declares run again, nested as by `run_nested`: each kept slot is reset in
    /// place first (its region, life and grant kept), so that the member's open adopts it. Members the program does
    /// not declare, or of two runners, are a Bug by name before anything is reset.
    pub fn rerun_nested(&mut self, exec: &mut Exec, binding: &mut Binding<'_>, members: &[u16], run: &mut dyn FnMut(&mut Entry, &mut Exec, &mut Binding<'_>, usize) -> Result<()>) -> Result<()> {
        self.rerun_nested_as(exec, binding, members, false, run)
    }

    /// `rerun_nested` of a set whose kept members fill again (an enclosing owner changed a param their fill reads, as
    /// ExecReScanAgg rebuilds a kept table): their slots are reset too.
    pub fn refill_nested(&mut self, exec: &mut Exec, binding: &mut Binding<'_>, members: &[u16], run: &mut dyn FnMut(&mut Entry, &mut Exec, &mut Binding<'_>, usize) -> Result<()>) -> Result<()> {
        self.rerun_nested_as(exec, binding, members, true, run)
    }

    fn rerun_nested_as(&mut self, exec: &mut Exec, binding: &mut Binding<'_>, members: &[u16], refill: bool, run: &mut dyn FnMut(&mut Entry, &mut Exec, &mut Binding<'_>, usize) -> Result<()>) -> Result<()> {
        let needs = match exec.node.program().v4.as_deref().and_then(|d| d.lifetimes.run_of(members)) {
            Some(needs) => needs,
            None if members.is_empty() => gravity_program::lifetime::RunNeeds::default(),
            None => return Err(Error::Refused(format!("gravity: Bug: a run again of pipelines {members:?} the program's lifetimes do not declare as one runner's (gravity_program lifetime)").into())), // alloc: Cold
        };
        // the set's last pins are unpinned, this run's kept past the owner's reattach
        let keep = exec.node.rerun_keep_begin(members.first().copied().unwrap_or(u16::MAX), if refill { members } else { &[] });
        for &m in members {
            let kept = |p: &Program| p.v4.as_deref().and_then(|d| d.lifetimes.member(m)).is_some_and(|x| x.life == gravity_program::lifetime::RunLife::FirstRun);
            let (product, kept) = (exec.node.program().pipelines.get(m as usize).map(|x| x.produces()), needs.kept && kept(exec.node.program()));
            match product {
                // a member PostgreSQL keeps is reset only before a run produced it; after that its open over the live
                // slot refuses by name, unless the run refills it
                Some(Some(slot)) if kept && !refill && !exec.node.is_rerun_unrun(slot) => {}
                // each run resets every member's slot here. A lazy build's feeder steps past with its build, its slot
                // unkept: it has to be reopened, or its next claim runs over the region the waiting probe's pipeline
                // pointed at
                Some(Some(slot)) => {
                    exec.node.keep_member(slot);
                    exec.node.reset_in_place(slot);
                }
                // an InitPlan's cell end produces no slot: it opens again as a slot's producers do
                Some(None) => exec.node.reopen(m as usize),
                None => {}
            }
            // an empty build's mask is that run's (PostgreSQL skips the outer of an empty build per rescan), never the
            // statement's
            exec.runs_again(m as usize);
            exec.node.keep_stores(m as usize);
        }
        // an error an earlier call held for a member's region, reset above, is dropped
        exec.node.spill.call_begin(&|b| members.iter().any(|&m| m as usize == b));
        let lazy_of = |p: &Program, m: u16| p.v4.as_deref().and_then(|d| d.lifetimes.member(m)).and_then(|x| x.lazy_probe()).filter(|q| members.contains(q));
        let _demand = crate::ahead_trace::demand(crate::ahead_trace::Origin::Rerun, exec.node.program(), members.last().map_or(usize::MAX, |&m| m as usize));
        let r = self.run_nested_with(exec, binding, members, needs.lazy.then_some(&lazy_of as &dyn Fn(&Program, u16) -> Option<u16>), run);
        exec.node.spill.call_end();
        exec.node.rerun_keep_end(keep);
        exec.node.rerun_done(members);
        r
    }

    /// A pulled set's `members` run on, nested inside the reader's call: each producer not yet run runs whole, once
    /// per execution; the last member, the pulled pipeline, is called on the leader until it stops (`Step::Suspended`)
    /// or ends. A stop parks its call and the next pull resumes it; its end is sticky. After an error every later pull
    /// is that error where a build holds it, else one by name; a cancel drops the call. The slot is live, zeroed, at
    /// the reader's open and adopted by the first pull; its end runs no merge finish.
    pub fn pull_nested(&mut self, exec: &mut Exec, binding: &mut Binding<'_>, members: &[u16], run: &mut dyn FnMut(&mut Entry, &mut Exec, &mut Binding<'_>, usize) -> Result<()>) -> Result<Pulled> {
        let Some((&last, producers)) = members.split_last() else { return Err(Error::Refused("gravity: Bug: a pull of no member (M8 RT-2f)".into())) };
        if exec.node.program().pipelines.get(last as usize).is_none_or(|x| crate::pull::is_emit(exec.node.program(), last as usize) || x.produces().is_none()) {
            return Err(Error::Refused(format!("gravity: Bug: pulled pipeline {last} does not end in a breaker (its store; M8 RT-2f)").into())); // alloc: Cold
        }
        match exec.node.pull_phase(last) {
            1 => return Ok(Pulled::Done),
            2 => return Err(exec.node.spill.raise_held().unwrap_or_else(|| Error::Refused(format!("gravity: a pulled set (pipeline {last}) read again after its error (M8 RT-2f)").into()))), // alloc: Cold
            _ => {}
        }
        // a data-modifying CTE's writer binds at its set's first pull (fireBSTriggers at its ModifyTable's first call)
        // and queues its AFTER STATEMENT events once the set ran to its end
        exec.node.bind_at(&binding.as_ref(), last)?;
        let (nest, resume_next, state) = (exec.node.nest(), exec.resume_next, exec.state);
        let rows = OutRows::hold(exec);
        let q = exec.next_pipeline;
        let _demand = crate::ahead_trace::demand(crate::ahead_trace::Origin::Pull, exec.node.program(), last as usize);
        let r = match exec.node.nested_lane() {
            Err(e) => Err(e),
            Ok(outer) => {
                let h = exec.node.is_opened(q).then(|| exec.node.hold(q));
                exec.state = ExecState::Running;
                let program = exec.node.program().clone();
                let lazy = |m: u16| u16::try_from(program.pipelines[m as usize].lazy_for).is_ok_and(|q| members.contains(&q));
                let end = core::mem::replace(&mut exec.nest_end, last as usize);
                let mut passed = 0;
                let mut r: Result<Pulled> = 'pull: {
                    for &m in producers {
                        if exec.node.pull_ran(last, m) {
                            continue;
                        }
                        // a build a hold passed with its feeders
                        if (m as usize) < passed {
                            exec.node.mark_pull_ran(last, m);
                            continue;
                        }
                        // runs only at the probe's first row, as in `run_nested`: a hash join under a CTE Scan builds
                        // only when its outer has a row
                        if lazy(m) {
                            let q = program.pipelines[m as usize].lazy_for as usize;
                            if program.pipelines[m as usize].produces().is_some_and(|s| program.producer_of_slot(q, s) == Some(m as usize)) {
                                let split = exec.node.share(m as usize, exec.grant(), 1);
                                if let Err(e) = exec.node.open_pending(m as usize, split.breaker, split.images.bytes) {
                                    break 'pull Err(e);
                                }
                            }
                            exec.node.mark_pull_ran(last, m);
                            continue;
                        }
                        exec.next_pipeline = m as usize;
                        if let Err(e) = run(self, exec, binding, m as usize) {
                            crate::note_ahead(exec.node.program(), m as usize, &e);
                            break 'pull Err(e);
                        }
                        if gravity_abi::ctx::abort_set(binding.abort_flag) {
                            break 'pull Err(Error::Cancelled);
                        }
                        passed = exec.next_pipeline;
                        exec.node.mark_pull_ran(last, m);
                        exec.state = ExecState::Running;
                    }
                    exec.next_pipeline = last as usize;
                    exec.resume_next = match exec.node.unpark_pull(last) {
                        Ok(parked) => parked,
                        Err(e) => break 'pull Err(e),
                    };
                    let out_rows = exec.node.program().layout.out_rows;
                    let mut call = Call::batch(out_rows);
                    loop {
                        match self.run_pipeline(exec, binding, call) {
                            Ok(Step::Done) => break Ok(Pulled::Done),
                            Ok(Step::Suspended { .. }) => {
                                exec.node.park_pull(last);
                                break Ok(Pulled::Stopped);
                            }
                            // the probe's first row reached its lazy build: the build runs, the call resumes at its
                            // row
                            Ok(Step::BuildWait { pipeline }) => match self.build_wait(exec, binding, pipeline, run) {
                                Ok(()) => call = Call::resume(out_rows),
                                Err(e) => {
                                    crate::note_ahead(exec.node.program(), pipeline, &e);
                                    break Err(e);
                                }
                            },
                            Ok(s) => break Err(Error::Refused(format!("gravity: Bug: pulled pipeline {last} stopped with {s:?} (M8 RT-2f)").into())), // alloc: Cold
                            Err(e) => {
                                crate::note_ahead(exec.node.program(), last as usize, &e);
                                break Err(e);
                            }
                        }
                    }
                };
                exec.nest_end = end;
                match &r {
                    Ok(Pulled::Done) => exec.node.pull_over(last, true),
                    Ok(Pulled::Stopped) => {}
                    Err(_) => exec.node.pull_over(last, false),
                }
                if let Some(h) = h {
                    // a parked member's scratch and pins are kept past the reader (a re-arm unpins them)
                    let back = exec.node.reattach_pull(q, h, matches!(r, Ok(Pulled::Stopped)), last);
                    r = r.and_then(|pulled| back.map(|()| pulled));
                }
                exec.node.outer_lane(outer);
                r
            }
        };
        let back = rows.put_back(exec);
        exec.node.unnest(nest);
        exec.next_pipeline = q;
        (exec.resume_next, exec.state) = (resume_next, state);
        let r = r.and_then(|p| back.map(|()| p));
        match r {
            Ok(Pulled::Done) => exec.node.end_at(last).map(|()| Pulled::Done),
            r => r,
        }
    }

    /// A pulled set re-armed by the run of a rerun set holding it (ExecReScanCteScan: tuplestore_clear, the plan run
    /// again at the next read): a parked call is dropped, the producers that ran count as not run, every kept slot is
    /// reset in place. Its store's words are the owner run's.
    pub fn rearm_pulled(&mut self, exec: &mut Exec, members: &[u16]) -> Result<()> {
        let Some(&last) = members.last() else { return Ok(()) };
        exec.node.pull_rearm(last, members);
        // a recursive union's term, pulled again from its start as ExecRecursiveUnion rescans it
        exec.node.count_scan(last as usize);
        for &m in members {
            if let Some(Some(slot)) = exec.node.program().pipelines.get(m as usize).map(|x| x.produces()) {
                exec.node.reset_in_place(slot);
            }
            exec.runs_again(m as usize);
        }
        Ok(())
    }

    /// The next pipeline is a rerun set's member owned by `owner`, the pipeline that calls `m8_rerun`: stepped past
    /// unopened, its slot kept for the statement and opened zeroed now when `owner` reads it. `rerun_nested` runs it,
    /// or nothing does.
    pub fn skip_rerun(&mut self, exec: &mut Exec, owner: usize) -> Result<()> {
        self.skip_kept(exec, &[owner], true)
    }

    /// The slots the emits read stay live for the statement, so that `rewind_emit` reads them again.
    pub fn keep_for_rewind(&mut self, exec: &mut Exec) {
        for p in rewound_emits(exec.node.program()) {
            exec.node.keep_consumed(p);
        }
    }

    /// The emits run again from their first row over what the pipelines before them filled, as PostgreSQL's rescan
    /// from the top re-reads a Sort's kept rows; an Append's streamed arms too, in arm order. They are the program's
    /// last pipelines, so no fill runs again. The marks of arms an exec pruning removed are the runner's to set again.
    pub fn rewind_emit(&mut self, exec: &mut Exec) -> Result<()> {
        let program = exec.node.program();
        let emits = rewound_emits(program);
        if emits.is_empty() || (0..emits.start).any(|q| crate::pull::is_emit(program, q)) {
            return Err(Error::Refused("gravity: Bug: a rewind of emits that are not the program's last pipelines (D2701)".into()));
        }
        exec.node.release_hosts();
        for p in emits.clone() {
            exec.node.reopen(p);
            exec.unmask(p);
        }
        exec.next_pipeline = emits.start;
        exec.resume_next = false;
        exec.state = ExecState::Running;
        Ok(())
    }

    /// The next pipeline is a pulled set's last member (a CTE's plan): stepped past, its slot kept for the statement
    /// and opened zeroed now for its `readers` (they share one tuplestore, each pulling before it reads), who alone
    /// may open over it before its first pull.
    pub fn skip_pulled(&mut self, exec: &mut Exec, readers: &[usize]) -> Result<()> {
        self.skip_kept(exec, readers, false)
    }

    /// The next pipeline is a CTE's plan a rerun set of `owner` re-arms: stepped past, its store kept (each re-arm
    /// resets it in place) and opened zeroed now for the owner and every reader, who may open over it before the next
    /// pull fills it.
    pub fn skip_rearmed(&mut self, exec: &mut Exec, owner: usize, readers: &[usize]) -> Result<()> {
        let owners: Vec<usize> = core::iter::once(owner).chain(readers.iter().copied()).collect(); // alloc: Exec
        self.skip_kept(exec, &owners, true)
    }

    /// An Init whose members run ahead of their place: `skip` steps past `p`, a rerun set's member before them, now;
    /// the runner steps past it at its own place with nothing to do.
    pub fn step_early(&mut self, exec: &mut Exec, p: usize, skip: impl FnOnce(&mut Entry, &mut Exec) -> Result<()>) -> Result<()> {
        if exec.early.contains(&(p as u16)) {
            return Ok(());
        }
        let (next, state) = (core::mem::replace(&mut exec.next_pipeline, p), exec.state);
        skip(self, exec)?;
        (exec.next_pipeline, exec.state) = (next, state);
        exec.early.push(p as u16); // alloc: Exec
        Ok(())
    }

    fn skip_kept(&mut self, exec: &mut Exec, owners: &[usize], every: bool) -> Result<()> {
        let p = exec.next_pipeline;
        if exec.early.contains(&(p as u16)) {
            exec.next_pipeline += 1;
            exec.state = ExecState::Running;
            return Ok(());
        }
        let split = exec.node.share(p, exec.grant(), 1);
        if let Err(e) = exec.node.defer_rerun(p, owners, every, split.breaker, split.images.bytes) {
            exec.state = ExecState::Failed;
            return Err(e);
        }
        exec.next_pipeline += 1;
        exec.state = ExecState::Running;
        Ok(())
    }

    /// The next pipeline is an Init's member: stepped past unopened; `run_nested` runs it at the first read, or
    /// nothing does.
    pub fn skip_deferred(&mut self, exec: &mut Exec) {
        exec.node.defer(exec.next_pipeline);
        exec.next_pipeline += 1;
        exec.state = ExecState::Running;
    }

    /// The owner fold at width 1: the leader's own phase-1 table and its spill file folded a partition at a time into
    /// a region of the leader's arena sized from the records it holds (never below the shape's floor); the slot region
    /// carries a one-owner header pointing at it.
    pub fn own_single(&mut self, exec: &mut Exec, merge: &dyn Merge, pbits: u8) -> Result<()> {
        let p = exec.next_pipeline;
        self.own_single_of(exec, p, merge, pbits)
    }

    /// A site-less producer's `run_pipeline` has already advanced past it on `Done`.
    pub fn own_single_of(&mut self, exec: &mut Exec, p: usize, merge: &dyn Merge, pbits: u8) -> Result<()> {
        let Some(slot) = exec.node.program().pipelines[p].produces() else { return Ok(()) };
        // once the stream spilled, its files are at its partition count; a run's last arm may hold an empty, unlaid
        // region whose own rule differs
        let pbits = match exec.node.run_stream_bits(p) {
            0 => pbits,
            b => b,
        };
        // a pipeline no claim reached opens its slot here: the one-owner header needs the region, and the consumer
        // then reads an Owned region of zero records
        Self::open_unclaimed(exec, p)?;
        // a two-round owner at its floor spills round 2 into the one owner's file
        exec.node.spill.provision(1);
        // a spilled group past the statement's room, read by a refilling emit, folds one batch of its partitions at a
        // time (mem/batch.rs)
        if Self::own_batched_of(exec, p, merge, slot, pbits)? {
            return Ok(());
        }
        let (src, src_len) = {
            let r = exec.node.slot_region(slot);
            (r.as_ptr() as *const u8, r.len())
        };
        let partial = Partial { ordinal: 0, bytes: raw::slot_bytes(src, src_len), rows_processed: 0 };
        let ctx = exec.node.ctx();
        // a two-pass form's second pass runs over site 1
        let site = raw::site_of(ctx, exec.node.program().pipelines[p].driving_site.max(0) as usize);
        // the parts this source published as resident runs, after the files
        let runs = usize::try_from(exec.node.program().pipelines[p].driving_site).ok().and_then(|i| raw::source_of(ctx, i)).and_then(|s| s.owner_input(pbits));
        // one array, filled in place: a rescanned owner phase built two of 66 entries each
        let mut files: [&dyn crate::SpillFile; 66] = [&crate::section::NO_FILE; 66];
        let mut nf = 0usize;
        for f in exec.node.spill.stream(slot).files.iter().flatten().map(|f| f.as_ref()).chain(runs) {
            if nf < files.len() {
                files[nf] = f;
                nf += 1;
            }
        }
        let gate = || exec.node.owner_refuses(Some(slot));
        let region = crate::section::own_all(merge, ctx, &exec.node.spill, Some(slot), &[partial], &files[..nf], site, pbits, &mut [], &gate, exec.node.owner_give_floor())?;
        crate::section::owned_header(exec.node.slot_region(slot), region)?;
        exec.node.give_folded(slot);
        Ok(())
    }

    /// When producer `p`'s slot takes it, the leader's phase-1 table is scattered to the slot's files, then the first
    /// batch folded. `false`: the one owner folds every partition.
    fn own_batched_of(exec: &mut Exec, p: usize, merge: &dyn Merge, slot: u8, pbits: u8) -> Result<bool> {
        let node = &mut exec.node;
        let ctx = node.ctx();
        let driving = node.program().pipelines[p].driving_site;
        // a run's last arm folds every arm's records; a source's own runs are read in place
        if node.in_arm_run(p) || usize::try_from(driving).ok().and_then(|i| raw::source_of(ctx, i)).is_some_and(|s| s.has_owner_input()) {
            return Ok(false);
        }
        let room = crate::mem::batch::room(ctx);
        let fold = {
            let r = node.slot_region(slot);
            let partial = Partial { ordinal: 0, bytes: raw::slot_bytes(r.as_ptr(), r.len()), rows_processed: 0 };
            let (held, rec) = crate::mem::batch::held_of(&[partial], node.spill.stream(slot));
            crate::mem::batch::fold_for(node.program(), p, slot, node.spill.stream(slot), merge, &[partial], held, rec, room, 0, &mut || crate::section::kept_run(merge))
        };
        let Some(fold) = fold else { return Ok(false) };
        node.spill_leader(p)?;
        let pbits = match node.spill.stream(slot).bits0() {
            0 => pbits,
            b => b,
        };
        let site = (!node.program().sites.is_empty()).then_some(driving.max(0) as usize);
        let leader = raw::slot_bytes_mut(node.slot_region(slot));
        let budget = crate::mem::batch::budget(ctx, node.program(), p);
        let spill: *mut crate::mem::spill::SpillTable = &mut *node.spill;
        crate::mem::batch::lay(ctx, spill, slot, fold, pbits, budget, leader, site)?;
        Ok(true)
    }

    /// The leader's partial does not fit its consumer's table (the merge's `finish` refused): scattered whole into its
    /// file, as a section does; the seal then finds the region empty.
    pub fn spill_leader_partial(&mut self, exec: &mut Exec) -> Result<u64> {
        let p = exec.next_pipeline;
        self.spill_leader_partial_of(exec, p)
    }

    pub fn spill_leader_partial_of(&mut self, exec: &mut Exec, p: usize) -> Result<u64> {
        exec.node.spill_leader(p)
    }

    /// Whether the running recheck's epq probe builds first, as PostgreSQL's join does once a recheck of the statement
    /// set its hj_OuterNotEmpty: an error of a `recheck_hold_epq` build is then the recheck's at once.
    pub fn rerun_seen(&self) -> bool {
        self.rerun_seen
    }

    /// Pipeline `p` failed with `e`. PostgreSQL's outer-first hash join never runs its build when the outer is empty:
    /// a statement's error (never a cancel, a recheck or a bad return) whose merge takes it is held for the consumer's
    /// raise, the pipeline passes as done: `Ok(())`. Otherwise `Err(e)`: so too for a lazy build (`waited`), but not
    /// for a held run's fill (exec ops/sort/held.rs).
    pub fn defer_failed(&mut self, exec: &mut Exec, binding: &mut Binding<'_>, merge: &dyn Merge, p: usize, e: Error) -> Result<()> {
        crate::note_unsupported(Some(p), &e, false);
        crate::note_ahead(exec.node.program(), p, &e);
        if !crate::mem::spill::holdable(&e) || exec.next_pipeline != p {
            return Err(e);
        }
        let Some(slot) = exec.node.program().pipelines[p].produces() else { return Err(e) };
        if exec.node.slot_region(slot).is_empty() || Self::waited(exec, merge, slot) {
            return Err(e);
        }
        if !matches!(merge.defer_error(&mut exec.node.leader_state(slot, binding.sink)), Ok(true)) {
            return Err(e);
        }
        Self::hold_and_pass(exec, p, p, p, e);
        Ok(())
    }

    /// Pipeline `p` failed with `e` and its rows reach only a later build `b` whose merge defers: PostgreSQL runs that
    /// build, and so its feeders, only once a row reaches the probe. The error is held as the build's own, `p..=b`
    /// pass unrun and `b`'s region alone opens failed (`open_held`). `Err(e)` when no such build takes it; never for a
    /// lazy build or one a nested run does not run itself. The walk passes an out-of-order run's owner by: it reads
    /// none of its members' rows. Limit: at width >= 2 with several raising rows the error held is the first
    /// participant's, not necessarily the one a serial scan meets first; its SQLSTATE is the same.
    pub fn defer_fed<'m>(&mut self, exec: &mut Exec, binding: &mut Binding<'_>, merge_for: &dyn Fn(usize) -> &'m dyn Merge, p: usize, e: Error) -> Result<()> {
        crate::note_ahead(exec.node.program(), p, &e);
        let n = exec.node.program().pipelines.len();
        if !crate::mem::spill::holdable(&e) || exec.next_pipeline != p {
            return Err(e);
        }
        // the last pipeline that reads the slot `y` produces before its next producer, the run's owner apart
        let owner = exec.nest_owner;
        let last = |y: usize| {
            let program = exec.node.program();
            match program.pipelines[y].produces() {
                Some(s) if owner != NO_OWNER => (y + 1..n).filter(|&c| c != owner && program.pipelines[c].consumes.contains(&s) && program.producer_of_slot(c, s) == Some(y)).last().unwrap_or(y),
                _ => program.last_consumer(y),
            }
        };
        // the first deferring merge down `p`'s last consumers; every pipeline from `p` to it is read by it at the
        // latest
        let mut x = p;
        let b = loop {
            let c = last(x);
            if c <= x || c >= n.min(exec.nest_end) || exec.node.program().pipelines[c].produces().is_none() {
                return Err(e);
            }
            if merge_for(c).defers() {
                break c;
            }
            x = c;
        };
        if (p..b).any(|y| last(y) > b) {
            return Err(e);
        }
        let Some(slot) = exec.node.program().pipelines[b].produces() else { return Err(e) };
        if Self::waited(exec, merge_for(b), slot) {
            return Err(e);
        }
        // the slots whose last reader is one of `p..b` free before `b` opens its own, which may reuse one's number
        for y in p..b {
            exec.node.free_after(y);
        }
        exec.next_pipeline = b;
        Self::open_held(exec, b)?;
        if !matches!(merge_for(b).defer_error(&mut exec.node.leader_state(slot, binding.sink)), Ok(true)) {
            return Err(e);
        }
        Self::hold_and_pass(exec, p, b, b, e);
        Ok(())
    }

    /// Slot `slot`'s deferring build is a lazy one that has not run: it runs in its reader's `build_wait`, because a
    /// row reached that reader, where PostgreSQL's join builds and raises. Its probe takes no deferral, so a held
    /// error would never be raised. A held run's fill is not one: its reader raises at the record the fill stopped at.
    fn waited(exec: &Exec, merge: &dyn Merge, slot: u8) -> bool {
        merge.defers() && exec.node.is_pending(slot)
    }

    /// `e` (and the host's stashed error behind it) held for the consumer's raise, `p`'s open sites closed, pipelines
    /// `p..=b` passed as done (`free_after` from `freed` on: the caller ran it for those before).
    fn hold_and_pass(exec: &mut Exec, p: usize, b: usize, freed: usize, e: Error) {
        exec.node.spill.hold_for(crate::mem::spill::HeldError::take(e), b);
        // the sites left open mid-claim close, those of a set `p` pulled among them (a later open has to find them
        // clean), but never a site a held call keeps: closing the owner's from inside a nested rerun started its scan
        // over at every call (an endless statement)
        exec.node.ended_site_words(p);
        let last = b + 1 >= exec.node.program().pipelines.len();
        for y in p..=b {
            if y >= freed {
                exec.node.free_after(y);
            }
            exec.node.mark_opened(y);
        }
        exec.next_pipeline = b + 1;
        exec.state = if last { ExecState::Done } else { ExecState::Running };
    }

    /// After the last claim of a claim-driven pipeline: its remainder is sealed into the spill files when the
    /// execution spilled, its slots settled.
    pub fn end_claims(&mut self, exec: &mut Exec) -> Result<()> {
        let p = exec.next_pipeline;
        let last = p + 1 >= exec.node.program().pipelines.len();
        // no claim at all (an empty relation): the slot still opens, zeroed, so that its consumer finds an empty
        // partial
        Self::open_unclaimed(exec, p)?;
        if let Err(e) = exec.node.end_production(p) {
            exec.state = ExecState::Failed;
            return Err(e);
        }
        exec.node.ended_site_words(p);
        exec.node.free_after(p);
        exec.next_pipeline += 1;
        exec.state = if last { ExecState::Done } else { ExecState::Running };
        Ok(())
    }

    /// The next pipeline is a later arm of a run that ended at its first arm: stepped past with no open, finish or
    /// seal, which would write over the slot the first arm sealed. `true`: stepped past.
    pub fn skip_ended(&mut self, exec: &mut Exec) -> Result<bool> {
        let p = exec.next_pipeline;
        if !exec.node.arm_ended(p) {
            return Ok(false);
        }
        exec.node.ended_site_words(p);
        exec.node.free_after(p);
        exec.next_pipeline += 1;
        exec.state = if p + 1 >= exec.node.program().pipelines.len() { ExecState::Done } else { ExecState::Running };
        Ok(true)
    }

    /// Opens a width-1 producer's slot no claim reached before its merge's owner fold and finish: a finish that writes
    /// the leader's header has to write the region the consumer reads, not one `end_claims` would then open over.
    pub fn open_unclaimed_of(&mut self, exec: &mut Exec, p: usize) -> Result<()> {
        Self::open_unclaimed(exec, p)
    }

    /// Deferring build `b`, whose feeders pass unrun, opens its slot for the FAILED stamp alone: it never runs, so it
    /// binds none of the slots it consumes, of which a feeder after the failed one never opened its own.
    fn open_held(exec: &mut Exec, b: usize) -> Result<()> {
        if !exec.node.is_opened(b) {
            let split = exec.node.share(b, exec.grant(), 1);
            if let Err(e) = exec.node.open_produced(b, split.breaker, split.images.bytes) {
                exec.state = ExecState::Failed;
                return Err(e);
            }
            exec.node.mark_opened(b);
        }
        Ok(())
    }

    /// Zeroed, at the width-1 share, once.
    fn open_unclaimed(exec: &mut Exec, p: usize) -> Result<()> {
        if !exec.node.is_opened(p) {
            let split = exec.node.share(p, exec.grant(), 1);
            if let Err(e) = exec.node.open_pipeline(p, split.breaker, split.images.bytes) {
                exec.state = ExecState::Failed;
                return Err(e);
            }
            exec.node.mark_opened(p);
        }
        Ok(())
    }

    /// Of the pipeline in flight: the produced slot's region.
    pub fn leader_partial<'a>(&self, exec: &'a Exec) -> Partial<'a> {
        self.leader_partial_of(exec, exec.next_pipeline)
    }

    /// The owner fold's partition count for pipeline `p`'s single owner: a spilled stream's own, else the leader
    /// partial's; `None`: the merge does not partition and nothing spilled.
    pub fn owner_bits_of(&self, exec: &Exec, p: usize, merge: &dyn Merge) -> Option<u8> {
        match exec.node.run_stream_bits(p) {
            0 => merge.partition_bits(&[self.leader_partial_of(exec, p)]),
            b => Some(b),
        }
    }

    /// In bytes: its slot's phase-1 table's records and its stream's files'.
    pub fn owner_held_of(&self, exec: &Exec, p: usize) -> u64 {
        exec.node.program().pipelines[p].produces().map_or(0, |slot| exec.node.owner_held(slot))
    }

    pub fn leader_partial_of<'a>(&self, exec: &'a Exec, p: usize) -> Partial<'a> {
        let bytes = match exec.node.program().pipelines[p].produces() {
            Some(slot) => &*exec.node.slot_region(slot),
            None => &[],
        };
        Partial { ordinal: 0, bytes, rows_processed: 0 }
    }

    pub fn run_to_end(&mut self, exec: &mut Exec, binding: &mut Binding<'_>) -> Result<u64> {
        let cap = exec.node.program().layout.out_rows;
        let mut call = Call::batch(cap);
        loop {
            match self.run(exec, binding, call)? {
                Step::Done => return Ok(exec.calls),
                Step::Suspended { .. } => call = Call::resume(cap),
                Step::Recheck { site } => {
                    exec.state = ExecState::Failed;
                    return Err(Error::Recheck(site));
                }
                Step::BuildWait { pipeline } => {
                    exec.state = ExecState::Failed;
                    return Err(Error::BuildWait(pipeline));
                }
            }
        }
    }

    pub fn end(&mut self, exec: Exec, ok: bool) {
        if self.recheck_instr == exec.node.instr_ptr() {
            self.recheck_instr = core::ptr::null_mut();
        }
        if ok {
            self.stats.ended_ok += 1;
        } else {
            self.stats.ended_failed += 1;
        }
        exec.node.finish_feedback(ok);
        self.release(exec.key, exec.node);
    }

    /// EvalPlanQual: a second node of the key, every site substituted by the caller (the rechecked one with the newest
    /// version's position, the others held at theirs), one call under the same Binding parts (same snapshot). `Pass`
    /// when a row came out or a write happened; the second value is the rows the recheck node processed. `copies`: the
    /// stopped node's positions, whose COPY mark sites a recheck without producers flags `POS_COPY`.
    pub fn recheck(
        &mut self,
        key: Option<PlanKey>,
        program: &Arc<Program>,
        derive: &mut dyn Derive,
        binding: &Binding<'_>,
        substitute: &mut dyn FnMut(usize, &mut dyn Source),
        out: RowBuf<'_>,
        pending: Option<&mut Pending>,
        rerun: Option<Rerun<'_>>,
        copies: &[ScanPos],
    ) -> Result<(Recheck, u64)> {
        self.stats.rechecks += 1;
        let stopped_instr = core::mem::replace(&mut self.recheck_instr, core::ptr::null_mut());
        let mut node = self.acquire(key, program, derive)?;
        for i in 0..program.sites.len() {
            if let Some(s) = node.source_mut(i) {
                substitute(i, s);
            }
        }
        // a MERGE recheck's two rows come in the stopped pipeline's one call
        let out_cap = if pending.is_some() { 2 } else { 1 };
        let mut cap = Capture { out, got: false, pending };
        let mut b = Binding::new(binding.parts, &mut cap);
        let lane = core::mem::take(&mut self.recheck_lane);
        if let Err(e) = node.apply(&mut b).and_then(|()| node.recheck_lane(lane)) {
            self.release(key, node);
            return Err(e);
        }
        // the recheck node re-evaluates, it never locks again
        node.for_each_host(|h| {
            if let crate::node::HostRef::Locker(l) = h {
                l.epq(true);
            }
        });
        // a stop past producers (a write or lock over a join) reruns them first on this node
        let stopped = core::mem::take(&mut self.recheck_pipeline);
        let (mut node, called) = match program.pipelines[..stopped].iter().any(|p| p.produces().is_some()) {
            false => {
                // a COPY mark's scan in the stopped pipeline itself (a MERGE nest's VALUES outer) emits the stopped
                // row's stored datum alone
                node.set_copies(Some(copies));
                let called = node.call_pipeline(stopped, Call::batch(out_cap));
                node.set_copies(None);
                (node, called)
            }
            true => self.rerun(key, node, &mut b, stopped, rerun, out_cap),
        };
        node.for_each_host(|h| {
            if let crate::node::HostRef::Locker(l) = h {
                l.epq(false);
            }
        });
        let written = b.rows_processed;
        drop(b);
        if called.is_ok() {
            node.fold_recheck(stopped_instr);
        }
        let r = match called {
            Ok(Ret::Recheck { site }) => Err(Error::Recheck(site)),
            Ok(_) => Ok((if cap.got || written > 0 { Recheck::Pass } else { Recheck::Skip }, written)),
            Err(e) => Err(e),
        };
        self.release(key, node);
        r
    }

    /// The producers before the stopped pipeline, each run whole by the caller's `rerun`, then one call of the stopped
    /// pipeline; an emit before it (a sibling Append arm) is stepped over. Without `rerun` the recheck refuses: the
    /// stopped pipeline would probe an empty product.
    fn rerun(&mut self, key: Option<PlanKey>, node: Box<Node>, b: &mut Binding<'_>, stopped: usize, rerun: Option<Rerun<'_>>, out_cap: u32) -> (Box<Node>, Result<Ret>) {
        let Some(r) = rerun else { return (node, Err(Error::host("gravity: a recheck past producers without the runner's plan (D655)"))) };
        let _demand = crate::ahead_trace::scope(crate::ahead_trace::Origin::Recheck);
        let binding_id = b as *const Binding<'_> as *const ();
        let seen = stopped < 64 && self.epq_outer.as_ref().is_some_and(|(w, mask)| mask >> stopped & 1 != 0 && w.upgrade().is_some_and(|l| std::rc::Rc::ptr_eq(&l, &r.lease)));
        self.rerun_seen = seen;
        let lease = std::rc::Rc::downgrade(&r.lease);
        // released with the node: `release` clears it
        let mut node = node;
        node.set_stmt(&*r.lease);
        node.set_copies(Some(r.positions));
        let empty_past = past_words(node.program().pipelines.len());
        let mut exec = Exec { node, key, state: ExecState::Ready, calls: 0, next_pipeline: 0, binding_id, slot_salt: None, lease: r.lease, empty: 0, empty_by: Vec::new(), fed_empty: Vec::new(), empty_past, resume_next: false, nest_owner: NO_OWNER, nest_end: usize::MAX, early: Vec::new() }; // alloc: Exec
        let mut ran = Ok(());
        while exec.next_pipeline < stopped && ran.is_ok() {
            let q = exec.next_pipeline;
            if exec.node.program().pipelines[q].produces().is_none() {
                exec.next_pipeline += 1;
                continue;
            }
            // a producer only a COPY-marked subquery reads is never rerun (PostgreSQL never re-evaluates it): its slot
            // opens empty, and the consumer's copy entry hands the stopped row's stored record in. The slots it was
            // the last consumer of end here: a later producer of such a number has to find it free. A product no
            // pipeline of the recheck reads (a LAZY hashed set's, an InitPlan's) is stepped past unopened: the set's
            // first probe builds it
            if exec.node.program().pipelines[q].recheck_skip {
                if read_by_recheck(exec.node.program(), q) {
                    let split = exec.node.share(q, exec.grant(), 1);
                    ran = exec.node.open_pipeline(q, split.breaker, split.images.bytes);
                } else {
                    exec.node.defer(q);
                }
                if ran.is_ok() {
                    exec.node.free_after(q);
                }
                exec.next_pipeline += 1;
                continue;
            }
            // a lazy build of the stopped pipeline and its feeders are stepped past, as in the statement's run: a test
            // row that fails the quals below the probe never builds. Not once PostgreSQL builds first (`seen`): then
            // it reruns here, before the call a lazy build in the statement run's order (`recheck_hold`) is stepped
            // past even then: PostgreSQL builds it only when its join is asked for a row
            let pipe = &exec.node.program().pipelines[q];
            if (!seen || pipe.recheck_hold) && usize::try_from(pipe.lazy_for).is_ok_and(|l| l == stopped) {
                ran = self.skip_lazy(&mut exec).map(|_| ());
                continue;
            }
            ran = (r.run)(self, &mut exec, b).and_then(|()| match exec.next_pipeline == q {
                true => Err(Error::host("gravity: a recheck producer ran without advancing past its pipeline")),
                false => Ok(()),
            });
        }
        // from then on PostgreSQL's outer-first INNER / SEMI join builds first and, over an empty build, returns
        // before its outer side runs: the stopped pipeline is not called, so its outer's errors never happen
        if ran.is_ok() && seen && build_first_empty(&exec.node, stopped) {
            let Exec { mut node, .. } = exec;
            node.set_copies(None);
            return (node, Ok(Ret::Done));
        }
        // the marked probe records what sets hj_OuterNotEmpty in this call alone (zeroed first: PostgreSQL resets the
        // flag after a non-empty build)
        let word = epq_word(&exec.node, stopped);
        if let Some(i) = word {
            crate::mem::region::set_frame_word(&exec.node, i, 0);
        }
        // opened over the rebuilt products, and marked opened, so that a nested run its call makes holds its partials
        // and puts them back after
        let opened = ran.and_then(|()| {
            let split = exec.node.share(stopped, exec.grant(), 1);
            exec.node.open_pipeline(stopped, split.breaker, split.images.bytes).map(|()| exec.node.mark_opened(stopped))
        });
        // published as the current execution, so that a nested run the call makes (a MERGE action's SubPlan) re-enters
        // this node, never the statement's a stop at a lazy build's probe runs the build by the runner's rerun arm,
        // then the call resumes at that row
        let mut call = Call::batch(out_cap);
        let called = opened.and_then(|()| loop {
            let (ep, xp, bp): (*mut Entry, *mut Exec, *mut Binding<'_>) = (&mut *self, &mut exec, &mut *b);
            match raw::call_stopped_published(ep, xp, bp, stopped, call) {
                Ok(Ret::BuildWait { consumed }) => {
                    let waited = lazy_build(exec.node.program(), stopped, consumed).and_then(|lb| {
                        exec.next_pipeline = stopped;
                        // stepped in the loop above, its slot opened or deferred there: never run here
                        let program = exec.node.program().clone();
                        self.build_wait(&mut exec, b, lb, &mut |e, x, bb, p| match program.pipelines[p].recheck_skip {
                            true => Ok(()),
                            false => (r.run)(e, x, bb),
                        })
                    });
                    if let Err(e) = waited {
                        break Err(e);
                    }
                    exec.resume_next = false;
                    call = Call::resume(out_cap);
                }
                other => break other,
            }
        });
        let Exec { mut node, .. } = exec;
        node.set_copies(None);
        if let (Ok(ret), Some(i)) = (&called, word) {
            if !matches!(ret, Ret::Recheck { .. }) {
                let set = crate::mem::region::frame_word(&node, i).is_some_and(|w| w != 0);
                self.epq_note(lease, stopped, set);
            }
        }
        (node, called)
    }

    /// After a called recheck; `set` is the stopped probe's record.
    fn epq_note(&mut self, lease: std::rc::Weak<Reservation>, stopped: usize, set: bool) {
        if stopped >= 64 {
            return;
        }
        match &mut self.epq_outer {
            Some((had, mask)) if had.ptr_eq(&lease) => *mask = (*mask & !(1 << stopped)) | ((set as u64) << stopped),
            _ if set => self.epq_outer = Some((lease, 1 << stopped)),
            _ => {}
        }
    }
}

/// The emits a soft rewind runs again: the program's last pipelines that are emits, in pipeline order.
fn rewound_emits(program: &Program) -> core::ops::Range<usize> {
    let n = program.pipelines.len();
    let first = (0..n).rev().take_while(|&p| crate::pull::is_emit(program, p)).last().unwrap_or(n);
    first..n
}

/// A kernel's scratch refusal (kind 2) in a statement whose draw the grant pool refused is that refusal: the named out
/// of memory (53200) a refused breaker region raises, not "unsupported execution". Any other error as it is.
fn pool_refused(stmt: &Reservation, e: Error) -> Error {
    match e {
        Error::Unsupported(gravity_abi::status::UNSUPPORTED_SCRATCH) if stmt.refused() != 0 => {
            let pool = &crate::mem::grant::POOL;
            Error::OutOfMemory { bytes: stmt.refused(), held: pool.held(), capacity: pool.capacity(), why: None }
        }
        e => e,
    }
}

/// Whether the recheck opens the slot of `recheck_skip` producer `q` empty: a pipeline it runs reads it, or a
/// `recheck_skip` consumer it opens does (an open reads every slot it consumes live).
fn read_by_recheck(program: &Program, q: usize) -> bool {
    stack_depth_core::check_stack_depth_or_panic();
    program.consumers_of(gravity_program::LifeId(q as u16)).any(|r| !program.pipelines[r].recheck_skip || read_by_recheck(program, r))
}

/// The build of pipeline `stopped`'s marked probe, rerun by the recheck and unspilled, came out empty. An unlaid
/// region or one without a reading (`read[0]`) is never empty here.
fn build_first_empty(node: &Node, stopped: usize) -> bool {
    let program = node.program();
    marked(node, stopped).any(|p| {
        let rerun = program.pipelines.get(p.pipeline as usize).is_some_and(|q| !q.recheck_skip && q.produces() == Some(p.slot));
        rerun && node.spill_parts_of(p.slot) == 0 && p.read_rows(0, node.slot_region(p.slot)) == Some(0)
    })
}

/// Where pipeline `stopped`'s marked probe records PostgreSQL's hj_OuterNotEmpty points.
fn epq_word(node: &Node, stopped: usize) -> Option<u16> {
    marked(node, stopped).find_map(|p| p.epq_word())
}

/// The BuildSide protos of pipeline `stopped`'s marked probe (`BUILDSIDE_EPQ_FIRST`, lowerv4 rerun/epq/marks.rs).
fn marked(node: &Node, stopped: usize) -> impl Iterator<Item = &gravity_program::protos::Proto> {
    let protos = node.program().v4.as_ref().map_or(&[][..], |v4| &v4.protos[..]);
    protos.iter().filter(move |p| p.peer as usize == stopped && p.epq_word().is_some())
}

/// What `Entry::recheck` reruns a stopped pipeline's producers with: the admission their breakers draw from and the
/// runner's width-1 run of one producer (exec epq.rs).
pub struct Rerun<'r> {
    pub lease: std::rc::Rc<Reservation>,
    pub run: &'r mut dyn FnMut(&mut Entry, &mut Exec, &mut Binding<'_>) -> Result<()>,
    /// The stopped node's settled positions (a COPY mark site's stored row).
    pub positions: &'r [gravity_abi::ScanPos],
}

#[cfg(test)]
#[allow(unsafe_code)]
mod tests {
    use super::*;

    /// A word's ran bits are those of its 64 pipelines before `next`.
    #[test]
    fn the_run_empty_words_past_63_are_sized_by_the_program() {
        assert_eq!([0, 1, 64, 65, 128, 129, 200].map(|n| past_words(n).len()), [0, 0, 0, 1, 1, 2, 3]);
        assert_eq!((ran_of(0, 0), ran_of(3, 0), ran_of(64, 0), ran_of(99, 0)), (0, 0b111, u64::MAX, u64::MAX));
        assert_eq!((ran_of(10, 64), ran_of(70, 64), ran_of(128, 64), ran_of(200, 64)), (0, 0b11_1111, u64::MAX, u64::MAX));
    }

    /// Two lazy builds of probe 6, each over a settled union (p0 / p1 feed the record p2 reads; p3 / p4 the one p5
    /// reads): each wait runs its own union's every feed, the other's none.
    #[test]
    fn a_lazy_builds_wait_runs_every_feed_of_its_settled_union_and_no_other() {
        use gravity_abi::breaker::{Breaker, BreakerKind};
        use gravity_program::protos::{Proto, ProtoKind, V4Descs};
        use gravity_program::{Arena, Code, End, Layout, Pipeline, Reason, WritePlan};
        unsafe extern "C-unwind" fn noop(_: *mut gravity_abi::Ctx) -> i64 {
            0
        }
        let arena = Arena::new(1 << 14);
        let a = arena.handle();
        let end = |kind, slot: u8| End::Breaker(Breaker::sized(kind, 4096).in_slot(slot));
        let lazy = |kind, slot: u8, reads: Option<u8>| {
            let p = Pipeline { lazy_for: 6, ..Pipeline::serial(-1, end(kind, slot), Reason::NoDrivingSite) };
            reads.map_or(p, |s| p.consuming_in(a, s))
        };
        let probe = Pipeline::serial(-1, End::Sink, Reason::NoDrivingSite).consuming_in(a, 0).consuming_in(a, 1);
        let ps = [
            Pipeline { live_through: 6, ..lazy(BreakerKind::Materialize, 3, None) },
            lazy(BreakerKind::Materialize, 2, None),
            lazy(BreakerKind::HashBuild, 0, Some(2)),
            lazy(BreakerKind::Materialize, 5, None),
            lazy(BreakerKind::Materialize, 4, None),
            lazy(BreakerKind::HashBuild, 1, Some(4)),
            probe,
        ];
        let program = Program::with_declared_pipelines(Layout { nsites: 0, out_natts: 0, out_rows: 64, scratch_bytes: 0, exec_bytes: 0 }, &[], &[], WritePlan::SELECT, ps.into_iter().map(|p| (p, Code::hand(noop))));
        let feeds = |k: u16| Proto::new(ProtoKind::Feeds, k).peer(k - 1);
        let program = program.with_v4(V4Descs::new(vec![feeds(1), feeds(4)])); // alloc: Cold
        let run = |b: usize| (0..6).filter(|&p| fed_lazy(&program, p, b, 6)).collect::<Vec<_>>(); // alloc: Cold
        assert_eq!(run(2), [0, 1, 2], "the first build's wait: both feeds of its union, in order");
        assert_eq!(run(5), [3, 4, 5], "the second build's wait: its own union only");
    }

    /// A LAZY set's build, which no pipeline consumes (its probe reads the set through the param handle), steps past
    /// unopened.
    #[test]
    fn a_skipped_producer_opens_only_when_a_pipeline_the_recheck_opens_reads_it() {
        use gravity_abi::breaker::{Breaker, BreakerKind};
        use gravity_program::{Arena, Code, End, Layout, Pipeline, Reason, WritePlan};
        unsafe extern "C-unwind" fn noop(_: *mut gravity_abi::Ctx) -> i64 {
            0
        }
        let arena = Arena::new(1 << 14);
        let a = arena.handle();
        let skip = |kind, slot: u8, reads: Option<u8>| {
            let p = Pipeline { recheck_skip: true, ..Pipeline::serial(-1, End::Breaker(Breaker::sized(kind, 4096).in_slot(slot)), Reason::NoDrivingSite) };
            reads.map_or(p, |s| p.consuming_in(a, s))
        };
        let ps = [
            skip(BreakerKind::HashBuild, 0, None),
            skip(BreakerKind::Materialize, 1, None),
            skip(BreakerKind::Materialize, 2, Some(1)),
            skip(BreakerKind::Materialize, 3, None),
            Pipeline::serial(-1, End::Sink, Reason::NoDrivingSite).consuming_in(a, 2),
        ];
        let program = Program::with_declared_pipelines(Layout { nsites: 0, out_natts: 0, out_rows: 64, scratch_bytes: 0, exec_bytes: 0 }, &[], &[], WritePlan::SELECT, ps.into_iter().map(|p| (p, Code::hand(noop))));
        let opened = (0..4).filter(|&q| read_by_recheck(&program, q)).collect::<Vec<_>>(); // alloc: Cold
        assert_eq!(opened, [1, 2], "the chain the rerun reader reads opens; the unconsumed build and the unread one step past");
    }

    /// The node's region is overwritten once the recheck releases it.
    #[test]
    fn a_recheck_row_owns_its_by_reference_images() {
        let (mut values, mut isnull, mut region) = ([0u64; 3], [0u8; 3], Vec::new()); // alloc: Cold
        let mut node_region = *b"imageone";
        {
            let mut cap = Capture { out: RowBuf { values: &mut values, isnull: &mut isnull, region: &mut region, byref: &[false, true, true] }, got: false, pending: None };
            let v = [7u64, node_region.as_ptr() as u64, 0];
            assert_eq!(cap.push(BorrowedBatch { natts: 3, rows: 1, values: &v, isnull: &[0, 0, 1], region: &node_region }).unwrap(), Flow::Stop);
            assert!(cap.got);
        }
        node_region.fill(b'!');
        assert_eq!((values[0], values[1], isnull), (7, region.as_ptr() as u64, [0, 0, 1]));
        assert_eq!(unsafe { core::slice::from_raw_parts(values[1] as *const u8, 8) }, b"imageone");
    }

    /// One batch of two rows, or two batches of one; without a `Pending` it stops at the first row.
    #[test]
    fn a_merge_recheck_keeps_its_pending_second_row() {
        for split in [false, true] {
            let (mut values, mut isnull, mut region) = ([0u64; 2], [0u8; 2], Vec::new()); // alloc: Cold
            let mut pending = Pending::default();
            let mut node_region = *b"by-sourceinserted";
            {
                let mut cap = Capture { out: RowBuf { values: &mut values, isnull: &mut isnull, region: &mut region, byref: &[false, true] }, got: false, pending: Some(&mut pending) };
                let base = node_region.as_ptr() as u64;
                let v = [1u64, base, 2, base + 9];
                if split {
                    assert_eq!(cap.push(BorrowedBatch { natts: 2, rows: 1, values: &v[..2], isnull: &[0, 0], region: &node_region }).unwrap(), Flow::Continue, "one row: the pending one may come");
                    assert_eq!(cap.push(BorrowedBatch { natts: 2, rows: 1, values: &v[2..], isnull: &[0, 0], region: &node_region }).unwrap(), Flow::Stop);
                } else {
                    assert_eq!(cap.push(BorrowedBatch { natts: 2, rows: 2, values: &v, isnull: &[0, 0, 0, 0], region: &node_region }).unwrap(), Flow::Stop);
                }
            }
            node_region.fill(b'!');
            assert!(pending.got);
            assert_eq!((values[0], pending.values[0]), (1, 2));
            assert_eq!(unsafe { core::slice::from_raw_parts(values[1] as *const u8, 9) }, b"by-source");
            assert_eq!(unsafe { core::slice::from_raw_parts(pending.values[1] as *const u8, 8) }, b"inserted");
        }
    }

    /// On every exit, an unwind out of the call too. The published pointers are only stored here.
    #[test]
    fn a_call_puts_the_current_before_it_back_on_every_exit_an_unwind_too() {
        let mut e = Entry::new(1);
        let cell = CurrentCell::new(None);
        assert!(!e.has_current_slot());
        e.with_current_slot(&cell, |e| {
            assert!(e.has_current_slot());
            let outer = core::ptr::NonNull::<Exec>::dangling().as_ptr();
            let inner = outer.wrapping_add(1);
            let b: *mut Binding<'static> = core::ptr::NonNull::dangling().as_ptr();
            let this: *mut Entry = e;
            cell.set(Some(Current { entry: this, exec: outer, binding: b }));
            let exec_now = || cell.get().map(|c| c.exec);
            assert_eq!(unsafe { Entry::publish_current(this, inner, b, || exec_now()) }, Some(inner), "the call's own");
            assert_eq!(exec_now(), Some(outer), "the one before, back after a return");
            let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| unsafe {
                Entry::publish_current(this, inner, b, || {
                    assert_eq!(exec_now(), Some(inner));
                    std::panic::resume_unwind(Box::new(())) // alloc: Cold
                })
            }));
            assert!(r.is_err());
            assert_eq!(exec_now(), Some(outer), "the one before, back after an unwind");
        });
        assert!(!e.has_current_slot(), "the slot is off the entry after the run");
    }

    /// A nested run's slot gives back the outer one.
    #[test]
    fn a_runs_slot_comes_off_on_unwind_and_a_nested_run_gives_back_the_outer() {
        let mut e = Entry::new(1);
        let (outer, inner) = (CurrentCell::new(None), CurrentCell::new(None));
        e.with_current_slot(&outer, |e| {
            e.with_current_slot(&inner, |e| assert_eq!(e.current, &inner as *const CurrentCell));
            assert_eq!(e.current, &outer as *const CurrentCell, "the outer run's slot, back");
        });
        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| e.with_current_slot(&outer, |_| std::panic::resume_unwind(Box::new(()))))); // alloc: Cold
        assert!(r.is_err());
        assert!(!e.has_current_slot(), "the slot is off the entry after the unwind");
    }
}
