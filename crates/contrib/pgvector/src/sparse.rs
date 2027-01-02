//! sparsevec.c: a vector that keeps its elements other than zero, each with its index.

use datum::Datum;
use mcx::{Mcx, PgVec};
use types_error::{
    PgError, PgResult, ERRCODE_DATA_EXCEPTION, ERRCODE_INVALID_PARAMETER_VALUE,
    ERRCODE_NUMERIC_VALUE_OUT_OF_RANGE, ERRCODE_PROGRAM_LIMIT_EXCEEDED,
};
use types_fmgr::{cstring_result, FmgrInfo, FunctionCallInfoBaseData as Fcinfo};

use crate::funcs::{arg_vector, array_values, image_datum, integer_typmod};
use crate::vec::{
    check_dim as check_dense_dim, check_expected_dim, invalid_text, strtof_prefix, vector_isspace,
    Elem, StrtofVal, VecBuilder,
};

pub const SPARSEVEC_MAX_DIM: i32 = 1_000_000_000;
pub const SPARSEVEC_MAX_NNZ: usize = 16000;

// Payload after the 4-byte varlena header: i32 dim, i32 nnz, i32 unused, i32 indices[nnz], f32 values[nnz].
// The indices count from 0 and ascend.
const HDR: usize = 12;

#[derive(Clone, Copy)]
pub struct SparseView<'a> {
    dim: i32,
    indices: &'a [[u8; 4]],
    values: &'a [[u8; 4]],
}

fn corrupt() -> Box<PgError> {
    PgError::error("corrupt sparsevec datum").into()
}

impl<'a> SparseView<'a> {
    pub fn from_payload(data: &'a [u8]) -> PgResult<SparseView<'a>> {
        let (head, rest) = data.split_first_chunk::<HDR>().ok_or_else(corrupt)?;
        let int =
            |at: usize| i32::from_ne_bytes([head[at], head[at + 1], head[at + 2], head[at + 3]]);
        let nnz = usize::try_from(int(4)).map_err(|_| corrupt())?;
        let words = rest.as_chunks::<4>().0;
        if int(0) < 1 || nnz > SPARSEVEC_MAX_NNZ || words.len() < 2 * nnz {
            return Err(corrupt());
        }
        let (indices, values) = words[..2 * nnz].split_at(nnz);
        Ok(SparseView {
            dim: int(0),
            indices,
            values,
        })
    }

    pub fn dim(&self) -> i32 {
        self.dim
    }

    pub fn nnz(&self) -> usize {
        self.indices.len()
    }

    #[inline]
    fn index(&self, i: usize) -> i32 {
        i32::from_ne_bytes(self.indices[i])
    }

    #[inline]
    fn value(&self, i: usize) -> f32 {
        f32::from_ne_bytes(self.values[i])
    }

    fn values(&self) -> impl Iterator<Item = f32> + Clone + 'a {
        self.values.iter().map(|v| f32::from_ne_bytes(*v))
    }

    fn pairs(&self) -> impl Iterator<Item = (i32, f32)> + Clone + 'a {
        self.indices
            .iter()
            .map(|i| i32::from_ne_bytes(*i))
            .zip(self.values())
    }
}

/// The full image of a sparsevec of `nnz` elements.
fn build<'m>(
    mcx: Mcx<'m>,
    dim: i32,
    nnz: usize,
    elements: impl Iterator<Item = (i32, f32)>,
) -> PgResult<PgVec<'m, u8>> {
    let size = 4 + HDR + 8 * nnz;
    let mut img: PgVec<'m, u8> = mcx::vec_with_capacity_in(mcx, size)?;
    img.resize(size, 0);
    img[..4].copy_from_slice(&((size as u32) << 2).to_ne_bytes());
    img[4..8].copy_from_slice(&dim.to_ne_bytes());
    img[8..12].copy_from_slice(&(nnz as i32).to_ne_bytes());
    let (indices, values) = img[4 + HDR..].split_at_mut(4 * nnz);
    let places = indices
        .as_chunks_mut::<4>()
        .0
        .iter_mut()
        .zip(values.as_chunks_mut::<4>().0);
    for ((i, v), (index, value)) in places.zip(elements) {
        *i = index.to_ne_bytes();
        *v = value.to_ne_bytes();
    }
    Ok(img)
}

