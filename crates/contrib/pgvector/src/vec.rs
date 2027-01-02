use core::marker::PhantomData;

use mcx::{Mcx, PgVec};
use types_error::{
    PgError, PgResult, ERRCODE_DATA_EXCEPTION, ERRCODE_INVALID_TEXT_REPRESENTATION,
    ERRCODE_NUMERIC_VALUE_OUT_OF_RANGE, ERRCODE_PROGRAM_LIMIT_EXCEEDED,
};

mod kernels;
#[cfg(test)]
mod tests;

pub use kernels::*;

use crate::half::{f32_to_half, half_to_f32};

pub const VECTOR_MAX_DIM: usize = 16000;

// Payload layout after the 4-byte varlena header: i16 dim, i16 unused, E x[dim].
pub const VECTOR_PAYLOAD_HDR: usize = 4;

/// An element of a dense vector: `f32` (vector) or [`Half`] (halfvec). Everything computes in single precision.
pub trait Elem: Copy + 'static {
    const NAME: &'static str;
    const SIZE: usize;
    /// # Safety
    /// `p` is readable for `SIZE` bytes.
    unsafe fn load(p: *const u8) -> f32;
    /// Eight elements at once.
    /// # Safety
    /// `p` is readable for `8 * SIZE` bytes, and the processor has AVX and F16C.
    #[cfg(target_arch = "x86_64")]
    unsafe fn load8(p: *const u8) -> core::arch::x86_64::__m256;
    /// Writes the nearest value to the `SIZE` bytes of `to`; one too large for the type becomes infinite.
    fn store(to: &mut [u8], v: f32);
    /// The value as the binary format sends it, in `SIZE` bytes.
    fn bits(v: f32) -> u32;
    fn of_bits(bits: u32) -> f32;
}

impl Elem for f32 {
    const NAME: &'static str = "vector";
    const SIZE: usize = 4;
    #[inline(always)]
    unsafe fn load(p: *const u8) -> f32 {
        // SAFETY: the caller's.
        unsafe { (p as *const f32).read_unaligned() }
    }
    #[cfg(target_arch = "x86_64")]
    #[inline]
    #[target_feature(enable = "avx,f16c,fma")]
    unsafe fn load8(p: *const u8) -> core::arch::x86_64::__m256 {
        // SAFETY: the caller's.
        unsafe { core::arch::x86_64::_mm256_loadu_ps(p as *const f32) }
    }
    #[inline]
    fn store(to: &mut [u8], v: f32) {
        to.copy_from_slice(&v.to_ne_bytes());
    }
    fn bits(v: f32) -> u32 {
        v.to_bits()
    }
    fn of_bits(bits: u32) -> f32 {
        f32::from_bits(bits)
    }
}

#[derive(Clone, Copy)]
pub struct Half;

impl Elem for Half {
    const NAME: &'static str = "halfvec";
    const SIZE: usize = 2;
    #[inline(always)]
    unsafe fn load(p: *const u8) -> f32 {
        // SAFETY: the caller's.
        half_to_f32(unsafe { (p as *const u16).read_unaligned() })
    }
    #[cfg(target_arch = "x86_64")]
    #[inline]
    #[target_feature(enable = "avx,f16c,fma")]
    unsafe fn load8(p: *const u8) -> core::arch::x86_64::__m256 {
        use core::arch::x86_64::*;
        // SAFETY: the caller's.
        _mm256_cvtph_ps(unsafe { _mm_loadu_si128(p as *const __m128i) })
    }
    #[inline]
    fn store(to: &mut [u8], v: f32) {
        to.copy_from_slice(&f32_to_half(v).to_ne_bytes());
    }
    fn bits(v: f32) -> u32 {
        f32_to_half(v) as u32
    }
    fn of_bits(bits: u32) -> f32 {
        half_to_f32(bits as u16)
    }
}

#[derive(Clone, Copy)]
pub struct VecView<'a, E = f32> {
    data: &'a [u8],
    elem: PhantomData<E>,
}

