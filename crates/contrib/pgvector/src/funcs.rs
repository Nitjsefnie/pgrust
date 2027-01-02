use datum::Datum;
use mcx::{Mcx, PgVec};
use types_core::{Oid, FLOAT4OID, FLOAT8OID, INT4OID, NUMERICOID};
use types_error::{
    PgError, PgResult, ERRCODE_DATA_EXCEPTION, ERRCODE_INVALID_PARAMETER_VALUE,
    ERRCODE_NULL_VALUE_NOT_ALLOWED,
};
use types_fmgr::{cstring_result, FmgrInfo, FunctionCallInfoBaseData as Fcinfo};
use types_tuple::varatt;

use crate::vec::{
    check_dim, check_dims, check_element, check_expected_dim, inner_product,
    cosine_similarity, l1_distance, l2_squared_distance, parse_vector, vector_cmp_internal,
    vector_norm, Elem, VecBuilder, VecView, VECTOR_MAX_DIM,
};

pub(crate) fn image_datum(img: PgVec<'_, u8>) -> Datum {
    let d = Datum::from_usize(img.as_ptr() as usize);
    core::mem::forget(img);
    d
}

// SAFETY contract of callers: arg i is a non-null vector varlena (strict fns).
pub(crate) unsafe fn arg_vector<'a, E: Elem>(fcinfo: &'a Fcinfo, i: usize) -> PgResult<VecView<'a, E>> {
    let v = unsafe { fcinfo.arg_varlena_packed(i)? };
    VecView::from_payload(v.data())
}

unsafe fn detoasted_image<'m>(mcx: Mcx<'m>, d: Datum) -> PgResult<&'m [u8]> {
    let p = d.as_usize() as *const u8;
    unsafe {
        if varatt::varatt_is_4b_u(p) {
            Ok(core::slice::from_raw_parts(p, varatt::varsize_4b(p)))
        } else if varatt::varatt_is_1b(p) && !varatt::varatt_is_1b_e(p) {
            let src = core::slice::from_raw_parts(
                p.add(varatt::VARHDRSZ_SHORT),
                varatt::varsize_1b(p) - varatt::VARHDRSZ_SHORT,
            );
            let total = 4 + src.len();
            let mut buf: PgVec<'m, u8> = mcx::vec_with_capacity_in(mcx, total)?;
            mcx::vec_append_bytes(
                &mut buf,
                &varatt::set_varsize_4b_word(total as u32).to_ne_bytes(),
            )?;
            mcx::vec_append_bytes(&mut buf, src)?;
            let out = core::slice::from_raw_parts(buf.as_ptr(), buf.len());
            core::mem::forget(buf);
            Ok(out)
        } else {
            let raw = core::slice::from_raw_parts(p, varatt::varsize_any(p));
            let flat = detoast::detoast_attr(mcx, raw)?;
            let out = core::slice::from_raw_parts(flat.as_ptr(), flat.len());
            core::mem::forget(flat);
            Ok(out)
        }
    }
}

pub fn fc_in<E: Elem>(_f: Option<&mut FmgrInfo>, fcinfo: &mut Fcinfo) -> PgResult<Datum> {
    // SAFETY: strict input fn — arg0 cstring, arg2 typmod.
    let lit = unsafe { fcinfo.arg_cstring(0) }.to_bytes();
    let typmod = fcinfo.arg_i32(2);
    let mut x = [0.0f32; VECTOR_MAX_DIM];
    let dim = parse_vector::<E>(lit, typmod, &mut x)?;
    let mut b = VecBuilder::<E>::new(fcinfo.result_mcx(), dim)?;
    for (i, v) in x[..dim].iter().enumerate() {
        b.set(i, *v);
    }
    Ok(image_datum(b.image()))
}