#[track_caller]
#[cold]
fn data_error(message: impl Into<String>) -> Box<PgError> {
    PgError::error(message.into())
        .with_sqlstate(ERRCODE_DATA_EXCEPTION)
        .into()
}

#[track_caller]
#[cold]
fn limit_error(message: impl Into<String>) -> Box<PgError> {
    PgError::error(message.into())
        .with_sqlstate(ERRCODE_PROGRAM_LIMIT_EXCEEDED)
        .into()
}

fn check_dims(a: &SparseView<'_>, b: &SparseView<'_>) -> PgResult<()> {
    if a.dim != b.dim {
        return Err(data_error(format!(
            "different sparsevec dimensions {} and {}",
            a.dim, b.dim
        )));
    }
    Ok(())
}

fn check_dim(dim: i32) -> PgResult<()> {
    if dim < 1 {
        return Err(data_error("sparsevec must have at least 1 dimension"));
    }
    if dim > SPARSEVEC_MAX_DIM {
        return Err(limit_error(format!(
            "sparsevec cannot have more than {SPARSEVEC_MAX_DIM} dimensions"
        )));
    }
    Ok(())
}

fn too_many_elements() -> Box<PgError> {
    limit_error(format!(
        "sparsevec cannot have more than {SPARSEVEC_MAX_NNZ} non-zero elements"
    ))
}

fn check_nnz(nnz: i32, dim: i32) -> PgResult<()> {
    if nnz < 0 {
        return Err(data_error(
            "sparsevec cannot have negative number of elements",
        ));
    }
    if nnz as usize > SPARSEVEC_MAX_NNZ {
        return Err(too_many_elements());
    }
    if nnz > dim {
        return Err(limit_error(
            "sparsevec cannot have more elements than dimensions",
        ));
    }
    Ok(())
}

fn check_index(index: i32, before: Option<i32>, dim: i32) -> PgResult<()> {
    if index < 0 || index >= dim {
        return Err(data_error("sparsevec index out of bounds"));
    }
    match before {
        Some(b) if index < b => Err(data_error("sparsevec indices must be in ascending order")),
        Some(b) if index == b => Err(data_error("sparsevec indices must not contain duplicates")),
        _ => Ok(()),
    }
}

fn check_element(value: f32) -> PgResult<()> {
    if value.is_nan() {
        return Err(data_error("NaN not allowed in sparsevec"));
    }
    if value.is_infinite() {
        return Err(data_error("infinite value not allowed in sparsevec"));
    }
    Ok(())
}

/// strtol in base 10 over the start of `s`: the value, held within `i64`, and the bytes read.
fn strtol_prefix(s: &[u8]) -> Option<(i64, usize)> {
    let blank = s
        .iter()
        .take_while(|c| pg_string::isspace_c_locale(**c))
        .count();
    let sign = s.get(blank).copied().filter(|c| matches!(c, b'+' | b'-'));
    let start = blank + sign.is_some() as usize;
    let digits = s[start..].iter().take_while(|c| c.is_ascii_digit()).count();
    if digits == 0 {
        return None;
    }
    let value = s[start..start + digits].iter().fold(0i64, |v, c| {
        let d = (c - b'0') as i64;
        if sign == Some(b'-') {
            v.saturating_mul(10).saturating_sub(d)
        } else {
            v.saturating_mul(10).saturating_add(d)
        }
    });
    Some((value, start + digits))
}

/// Whether a number that strtof read as zero was written as another one, which C reports as ERANGE.
fn underflowed(token: &[u8]) -> bool {
    let token = token.trim_ascii_start();
    let digits = token
        .strip_prefix(b"-")
        .or(token.strip_prefix(b"+"))
        .unwrap_or(token);
    let (digits, exponent) = match digits {
        [b'0', b'x' | b'X', rest @ ..] => (rest, b'p'),
        _ => (digits, b'e'),
    };
    digits
        .iter()
        .take_while(|c| c.to_ascii_lowercase() != exponent)
        .any(|c| !matches!(c, b'0' | b'.'))
}

