//! A window's aggregate over the rows so far, folded as a plain one.
use types_nodes::primnodes::WindowFunc;

use super::*;

/// `f` over `child`'s rows as an aggregate, where its state is a few words.
pub(in crate::ops) fn of<'p>(
    b: &Builder<'p, '_>,
    child: &Open<'p>,
    f: &'p WindowFunc<'p>,
    k: Kind,
    id: i32,
) -> Option<AggDecl<'p>> {
    let mcx = b.alloc?;
    let mut args = NodeList::with_capacity(mcx, f.args.len()).ok()?;
    for (i, e) in f.args.iter().enumerate() {
        let entry = Node::mk_target_entry(mcx, e, i as i16 + 1, None, false).ok()?;
        args.lappend(mcx, entry).ok()?;
    }
    let call = Aggref {
        aggfnoid: f.winfnoid,
        aggtype: f.wintype,
        aggcollid: f.wincollid,
        inputcollid: f.inputcollid,
        args,
        aggfilter: f.aggfilter,
        aggstar: f.winstar,
        aggno: 0,
        aggtransno: 0,
        location: f.location,
        ..Aggref::default()
    };
    let mut sh = Shape::new(b.arena);
    let mut distinct = NONE;
    let call = Node::mk(mcx, call).ok()?;
    cell(b, child, call, &mut sh, &mut distinct, k, id).ok()?;
    let a = *sh.aggs.last()?;
    use Register as R;
    let few = match a.reg {
        R::SumInt | R::SumInt128 | R::AvgInt | R::AvgInt128 => true,
        R::MinInt | R::MaxInt | R::MinImage | R::MaxImage | R::BoolAnd | R::BoolOr => true,
        R::BitAnd | R::BitOr | R::BitXor => true,
        R::MinNum | R::MaxNum => true,
        R::SumNum => a.trans == Trans::Abi(SlotKind::SumNum),
        R::AvgNum => a.trans == Trans::Abi(SlotKind::AvgNum),
        _ => false,
    };
    (few && a.trans.abi().is_some()).then_some(a)
}