pub fn fc_out<E: Elem>(_f: Option<&mut FmgrInfo>, fcinfo: &mut Fcinfo) -> PgResult<Datum> {
    // SAFETY: strict fn — arg0 vector.
    let v = unsafe { arg_vector::<E>(fcinfo, 0)? };
    let dim = v.dim();
    let mcx = fcinfo.result_mcx();
    let mut out: PgVec<'_, u8> =
        mcx::vec_with_capacity_in(mcx, ryu::FLOAT_SHORTEST_DECIMAL_LEN * dim + 3)?;
    let mut scratch = [0u8; ryu::FLOAT_SHORTEST_DECIMAL_LEN];
    mcx::vec_append_bytes(&mut out, b"[")?;
    for i in 0..dim {
        if i > 0 {
            mcx::vec_append_bytes(&mut out, b",")?;
        }
        let n = ryu::float_to_shortest_decimal_bufn(v.x(i), &mut scratch);
        mcx::vec_append_bytes(&mut out, &scratch[..n])?;
    }
    mcx::vec_append_bytes(&mut out, b"]\0")?;
    Ok(cstring_result(out))
}

/// The one number of a type modifier.
pub(crate) fn integer_typmod(fcinfo: &Fcinfo) -> PgResult<i32> {
    let mcx = fcinfo.result_mcx();
    // SAFETY: strict fn — arg0 cstring[].
    let arr = unsafe { detoasted_image(mcx, fcinfo.arg(0))? };
    let tl = arrayfuncs::array_get_integer_typmods(mcx, arr)?;
    if tl.len() != 1 {
        return Err(PgError::error("invalid type modifier")
            .with_sqlstate(ERRCODE_INVALID_PARAMETER_VALUE)
            .into());
    }
    Ok(tl[0])
}

pub fn fc_typmod_in<E: Elem>(_f: Option<&mut FmgrInfo>, fcinfo: &mut Fcinfo) -> PgResult<Datum> {
    let typmod = integer_typmod(fcinfo)?;
    if typmod < 1 {
        return Err(
            PgError::error(format!("dimensions for type {} must be at least 1", E::NAME))
                .with_sqlstate(ERRCODE_INVALID_PARAMETER_VALUE)
                .into(),
        );
    }
    if typmod as usize > VECTOR_MAX_DIM {
        return Err(PgError::error(format!(
            "dimensions for type {} cannot exceed {VECTOR_MAX_DIM}",
            E::NAME
        ))
        .with_sqlstate(ERRCODE_INVALID_PARAMETER_VALUE)
        .into());
    }
    Ok(Datum::from_i32(typmod))
}

pub fn fc_recv<E: Elem>(_f: Option<&mut FmgrInfo>, fcinfo: &mut Fcinfo) -> PgResult<Datum> {
    // SAFETY: recv arg0 is the live StringInfo per the recv ABI.
    let buf = unsafe { fcinfo.arg_stringinfo(0) };
    let typmod = fcinfo.arg_i32(2);
    let dim = pqformat::pq_getmsgint(buf, 2)? as u16 as i16;
    let unused = pqformat::pq_getmsgint(buf, 2)? as u16 as i16;
    if dim < 1 {
        check_dim::<E>(0)?;
    }
    check_dim::<E>(dim as usize)?;
    check_expected_dim(typmod, dim as usize)?;
    if unused != 0 {
        return Err(
            PgError::error(format!("expected unused to be 0, not {unused}"))
                .with_sqlstate(ERRCODE_DATA_EXCEPTION)
                .into(),
        );
    }
    let mut b = VecBuilder::<E>::new(fcinfo.result_mcx(), dim as usize)?;
    for i in 0..dim as usize {
        let x = E::of_bits(pqformat::pq_getmsgint(buf, E::SIZE as i32)?);
        check_element::<E>(x)?;
        b.set(i, x);
    }
    Ok(image_datum(b.image()))
}

