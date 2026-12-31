//! Cache keys: hashed and compared as datums or by their operators (nodeMemoize.c).

use super::*;

/// `datum_image_hash` (datum.c); detoast scratch lands in the per-tuple mcx.
pub(super) fn datum_image_hash(mcx: Mcx<'_>, value: Datum, byval: bool, len: i16) -> PgResult<u32> {
    if byval {
        let raw = truncate_byval(value, len).to_ne_bytes();
        return Ok(hashfn::hash_bytes(&raw));
    }
    let p = value.as_usize() as *const u8;
    if len > 0 {
        // SAFETY: by-ref fixed-length datum, live for the eval cycle.
        return Ok(hashfn::hash_bytes(unsafe {
            core::slice::from_raw_parts(p, len as usize)
        }));
    }
    if len == -1 {
        return Ok(hashfn::hash_bytes(varlena_data(mcx, p)?));
    }
    debug_assert!(len == -2);
    // SAFETY: by-ref cstring datum, NUL-terminated.
    let s = unsafe { core::ffi::CStr::from_ptr(p.cast()) };
    Ok(hashfn::hash_bytes(s.to_bytes_with_nul()))
}

/// `datum_image_eq` (datum.c); detoast scratch lands in `mcx`.
pub(super) fn datum_image_eq(
    mcx: Mcx<'_>,
    a: Datum,
    b: Datum,
    byval: bool,
    len: i16,
) -> PgResult<bool> {
    if byval {
        return Ok(truncate_byval(a, len) == truncate_byval(b, len));
    }
    let (pa, pb) = (a.as_usize() as *const u8, b.as_usize() as *const u8);
    if len > 0 {
        // SAFETY: by-ref fixed-length datums, live for the eval cycle.
        return Ok(unsafe {
            core::slice::from_raw_parts(pa, len as usize)
                == core::slice::from_raw_parts(pb, len as usize)
        });
    }
    if len == -1 {
        return Ok(varlena_data(mcx, pa)? == varlena_data(mcx, pb)?);
    }
    debug_assert!(len == -2);
    // SAFETY: by-ref cstring datums, NUL-terminated.
    unsafe { Ok(core::ffi::CStr::from_ptr(pa.cast()) == core::ffi::CStr::from_ptr(pb.cast())) }
}

pub(super) fn truncate_byval(v: Datum, len: i16) -> usize {
    let x = v.as_usize();
    match len {
        1 => x as u8 as usize,
        2 => x as u16 as usize,
        4 => x as u32 as usize,
        _ => x,
    }
}

pub(super) fn varlena_data<'m>(mcx: Mcx<'m>, p: *const u8) -> PgResult<&'m [u8]> {
    // SAFETY: by-ref varlena datum readable through its header.
    unsafe {
        let flat = if varatt::varatt_is_1b_e(p)
            || (!varatt::varatt_is_1b(p) && !varatt::varatt_is_4b_u(p))
        {
            let image = core::slice::from_raw_parts(p, varatt::varsize_any(p));
            detoast_seams::detoast_attr::call(mcx, image)?
                .leak()
                .as_ptr()
        } else {
            p
        };
        if varatt::varatt_is_1b(flat) {
            Ok(core::slice::from_raw_parts(
                flat.add(varatt::VARHDRSZ_SHORT),
                varatt::varsize_1b(flat) - varatt::VARHDRSZ_SHORT,
            ))
        } else {
            Ok(core::slice::from_raw_parts(
                flat.add(varatt::VARHDRSZ),
                varatt::varsize_4b(flat) - varatt::VARHDRSZ,
            ))
        }
    }
}

#[inline]
pub(super) fn eval_key<'mcx>(
    key: &mut KeyExpr<'mcx>,
    ecxt: EcxtId,
    estate: &mut EStateData<'mcx>,
) -> PgResult<(Datum, bool)> {
    match key {
        KeyExpr::Param(pid) => {
            let prm = &estate.es_param_exec_vals[*pid as usize];
            debug_assert!(!prm.exec_plan, "nestloop params are never pending");
            Ok((prm.value, prm.isnull))
        }
        KeyExpr::Expr(expr) => {
            let per_tuple = estate.ecxt(ecxt).per_tuple_mcx();
            // SAFETY: the per-tuple context outlives this eval (reset-only).
            unsafe { expr.arm_result_mcx_raw(per_tuple) };
            let r = ::executils::exec_eval_expr_with_subplans(expr, estate, ecxt)?;
            Ok((r.value, r.isnull))
        }
    }
}

