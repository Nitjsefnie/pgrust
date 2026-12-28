//! The match marks beside a build.
use super::*;

pub(crate) fn region(b: &mut FunctionBuilder<'_>, env: &Env, consumed: Option<usize>) -> Value {
    let pb = b.load(Type::Ptr, env.ctx, hdr::PROGRAM as i32);
    let pp = b.load(Type::Ptr, pb, prog::PARTIAL as i32);
    match consumed {
        None => b.load(Type::Ptr, pp, partials::OWN as i32),
        Some(i) if i < 2 => b.load(Type::Ptr, pp, (partials::CONSUMED + 8 * i) as i32),
        Some(i) => {
            let m = b.load(Type::Ptr, pp, partials::MORE as i32);
            b.load(Type::Ptr, m, (8 * i) as i32)
        }
    }
}

/// The first mark's address in the build whose region is at `base`.
#[allow(dead_code)] // M7-PROBE's walk (B1) and join/drain_src.rs (M7-DRAIN B2) call it
pub(crate) fn marks_base(b: &mut FunctionBuilder<'_>, base: Value) -> Value {
    let p = b.conv(ConvOp::IntToPtr, Type::Ptr, base);
    let off = b.load(Type::I64, p, MARKS as i32);
    b.int_bin(IntBinOp::Add, base, off)
}

fn mark_at(b: &mut FunctionBuilder<'_>, marks: Value, recs: Value, rec: Value, size: u32) -> Value {
    let (rec, recs, marks) = (
        b.conv(ConvOp::PtrToInt, Type::I64, rec),
        b.conv(ConvOp::PtrToInt, Type::I64, recs),
        b.conv(ConvOp::PtrToInt, Type::I64, marks),
    );
    let (off, size) = (
        b.int_bin(IntBinOp::Sub, rec, recs),
        b.iconst(Type::I64, size as i64),
    );
    let i = b.int_bin(IntBinOp::Udiv, off, size);
    let a = b.int_bin(IntBinOp::Add, marks, i);
    b.conv(ConvOp::IntToPtr, Type::Ptr, a)
}

/// A plain store: every worker stores the same byte.
#[allow(dead_code)] // M7-PROBE's walk (B1)
pub(crate) fn mark(b: &mut FunctionBuilder<'_>, marks: Value, recs: Value, rec: Value, size: u32) {
    let (p, one) = (mark_at(b, marks, recs, rec, size), b.iconst(Type::I8, 1));
    b.store(p, 0, one);
}

/// RIGHT SEMI's test before its join qual.
pub(crate) fn marked(
    b: &mut FunctionBuilder<'_>,
    marks: Value,
    recs: Value,
    rec: Value,
    size: u32,
) -> Value {
    let p = mark_at(b, marks, recs, rec, size);
    let (v, z) = (b.load_zext(Type::I8, p, 0), b.iconst(Type::I64, 0));
    b.icmp(IntCond::Ne, v, z)
}