pub fn fc_send<E: Elem>(_f: Option<&mut FmgrInfo>, fcinfo: &mut Fcinfo) -> PgResult<Datum> {
    // SAFETY: strict fn — arg0 vector.
    let v = unsafe { arg_vector::<E>(fcinfo, 0)? };
    let mut buf = pqformat::pq_begintypsend(fcinfo.result_mcx())?;
    pqformat::pq_sendint(&mut buf, v.dim() as u32, 2)?;
    pqformat::pq_sendint(&mut buf, 0, 2)?;
    for i in 0..v.dim() {
        pqformat::pq_sendint(&mut buf, E::bits(v.x(i)), E::SIZE as i32)?;
    }
    Ok(types_fmgr::varlena_result(pqformat::pq_endtypsend(buf)))
}

pub fn fc_typmod<E: Elem>(_f: Option<&mut FmgrInfo>, fcinfo: &mut Fcinfo) -> PgResult<Datum> {
    // SAFETY: strict fn — arg0 vector, arg1 typmod.
    let v = unsafe { arg_vector::<E>(fcinfo, 0)? };
    let typmod = fcinfo.arg_i32(1);
    check_expected_dim(typmod, v.dim())?;
    Ok(fcinfo.arg(0))
}

/// The values of a one-dimensional array without nulls, as array_to_vector, array_to_halfvec and
/// array_to_sparsevec read them; `check` sees their number before any is converted.
pub(crate) fn array_values<'m>(
    mcx: Mcx<'m>,
    arr: Datum,
    check: impl FnOnce(usize) -> PgResult<()>,
) -> PgResult<PgVec<'m, f32>> {
    // SAFETY: callers are strict fns whose arg is an array.
    let arr = unsafe { detoasted_image(mcx, arr)? };
    if arrayfuncs::arr_ndim(arr) > 1 {
        return Err(PgError::error("array must be 1-D")
            .with_sqlstate(ERRCODE_DATA_EXCEPTION)
            .into());
    }
    if arrayfuncs::arr_hasnull(arr) && arrayfuncs::array_contains_nulls(arr)? {
        return Err(PgError::error("array must not contain nulls")
            .with_sqlstate(ERRCODE_NULL_VALUE_NOT_ALLOWED)
            .into());
    }

    let elemtype: Oid = arrayfuncs::arr_elemtype(arr);
    // numeric is not in builtin_meta: varlena, int-aligned.
    let (elmlen, elmbyval, elmalign) = if elemtype == NUMERICOID {
        (-1, false, b'i')
    } else {
        arrayfuncs::construct::builtin_meta(elemtype)?
    };
    let (elems, _nulls) = arrayfuncs::deconstruct_array(mcx, arr, elmlen, elmbyval, elmalign, true)?;
    check(elems.len())?;

    let mut values: PgVec<'m, f32> = mcx::vec_with_capacity_in(mcx, elems.len())?;
    for d in elems.iter() {
        values.push(match elemtype {
            INT4OID => d.as_i32() as f32,
            FLOAT8OID => d.as_f64() as f32,
            FLOAT4OID => d.as_f32(),
            NUMERICOID => {
                let p = d.as_usize() as *const u8;
                // SAFETY: non-null numeric element datum inside the array image.
                let payload = unsafe {
                    let total = varatt::varsize_any(p);
                    let hdr = if varatt::varatt_is_1b(p) { 1 } else { 4 };
                    core::slice::from_raw_parts(p.add(hdr), total - hdr)
                };
                adt_numeric::ops::numeric_float4(adt_numeric::Num::from_payload(payload))?
            }
            _ => {
                return Err(PgError::error("unsupported array type")
                    .with_sqlstate(ERRCODE_DATA_EXCEPTION)
                    .into())
            }
        });
    }
    Ok(values)
}

/// A vector of `values`, which the type must be able to hold.
fn from_values<E: Elem>(mcx: Mcx<'_>, n: usize, values: impl Iterator<Item = f32>) -> PgResult<Datum> {
    let mut b = VecBuilder::<E>::new(mcx, n)?;
    for (i, v) in values.enumerate() {
        b.set_checked(i, v)?;
    }
    for i in 0..n {
        check_element::<E>(b.get(i))?;
    }
    Ok(image_datum(b.image()))
}

