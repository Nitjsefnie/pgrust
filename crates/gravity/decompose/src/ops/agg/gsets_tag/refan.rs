//! The tagged fan-out made wider once its cells are made.
use super::*;

/// D4620: `open`'s fan-out (`fan_out`'s ProjectSet, the tag's series) widened to the tags `lo..=hi`: the cascade's record
/// merge declined after the group's cells were made, so every row fans out to every set. Whether the series was found.
pub(super) fn refan<'p>(
    mcx: mcx::Mcx<'p>,
    arena: gravity_program::ArenaRef,
    open: &mut Open<'p>,
    at: &Places,
    hi: usize,
) -> types_error::PgResult<bool> {
    use crate::ops::shared::srf::{SrfDesc, SrfFn};
    let series = |op: &Op<'p>| matches!(op, Op::Srf(d) if d.functions.len() == 1 && d.functions[0].resno == at.tag_at && d.functions[0].funcid == crate::catalog::srf::F_GENERATE_SERIES_INT4_INT4);
    let Some(j) = open.ops.iter().rposition(series) else {
        return Ok(false);
    };
    let (place, old, lo, kind) = match &open.ops[j] {
        Op::Srf(d) => (
            d.place,
            d.tlist,
            d.functions[0].args.nth(0),
            d.functions[0].kind,
        ),
        _ => return Ok(false),
    };
    let call = Node::mk(
        mcx,
        FuncExpr {
            funcid: crate::catalog::srf::F_GENERATE_SERIES_INT4_INT4,
            funcresulttype: types_core::INT4OID,
            funcretset: true,
            args: NodeList::make2(mcx, lo, fixed_int4(mcx, hi as i32)?)?,
            location: -1,
            ..Default::default()
        },
    )?;
    let mut l = NodeList::with_capacity(mcx, old.iter().count())?;
    for e in old.iter() {
        match e.as_target_entry().filter(|te| te.resno == at.tag_at) {
            Some(_) => l.lappend(
                mcx,
                Node::mk_target_entry(mcx, call, at.tag_at, None, false)?,
            )?,
            None => l.lappend(mcx, e)?,
        }
    }
    let tlist = Node::mk_list(mcx, l)?.as_list().expect("a list node");
    let f = call.as_func_expr().expect("just built");
    let mut functions = ArenaVec::new_in(arena);
    functions.push(SrfFn {
        resno: at.tag_at,
        node: call,
        funcid: f.funcid,
        args: &f.args,
        kind,
        cols: 1,
        coltypes: &NoOids::<'p>::OIDS,
    });
    open.ops[j] = Op::Srf(SrfDesc {
        place,
        functions,
        tlist,
    });
    if let Some(Op::Project(p)) = open.ops.get_mut(j + 1) {
        if core::ptr::eq(*p, old) {
            *p = tlist;
        }
    }
    Ok(true)
}
