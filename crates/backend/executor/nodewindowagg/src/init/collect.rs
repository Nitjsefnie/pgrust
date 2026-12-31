//! The window functions of a target list, and which are built in (nodeWindowAgg.c).

use super::*;

pub(crate) struct CollectWindowFuncs<'a, 'mcx> {
    pub(crate) out: &'a mut PgVec<'mcx, (Node<'mcx>, &'mcx WindowFunc<'mcx>)>,
}

impl<'mcx> nodes_core::NodeWalker<'mcx> for CollectWindowFuncs<'_, 'mcx> {
    fn visit(&mut self, node: Node<'mcx>) -> PgResult<bool> {
        if node.node_tag() == NodeTag::T_WindowFunc {
            self.out.push((node, node.as_window_func().unwrap()));
            return Ok(false);
        }
        nodes_core::expression_tree_walker(node, self)
    }
}

pub(crate) fn collect_window_funcs<'mcx>(
    node: Node<'mcx>,
    out: &mut PgVec<'mcx, (Node<'mcx>, &'mcx WindowFunc<'mcx>)>,
) -> PgResult<()> {
    use nodes_core::NodeWalker as _;
    CollectWindowFuncs { out }.visit(node).map(|_| ())
}

// get_fn_expr_arg_stable (fmgr.c): Const or extern Param.
pub(crate) fn arg_is_stable(node: Node<'_>) -> bool {
    match node.node_tag() {
        NodeTag::T_Const => true,
        NodeTag::T_Param => node
            .as_param()
            .map(|p| p.paramkind == ::types_nodes::primnodes::ParamKind::PARAM_EXTERN)
            .unwrap_or(false),
        _ => false,
    }
}

pub(crate) fn wfkind_for_builtin(oid: Oid) -> Option<WfKind> {
    Some(match oid {
        F_WINDOW_ROW_NUMBER => WfKind::RowNumber,
        F_WINDOW_RANK => WfKind::Rank,
        F_WINDOW_DENSE_RANK => WfKind::DenseRank,
        F_WINDOW_PERCENT_RANK => WfKind::PercentRank,
        F_WINDOW_CUME_DIST => WfKind::CumeDist,
        F_WINDOW_NTILE => WfKind::Ntile,
        F_WINDOW_LAG => WfKind::LeadLag {
            forward: false,
            withoffset: false,
            withdefault: false,
        },
        F_WINDOW_LAG_WITH_OFFSET => WfKind::LeadLag {
            forward: false,
            withoffset: true,
            withdefault: false,
        },
        F_WINDOW_LAG_WITH_OFFSET_AND_DEFAULT => WfKind::LeadLag {
            forward: false,
            withoffset: true,
            withdefault: true,
        },
        F_WINDOW_LEAD => WfKind::LeadLag {
            forward: true,
            withoffset: false,
            withdefault: false,
        },
        F_WINDOW_LEAD_WITH_OFFSET => WfKind::LeadLag {
            forward: true,
            withoffset: true,
            withdefault: false,
        },
        F_WINDOW_LEAD_WITH_OFFSET_AND_DEFAULT => WfKind::LeadLag {
            forward: true,
            withoffset: true,
            withdefault: true,
        },
        F_WINDOW_FIRST_VALUE => WfKind::FirstValue,
        F_WINDOW_LAST_VALUE => WfKind::LastValue,
        F_WINDOW_NTH_VALUE => WfKind::NthValue,
        _ => return None,
    })
}

// C dispatches window functions through fmgr (fmgr_info resolves an internal-language pg_proc row
// by prosrc).
pub(crate) fn wfkind_for(mcx: ::mcx::Mcx<'_>, winfnoid: Oid) -> PgResult<Option<WfKind>> {
    if let Some(k) = wfkind_for_builtin(winfnoid) {
        return Ok(Some(k));
    }
    // fmgr_info resolves prosrc by name only for prolang = internal (INTERNALlanguageId = 12).
    let Some(shape) = syscache_seams::lookup_pg_proc_shape::call(winfnoid)? else {
        return Ok(None);
    };
    if shape.prolang != 12 {
        return Ok(None);
    }
    let prosrc = syscache_seams::lookup_pg_proc_prosrc::call(mcx, winfnoid)?;
    Ok(prosrc
        .as_deref()
        .map(::fmgr_core::fmgr_internal_function)
        .filter(|&oid| oid != 0)
        .and_then(wfkind_for_builtin))
}

pub(crate) fn build_argstates<'mcx>(
    mcx: ::mcx::Mcx<'mcx>,
    args: &NodeList<'mcx>,
    params: ::execexpr::ParamBind<'mcx>,
    sub: Option<::execexpr::SubplanCompileEnv>,
) -> PgResult<PgVec<'mcx, PgBox<'mcx, ExprState<'mcx>>>> {
    let mut out = PgVec::new_in(mcx);
    for a in args.iter() {
        out.push(
            ::execexpr::exec_init_expr_subplans(mcx, Some(a), params, sub)?
                .expect("window arg ExprState"),
        );
    }
    Ok(out)
}