pub fn fc_from_array<E: Elem>(_f: Option<&mut FmgrInfo>, fcinfo: &mut Fcinfo) -> PgResult<Datum> {
    let mcx = fcinfo.result_mcx();
    let typmod = fcinfo.arg_i32(1);
    let values = array_values(mcx, fcinfo.arg(0), |n| {
        check_dim::<E>(n)?;
        check_expected_dim(typmod, n)
    })?;
    from_values::<E>(mcx, values.len(), values.iter().copied())
}

/// halfvec_to_vector and vector_to_halfvec.
pub fn fc_convert<From: Elem, To: Elem>(_f: Option<&mut FmgrInfo>, fcinfo: &mut Fcinfo) -> PgResult<Datum> {
    // SAFETY: strict fn — arg0 vector, arg1 typmod.
    let v = unsafe { arg_vector::<From>(fcinfo, 0)? };
    check_dim::<To>(v.dim())?;
    check_expected_dim(fcinfo.arg_i32(1), v.dim())?;
    let mut b = VecBuilder::<To>::new(fcinfo.result_mcx(), v.dim())?;
    for (i, x) in v.iter().enumerate() {
        b.set_checked(i, x)?;
    }
    Ok(image_datum(b.image()))
}

pub fn fc_to_float4<E: Elem>(_f: Option<&mut FmgrInfo>, fcinfo: &mut Fcinfo) -> PgResult<Datum> {
    // SAFETY: strict fn — arg0 vector.
    let v = unsafe { arg_vector::<E>(fcinfo, 0)? };
    let mcx = fcinfo.result_mcx();
    let mut datums: PgVec<'_, Datum> = mcx::vec_with_capacity_in(mcx, v.dim())?;
    for i in 0..v.dim() {
        datums.push(Datum::from_f32(v.x(i)));
    }
    let img = arrayfuncs::construct_array(mcx, &datums, FLOAT4OID, 4, true, b'i')?;
    Ok(image_datum(img))
}

fn binary_2arg<'a, E: Elem>(fcinfo: &'a Fcinfo) -> PgResult<(VecView<'a, E>, VecView<'a, E>)> {
    // SAFETY: strict fns — args 0 and 1 are vectors.
    let a = unsafe { arg_vector::<E>(fcinfo, 0)? };
    let b = unsafe { arg_vector::<E>(fcinfo, 1)? };
    Ok((a, b))
}

pub fn fc_l2_distance<E: Elem>(_f: Option<&mut FmgrInfo>, fcinfo: &mut Fcinfo) -> PgResult<Datum> {
    let (a, b) = binary_2arg::<E>(fcinfo)?;
    check_dims(&a, &b)?;
    Ok(Datum::from_f64((l2_squared_distance(&a, &b) as f64).sqrt()))
}

pub fn fc_l2_squared_distance<E: Elem>(
    _f: Option<&mut FmgrInfo>,
    fcinfo: &mut Fcinfo,
) -> PgResult<Datum> {
    let (a, b) = binary_2arg::<E>(fcinfo)?;
    check_dims(&a, &b)?;
    Ok(Datum::from_f64(l2_squared_distance(&a, &b) as f64))
}

pub fn fc_inner_product<E: Elem>(_f: Option<&mut FmgrInfo>, fcinfo: &mut Fcinfo) -> PgResult<Datum> {
    let (a, b) = binary_2arg::<E>(fcinfo)?;
    check_dims(&a, &b)?;
    Ok(Datum::from_f64(inner_product(&a, &b) as f64))
}

pub fn fc_negative_inner_product<E: Elem>(
    _f: Option<&mut FmgrInfo>,
    fcinfo: &mut Fcinfo,
) -> PgResult<Datum> {
    let (a, b) = binary_2arg::<E>(fcinfo)?;
    check_dims(&a, &b)?;
    Ok(Datum::from_f64(-(inner_product(&a, &b) as f64)))
}