pub(super) fn prepare_probe_slot<'mcx>(
    node: &mut MemoizeState<'mcx>,
    estate: &mut EStateData<'mcx>,
) -> PgResult<()> {
    exectuples::exec_clear_tuple(&mut node.probeslot, estate.es_query_cxt);
    for i in 0..node.param_exprs.len() {
        let (value, isnull) = eval_key(&mut node.param_exprs[i], node.ps_ExprContext, estate)?;
        let base = node.probeslot.base_mut();
        base.tts_values[i] = value;
        base.tts_isnull[i] = isnull;
    }
    exectuples::exec_store_virtual_tuple(&mut node.probeslot);
    Ok(())
}

pub(super) fn probe_hash<'mcx>(
    node: &mut MemoizeState<'mcx>,
    estate: &mut EStateData<'mcx>,
) -> PgResult<u32> {
    let per_tuple = estate.ecxt(node.ps_ExprContext).per_tuple_mcx();
    if node.binary_mode {
        let mut hashkey: u32 = 0;
        let base = node.probeslot.base();
        for (i, &KeyAttr { byval, len }) in node.key_attrs.iter().enumerate() {
            hashkey = hashkey.rotate_left(1);
            if !base.tts_isnull[i] {
                hashkey ^= datum_image_hash(per_tuple, base.tts_values[i], byval, len)?;
            }
        }
        Ok(hashfn::murmurhash32(hashkey))
    } else {
        let hash_expr = node.hash_expr.as_mut().expect("logical-mode hash expr");
        // SAFETY: the per-tuple context outlives this eval (reset-only).
        unsafe { hash_expr.arm_result_mcx_raw(per_tuple) };
        let mut slots = EvalSlots {
            scan: None,
            inner: Some(&mut node.probeslot),
            outer: None,
        };
        let r = exec_eval_expr(hash_expr, &mut slots)?;
        debug_assert!(!r.isnull);
        Ok(hashfn::murmurhash32(r.value.as_u32()))
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn probe_equal<'mcx>(
    tableslot: &mut SlotData<'mcx>,
    probeslot: &mut SlotData<'mcx>,
    eq_expr: Option<&mut PgBox<'mcx, ExprState<'mcx>>>,
    key_attrs: &[KeyAttr],
    binary_mode: bool,
    per_tuple: Mcx<'_>,
    slot_mcx: Mcx<'mcx>,
    params: NonNull<MinimalTupleData>,
) -> PgResult<bool> {
    // SAFETY: entry images live in the table context until evicted/reset.
    unsafe { exectuples::exec_store_minimal_tuple_ptr(tableslot, slot_mcx, params) };
    if binary_mode {
        exectuples::slot_getallattrs(tableslot);
        exectuples::slot_getallattrs(probeslot);
        let t = tableslot.base();
        let p = probeslot.base();
        for (i, &KeyAttr { byval, len }) in key_attrs.iter().enumerate() {
            if t.tts_isnull[i] != p.tts_isnull[i] {
                return Ok(false);
            }
            if t.tts_isnull[i] {
                continue;
            }
            if !datum_image_eq(per_tuple, t.tts_values[i], p.tts_values[i], byval, len)? {
                return Ok(false);
            }
        }
        Ok(true)
    } else {
        let eq = eq_expr.expect("logical-mode eq expr");
        // SAFETY: the per-tuple context outlives this eval (reset-only).
        unsafe { eq.arm_result_mcx_raw(per_tuple) };
        let mut slots = EvalSlots {
            scan: None,
            inner: Some(tableslot),
            outer: Some(probeslot),
        };
        exec_qual(Some(eq), &mut slots)
    }
}
