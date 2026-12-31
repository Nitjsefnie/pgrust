//! What ExecInitAgg looks up and checks of its aggregates (nodeAgg.c).

use super::*;

// A droppy MemoryContext pinned in the no-drop query arena.
pub(super) fn make_owned_context<'mcx>(
    mcx: ::mcx::Mcx<'mcx>,
    ctx: MemoryContext,
) -> PgResult<::mcx::Mcx<'mcx>> {
    let layout = core::alloc::Layout::new::<MemoryContext>();
    let raw = ::mcx::Allocator::allocate(&mcx, layout).map_err(|_| mcx.oom(layout.size()))?;
    let p: NonNull<MemoryContext> = raw.cast();
    // SAFETY: fresh allocation of the exact layout; the callback fires exactly
    // once, before the arena bytes are reclaimed.
    unsafe { p.write(ctx) };
    mcx.context()
        .register_reset_callback(move || unsafe { core::ptr::drop_in_place(p.as_ptr()) });
    // SAFETY: the context lives in the query arena for 'mcx.
    Ok(unsafe { p.as_ref() }.mcx())
}

pub(super) fn make_agg_state_node<'mcx>(
    mcx: ::mcx::Mcx<'mcx>,
    ctx: MemoryContext,
) -> PgResult<NonNull<AggStateNode>> {
    let layout = Layout::new::<AggStateNode>();
    let raw = mcx.allocate(layout).map_err(|_| mcx.oom(layout.size()))?;
    let p: NonNull<AggStateNode> = raw.cast();
    // SAFETY: fresh allocation of the exact layout.
    unsafe { p.write(AggStateNode::new(ctx)) };
    // The node's MemoryContext is droppy inside a no-drop arena: the query
    // context's reset callback is its destructor (docs/no-drop.md guard rule).
    // SAFETY: fires exactly once, before the arena bytes are reclaimed.
    mcx.context()
        .register_reset_callback(move || unsafe { core::ptr::drop_in_place(p.as_ptr()) });
    Ok(p)
}

#[track_caller]
#[cold]
#[inline(never)]
pub(super) fn agg_lookup_failed(aggfnoid: Oid) -> Box<PgError> {
    Box::new(PgError::error(format!(
        "cache lookup failed for aggregate {aggfnoid}"
    )))
}

// ExecInitAgg (nodeAgg.c:4035): strict transfn + NULL initval needs the
// first aggregated input (past any ordered-set direct args) binary-coercible
// to the transtype, so the first-value path can seed the transValue with it.
pub(super) fn check_strict_trans_compat(aggref: &Aggref<'_>, transtype: Oid) -> PgResult<()> {
    let n_direct = aggref.aggdirectargs.len();
    let input_type = aggref.aggargtypes.iter().nth(n_direct);
    if input_type.is_none() || !coerce::IsBinaryCoercible(input_type.unwrap(), transtype)? {
        return Err(agg_incompatible_trans_type(aggref.aggfnoid));
    }
    Ok(())
}

#[track_caller]
#[cold]
#[inline(never)]
pub(super) fn agg_incompatible_trans_type(aggfnoid: Oid) -> Box<PgError> {
    Box::new(
        PgError::error(format!(
            "aggregate {aggfnoid} needs to have compatible input type and transition type"
        ))
        .with_sqlstate(::types_error::ERRCODE_INVALID_FUNCTION_DEFINITION),
    )
}

#[track_caller]
#[cold]
#[inline(never)]
pub(super) fn agg_permission_denied(aggfnoid: Oid) -> Box<PgError> {
    let msg = match syscache_seams::pg_proc_proname::call(aggfnoid) {
        Ok(Some(name)) => format!(
            "permission denied for aggregate {}",
            core::str::from_utf8(name.name_str()).expect("catalog NameData is valid UTF-8")
        ),
        _ => format!("permission denied for aggregate {aggfnoid}"),
    };
    Box::new(PgError::error(msg).with_sqlstate(::types_error::ERRCODE_INSUFFICIENT_PRIVILEGE))
}

#[track_caller]
#[cold]
#[inline(never)]
pub(super) fn fn_permission_denied(fnoid: Oid) -> Box<PgError> {
    let msg = match syscache_seams::pg_proc_proname::call(fnoid) {
        Ok(Some(name)) => format!(
            "permission denied for function {}",
            core::str::from_utf8(name.name_str()).expect("catalog NameData is valid UTF-8")
        ),
        _ => format!("permission denied for function {fnoid}"),
    };
    Box::new(PgError::error(msg).with_sqlstate(::types_error::ERRCODE_INSUFFICIENT_PRIVILEGE))
}

