//! The fingerprint of a hashed key.
use super::*;

/// A float's word in the set: equal words are equal values, `-0 = 0` and every NaN equal.
pub(crate) fn float_key(b: &mut FunctionBuilder<'_>, v: Value, f32: bool) -> Value {
    let v = match b.value_type(v) {
        Type::F64 => b.conv(ConvOp::Bitcast, Type::I64, v),
        Type::F32 => {
            let i = b.conv(ConvOp::Bitcast, Type::I32, v);
            b.conv(ConvOp::Zext, Type::I64, i)
        }
        _ => v,
    };
    crate::rep::word::hash::float_image(b, v, f32)
}

/// The Fp128 (lo, hi) of the by-reference value `v`, or (0, 0) when `valid` is false; a host error raises.
pub(crate) fn fp(
    b: &mut FunctionBuilder<'_>,
    env: &Env,
    v: Value,
    valid: Value,
    form: u64,
) -> (Value, Value) {
    let (l_val, l_out) = (b.create_block(&[]), b.create_block(&[Type::I64, Type::I64]));
    b.cond_br(valid, (l_val, &[]), (l_out, &[env.zero, env.zero]));
    b.switch_to(l_val);
    let p = if b.value_type(v) == Type::Ptr {
        v
    } else {
        b.conv(ConvOp::IntToPtr, Type::Ptr, v)
    };
    let s = b.declare_stack_slot(16, 8);
    let out = b.stack_addr(s);
    let f = host(
        b,
        "m6_hosted_fp",
        &[Type::Ptr, Type::I64, Type::Ptr],
        crate::rep::hosted::hash::fp_entry(),
    );
    let form = b.iconst(Type::I64, form as i64);
    let st = b
        .call_host(f, &[p, form, out], Some(Type::I64))
        .unwrap_or(env.zero);
    let bad = b.icmp(IntCond::Ne, st, env.zero);
    raise_if(b, env, bad);
    let (lo, hi) = (b.load(Type::I64, out, 0), b.load(Type::I64, out, 8));
    b.br(l_out, &[lo, hi]);
    b.switch_to(l_out);
    let o = b.block_params(l_out);
    (o[0], o[1])
}

/// `fp` of the class of `v` under the user key `spec`, whose hash or equality may raise.
pub(crate) fn user_fp(
    b: &mut FunctionBuilder<'_>,
    env: &Env,
    v: Value,
    valid: Value,
    spec: u64,
) -> (Value, Value) {
    let (l_val, l_out) = (b.create_block(&[]), b.create_block(&[Type::I64, Type::I64]));
    b.cond_br(valid, (l_val, &[]), (l_out, &[env.zero, env.zero]));
    b.switch_to(l_val);
    let p = if b.value_type(v) == Type::Ptr {
        v
    } else {
        b.conv(ConvOp::IntToPtr, Type::Ptr, v)
    };
    let Some(keys) = crate::frame::env::user_keys(b, env.ctx) else {
        crate::refuse!(
            env.node,
            Reason::Bug {
                payload: crate::frame::env::NO_USER_KEYS
            }
        )
    };
    let s = b.declare_stack_slot(16, 8);
    let out = b.stack_addr(s);
    let entry = gravity_kernels::contract::entry4::<gravity_kernels::typesem::userfp::UserFp>
        as *const () as usize;
    let f = host(
        b,
        "m6_user_fp",
        &[Type::Ptr, Type::I64, Type::Ptr, Type::I64, Type::Ptr],
        entry,
    );
    let spec = b.iconst(Type::I64, spec as i64);
    let st = b
        .call_host(f, &[env.ctx, keys, p, spec, out], Some(Type::I64))
        .unwrap_or(env.zero);
    let bad = b.icmp(IntCond::Ne, st, env.zero);
    raise_if(b, env, bad);
    let (lo, hi) = (b.load(Type::I64, out, 0), b.load(Type::I64, out, 8));
    b.br(l_out, &[lo, hi]);
    b.switch_to(l_out);
    let o = b.block_params(l_out);
    (o[0], o[1])
}

/// `fp` of the collation sort key of the string `v`.
pub(crate) fn coll_fp(
    b: &mut FunctionBuilder<'_>,
    env: &mut Env,
    node: i32,
    (v, valid): (Value, Value),
    coll: u32,
    tf: &TypeFacts,
) -> (Value, Value) {
    use crate::rep::varlena::hash::{out2, payload, ptr, raise_on, release};
    let (l_val, l_out) = (b.create_block(&[]), b.create_block(&[Type::I64, Type::I64]));
    b.cond_br(valid, (l_val, &[]), (l_out, &[env.zero, env.zero]));
    b.switch_to(l_val);
    let mut cx = env.lx(b, node);
    let p = ptr(cx.b, v);
    let (bytes, len, mark) = payload(&mut cx, p, tf);
    let (out, oid) = (out2(cx.b), cx.b.iconst(Type::I64, i64::from(coll)));
    let flags = HostFlags {
        may_error: true,
        touches_memory: true,
        ..HostFlags::default()
    };
    let f = cx.b.declare_host_once(
        "text_strnxfrm",
        &[Type::Ptr, Type::Ptr, Type::I64, Type::I64, Type::Ptr],
        Some(Type::I64),
        gravity_kernels::host_abi::text_strnxfrm as *const () as usize,
        flags,
    );
    let st =
        cx.b.call_host(f, &[env.ctx, bytes, len, oid, out], Some(Type::I64))
            .unwrap_or(env.zero);
    raise_on(&mut cx, st);
    let (lo, hi) = (cx.b.load(Type::I64, out, 0), cx.b.load(Type::I64, out, 8));
    release(&mut cx, mark); // D2239: a detoasted copy goes back once the sort key's image is taken (rep key.coll's order)
    cx.b.br(l_out, &[lo, hi]);
    cx.b.switch_to(l_out);
    let o = cx.b.block_params(l_out);
    let r = (o[0], o[1]);
    env.memo = cx.memo;
    r
}