impl<'a, E: Elem> VecView<'a, E> {
    pub fn from_payload(data: &'a [u8]) -> PgResult<VecView<'a, E>> {
        if data.len() < VECTOR_PAYLOAD_HDR {
            return Err(corrupt::<E>());
        }
        // Validate the raw stored dimension *before* any widening. The on-disk
        // dim is an i16, so a negative value (e.g. bytes FF FF = -1) would
        // sign-extend to a huge usize in dim(); reject it here so it can never
        // reach the unsafe distance kernels. A valid image always carries a
        // dim in 1..=VECTOR_MAX_DIM (all SQL constructors enforce that).
        let raw_dim = i16::from_ne_bytes([data[0], data[1]]);
        if raw_dim < 1 || raw_dim as usize > VECTOR_MAX_DIM {
            return Err(corrupt::<E>());
        }
        let v = VecView { data, elem: PhantomData };
        // Checked arithmetic so no dim can make `want` wrap to a value smaller
        // than the true element-array span and slip past the length check.
        let want = (v.dim())
            .checked_mul(E::SIZE)
            .and_then(|n| n.checked_add(VECTOR_PAYLOAD_HDR))
            .ok_or_else(corrupt::<E>)?;
        if data.len() < want {
            return Err(corrupt::<E>());
        }
        Ok(v)
    }

    #[inline]
    pub fn dim(&self) -> usize {
        i16::from_ne_bytes([self.data[0], self.data[1]]) as usize
    }

    #[inline]
    pub fn x(&self, i: usize) -> f32 {
        let off = VECTOR_PAYLOAD_HDR + i * E::SIZE;
        let bytes = &self.data[off..off + E::SIZE];
        // SAFETY: SIZE bytes, by the slice.
        unsafe { E::load(bytes.as_ptr()) }
    }

    #[inline]
    pub fn xs_ptr(&self) -> *const u8 {
        // SAFETY of use sites: dim()*SIZE readable bytes past VECTOR_PAYLOAD_HDR
        // (checked in from_payload); reads are unaligned loads.
        self.data[VECTOR_PAYLOAD_HDR..].as_ptr()
    }

    pub fn iter(&self) -> impl Iterator<Item = f32> + Clone + '_ {
        (0..self.dim()).map(|i| self.x(i))
    }
}

pub struct VecBuilder<'mcx, E = f32> {
    img: PgVec<'mcx, u8>,
    elem: PhantomData<E>,
}

// Full varlena image (4-byte header), zero-initialized elements like C InitVector.
impl<'mcx, E: Elem> VecBuilder<'mcx, E> {
    pub fn new(mcx: Mcx<'mcx>, dim: usize) -> PgResult<VecBuilder<'mcx, E>> {
        let size = 4 + VECTOR_PAYLOAD_HDR + dim * E::SIZE;
        let mut img: PgVec<'mcx, u8> = mcx::vec_with_capacity_in(mcx, size)?;
        img.resize(size, 0);
        let hdr = ((size as u32) << 2).to_ne_bytes();
        img[..4].copy_from_slice(&hdr);
        img[4..6].copy_from_slice(&(dim as i16).to_ne_bytes());
        Ok(VecBuilder { img, elem: PhantomData })
    }

    #[inline]
    pub fn set(&mut self, i: usize, v: f32) {
        let off = 4 + VECTOR_PAYLOAD_HDR + i * E::SIZE;
        E::store(&mut self.img[off..off + E::SIZE], v);
    }

    /// Like `set`, for a value from elsewhere: a finite one the type cannot hold is an error (Float4ToHalf).
    pub fn set_checked(&mut self, i: usize, v: f32) -> PgResult<()> {
        self.set(i, v);
        if v.is_finite() && self.get(i).is_infinite() {
            let mut scratch = [0u8; ryu::FLOAT_SHORTEST_DECIMAL_LEN];
            let n = ryu::float_to_shortest_decimal_bufn(v, &mut scratch);
            return Err(out_of_range::<E>(&scratch[..n]));
        }
        Ok(())
    }

    #[inline]
    pub fn get(&self, i: usize) -> f32 {
        let off = 4 + VECTOR_PAYLOAD_HDR + i * E::SIZE;
        let bytes = &self.img[off..off + E::SIZE];
        // SAFETY: SIZE bytes, by the slice.
        unsafe { E::load(bytes.as_ptr()) }
    }

    pub fn image(self) -> PgVec<'mcx, u8> {
        self.img
    }
}