/// The dimensions and the elements, in ascending order of their indices.
fn parse(lit: &[u8], typmod: i32) -> PgResult<(i32, Vec<(i32, f32)>)> {
    let invalid = |detail: Option<&str>| invalid_text("sparsevec", lit, detail);
    let max_nnz = 1 + lit.iter().filter(|c| **c == b',').count();
    if max_nnz > SPARSEVEC_MAX_NNZ {
        return Err(too_many_elements());
    }
    let mut elements: Vec<(i32, f32)> = ::mcx::std_vec_with_capacity("pgvector", max_nnz)?;
    let mut pt = 0;
    let blanks = |pt: &mut usize| {
        *pt += lit[*pt..]
            .iter()
            .take_while(|c| vector_isspace(**c))
            .count()
    };

    blanks(&mut pt);
    if lit.get(pt) != Some(&b'{') {
        return Err(invalid(Some("Vector contents must start with \"{\".")));
    }
    pt += 1;
    blanks(&mut pt);
    if lit.get(pt) == Some(&b'}') {
        pt += 1;
    } else {
        loop {
            let (index, read) = strtol_prefix(&lit[pt..]).ok_or_else(|| invalid(None))?;
            let index = index.clamp(i32::MIN as i64 + 1, i32::MAX as i64) as i32;
            pt += read;
            blanks(&mut pt);
            if lit.get(pt) != Some(&b':') {
                return Err(invalid(None));
            }
            pt += 1;
            blanks(&mut pt);
            let (value, read) = strtof_prefix(&lit[pt..]).ok_or_else(|| invalid(None))?;
            let token = &lit[pt..pt + read];
            let value = match value {
                StrtofVal::Ok(v) if v != 0.0 || !underflowed(token) => v,
                _ => {
                    return Err(PgError::error(format!(
                        "\"{}\" is out of range for type sparsevec",
                        String::from_utf8_lossy(token)
                    ))
                    .with_sqlstate(ERRCODE_NUMERIC_VALUE_OUT_OF_RANGE)
                    .into())
                }
            };
            check_element(value)?;
            if value != 0.0 {
                // From 1 in SQL, from 0 within.
                elements.push((index - 1, value));
            }
            pt += read;
            blanks(&mut pt);
            pt += 1;
            match lit.get(pt - 1) {
                Some(b',') => {}
                Some(b'}') => break,
                _ => return Err(invalid(None)),
            }
        }
    }

    blanks(&mut pt);
    if lit.get(pt) != Some(&b'/') {
        return Err(invalid(Some("Unexpected end of input.")));
    }
    pt += 1;
    let (dim, read) = strtol_prefix(&lit[pt..]).ok_or_else(|| invalid(None))?;
    let dim = dim.clamp(i32::MIN as i64, i32::MAX as i64) as i32;
    pt += read;
    blanks(&mut pt);
    if pt != lit.len() {
        return Err(invalid(Some("Junk after closing.")));
    }

    check_dim(dim)?;
    check_expected(typmod, dim)?;
    elements.sort_unstable_by_key(|e| e.0);
    let mut before = None;
    for (index, _) in &elements {
        check_index(*index, before, dim)?;
        before = Some(*index);
    }
    Ok((dim, elements))
}

fn check_expected(typmod: i32, dim: i32) -> PgResult<()> {
    check_expected_dim(typmod, dim as usize)
}

// SAFETY contract of callers: arg i is a non-null sparsevec (strict fns).
unsafe fn arg_sparse<'a>(fcinfo: &'a Fcinfo, i: usize) -> PgResult<SparseView<'a>> {
    SparseView::from_payload(unsafe { fcinfo.arg_varlena_packed(i)? }.data())
}

