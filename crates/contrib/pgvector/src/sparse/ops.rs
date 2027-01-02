//! What sparsevec converts to and computes.

use super::*;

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
pub(super) fn sum_differences(
    a: &SparseView<'_>,
    b: &SparseView<'_>,
    of: impl Fn(f32) -> f32,
) -> f64 {
    let mut distance = 0.0f32;
    merge(a, b, |x, y| {
        distance += of(x.unwrap_or(0.0) - y.unwrap_or(0.0))
    });
    distance as f64
}

pub(super) fn l2_squared(a: &SparseView<'_>, b: &SparseView<'_>) -> f64 {
    sum_differences(a, b, |d| d * d)
}

pub(super) fn inner_product(a: &SparseView<'_>, b: &SparseView<'_>) -> f64 {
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
pub(super) fn compare(a: &SparseView<'_>, b: &SparseView<'_>) -> i32 {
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