// ExecInitAgg (nodeAgg.c:3861-3885 finalfn / serialfn / deserialfn,
// :3959-3963 transfn): EXECUTE check on one component function as the
// aggregate owner, then InvokeFunctionExecuteHook (objectaccess.h:213).
pub(super) fn component_fn_aclcheck(fnoid: Oid, agg_owner: Oid) -> PgResult<()> {
    let aclresult =
        aclchk_seams::object_aclcheck::call(PROCEDURE_RELATION_ID, fnoid, agg_owner, ACL_EXECUTE)?;
    if aclresult != ACLCHECK_OK {
        return Err(fn_permission_denied(fnoid));
    }
    ::objectaccess::InvokeFunctionExecuteHook(fnoid)?;
    Ok(())
}

pub(super) fn lookup_agg_owner(aggfnoid: Oid) -> PgResult<Oid> {
    Ok(syscache_seams::lookup_pg_proc_secdef::call(aggfnoid)?
        .ok_or_else(|| {
            Box::new(PgError::error(format!(
                "cache lookup failed for function {aggfnoid}"
            )))
        })?
        .proowner)
}

pub(super) fn collect_aggrefs<'mcx>(
    node: Node<'mcx>,
    out: &mut PgVec<'mcx, (Node<'mcx>, &'mcx Aggref<'mcx>)>,
) -> PgResult<()> {
    match node.node_tag() {
        NodeTag::T_Aggref => out.push((node, node.as_aggref().unwrap())),
        // GroupingFunc args are never evaluated (EEOP_GROUPING_FUNC reads grouped_cols only).
        NodeTag::T_GroupingFunc => {}
        NodeTag::T_TargetEntry => collect_aggrefs(node.as_target_entry().unwrap().expr, out)?,
        NodeTag::T_Var | NodeTag::T_Const => {}
        NodeTag::T_FuncExpr => {
            for a in node.as_func_expr().unwrap().args.iter() {
                collect_aggrefs(a, out)?;
            }
        }
        NodeTag::T_OpExpr => {
            for a in node.as_op_expr().unwrap().args.iter() {
                collect_aggrefs(a, out)?;
            }
        }
        NodeTag::T_Param
        | NodeTag::T_CaseTestExpr
        | NodeTag::T_SQLValueFunction
        | NodeTag::T_NextValueExpr
        | NodeTag::T_CoerceToDomainValue => {}
        NodeTag::T_RelabelType => collect_aggrefs(node.as_relabel_type().unwrap().arg, out)?,
        NodeTag::T_CoerceViaIO => collect_aggrefs(node.as_coerce_via_io().unwrap().arg, out)?,
        NodeTag::T_ArrayCoerceExpr => {
            let a = node.as_array_coerce_expr().unwrap();
            collect_aggrefs(a.arg, out)?;
            if let Some(e) = a.elemexpr {
                collect_aggrefs(e, out)?;
            }
        }
        NodeTag::T_ConvertRowtypeExpr => {
            collect_aggrefs(node.as_convert_rowtype_expr().unwrap().arg, out)?
        }
        NodeTag::T_CoerceToDomain => collect_aggrefs(node.as_coerce_to_domain().unwrap().arg, out)?,
        NodeTag::T_BoolExpr => {
            for a in node.as_bool_expr().unwrap().args.iter() {
                collect_aggrefs(a, out)?;
            }
        }
        NodeTag::T_NullTest => {
            if let Some(a) = node.as_null_test().unwrap().arg {
                collect_aggrefs(a, out)?;
            }
        }
        NodeTag::T_BooleanTest => {
            if let Some(a) = node.as_boolean_test().unwrap().arg {
                collect_aggrefs(a, out)?;
            }
        }
        NodeTag::T_DistinctExpr => {
            for a in node.as_distinct_expr().unwrap().args.iter() {
                collect_aggrefs(a, out)?;
            }
        }
        NodeTag::T_ScalarArrayOpExpr => {
            for a in node.as_scalar_array_op_expr().unwrap().args.iter() {
                collect_aggrefs(a, out)?;
            }
        }
        NodeTag::T_ArrayExpr => {
            for e in node.as_array_expr().unwrap().elements.iter() {
                collect_aggrefs(e, out)?;
            }
        }
        NodeTag::T_RowExpr => {
            for a in node.as_row_expr().unwrap().args.iter() {
                collect_aggrefs(a, out)?;
            }
        }
        NodeTag::T_RowCompareExpr => {
            let rc = node.as_row_compare_expr().unwrap();
            for a in rc.largs.iter().chain(rc.rargs.iter()) {
                collect_aggrefs(a, out)?;
            }
        }
        NodeTag::T_CaseExpr => {
            let c = node.as_case_expr().unwrap();
            if let Some(a) = c.arg {
                collect_aggrefs(a, out)?;
            }
            for w in c.args.iter() {
                let cw = w.as_case_when().expect("CaseWhen");
                collect_aggrefs(cw.expr.expect("CaseWhen.expr"), out)?;
                collect_aggrefs(cw.result.expect("CaseWhen.result"), out)?;
            }
            if let Some(d) = c.defresult {
                collect_aggrefs(d, out)?;
            }
        }
        NodeTag::T_CoalesceExpr => {
            for a in node.as_coalesce_expr().unwrap().args.iter() {
                collect_aggrefs(a, out)?;
            }
        }
        NodeTag::T_MinMaxExpr => {
            for a in node.as_min_max_expr().unwrap().args.iter() {
                collect_aggrefs(a, out)?;
            }
        }
        NodeTag::T_JsonValueExpr => {
            let j = node.as_json_value_expr().unwrap();
            for e in [j.raw_expr, j.formatted_expr].into_iter().flatten() {
                collect_aggrefs(e, out)?;
            }
        }
        NodeTag::T_JsonConstructorExpr => {
            let c = node.as_json_constructor_expr().unwrap();
            for a in c.args.iter() {
                collect_aggrefs(a, out)?;
            }
            for e in [c.func, c.coercion].into_iter().flatten() {
                collect_aggrefs(e, out)?;
            }
        }
        NodeTag::T_JsonIsPredicate => {
            if let Some(e) = node.as_json_is_predicate().unwrap().expr {
                collect_aggrefs(e, out)?;
            }
        }
        NodeTag::T_SubPlan => {
            let sp = node.as_sub_plan().unwrap();
            if let Some(te) = sp.testexpr {
                collect_aggrefs(te, out)?;
            }
            for a in sp.args.iter() {
                collect_aggrefs(a, out)?;
            }
        }
        NodeTag::T_XmlExpr => {
            let x = node.as_xml_expr().unwrap();
            for a in x.named_args.iter().chain(x.args.iter()) {
                collect_aggrefs(a, out)?;
            }
        }
        NodeTag::T_SubscriptingRef => {
            let sref = node.as_subscripting_ref().unwrap();
            for a in sref.refupperindexpr.iter().flatten() {
                collect_aggrefs(a, out)?;
            }
            for a in sref.reflowerindexpr.iter().flatten() {
                collect_aggrefs(a, out)?;
            }
            if let Some(e) = sref.refexpr {
                collect_aggrefs(e, out)?;
            }
            if let Some(e) = sref.refassgnexpr {
                collect_aggrefs(e, out)?;
            }
        }
        // C expression_tree_walker recursion for the OpExpr-shaped and
        // field-access families (primnodes.h).
        NodeTag::T_NullIfExpr => {
            for a in node.as_null_if_expr().unwrap().args.iter() {
                collect_aggrefs(a, out)?;
            }
        }
        NodeTag::T_FieldSelect => collect_aggrefs(node.as_field_select().unwrap().arg, out)?,
        NodeTag::T_FieldStore => {
            let fs = node.as_field_store().unwrap();
            collect_aggrefs(fs.arg, out)?;
            for v in fs.newvals.iter() {
                collect_aggrefs(v, out)?;
            }
        }
        NodeTag::T_NamedArgExpr => {
            if let Some(a) = node.as_named_arg_expr().unwrap().arg {
                collect_aggrefs(a, out)?;
            }
        }
        // C registers Aggrefs during total expression_tree_walker-based walks (execExpr.c
        // ExecInitExprRec T_Aggref.
        _ => {
            struct Collect<'a, 'mcx> {
                out: &'a mut PgVec<'mcx, (Node<'mcx>, &'mcx Aggref<'mcx>)>,
            }
            impl<'mcx> ::nodes_core::NodeWalker<'mcx> for Collect<'_, 'mcx> {
                fn visit(&mut self, child: Node<'mcx>) -> PgResult<bool> {
                    collect_aggrefs(child, self.out)?;
                    Ok(false)
                }
            }
            ::nodes_core::expression_tree_walker_dyn(node, &mut Collect { out })?;
        }
    }
    Ok(())
}

// GetAggInitVal (nodeAgg.c): initval text through the transtype's typinput.
pub(super) fn get_agg_init_val(mcx: ::mcx::Mcx<'_>, text: &str, transtype: Oid) -> PgResult<Datum> {
    let (typinput, typioparam) = lsyscache::getTypeInputInfo(transtype)?;
    let mut flinfo = fmgr_core::fmgr_info(typinput)?;
    let cstr = std::ffi::CString::new(text).expect("agginitval text contains an interior NUL");
    let d = ::types_fmgr::input_function_call(&mut flinfo, Some(&cstr), typioparam, -1, mcx)?;
    let (typlen, typbyval) = lsyscache::get_typlenbyval(transtype)?;
    if typbyval {
        Ok(d)
    } else {
        // SAFETY: non-null by-ref in-function result, live until flinfo drops.
        unsafe { ::execexpr::agg_datum_copy(mcx, d, typlen) }
    }
}