fn two<'a>(fcinfo: &'a Fcinfo) -> PgResult<(SparseView<'a>, SparseView<'a>)> {
    // SAFETY: strict fns — args 0 and 1 are sparsevecs.
    unsafe { Ok((arg_sparse(fcinfo, 0)?, arg_sparse(fcinfo, 1)?)) }
}

fn two_alike<'a>(fcinfo: &'a Fcinfo) -> PgResult<(SparseView<'a>, SparseView<'a>)> {
    let (a, b) = two(fcinfo)?;
    check_dims(&a, &b)?;
    Ok((a, b))
}

pub fn fc_in(_f: Option<&mut FmgrInfo>, fcinfo: &mut Fcinfo) -> PgResult<Datum> {
    // SAFETY: strict input fn — arg0 cstring, arg2 typmod.
    let lit = unsafe { fcinfo.arg_cstring(0) }.to_bytes();
    let (dim, elements) = parse(lit, fcinfo.arg_i32(2))?;
    Ok(image_datum(build(
        fcinfo.result_mcx(),
        dim,
        elements.len(),
        elements.iter().copied(),
    )?))
}

pub fn fc_out(_f: Option<&mut FmgrInfo>, fcinfo: &mut Fcinfo) -> PgResult<Datum> {
    // SAFETY: strict fn — arg0 sparsevec.
    let a = unsafe { arg_sparse(fcinfo, 0)? };
    let mut out: PgVec<'_, u8> = mcx::vec_with_capacity_in(
        fcinfo.result_mcx(),
        (12 + ryu::FLOAT_SHORTEST_DECIMAL_LEN) * a.nnz() + 15,
    )?;
    let mut scratch = [0u8; ryu::FLOAT_SHORTEST_DECIMAL_LEN];
    out.push(b'{');
    for (i, (index, value)) in a.pairs().enumerate() {
        if i > 0 {
            out.push(b',');
        }
        let n = numutils::pg_ltoa(index.wrapping_add(1), &mut scratch);
        mcx::vec_append_bytes(&mut out, &scratch[..n])?;
        out.push(b':');
        let n = ryu::float_to_shortest_decimal_bufn(value, &mut scratch);
        mcx::vec_append_bytes(&mut out, &scratch[..n])?;
    }
    mcx::vec_append_bytes(&mut out, b"}/")?;
    let n = numutils::pg_ltoa(a.dim, &mut scratch);
    mcx::vec_append_bytes(&mut out, &scratch[..n])?;
    out.push(0);
    Ok(cstring_result(out))
}

pub fn fc_typmod_in(_f: Option<&mut FmgrInfo>, fcinfo: &mut Fcinfo) -> PgResult<Datum> {
    let typmod = integer_typmod(fcinfo)?;
    let bad = |message: String| {
        Err(PgError::error(message)
            .with_sqlstate(ERRCODE_INVALID_PARAMETER_VALUE)
            .into())
    };
    if typmod < 1 {
        return bad("dimensions for type sparsevec must be at least 1".into());
    }
    if typmod > SPARSEVEC_MAX_DIM {
        return bad(format!(
            "dimensions for type sparsevec cannot exceed {SPARSEVEC_MAX_DIM}"
        ));
    }
    Ok(Datum::from_i32(typmod))
}

pub fn fc_recv(_f: Option<&mut FmgrInfo>, fcinfo: &mut Fcinfo) -> PgResult<Datum> {
    // SAFETY: recv arg0 is the live StringInfo per the recv ABI.
    let buf = unsafe { fcinfo.arg_stringinfo(0) };
    let dim = pqformat::pq_getmsgint(buf, 4)? as i32;
    let nnz = pqformat::pq_getmsgint(buf, 4)? as i32;
    let unused = pqformat::pq_getmsgint(buf, 4)? as i32;
    check_dim(dim)?;
    check_nnz(nnz, dim)?;
    check_expected(fcinfo.arg_i32(2), dim)?;
    if unused != 0 {
        return Err(data_error(format!("expected unused to be 0, not {unused}")));
    }
    let nnz = nnz as usize;
    let mut elements: Vec<(i32, f32)> = ::mcx::std_vec_with_capacity("pgvector", nnz)?;
    for i in 0..nnz {
        let index = pqformat::pq_getmsgint(buf, 4)? as i32;
        check_index(index, i.checked_sub(1).map(|b| elements[b].0), dim)?;
        elements.push((index, 0.0));
    }
    for e in &mut elements {
        e.1 = pqformat::pq_getmsgfloat4(buf)?;
        check_element(e.1)?;
        if e.1 == 0.0 {
            return Err(data_error(
                "binary representation of sparsevec cannot contain zero values",
            ));
        }
    }
    Ok(image_datum(build(
        fcinfo.result_mcx(),
        dim,
        nnz,
        elements.iter().copied(),
    )?))
}

