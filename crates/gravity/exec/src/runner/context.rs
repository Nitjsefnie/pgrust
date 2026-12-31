//! Where a statement's memory lies: a level's root, an admission's own context, a portal's.

use super::*;
use gravity_driver::mem::root::Root;

/// A level's root (`GravityAdmit`, `Backend::admit_ctx`): it lives with the backend's state, so its bytes are the
/// backend's session's (LEDGER2: a Gravity-side root named at its creation); an admission's planning context is its child
/// (admit `plan::PlanCtx`), which names its statement's plan owner. What is placed in it is freed by its user: its reset
/// finds it empty.
pub(crate) fn level_root() -> Rc<Root> {
    let root = Root::new("GravityAdmit");
    root.set_owner_session();
    Rc::new(root) // alloc: Exec charged Backend::_held
}

impl Backend {
    /// The level's root, for an admission's planning context.
    pub(crate) fn admit_root(&self) -> Rc<Root> {
        self.admit_ctx.clone()
    }

    /// An empty context for the admission made now, which holds it while it lives (`Admitted::keep`), at whatever level or in
    /// the thread's pool (`admit::kept`): the last one's when that admission is gone, so statements admitted one after
    /// another take one context.
    pub(crate) fn admission_root(&mut self) -> Rc<Root> {
        if let Some(last) = self.admission.as_mut() {
            if let Some(root) = Rc::get_mut(last) {
                root.reset();
                return last.clone();
            }
        }
        let root = Root::small_wholesale("GravityAdmission");
        root.set_owner_session();
        self.admission.insert(Rc::new(root)).clone() // alloc: Program
    }
}

/// `admit_any` in a context of the admission's own, which goes with it: the nodes a decomposition makes are never freed one
/// by one, so in a context of the level's every statement admitted anew would leave its own for the session.
pub(super) fn admit_kept(
    b: &mut Backend,
    pstmt: &'static PlannedStmt<'static>,
    params: ParamListHandle,
    extended: bool,
    counted: bool,
) -> PgResult<Option<Admitted>> {
    let root = b.admission_root();
    let mut slot = None;
    admit_any(
        b,
        super::raw::admission_mcx(&root),
        pstmt,
        params,
        extended,
        counted,
        WORDS,
        &mut slot,
    )?;
    if let Some(a) = slot.as_mut() {
        a.keep = Some(root);
    }
    Ok(slot)
}

/// A portal's context, from its Bind to its PortalDrop; made at its slot's first Bind.
#[derive(Default)]
pub(super) struct PortalCx(Option<Root>);

impl PortalCx {
    /// Emptied for the portal bound now: a Bind that failed left what it allocated.
    pub(super) fn begin(&mut self) -> Mcx<'static> {
        self.0
            .get_or_insert_with(|| {
                let root = Root::small_wholesale("GravityPortal");
                root.set_owner_session();
                root
            })
            .reset();
        self.mcx()
    }

    pub(super) fn mcx(&self) -> Mcx<'static> {
        super::raw::portal_mcx(self.0.as_ref().expect("bound"))
    }

    pub(super) fn end(&mut self) {
        if let Some(root) = self.0.as_mut() {
            root.reset();
        }
    }
}

/// The portal's token and result descriptor. The descriptor is `cache`'s when it was built for this plan (`key`: the plan
/// source and its generation, so a replan builds anew) and this program; else built (`desc_of`) and kept there. It is
/// never mutated after it is built: every portal of the plan shares it, each dropping its clone at PortalDrop.
pub(super) fn set_portal_desc(
    portal: &Portal<'static>,
    token: u64,
    a: &Admitted,
    mcx: Mcx<'static>,
    key: PlanKey,
    cache: &mut Option<(
        PlanKey,
        *const Program,
        Rc<types_tuple::TupleDescData<'static>>,
    )>,
) {
    let mut p = portal.borrow_mut();
    p.gravity = token;
    if a.out_natts > 0 {
        let program = Arc::as_ptr(&a.program);
        let desc = match cache {
            Some((k, prog, d)) if *k == key && core::ptr::eq(*prog, program) => d.clone(),
            _ => {
                let d = desc_of(mcx, a);
                *cache = Some((key, program, d.clone()));
                d
            }
        };
        p.tupDesc = Some(desc);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An admission's context goes with the admission, so what it left there does not stay with the level: the next one
    /// takes the same context emptied, or its own while the last admission lives.
    #[test]
    fn an_admissions_context_goes_with_it() {
        let mut b = Backend::new_for_test();
        let admit = |b: &mut Backend| {
            let root = b.admission_root();
            assert_eq!(root.used(), 0, "a context starts empty");
            root.mcx().alloc_bytes(100).expect("room"); // a node, never freed by itself
            root
        };
        let first = admit(&mut b);
        let one = Rc::as_ptr(&first);
        let filed = admit(&mut b);
        assert_ne!(
            Rc::as_ptr(&filed),
            one,
            "the first admission lives: the second has its own"
        );
        core::mem::drop(first);
        let third = admit(&mut b);
        assert_ne!(
            Rc::as_ptr(&third),
            Rc::as_ptr(&filed),
            "a filed admission keeps its own"
        );
        let three = Rc::as_ptr(&third);
        core::mem::drop(third);
        let fourth = admit(&mut b);
        assert_eq!(
            Rc::as_ptr(&fourth),
            three,
            "one after another they take one context"
        );
        core::mem::drop(fourth);
        b.empty_deep();
        assert_eq!(
            b.admission_root().used() + b.admit_root().used(),
            0,
            "an emptied level holds nothing of them"
        );
    }

    /// A Bind starts empty, whatever a failed one left; a dropped portal holds nothing.
    #[test]
    fn a_portals_context_ends_with_it() {
        let mut cx = PortalCx::default();
        cx.begin().alloc_bytes(100).expect("room");
        assert_eq!(cx.begin().context().used(), 0);
        cx.mcx().alloc_bytes(100).expect("room");
        cx.end();
        assert_eq!(cx.mcx().context().used(), 0);
    }
}
