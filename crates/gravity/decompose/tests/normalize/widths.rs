use super::*;

/// `0 + b` over an int4 constant and an int8 column is int48pl as written, int84pl as the rule meets it.
#[test]
fn a_constant_of_another_width_on_the_left_keeps_its_class() {
    use gravity_decompose::normalize::identity_class;
    let ctx = MemoryContext::new("normalize");
    let m = ctx.mcx();
    let (two, four, eight) = (
        types_core::INT2OID,
        types_core::INT4OID,
        types_core::INT8OID,
    );
    for (opno, func, unit, narrow, wide) in [
        (692, 1278, 0, four, eight),
        (822, 841, 0, two, eight),
        (552, 178, 0, two, four),
        (694, 1280, 1, four, eight),
        (824, 943, 1, two, eight),
        (544, 170, 1, two, four),
    ] {
        let col = Node::mk_var(m, 1, 3, wide, -1, 0, 0).unwrap();
        let of = |v: i64| {
            let c = Node::mk_const(
                m,
                narrow,
                -1,
                0,
                if narrow == two { 2 } else { 4 },
                Datum::from_i64(v),
                false,
                true,
            )
            .unwrap();
            let args = NodeList::from_slice(m, &[c, col]).unwrap();
            Node::mk(
                m,
                OpExpr {
                    opno,
                    opfuncid: func,
                    opresulttype: wide,
                    opretset: false,
                    opcollid: 0,
                    inputcollid: 0,
                    args,
                    location: -1,
                },
            )
            .unwrap()
        };
        assert_eq!(
            (identity_class(of(unit)), identity_class(of(8))),
            (Some(true), Some(false)),
            "function {func}"
        );
        assert!(
            expr(m, &NoFacts, of(unit)).unwrap().ptr_eq(col),
            "function {func}: the operand itself"
        );
        assert!(
            expr(m, &NoFacts, of(8)).unwrap().as_op_expr().is_some(),
            "function {func}: an operator stays"
        );
    }
}

/// ops/shared/order.rs `index_order`: an INCLUDE column stands in no order, so the Incremental Sort by it stays; as the
/// index's second key column it is in the sort's order already.
#[test]
fn an_included_column_orders_no_rows() {
    let plan = include_str!("../standing/sums-presorted.plan");
    let sorts = |nkeyatts: u8| {
        let from = "keys=1,2 opts=0,0 unique=f am=btree partial=f deferrable=f excl=f primary=f nkeyatts=2";
        assert!(plan.contains(from));
        let text = plan.replace(from, &format!("keys=1,3 opts=0,0 unique=f am=btree partial=f deferrable=f excl=f primary=f nkeyatts={nkeyatts}"));
        let ctx = MemoryContext::new("normalize");
        let fx = gravity_decompose::corpus::load(ctx.mcx(), &text).unwrap();
        let arena = gravity_program::Arena::new(1 << 22);
        let g = gravity_decompose::decompose_in(arena.handle(), fx.stmt, &fx.facts, fx.mcx)
            .expect("the grouping maps");
        let mut out = String::new();
        gravity_decompose::dump::dump(&g, &mut out).unwrap();
        out.contains(" presorted=")
    };
    assert_eq!((sorts(2), sorts(1)), (false, true));
}