pub fn fc_send(_f: Option<&mut FmgrInfo>, fcinfo: &mut Fcinfo) -> PgResult<Datum> {
    // SAFETY: strict fn — arg0 sparsevec.
    let a = unsafe { arg_sparse(fcinfo, 0)? };
    let mut buf = pqformat::pq_begintypsend(fcinfo.result_mcx())?;
    for head in [a.dim, a.nnz() as i32, 0] {
        pqformat::pq_sendint(&mut buf, head as u32, 4)?;
    }
    for (index, _) in a.pairs() {
        pqformat::pq_sendint(&mut buf, index as u32, 4)?;
    }
    for value in a.values() {
        pqformat::pq_sendfloat4(&mut buf, value)?;
    }
    Ok(types_fmgr::varlena_result(pqformat::pq_endtypsend(buf)))
}

pub fn fc_typmod(_f: Option<&mut FmgrInfo>, fcinfo: &mut Fcinfo) -> PgResult<Datum> {
    // SAFETY: strict fn — arg0 sparsevec, arg1 typmod.
    let a = unsafe { arg_sparse(fcinfo, 0)? };
    check_expected(fcinfo.arg_i32(1), a.dim)?;
    Ok(fcinfo.arg(0))
}

/// The elements of a dense vector that are not zero.
fn from_dense<'m>(
    mcx: Mcx<'m>,
    dim: usize,
    dense: impl Iterator<Item = f32> + Clone,
) -> PgResult<PgVec<'m, u8>> {
    let elements = (0i32..).zip(dense).filter(|e| e.1 != 0.0);
    let nnz = elements.clone().count();
    check_nnz(nnz as i32, dim as i32)?;
    build(mcx, dim as i32, nnz, elements)
}

/// vector_to_sparsevec and halfvec_to_sparsevec.
pub fn fc_from_vector<E: Elem>(_f: Option<&mut FmgrInfo>, fcinfo: &mut Fcinfo) -> PgResult<Datum> {
    // SAFETY: strict fn — arg0 vector, arg1 typmod.
    let v = unsafe { arg_vector::<E>(fcinfo, 0)? };
    check_dim(v.dim() as i32)?;
    check_expected_dim(fcinfo.arg_i32(1), v.dim())?;
    Ok(image_datum(from_dense(
        fcinfo.result_mcx(),
        v.dim(),
        v.iter(),
    )?))
}

/// sparsevec_to_vector and sparsevec_to_halfvec.
pub fn fc_to_vector<E: Elem>(_f: Option<&mut FmgrInfo>, fcinfo: &mut Fcinfo) -> PgResult<Datum> {
    // SAFETY: strict fn — arg0 sparsevec, arg1 typmod.
    let a = unsafe { arg_sparse(fcinfo, 0)? };
    check_dense_dim::<E>(a.dim as usize)?;
    check_expected(fcinfo.arg_i32(1), a.dim)?;
    let mut b = VecBuilder::<E>::new(fcinfo.result_mcx(), a.dim as usize)?;
    for (index, value) in a.pairs() {
        if index < 0 || index >= a.dim {
            return Err(PgError::error("index out of bounds").into());
        }
        b.set_checked(index as usize, value)?;
    }
    Ok(image_datum(b.image()))
}

