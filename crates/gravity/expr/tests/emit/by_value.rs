use super::*;

/// Two statements that differ in a by-value constant share a program (no key holds its value): their code is the same.
#[test]
fn a_by_value_constant_stays_out_of_the_code() {
    install_seams();
    let cx = MemoryContext::new("emit-test");
    let m = cx.mcx();
    let code = |origin: i64| {
        let e = funcexpr(
            m,
            6177,
            TIMESTAMPOID,
            0,
            &[
                interval_const(m, 0, 7, 0),
                scan_var(m, 1, TIMESTAMPOID),
                konst(m, TIMESTAMPOID, 8, true, Some(Datum::from_i64(origin))),
            ],
        );
        let c = Expr::compile(lists(), e, &PgCatalog, ParamBind::NONE).unwrap();
        let needs = c.param_needs(scratch()).unwrap().len();
        format!("{:?}", build(&c, 1, needs, false, false).unwrap().0)
    };
    assert_eq!(code(0), code(3 * USECS_DAY), "a date_bin's origin");
    assert_eq!(code(0), code(i64::MAX), "an infinite origin");
}
