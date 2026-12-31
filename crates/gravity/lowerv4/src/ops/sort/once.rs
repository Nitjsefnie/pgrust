//! A run whose one reader takes each row once gives back the rows it has passed: a run cell lives until the next row.
use gravity_decompose::join::JoinDesc;
use gravity_decompose::Op;
use gravity_ir::builder::FunctionBuilder;
use gravity_ir::{IntCond, Type, Value};
use gravity_kernels::host_abi::{SORT_MODE_MEM, SORT_MODE_ONCE};

use crate::graph::Gx;

/// Pipeline `k` alone reads sort `producer`'s run, once.
pub(super) fn reads(gx: &Gx<'_, '_>, producer: usize, k: usize) -> bool {
    let g = gx.graph;
    let ps = gx.pipelines();
    let merges = |o: &Op<'_>| matches!(o, Op::Join(JoinDesc::Merge { .. }));
    let slots = &ps[k].desc.consumes;
    let inner = |s: &u8| ps.inners().iter().any(|(_, p)| p.desc.consumes.contains(s));
    g.reruns.is_empty()
        && g.held.is_empty()
        && !g.recheck
        && super::exact_feed::one_reader(gx, producer) == Some(k)
        && !ps[k].ops.iter().any(merges)
        && !slots.iter().any(inner)
}

pub(super) fn mode(b: &mut FunctionBuilder<'_>, mode: Value, once: bool) -> Value {
    if !once {
        return mode;
    }
    let mem = b.iconst(Type::I64, SORT_MODE_MEM);
    let given = b.iconst(Type::I64, SORT_MODE_ONCE);
    let whole = b.icmp(IntCond::Eq, mode, mem);
    b.select(whole, given, mode)
}