pub fn fc_from_array(_f: Option<&mut FmgrInfo>, fcinfo: &mut Fcinfo) -> PgResult<Datum> {
    let mcx = fcinfo.result_mcx();
    let typmod = fcinfo.arg_i32(1);
    let values = array_values(mcx, fcinfo.arg(0), |n| {
        check_dim(n as i32)?;
        check_expected_dim(typmod, n)
    })?;
    let img = from_dense(mcx, values.len(), values.iter().copied())?;
    for v in values.iter() {
        check_element(*v)?;
    }
    Ok(image_datum(img))
}

/// Calls `f` for each index that either vector has, with both values, in ascending order.
#[inline(always)]
fn merge(a: &SparseView<'_>, b: &SparseView<'_>, mut f: impl FnMut(Option<f32>, Option<f32>)) {
    let mut j = 0;
    for i in 0..a.nnz() {
        let at = a.index(i);
        while j < b.nnz() && b.index(j) < at {
            f(None, Some(b.value(j)));
            j += 1;
        }
        if j < b.nnz() && b.index(j) == at {
            f(Some(a.value(i)), Some(b.value(j)));
            j += 1;
        } else {
            f(Some(a.value(i)), None);
        }
    }
    for j in j..b.nnz() {
        f(None, Some(b.value(j)));
    }
}

/// The sum over each index of `of` the difference.
fn sum_differences(a: &SparseView<'_>, b: &SparseView<'_>, of: impl Fn(f32) -> f32) -> f64 {
    let mut distance = 0.0f32;
    merge(a, b, |x, y| {
        distance += of(x.unwrap_or(0.0) - y.unwrap_or(0.0))
    });
    distance as f64
}

fn l2_squared(a: &SparseView<'_>, b: &SparseView<'_>) -> f64 {
    sum_differences(a, b, |d| d * d)
}

fn inner_product(a: &SparseView<'_>, b: &SparseView<'_>) -> f64 {
    let mut distance = 0.0f32;
    merge(a, b, |x, y| {
        if let (Some(x), Some(y)) = (x, y) {
            distance += x * y;
        }
    });
    distance as f64
}

pub fn fc_l2_distance(_f: Option<&mut FmgrInfo>, fcinfo: &mut Fcinfo) -> PgResult<Datum> {
    let (a, b) = two_alike(fcinfo)?;
    Ok(Datum::from_f64(l2_squared(&a, &b).sqrt()))
}

pub fn fc_l2_squared_distance(_f: Option<&mut FmgrInfo>, fcinfo: &mut Fcinfo) -> PgResult<Datum> {
    let (a, b) = two_alike(fcinfo)?;
    Ok(Datum::from_f64(l2_squared(&a, &b)))
}

pub fn fc_inner_product(_f: Option<&mut FmgrInfo>, fcinfo: &mut Fcinfo) -> PgResult<Datum> {
    let (a, b) = two_alike(fcinfo)?;
    Ok(Datum::from_f64(inner_product(&a, &b)))
}

pub fn fc_negative_inner_product(
    _f: Option<&mut FmgrInfo>,
    fcinfo: &mut Fcinfo,
) -> PgResult<Datum> {
    let (a, b) = two_alike(fcinfo)?;
    Ok(Datum::from_f64(-inner_product(&a, &b)))
}

pub fn fc_cosine_distance(_f: Option<&mut FmgrInfo>, fcinfo: &mut Fcinfo) -> PgResult<Datum> {
    let (a, b) = two_alike(fcinfo)?;
    let squares = |v: &SparseView<'_>| v.values().fold(0.0f32, |n, x| n + x * x) as f64;
    let similarity = inner_product(&a, &b) / (squares(&a) * squares(&b)).sqrt();
    // A zero vector's NaN passes through clamp.
    Ok(Datum::from_f64(1.0 - similarity.clamp(-1.0, 1.0)))
}

pub fn fc_l1_distance(_f: Option<&mut FmgrInfo>, fcinfo: &mut Fcinfo) -> PgResult<Datum> {
    let (a, b) = two_alike(fcinfo)?;
    Ok(Datum::from_f64(sum_differences(&a, &b, f32::abs)))
}