#[track_caller]
#[cold]
fn corrupt<E: Elem>() -> Box<PgError> {
    PgError::error(format!("corrupt {} datum", E::NAME)).into()
}

#[track_caller]
#[cold]
fn out_of_range<E: Elem>(token: &[u8]) -> Box<PgError> {
    PgError::error(format!("\"{}\" is out of range for type {}", String::from_utf8_lossy(token), E::NAME))
        .with_sqlstate(ERRCODE_NUMERIC_VALUE_OUT_OF_RANGE)
        .into()
}

#[track_caller]
#[cold]
fn dim_error<E: Elem>() -> Box<PgError> {
    PgError::error(format!("{} must have at least 1 dimension", E::NAME))
        .with_sqlstate(ERRCODE_DATA_EXCEPTION)
        .into()
}

#[track_caller]
#[cold]
fn max_dim_error<E: Elem>() -> Box<PgError> {
    PgError::error(format!("{} cannot have more than {VECTOR_MAX_DIM} dimensions", E::NAME))
    .with_sqlstate(ERRCODE_PROGRAM_LIMIT_EXCEEDED)
    .into()
}

pub fn check_dim<E: Elem>(dim: usize) -> PgResult<()> {
    if dim < 1 {
        return Err(dim_error::<E>());
    }
    if dim > VECTOR_MAX_DIM {
        return Err(max_dim_error::<E>());
    }
    Ok(())
}

pub fn check_expected_dim(typmod: i32, dim: usize) -> PgResult<()> {
    if typmod != -1 && typmod as usize != dim {
        return Err(PgError::error(format!(
            "expected {typmod} dimensions, not {dim}"
        ))
        .with_sqlstate(ERRCODE_DATA_EXCEPTION)
        .into());
    }
    Ok(())
}

pub fn check_element<E: Elem>(value: f32) -> PgResult<()> {
    if value.is_nan() {
        return Err(PgError::error(format!("NaN not allowed in {}", E::NAME))
            .with_sqlstate(ERRCODE_DATA_EXCEPTION)
            .into());
    }
    if value.is_infinite() {
        return Err(PgError::error(format!("infinite value not allowed in {}", E::NAME))
            .with_sqlstate(ERRCODE_DATA_EXCEPTION)
            .into());
    }
    Ok(())
}

pub fn check_dims<E: Elem>(a: &VecView<'_, E>, b: &VecView<'_, E>) -> PgResult<()> {
    if a.dim() != b.dim() {
        return Err(PgError::error(format!(
            "different {} dimensions {} and {}",
            E::NAME,
            a.dim(),
            b.dim()
        ))
        .with_sqlstate(ERRCODE_DATA_EXCEPTION)
        .into());
    }
    Ok(())
}

pub(crate) fn vector_isspace(ch: u8) -> bool {
    // upstream vector.c vector_isspace includes '\v' (0x0b) and '\f' (0x0c).
    matches!(ch, b' ' | b'\t' | b'\n' | b'\r' | 0x0b | 0x0c)
}

#[track_caller]
#[cold]
pub(crate) fn invalid_text(typname: &str, lit: &[u8], detail: Option<&str>) -> Box<PgError> {
    let mut e = PgError::error(format!(
        "invalid input syntax for type {typname}: \"{}\"",
        String::from_utf8_lossy(lit)
    ))
    .with_sqlstate(ERRCODE_INVALID_TEXT_REPRESENTATION);
    if let Some(d) = detail {
        e = e.with_detail(d);
    }
    e.into()
}

