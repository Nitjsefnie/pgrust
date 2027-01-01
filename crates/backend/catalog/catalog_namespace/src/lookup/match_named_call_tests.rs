use super::*;
use mcx::{MemoryContext, PgString, PgVec};

const INT4OID: Oid = 23;

// 100 IN parameters (all defaulted), then 10 OUT ones at proargs positions 100..109, past FUNC_MAX_ARGS.
fn f110_arrays<'mcx>(mcx: mcx::Mcx<'mcx>) -> syscache_seams::PgProcResultArraysShape<'mcx> {
    let mut types: PgVec<'mcx, Oid> = mcx::vec_with_capacity_in(mcx, 110).unwrap();
    let mut modes: PgVec<'mcx, i8> = mcx::vec_with_capacity_in(mcx, 110).unwrap();
    let mut names: PgVec<'mcx, PgString<'mcx>> = PgVec::new_in(mcx);
    for i in 1..=100 {
        types.push(INT4OID);
        modes.push(FUNC_PARAM_IN);
        names.push(PgString::from_str_in(&format!("a{i}"), mcx).unwrap());
    }
    for i in 1..=10 {
        types.push(INT4OID);
        modes.push(b'o' as i8);
        names.push(PgString::from_str_in(&format!("o{i}"), mcx).unwrap());
    }
    syscache_seams::PgProcResultArraysShape {
        proallargtypes: Some(types),
        proargmodes: Some(modes),
        proargnames: Some(names),
    }
}

// PostgreSQL 7f0e1aac7a7b (18.6). CALL f110(o1 => 1, ..): a1..a100 are not given: no match.
#[test]
fn named_out_args_beyond_func_max_args_do_not_match() {
    let ctx = MemoryContext::new("test");
    let mcx = ctx.mcx();
    let arrays = f110_arrays(mcx);
    let names: Vec<String> = (1..=10).map(|i| format!("o{i}")).collect();
    let argnames: Vec<&str> = names.iter().map(String::as_str).collect();
    let got = MatchNamedCall(mcx, &arrays, 100, 100, 10, &argnames, true, 110).unwrap();
    assert!(got.is_none());
}

// The same fix. CALL p110(<100 positional>, o1 => NULL, .., o5 => NULL): 105..109 come from the defaults.
#[test]
fn positional_plus_named_out_args_beyond_func_max_args_match() {
    let ctx = MemoryContext::new("test");
    let mcx = ctx.mcx();
    let arrays = f110_arrays(mcx);
    let names: Vec<String> = (1..=5).map(|i| format!("o{i}")).collect();
    let argnames: Vec<&str> = names.iter().map(String::as_str).collect();
    let got = MatchNamedCall(mcx, &arrays, 100, 100, 105, &argnames, true, 110)
        .unwrap()
        .expect("all 110 parameters resolve");
    let expected: Vec<i32> = (0..110).collect();
    assert_eq!(got.as_slice(), expected.as_slice());
}