pub fn fc_cosine_distance<E: Elem>(_f: Option<&mut FmgrInfo>, fcinfo: &mut Fcinfo) -> PgResult<Datum> {
    let (a, b) = binary_2arg::<E>(fcinfo)?;
    check_dims(&a, &b)?;
    let mut similarity = cosine_similarity(&a, &b);
    if similarity > 1.0 {
        similarity = 1.0;
    } else if similarity < -1.0 {
        similarity = -1.0;
    }
    Ok(Datum::from_f64(1.0 - similarity))
}

pub fn fc_spherical_distance<E: Elem>(
    _f: Option<&mut FmgrInfo>,
    fcinfo: &mut Fcinfo,
) -> PgResult<Datum> {
    let (a, b) = binary_2arg::<E>(fcinfo)?;
    check_dims(&a, &b)?;
    let mut distance = inner_product(&a, &b) as f64;
    if distance > 1.0 {
        distance = 1.0;
    } else if distance < -1.0 {
        distance = -1.0;
    }
    Ok(Datum::from_f64(distance.acos() / core::f64::consts::PI))
}

pub fn fc_l1_distance<E: Elem>(_f: Option<&mut FmgrInfo>, fcinfo: &mut Fcinfo) -> PgResult<Datum> {
    let (a, b) = binary_2arg::<E>(fcinfo)?;
    check_dims(&a, &b)?;
    Ok(Datum::from_f64(l1_distance(&a, &b) as f64))
}

pub fn fc_dims<E: Elem>(_f: Option<&mut FmgrInfo>, fcinfo: &mut Fcinfo) -> PgResult<Datum> {
    // SAFETY: strict fn — arg0 vector.
    let a = unsafe { arg_vector::<E>(fcinfo, 0)? };
    Ok(Datum::from_i32(a.dim() as i32))
}

pub fn fc_norm<E: Elem>(_f: Option<&mut FmgrInfo>, fcinfo: &mut Fcinfo) -> PgResult<Datum> {
    // SAFETY: strict fn — arg0 vector.
    let a = unsafe { arg_vector::<E>(fcinfo, 0)? };
    Ok(Datum::from_f64(vector_norm(&a)))
}

/// The vector of length 1 in `a`'s direction; a zero vector stays as it is.
pub fn normalize<'m, E: Elem>(mcx: Mcx<'m>, a: &VecView<'_, E>) -> PgResult<PgVec<'m, u8>> {
    let mut b = VecBuilder::<E>::new(mcx, a.dim())?;
    let norm = vector_norm(a);
    if norm > 0.0 {
        for i in 0..a.dim() {
            b.set(i, (a.x(i) as f64 / norm) as f32);
            if b.get(i).is_infinite() {
                return Err(Box::new(adt_float::float_overflow_error()));
            }
        }
    }
    Ok(b.image())
}

pub fn fc_l2_normalize<E: Elem>(_f: Option<&mut FmgrInfo>, fcinfo: &mut Fcinfo) -> PgResult<Datum> {
    // SAFETY: strict fn — arg0 vector.
    let a = unsafe { arg_vector::<E>(fcinfo, 0)? };
    Ok(image_datum(normalize(fcinfo.result_mcx(), &a)?))
}

fn elementwise<E: Elem>(
    fcinfo: &mut Fcinfo,
    op: impl Fn(f32, f32) -> f32,
    check_underflow: bool,
) -> PgResult<Datum> {
    let (a, b) = binary_2arg::<E>(fcinfo)?;
    check_dims(&a, &b)?;
    let mut r = VecBuilder::<E>::new(fcinfo.result_mcx(), a.dim())?;
    for i in 0..a.dim() {
        r.set(i, op(a.x(i), b.x(i)));
    }
    for i in 0..a.dim() {
        let v = r.get(i);
        if v.is_infinite() {
            return Err(Box::new(adt_float::float_overflow_error()));
        }
        if check_underflow && v == 0.0 && !(a.x(i) == 0.0 || b.x(i) == 0.0) {
            return Err(Box::new(adt_float::float_underflow_error()));
        }
    }
    Ok(image_datum(r.image()))
}