pub fn fc_dims(_f: Option<&mut FmgrInfo>, fcinfo: &mut Fcinfo) -> PgResult<Datum> {
    // SAFETY: strict fn — arg0 sparsevec.
    Ok(Datum::from_i32(unsafe { arg_sparse(fcinfo, 0)? }.dim))
}

fn norm(a: &SparseView<'_>) -> f64 {
    a.values().fold(0.0, |n, x| n + x as f64 * x as f64).sqrt()
}

pub fn fc_l2_norm(_f: Option<&mut FmgrInfo>, fcinfo: &mut Fcinfo) -> PgResult<Datum> {
    // SAFETY: strict fn — arg0 sparsevec.
    Ok(Datum::from_f64(norm(&unsafe { arg_sparse(fcinfo, 0)? })))
}

/// The vector of length 1 in `a`'s direction, without the elements that become zero.
pub fn normalize<'m>(mcx: Mcx<'m>, a: &SparseView<'_>) -> PgResult<PgVec<'m, u8>> {
    let norm = norm(a);
    if norm == 0.0 {
        return build(mcx, a.dim, 0, core::iter::empty());
    }
    let scaled = a.pairs().map(|(i, x)| (i, (x as f64 / norm) as f32));
    if scaled.clone().any(|e| e.1.is_infinite()) {
        return Err(Box::new(adt_float::float_overflow_error()));
    }
    let kept = scaled.filter(|e| e.1 != 0.0);
    build(mcx, a.dim, kept.clone().count(), kept)
}

pub fn fc_l2_normalize(_f: Option<&mut FmgrInfo>, fcinfo: &mut Fcinfo) -> PgResult<Datum> {
    // SAFETY: strict fn — arg0 sparsevec.
    let a = unsafe { arg_sparse(fcinfo, 0)? };
    Ok(image_datum(normalize(fcinfo.result_mcx(), &a)?))
}

/// Values before dimensions, as arrays compare.
fn compare(a: &SparseView<'_>, b: &SparseView<'_>) -> i32 {
    let below_zero = |v: f32, yes: i32| if v < 0.0 { yes } else { -yes };
    let both = a.nnz().min(b.nnz());
    for i in 0..both {
        let (ai, bi, ax, bx) = (a.index(i), b.index(i), a.value(i), b.value(i));
        if ai < bi {
            return below_zero(ax, -1);
        }
        if ai > bi {
            return below_zero(bx, 1);
        }
        if ax < bx {
            return -1;
        }
        if ax > bx {
            return 1;
        }
    }
    if a.nnz() < b.nnz() && b.index(both) < a.dim {
        return below_zero(b.value(both), 1);
    }
    if a.nnz() > b.nnz() && a.index(both) < b.dim {
        return below_zero(a.value(both), -1);
    }
    a.dim.cmp(&b.dim) as i32
}

macro_rules! compared {
    ($($name:ident $op:tt),*) => {$(
        pub fn $name(_f: Option<&mut FmgrInfo>, fcinfo: &mut Fcinfo) -> PgResult<Datum> {
            let (a, b) = two(fcinfo)?;
            Ok(Datum::from_bool(compare(&a, &b) $op 0))
        }
    )*};
}
compared!(fc_lt <, fc_le <=, fc_eq ==, fc_ne !=, fc_ge >=, fc_gt >);

