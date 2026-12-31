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