pub fn fc_add<E: Elem>(_f: Option<&mut FmgrInfo>, fcinfo: &mut Fcinfo) -> PgResult<Datum> {
    elementwise::<E>(fcinfo, |x, y| x + y, false)
}

pub fn fc_sub<E: Elem>(_f: Option<&mut FmgrInfo>, fcinfo: &mut Fcinfo) -> PgResult<Datum> {
    elementwise::<E>(fcinfo, |x, y| x - y, false)
}

pub fn fc_mul<E: Elem>(_f: Option<&mut FmgrInfo>, fcinfo: &mut Fcinfo) -> PgResult<Datum> {
    elementwise::<E>(fcinfo, |x, y| x * y, true)
}

pub fn fc_concat<E: Elem>(_f: Option<&mut FmgrInfo>, fcinfo: &mut Fcinfo) -> PgResult<Datum> {
    let (a, b) = binary_2arg::<E>(fcinfo)?;
    let dim = a.dim() + b.dim();
    check_dim::<E>(dim)?;
    let mut r = VecBuilder::<E>::new(fcinfo.result_mcx(), dim)?;
    for i in 0..a.dim() {
        r.set(i, a.x(i));
    }
    for i in 0..b.dim() {
        r.set(a.dim() + i, b.x(i));
    }
    Ok(image_datum(r.image()))
}

// VarBit image: 4B varlena header, i32 bit length, zero-padded data bytes.
pub fn fc_binary_quantize<E: Elem>(_f: Option<&mut FmgrInfo>, fcinfo: &mut Fcinfo) -> PgResult<Datum> {
    // SAFETY: strict fn — arg0 vector.
    let a = unsafe { arg_vector::<E>(fcinfo, 0)? };
    let dim = a.dim();
    let nbytes = dim.div_ceil(8);
    let total = 4 + 4 + nbytes;
    let mut img: PgVec<'_, u8> = mcx::vec_with_capacity_in(fcinfo.result_mcx(), total)?;
    img.resize(total, 0);
    img[..4].copy_from_slice(&((total as u32) << 2).to_ne_bytes());
    img[4..8].copy_from_slice(&(dim as i32).to_ne_bytes());
    for i in 0..dim {
        if a.x(i) > 0.0 {
            img[8 + i / 8] |= 1 << (7 - (i % 8));
        }
    }
    Ok(image_datum(img))
}

pub fn fc_subvector<E: Elem>(_f: Option<&mut FmgrInfo>, fcinfo: &mut Fcinfo) -> PgResult<Datum> {
    // SAFETY: strict fn — arg0 vector, args 1-2 int4.
    let a = unsafe { arg_vector::<E>(fcinfo, 0)? };
    let mut start = fcinfo.arg_i32(1);
    let count = fcinfo.arg_i32(2);

    if count < 1 {
        check_dim::<E>(0)?;
    }
    let adim = a.dim() as i32;
    // start + count without i32 overflow (both checked positive / bounded).
    let end = if start > adim - count { adim + 1 } else { start + count };
    if start < 1 {
        start = 1;
    } else if start > adim {
        check_dim::<E>(0)?;
    }
    // C's CheckDim takes a signed dim: a negative (end - start) must raise
    // the 22000 "at least 1 dimension" error, not wrap through usize into
    // the 54000 max-dimension branch.
    let dim = end - start;
    if dim < 1 {
        check_dim::<E>(0)?;
    }
    let dim = dim as usize;
    check_dim::<E>(dim)?;
    let mut r = VecBuilder::<E>::new(fcinfo.result_mcx(), dim)?;
    for i in 0..dim {
        r.set(i, a.x((start - 1) as usize + i));
    }
    Ok(image_datum(r.image()))
}