// vector_in and halfvec_in: strtof-per-element between '[' ']'; `x` takes the values as the type holds them.
pub fn parse_vector<E: Elem>(lit: &[u8], typmod: i32, x: &mut [f32; VECTOR_MAX_DIM]) -> PgResult<usize> {
    let mut pt = 0usize;
    let n = lit.len();
    let mut dim = 0usize;

    while pt < n && vector_isspace(lit[pt]) {
        pt += 1;
    }
    if pt >= n || lit[pt] != b'[' {
        return Err(invalid_text(E::NAME, lit, Some("Vector contents must start with \"[\".")));
    }
    pt += 1;
    while pt < n && vector_isspace(lit[pt]) {
        pt += 1;
    }
    if pt < n && lit[pt] == b']' {
        return Err(dim_error::<E>());
    }

    loop {
        if dim == VECTOR_MAX_DIM {
            return Err(max_dim_error::<E>());
        }
        while pt < n && vector_isspace(lit[pt]) {
            pt += 1;
        }
        if pt >= n {
            return Err(invalid_text(E::NAME, lit, None));
        }
        let (val, consumed) = match strtof_prefix(&lit[pt..]) {
            Some(r) => r,
            None => return Err(invalid_text(E::NAME, lit, None)),
        };
        if let StrtofVal::Erange(tok_len) = val {
            return Err(out_of_range::<E>(&lit[pt..pt + tok_len]));
        }
        let StrtofVal::Ok(read) = val else { unreachable!() };
        let mut held = [0u8; 4];
        E::store(&mut held[..E::SIZE], read);
        // SAFETY: SIZE bytes were written.
        let val = unsafe { E::load(held.as_ptr()) };
        if val.is_infinite() && read.is_finite() {
            return Err(out_of_range::<E>(&lit[pt..pt + consumed]));
        }
        check_element::<E>(val)?;
        x[dim] = val;
        dim += 1;
        pt += consumed;

        while pt < n && vector_isspace(lit[pt]) {
            pt += 1;
        }
        if pt < n && lit[pt] == b',' {
            pt += 1;
        } else if pt < n && lit[pt] == b']' {
            pt += 1;
            break;
        } else {
            return Err(invalid_text(E::NAME, lit, None));
        }
    }

    while pt < n && vector_isspace(lit[pt]) {
        pt += 1;
    }
    if pt != n {
        return Err(invalid_text(E::NAME, lit, Some("Junk after closing right brace.")));
    }

    check_dim::<E>(dim)?;
    check_expected_dim(typmod, dim)?;
    Ok(dim)
}

pub enum StrtofVal {
    Ok(f32),
    // ERANGE with infinite result (overflow); payload = token length for the message.
    Erange(usize),
}

// libc strtof over a byte prefix: leading isspace skip, decimal/hex floats,
// inf/nan literals; underflow keeps the (denormal or zero) value like strtof.
pub fn strtof_prefix(s: &[u8]) -> Option<(StrtofVal, usize)> {
    let mut i = 0usize;
    // strtof skips C-locale isspace (VT included).
    while i < s.len() && pg_string::isspace_c_locale(s[i]) {
        i += 1;
    }
    let rest = &s[i..];
    let tok_len = float_token_len(rest)?;
    let token = core::str::from_utf8(&rest[..tok_len]).ok()?;
    let val: f32 = parse_float_token(token);
    if val.is_infinite() && !token_is_inf_literal(token) {
        return Some((StrtofVal::Erange(i + tok_len), i + tok_len));
    }
    Some((StrtofVal::Ok(val), i + tok_len))
}

fn token_is_inf_literal(tok: &str) -> bool {
    let t = tok.trim_start_matches(['+', '-']);
    t.len() >= 3 && t[..3].eq_ignore_ascii_case("inf")
}

fn parse_float_token(tok: &str) -> f32 {
    let neg = tok.starts_with('-');
    let t = tok.trim_start_matches(['+', '-']);
    if t.len() >= 3 && t[..3].eq_ignore_ascii_case("inf") {
        return if neg { f32::NEG_INFINITY } else { f32::INFINITY };
    }
    if t.len() >= 3 && t[..3].eq_ignore_ascii_case("nan") {
        return f32::NAN;
    }
    if t.len() >= 2 && t.as_bytes()[0] == b'0' && (t.as_bytes()[1] | 0x20) == b'x' {
        return parse_hex_f32(tok.as_bytes());
    }
    tok.parse::<f32>().unwrap_or(0.0)
}

