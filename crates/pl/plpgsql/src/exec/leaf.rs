use super::*;

mod ints;
pub(super) use ints::Ints;

impl<'a> Estate<'a> {
    #[inline]
    pub(super) fn arm_result_ctx(&self, se: &mut SimpleExpr) {
        let mcx = self.eval_ctx.mcx();
        let ctx = core::ptr::from_ref(mcx.context()) as usize;
        if se.armed != ctx {
            se.state.arm_result_mcx(mcx);
            se.armed = ctx;
        }
    }

    // Built-in functions over plain scalars alone: none calls back into SQL.
    pub(super) fn is_leaf_expr(&self, node: types_nodes::Node<'static>) -> bool {
        use types_nodes::primnodes::{
            BoolExpr, Const, FuncExpr, NullTest, OpExpr, Param, ParamKind,
        };
        // bool, int8, int2, int4, oid, float4, float8, date, time,
        // timestamp, timestamptz, interval, numeric
        let scalar = |t: Oid| {
            matches!(
                t,
                16 | 20 | 21 | 23 | 26 | 700 | 701 | 1082 | 1083 | 1114 | 1184 | 1186 | 1700
            )
        };
        let call = |f: Oid, t: Oid, args: &[types_nodes::Node<'static>]| {
            scalar(t)
                && fmgr_core::fmgr_isbuiltin(f).is_some()
                && args.iter().all(|&a| self.is_leaf_expr(a))
        };
        if let Some(c) = node.as_variant::<Const>() {
            scalar(c.consttype)
        } else if let Some(p) = node.as_variant::<Param>() {
            p.paramkind == ParamKind::PARAM_EXTERN
                && scalar(p.paramtype)
                && match self.func.datums.get((p.paramid - 1) as usize) {
                    Some(PlDatum::Var(v)) => v.promise == PROMISE_NONE,
                    Some(PlDatum::RecField(_)) => true,
                    _ => false,
                }
        } else if let Some(f) = node.as_variant::<FuncExpr>() {
            call(f.funcid, f.funcresulttype, f.args.as_slice())
        } else if let Some(o) = node.as_variant::<OpExpr>() {
            call(o.opfuncid, o.opresulttype, o.args.as_slice())
        } else if let Some(b) = node.as_variant::<BoolExpr>() {
            b.args.as_slice().iter().all(|&a| self.is_leaf_expr(a))
        } else if let Some(n) = node.as_variant::<NullTest>() {
            !n.argisrow && n.arg.is_some_and(|a| self.is_leaf_expr(a))
        } else {
            false
        }
    }

    pub(super) fn leaf_expr(&self, node: types_nodes::Node<'static>) -> Option<Ints> {
        self.is_leaf_expr(node).then(|| Ints::of(self.func, node))
    }

    // exec_eval_simple_expr for a valid leaf expression, its state left in
    // its slot. Ok(None) = take the general path.
    #[inline]
    pub(super) fn exec_eval_leaf(
        &mut self,
        expr: &PlExpr,
    ) -> PgResult<Option<(Datum, bool, Oid, i32)>> {
        let found = EXPR_PLANS.with(
            |t| match &mut t.borrow_mut().get_mut(&expr.expr_id)?.simple {
                SimpleState::Ready(se) if se.leaf.is_some() => {
                    Some(core::ptr::from_mut::<SimpleExpr>(se))
                }
                _ => None,
            },
        );
        let Some(se) = found else { return Ok(None) };
        // SAFETY: only PL/pgSQL code takes the box out of its slot, and a
        // leaf expression reaches none.
        let se = unsafe { &mut *se };
        if se.lxid != current_lxid()
            || !snapmgr::ActiveSnapshotSet()
            || !plancache::CachedPlanIsSimplyValidStamped(se.psrc, se.cplan, &mut se.stamp)?
        {
            return Ok(None);
        }
        if se.failed != se.lxid && self.promises == 0 {
            if let Some(value) = se.leaf.as_ref().and_then(|ints| ints.eval(&self.datums)) {
                return Ok(Some((value, false, se.rettype, se.rettypmod)));
            }
        }
        se.state
            .arm_param_callback_arg((self as *mut Estate<'a>).cast());
        self.arm_result_ctx(se);
        let mut slots = execexpr::EvalSlots {
            scan: None,
            inner: None,
            outer: None,
        };
        let r = execexpr::exec_eval_expr(&mut se.state, &mut slots);
        se.state.arm_param_callback_arg(core::ptr::null_mut());
        let again = se.failed == se.lxid;
        match r {
            Ok(r) => {
                if again {
                    self.eval_processed = 1;
                }
                Ok(Some((r.value, r.isnull, se.rettype, se.rettypmod)))
            }
            Err(e) if again => Err(spi_ctx_err(e, &expr.query, expr.parse_mode)),
            Err(e) => {
                se.failed = se.lxid;
                Err(e)
            }
        }
    }
}