pub fn fc_lt<E: Elem>(_f: Option<&mut FmgrInfo>, fcinfo: &mut Fcinfo) -> PgResult<Datum> {
    let (a, b) = binary_2arg::<E>(fcinfo)?;
    Ok(Datum::from_bool(vector_cmp_internal(&a, &b) < 0))
}

pub fn fc_le<E: Elem>(_f: Option<&mut FmgrInfo>, fcinfo: &mut Fcinfo) -> PgResult<Datum> {
    let (a, b) = binary_2arg::<E>(fcinfo)?;
    Ok(Datum::from_bool(vector_cmp_internal(&a, &b) <= 0))
}

pub fn fc_eq<E: Elem>(_f: Option<&mut FmgrInfo>, fcinfo: &mut Fcinfo) -> PgResult<Datum> {
    let (a, b) = binary_2arg::<E>(fcinfo)?;
    Ok(Datum::from_bool(vector_cmp_internal(&a, &b) == 0))
}

pub fn fc_ne<E: Elem>(_f: Option<&mut FmgrInfo>, fcinfo: &mut Fcinfo) -> PgResult<Datum> {
    let (a, b) = binary_2arg::<E>(fcinfo)?;
    Ok(Datum::from_bool(vector_cmp_internal(&a, &b) != 0))
}

pub fn fc_ge<E: Elem>(_f: Option<&mut FmgrInfo>, fcinfo: &mut Fcinfo) -> PgResult<Datum> {
    let (a, b) = binary_2arg::<E>(fcinfo)?;
    Ok(Datum::from_bool(vector_cmp_internal(&a, &b) >= 0))
}

pub fn fc_gt<E: Elem>(_f: Option<&mut FmgrInfo>, fcinfo: &mut Fcinfo) -> PgResult<Datum> {
    let (a, b) = binary_2arg::<E>(fcinfo)?;
    Ok(Datum::from_bool(vector_cmp_internal(&a, &b) > 0))
}

pub fn fc_cmp<E: Elem>(_f: Option<&mut FmgrInfo>, fcinfo: &mut Fcinfo) -> PgResult<Datum> {
    let (a, b) = binary_2arg::<E>(fcinfo)?;
    Ok(Datum::from_i32(vector_cmp_internal(&a, &b)))
}

struct StateArray<'a> {
    img: &'a [u8],
    n_items: usize,
}

impl<'a> StateArray<'a> {
    fn check(mcx: Mcx<'a>, d: Datum, caller: &str) -> PgResult<StateArray<'a>> {
        // SAFETY: caller passes a non-null float8[] state datum.
        let img = unsafe { detoasted_image(mcx, d)? };
        if arrayfuncs::arr_ndim(img) != 1
            || arrayfuncs::arr_dim(img, 0) < 1
            || arrayfuncs::arr_hasnull(img)
            || arrayfuncs::arr_elemtype(img) != FLOAT8OID
        {
            return Err(PgError::error(format!("{caller}: expected state array")).into());
        }
        Ok(StateArray {
            img,
            n_items: arrayfuncs::arr_dim(img, 0) as usize,
        })
    }

    // STATE_DIMS: dims[0] - 1.
    fn state_dims(&self) -> usize {
        self.n_items - 1
    }

    fn value(&self, i: usize) -> f64 {
        let off = arrayfuncs::arr_data_offset(self.img) + 8 * i;
        f64::from_ne_bytes(self.img[off..off + 8].try_into().unwrap())
    }
}

fn build_state_array<'m>(mcx: Mcx<'m>, vals: &[Datum]) -> PgResult<PgVec<'m, u8>> {
    arrayfuncs::construct_array(mcx, vals, FLOAT8OID, 8, true, b'd')
}