pub fn fc_cmp(_f: Option<&mut FmgrInfo>, fcinfo: &mut Fcinfo) -> PgResult<Datum> {
    let (a, b) = two(fcinfo)?;
    Ok(Datum::from_i32(compare(&a, &b)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn image(cx: &mcx::MemoryContext, lit: &str) -> Vec<u8> {
        let (dim, e) = parse(lit.as_bytes(), -1).unwrap();
        build(cx.mcx(), dim, e.len(), e.iter().copied()).unwrap()[4..].to_vec()
    }

    fn refusal(lit: &str) -> String {
        parse(lit.as_bytes(), -1)
            .err()
            .unwrap()
            .message()
            .to_string()
    }

    #[test]
    fn text_is_read_as_pgvector_reads_it() {
        let ok = |lit: &str| parse(lit.as_bytes(), -1).unwrap();
        assert_eq!(ok("{1:1.5,3:3.5}/5"), (5, vec![(0, 1.5), (2, 3.5)]));
        assert_eq!(ok(" { 3 : 2 , 1 : 1 } / 5 "), (5, vec![(0, 1.0), (2, 2.0)]));
        assert_eq!(ok("{}/5"), (5, vec![]));
        assert_eq!(ok("{1:0,2:-0}/5"), (5, vec![]));
        assert!(refusal("{1:1e-46}/1").contains("\"1e-46\" is out of range for type sparsevec"));
        assert!(refusal("{1:4e38}/1").contains("\"4e38\" is out of range"));
        assert!(refusal("{1:NaN}/1").contains("NaN not allowed in sparsevec"));
        assert_eq!(refusal("{0:1}/1"), "sparsevec index out of bounds");
        assert_eq!(
            refusal("{99999999999999999999:1}/5"),
            "sparsevec index out of bounds"
        );
        assert_eq!(
            refusal("{1:1,1:2}/2"),
            "sparsevec indices must not contain duplicates"
        );
        assert_eq!(refusal("{}/0"), "sparsevec must have at least 1 dimension");
        for bad in [
            "", "{", "{1}/1", "{1:}/1", "{1:1,}/1", "{1:1}", "{1:1}/", "{1:1}/1a", "1:1/1",
            "{1:1/1",
        ] {
            assert!(
                refusal(bad).starts_with("invalid input syntax for type sparsevec"),
                "{bad}"
            );
        }
    }

    #[test]
    fn distances_meet_every_element_once() {
        let cx = mcx::MemoryContext::new("t");
        let (a, b) = (
            image(&cx, "{1:1,3:2,4:-3,9:1}/9"),
            image(&cx, "{2:5,3:4,4:1,5:1,7:2}/9"),
        );
        let (a, b) = (
            SparseView::from_payload(&a).unwrap(),
            SparseView::from_payload(&b).unwrap(),
        );
        for (x, y) in [(&a, &b), (&b, &a)] {
            assert_eq!(l2_squared(x, y), 1.0 + 25.0 + 4.0 + 16.0 + 1.0 + 4.0 + 1.0);
            assert_eq!(inner_product(x, y), 8.0 - 3.0);
            assert_eq!(
                sum_differences(x, y, f32::abs),
                1.0 + 5.0 + 2.0 + 4.0 + 1.0 + 2.0 + 1.0
            );
        }
    }

    #[test]
    fn comparison_sees_the_zeros_between() {
        let cx = mcx::MemoryContext::new("t");
        let order =
            ["{1:-1}/2", "{}/1", "{2:-1}/2", "{}/2", "{2:1}/2", "{1:1}/2"].map(|l| image(&cx, l));
        for (i, x) in order.iter().enumerate() {
            for (j, y) in order.iter().enumerate() {
                let (x, y) = (
                    SparseView::from_payload(x).unwrap(),
                    SparseView::from_payload(y).unwrap(),
                );
                assert_eq!(compare(&x, &y), i.cmp(&j) as i32, "{i} {j}");
            }
        }
    }

    #[test]
    fn a_damaged_value_is_refused() {
        let cx = mcx::MemoryContext::new("t");
        let good = image(&cx, "{1:1,3:2}/5");
        assert!(SparseView::from_payload(&good).is_ok());
        assert!(SparseView::from_payload(&good[..good.len() - 1]).is_err());
        for (at, v) in [(0, 0i32), (0, -1), (4, -1), (4, 3), (4, i32::MAX)] {
            let mut bad = good.clone();
            bad[at..at + 4].copy_from_slice(&v.to_ne_bytes());
            assert!(SparseView::from_payload(&bad).is_err(), "{at} {v}");
        }
    }
}