// C99 hex-float grammar (strtof accepts it); round via f64 then narrow.
fn parse_hex_f32(tok: &[u8]) -> f32 {
    let mut i = 0usize;
    let mut neg = false;
    if i < tok.len() && (tok[i] == b'+' || tok[i] == b'-') {
        neg = tok[i] == b'-';
        i += 1;
    }
    i += 2; // 0x
    let mut mant: f64 = 0.0;
    let mut scale: f64 = 1.0;
    let mut seen_dot = false;
    while i < tok.len() {
        let c = tok[i];
        if c == b'.' {
            seen_dot = true;
            i += 1;
            continue;
        }
        let d = match (c as char).to_digit(16) {
            Some(d) => d,
            None => break,
        };
        mant = mant * 16.0 + d as f64;
        if seen_dot {
            scale *= 16.0;
        }
        i += 1;
    }
    mant /= scale;
    let mut exp: i32 = 0;
    if i < tok.len() && (tok[i] == b'p' || tok[i] == b'P') {
        i += 1;
        let mut eneg = false;
        if i < tok.len() && (tok[i] == b'+' || tok[i] == b'-') {
            eneg = tok[i] == b'-';
            i += 1;
        }
        while i < tok.len() && tok[i].is_ascii_digit() {
            exp = exp.saturating_mul(10).saturating_add((tok[i] - b'0') as i32);
            i += 1;
        }
        if eneg {
            exp = -exp;
        }
    }
    let v = mant * 2f64.powi(exp);
    (if neg { -v } else { v }) as f32
}

// Length of the leading strtof-recognizable token, or None.
fn float_token_len(s: &[u8]) -> Option<usize> {
    let mut i = 0usize;
    if i < s.len() && (s[i] == b'+' || s[i] == b'-') {
        i += 1;
    }
    let body = &s[i..];
    if body.len() >= 3 && body[..3].eq_ignore_ascii_case(b"inf") {
        if body.len() >= 8 && body[..8].eq_ignore_ascii_case(b"infinity") {
            return Some(i + 8);
        }
        return Some(i + 3);
    }
    if body.len() >= 3 && body[..3].eq_ignore_ascii_case(b"nan") {
        let mut j = 3;
        if body.len() > 3 && body[3] == b'(' {
            let mut k = 4;
            while k < body.len() && (body[k].is_ascii_alphanumeric() || body[k] == b'_') {
                k += 1;
            }
            if k < body.len() && body[k] == b')' {
                j = k + 1;
            }
        }
        return Some(i + j);
    }
    if body.len() >= 2
        && body[0] == b'0'
        && (body[1] == b'x' || body[1] == b'X')
        && body.len() > 2
        && (body[2].is_ascii_hexdigit() || body[2] == b'.')
    {
        let mut j = 2;
        let mut digits = 0;
        while j < body.len() && body[j].is_ascii_hexdigit() {
            j += 1;
            digits += 1;
        }
        if j < body.len() && body[j] == b'.' {
            j += 1;
            while j < body.len() && body[j].is_ascii_hexdigit() {
                j += 1;
                digits += 1;
            }
        }
        if digits == 0 {
            return None;
        }
        if j < body.len() && (body[j] == b'p' || body[j] == b'P') {
            let mut k = j + 1;
            if k < body.len() && (body[k] == b'+' || body[k] == b'-') {
                k += 1;
            }
            let e0 = k;
            while k < body.len() && body[k].is_ascii_digit() {
                k += 1;
            }
            if k > e0 {
                j = k;
            }
        }
        return Some(i + j);
    }
    let mut j = 0usize;
    let mut digits = 0;
    while j < body.len() && body[j].is_ascii_digit() {
        j += 1;
        digits += 1;
    }
    if j < body.len() && body[j] == b'.' {
        j += 1;
        while j < body.len() && body[j].is_ascii_digit() {
            j += 1;
            digits += 1;
        }
    }
    if digits == 0 {
        return None;
    }
    if j < body.len() && (body[j] == b'e' || body[j] == b'E') {
        let mut k = j + 1;
        if k < body.len() && (body[k] == b'+' || body[k] == b'-') {
            k += 1;
        }
        let e0 = k;
        while k < body.len() && body[k].is_ascii_digit() {
            k += 1;
        }
        if k > e0 {
            j = k;
        }
    }
    Some(i + j)
}