pub fn fc_accum<E: Elem>(_f: Option<&mut FmgrInfo>, fcinfo: &mut Fcinfo) -> PgResult<Datum> {
    let mcx = fcinfo.result_mcx();
    let state = StateArray::check(mcx, fcinfo.arg(0), &format!("{}_accum", E::NAME))?;
    // SAFETY: strict fn — arg1 vector.
    let newval = unsafe { arg_vector::<E>(fcinfo, 1)? };

    let mut dim = state.state_dims();
    let newarr = dim == 0;
    if newarr {
        dim = newval.dim();
    } else {
        check_expected_dim(dim as i32, newval.dim())?;
    }

    let n = state.value(0) + 1.0;
    let mut datums: PgVec<'_, Datum> = mcx::vec_with_capacity_in(mcx, dim + 1)?;
    datums.push(Datum::from_f64(n));
    if newarr {
        for i in 0..dim {
            datums.push(Datum::from_f64(newval.x(i) as f64));
        }
    } else {
        for i in 0..dim {
            let v = state.value(i + 1) + newval.x(i) as f64;
            if v.is_infinite() {
                return Err(Box::new(adt_float::float_overflow_error()));
            }
            datums.push(Datum::from_f64(v));
        }
    }
    Ok(image_datum(build_state_array(mcx, &datums)?))
}

/// Also halfvec's.
pub fn fc_vector_combine(_f: Option<&mut FmgrInfo>, fcinfo: &mut Fcinfo) -> PgResult<Datum> {
    let mcx = fcinfo.result_mcx();
    let s1 = StateArray::check(mcx, fcinfo.arg(0), "vector_combine")?;
    let s2 = StateArray::check(mcx, fcinfo.arg(1), "vector_combine")?;
    let (dim1, dim2) = (s1.state_dims(), s2.state_dims());
    let dim = if dim1 == 0 { dim2 } else { dim1 };
    if dim != 0 {
        check_dim::<f32>(dim)?;
    }
    if dim1 != 0 && dim2 != 0 {
        check_expected_dim(dim1 as i32, dim2)?;
    }
    let mut datums: PgVec<'_, Datum> = mcx::vec_with_capacity_in(mcx, dim + 1)?;
    datums.push(Datum::from_f64(s1.value(0) + s2.value(0)));
    for i in 1..=dim {
        datums.push(Datum::from_f64(match (dim1, dim2) {
            (0, _) => s2.value(i),
            (_, 0) => s1.value(i),
            _ => {
                let v = s1.value(i) + s2.value(i);
                if v.is_infinite() {
                    return Err(Box::new(adt_float::float_overflow_error()));
                }
                v
            }
        }));
    }
    Ok(image_datum(build_state_array(mcx, &datums)?))
}

pub fn fc_avg<E: Elem>(_f: Option<&mut FmgrInfo>, fcinfo: &mut Fcinfo) -> PgResult<Datum> {
    let mcx = fcinfo.result_mcx();
    let state = StateArray::check(mcx, fcinfo.arg(0), &format!("{}_avg", E::NAME))?;
    let n = state.value(0);
    if n == 0.0 {
        fcinfo.isnull = true;
        return Ok(Datum::null());
    }
    let dim = state.state_dims();
    check_dim::<E>(dim)?;
    let mut b = VecBuilder::<E>::new(mcx, dim)?;
    for i in 0..dim {
        b.set_checked(i, (state.value(i + 1) / n) as f32)?;
        check_element::<E>(b.get(i))?;
    }
    Ok(image_datum(b.image()))
}

#[cfg(test)]
mod tests {
    use super::*;

    // Upstream array_to_vector deconstructs through get_typlenbyvalalign +
    // deconstruct_array, so real[] converts (pgvector test/expected/cast.out);
    // deconstruct_array_builtin's table has no FLOAT4OID row.
    #[test]
    fn real_array_casts_to_vector() {
        let ctx = mcx::MemoryContext::new("pgvector-test");
        let mcx = ctx.mcx();
        let elems = [Datum::from_f32(1.0), Datum::from_f32(2.5), Datum::from_f32(-3.0)];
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
}
