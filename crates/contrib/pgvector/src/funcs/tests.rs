use super::*;

// deconstruct_array_builtin's table has no FLOAT4OID row.
#[test]
fn real_array_casts_to_vector() {
    let ctx = mcx::MemoryContext::new("pgvector-test");
    let mcx = ctx.mcx();
    let elems = [
        Datum::from_f32(1.0),
        Datum::from_f32(2.5),
        Datum::from_f32(-3.0),
    ];
    let arr = arrayfuncs::construct_array(mcx, &elems, FLOAT4OID, 4, true, b'i').unwrap();
    let mut fcinfo = types_fmgr::LocalFcinfo::<2>::new(0);
    // SAFETY: ctx outlives the call.
    unsafe { fcinfo.set_result_mcx(mcx) };
    fcinfo.set_arg(0, Datum::from_usize(arr.as_ptr() as usize));
    fcinfo.set_arg(1, Datum::from_i32(-1));
    let out = fc_from_array::<f32>(None, &mut fcinfo).unwrap();
    let mut probe = types_fmgr::LocalFcinfo::<1>::new(0);
    probe.set_arg(0, out);
    // SAFETY: out is a live vector varlena in ctx.
    let v = unsafe { arg_vector::<f32>(&probe, 0) }.unwrap();
    assert_eq!(v.dim(), 3);
    assert_eq!((v.x(0), v.x(1), v.x(2)), (1.0, 2.5, -3.0));
}
