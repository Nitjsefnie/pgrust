//! The sums behind the distances. pgvector sums in eight lanes with fused multiplications where the processor has them
//! (its intrinsics for halfvec, its compiler for vector) and one after the other elsewhere.

use super::*;

/// What a kernel sums, in up to three sums at once.
trait Sums {
    const N: usize;
    fn one(a: f32, b: f32, sums: &mut [f32; 3]);
    #[cfg(target_arch = "x86_64")]
    unsafe fn eight(
        a: core::arch::x86_64::__m256,
        b: core::arch::x86_64::__m256,
        sums: &mut [core::arch::x86_64::__m256; 3],
    );
}

macro_rules! sums {
    ($name:ident, $n:literal, |$a:ident, $b:ident, $s:ident| $one:block, $eight:block) => {
        struct $name;
        impl Sums for $name {
            const N: usize = $n;
            #[inline(always)]
            fn one($a: f32, $b: f32, $s: &mut [f32; 3]) $one
            #[cfg(target_arch = "x86_64")]
            #[inline]
            #[target_feature(enable = "avx,f16c,fma")]
            unsafe fn eight($a: core::arch::x86_64::__m256, $b: core::arch::x86_64::__m256, $s: &mut [core::arch::x86_64::__m256; 3]) {
                use core::arch::x86_64::*;
                $eight
            }
        }
    };
}

sums!(Squares, 1, |a, b, s| { s[0] += (a - b) * (a - b) }, {
    let diff = _mm256_sub_ps(a, b);
    s[0] = _mm256_fmadd_ps(diff, diff, s[0]);
});
sums!(Products, 1, |a, b, s| { s[0] += a * b }, {
    s[0] = _mm256_fmadd_ps(a, b, s[0])
});
sums!(
    Cosine,
    3,
    |a, b, s| {
        s[0] += a * b;
        s[1] += a * a;
        s[2] += b * b
    },
    {
        s[0] = _mm256_fmadd_ps(a, b, s[0]);
        s[1] = _mm256_fmadd_ps(a, a, s[1]);
        s[2] = _mm256_fmadd_ps(b, b, s[2]);
    }
);
sums!(Absolutes, 1, |a, b, s| { s[0] += (a - b).abs() }, {
    s[0] = _mm256_add_ps(
        s[0],
        _mm256_andnot_ps(_mm256_set1_ps(-0.0), _mm256_sub_ps(a, b)),
    );
});

/// # Safety
/// Both pointers are readable for the elements `from..dim`.
#[inline(always)]
unsafe fn sum_each<E: Elem, S: Sums>(
    pa: *const u8,
    pb: *const u8,
    from: usize,
    dim: usize,
    sums: &mut [f32; 3],
) {
    for i in from..dim {
        // SAFETY: the caller's.
        let (a, b) = unsafe { (E::load(pa.add(i * E::SIZE)), E::load(pb.add(i * E::SIZE))) };
        S::one(a, b, sums);
    }
}

/// # Safety
/// As `sum_each` from 0, and the processor has the features.
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx,f16c,fma")]
unsafe fn sum_eights<E: Elem, S: Sums>(pa: *const u8, pb: *const u8, dim: usize) -> [f32; 3] {
    use core::arch::x86_64::*;
    let mut wide = [_mm256_setzero_ps(); 3];
    let whole = dim / 8 * 8;
    for i in (0..whole).step_by(8) {
        // SAFETY: i + 8 <= dim.
        unsafe {
            S::eight(
                E::load8(pa.add(i * E::SIZE)),
                E::load8(pb.add(i * E::SIZE)),
                &mut wide,
            )
        };
    }
    let mut sums = [0.0f32; 3];
    for (sum, w) in sums.iter_mut().zip(wide).take(S::N) {
        let mut lanes = [0.0f32; 8];
        // SAFETY: eight lanes fit.
        unsafe { _mm256_storeu_ps(lanes.as_mut_ptr(), w) };
        *sum = lanes[1..].iter().fold(lanes[0], |t, x| t + x);
    }
    // SAFETY: the caller's.
    unsafe { sum_each::<E, S>(pa, pb, whole, dim, &mut sums) };
    sums
}

fn sums<E: Elem, S: Sums>(a: &VecView<'_, E>, b: &VecView<'_, E>) -> [f32; 3] {
    let (pa, pb, dim) = (a.xs_ptr(), b.xs_ptr(), a.dim().min(b.dim()));
    #[cfg(target_arch = "x86_64")]
    if dim >= 8
        && std::arch::is_x86_feature_detected!("f16c")
        && std::arch::is_x86_feature_detected!("fma")
    {
        // SAFETY: from_payload bounds both buffers to their dims; f16c and fma come with avx.
        return unsafe { sum_eights::<E, S>(pa, pb, dim) };
    }
    let mut sums = [0.0f32; 3];
    // SAFETY: as above.
    unsafe { sum_each::<E, S>(pa, pb, 0, dim, &mut sums) };
    sums
}

pub fn l2_squared_distance<E: Elem>(a: &VecView<'_, E>, b: &VecView<'_, E>) -> f32 {
    sums::<E, Squares>(a, b)[0]
}

pub fn inner_product<E: Elem>(a: &VecView<'_, E>, b: &VecView<'_, E>) -> f32 {
    sums::<E, Products>(a, b)[0]
}

pub fn cosine_similarity<E: Elem>(a: &VecView<'_, E>, b: &VecView<'_, E>) -> f64 {
    let [similarity, norma, normb] = sums::<E, Cosine>(a, b);
    similarity as f64 / ((norma as f64) * (normb as f64)).sqrt()
}

pub fn l1_distance<E: Elem>(a: &VecView<'_, E>, b: &VecView<'_, E>) -> f32 {
    sums::<E, Absolutes>(a, b)[0]
}

pub fn vector_norm<E: Elem>(a: &VecView<'_, E>) -> f64 {
    a.iter().fold(0.0, |n, x| n + x as f64 * x as f64).sqrt()
}

pub fn vector_cmp_internal<E: Elem>(a: &VecView<'_, E>, b: &VecView<'_, E>) -> i32 {
    let dim = a.dim().min(b.dim());
    for i in 0..dim {
        if a.x(i) < b.x(i) {
            return -1;
        }
        if a.x(i) > b.x(i) {
            return 1;
        }
    }
    if a.dim() < b.dim() {
        return -1;
    }
    if a.dim() > b.dim() {
        return 1;
    }
    0
}
