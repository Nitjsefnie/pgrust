//! Keys evaluated as the scan starts (nodeIndexscan.c, ExecIndexEvalRuntimeKeys and its arrays).

use super::*;

pub fn exec_index_eval_runtime_keys<'mcx>(
    estate: &mut EStateData<'mcx>,
    ecxt: EcxtId,
    runtime_keys: &mut [IndexRuntimeKeyInfo<'mcx>],
    scan_keys: &mut [ScanKeyData],
    orderby_keys: &mut [ScanKeyData],
) -> PgResult<()> {
    for rk in runtime_keys.iter_mut() {
        // SAFETY: the context outlives the plan.
        unsafe {
            rk.key_expr
                .arm_result_mcx_raw(estate.ecxt(ecxt).per_tuple_mcx())
        };
        let nd = if rk.key_expr.has_subplan() || !rk.key_expr.param_exec_deps().is_empty() {
            ::executils::exec_eval_expr_with_subplans(&mut rk.key_expr, estate, ecxt)?
        } else {
            let mut slots = EvalSlots {
                scan: None,
                inner: None,
                outer: None,
            };
            exec_eval_expr(&mut rk.key_expr, &mut slots)?
        };
        let key = if let Some(sub) = rk.row_member {
            // SAFETY: the row members' buffer lives with the query context.
            unsafe { &mut *sub.as_ptr() }
        } else if rk.orderby {
            &mut orderby_keys[rk.scan_key]
        } else {
            &mut scan_keys[rk.scan_key]
        };
        if nd.isnull {
            key.sk_argument = nd.value;
            key.sk_flags |= SK_ISNULL;
        } else {
            key.sk_argument = if rk.key_toastable {
                detoast_datum(estate.ecxt(ecxt).per_tuple_mcx(), nd.value)?
            } else {
                nd.value
            };
            key.sk_flags &= !SK_ISNULL;
        }
    }
    Ok(())
}

/// `PG_DETOAST_DATUM`: forced detoast so index support functions don't repeat it.
pub(super) fn detoast_datum<'m>(mcx: Mcx<'m>, v: ::datum::Datum) -> PgResult<::datum::Datum> {
    let p = v.as_usize() as *const u8;
    // SAFETY: non-null pass-by-ref varlena datum.
    unsafe {
        if (*p) & 0x03 == 0 {
            return Ok(v);
        }
        let image = core::slice::from_raw_parts(p, ::types_tuple::varatt::varsize_any(p));
        let flat = detoast::detoast_attr(mcx, image)?;
        Ok(::datum::Datum::from_usize(flat.leak().as_ptr() as usize))
    }
}

/// `ExecIndexEvalArrayKeys`: false when an array is null or empty, so nothing matches.
pub fn exec_index_eval_array_keys<'mcx>(
    _mcx: Mcx<'mcx>,
    estate: &mut EStateData<'mcx>,
    ecxt: EcxtId,
    array_keys: &mut [IndexArrayKeyInfo<'mcx>],
    scan_keys: &mut [ScanKeyData],
) -> PgResult<bool> {
    for ak in array_keys.iter_mut() {
        // SAFETY: the context outlives the plan.
        unsafe {
            ak.array_expr
                .arm_result_mcx_raw(estate.ecxt(ecxt).per_tuple_mcx())
        };
        let nd = if ak.array_expr.has_subplan() || !ak.array_expr.param_exec_deps().is_empty() {
            ::executils::exec_eval_expr_with_subplans(&mut ak.array_expr, estate, ecxt)?
        } else {
            let mut slots = EvalSlots {
                scan: None,
                inner: None,
                outer: None,
            };
            exec_eval_expr(&mut ak.array_expr, &mut slots)?
        };
        if nd.isnull {
            return Ok(false);
        }
        let per_tuple = estate.ecxt(ecxt).per_tuple_mcx();
        let flat = detoast_datum(per_tuple, nd.value)?;
        let p = flat.as_usize() as *const u8;
        // SAFETY: detoast_datum yields a 4B-uncompressed varlena.
        let image =
            unsafe { core::slice::from_raw_parts(p, ::types_tuple::varatt::varsize_any(p)) };
        let elemtype = arrayfuncs::arr_elemtype(image);
        let (elmlen, elmbyval, elmalign) = lsyscache::get_typlenbyvalalign(elemtype)?;
        let (elem_values, elem_nulls) = arrayfuncs::deconstruct_array(
            per_tuple,
            image,
            elmlen as i32,
            elmbyval,
            elmalign as u8,
            true,
        )?;
        if elem_values.is_empty() {
            return Ok(false);
        }
        let key = &mut scan_keys[ak.scan_key];
        key.sk_argument = elem_values[0];
        if elem_nulls[0] {
            key.sk_flags |= SK_ISNULL;
        } else {
            key.sk_flags &= !SK_ISNULL;
        }
        ak.elem_values.clear();
        ak.elem_values.extend_from_slice(&elem_values);
        ak.elem_nulls.clear();
        ak.elem_nulls.extend_from_slice(&elem_nulls);
        ak.next_elem = 1;
    }
    Ok(true)
}

/// `ExecIndexAdvanceArrayKeys`.
pub fn exec_index_advance_array_keys(
    array_keys: &mut [IndexArrayKeyInfo<'_>],
    scan_keys: &mut [ScanKeyData],
) -> bool {
    let mut found = false;
    for ak in array_keys.iter_mut().rev() {
        let mut next_elem = ak.next_elem;
        if next_elem >= ak.elem_values.len() {
            next_elem = 0;
            found = false; // need to advance the next array key
        } else {
            found = true;
        }
        let key = &mut scan_keys[ak.scan_key];
        key.sk_argument = ak.elem_values[next_elem];
        if ak.elem_nulls[next_elem] {
            key.sk_flags |= SK_ISNULL;
        } else {
            key.sk_flags &= !SK_ISNULL;
        }
        ak.next_elem = next_elem + 1;
        if found {
            break;
        }
    }
    found
}
