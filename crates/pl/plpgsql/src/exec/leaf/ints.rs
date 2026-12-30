use super::super::*;
use types_nodes::primnodes::{BoolExpr, BoolExprType, Const, FuncExpr, OpExpr, Param};

/// How deep a program's stack may grow; a deeper expression keeps the general path.
const DEPTH: usize = 8;

#[derive(Clone, Copy, Debug, PartialEq)]
enum Op {
    Var4(u32),
    Var8(u32),
    Lit(i64),
    Add,
    Sub,
    Mul,
    Div,
    Mod,
    Eq,
    Ne,
    Lt,
    Gt,
    Le,
    Ge,
    And,
    Or,
    Not,
    /// The result of an int4 function: out of its range the general path raises the error.
    Fit4,
}

/// A leaf expression over int4 and int8 variables as a postfix program; empty for any other leaf. It answers only what
/// is not null and raises nothing: the general path evaluates the rest again, which these functions allow, being pure.
#[derive(Debug)]
pub(in super::super) struct Ints {
    ops: Box<[Op]>,
    ret: Oid,
}

const INT8: Oid = 20;
const INT4: Oid = 23;
const BOOL: Oid = 16;

/// pg_proc numbers of the functions over int4 and int8, with whether the result is an int4.
fn op_of(func: Oid) -> Option<(Op, bool)> {
    Some(match func {
        463 | 1274 | 1278 => (Op::Add, false),
        464 | 1275 | 1279 => (Op::Sub, false),
        465 | 1276 | 1280 => (Op::Mul, false),
        466 | 1277 | 1281 => (Op::Div, false),
        945 => (Op::Mod, false),
        177 => (Op::Add, true),
        181 => (Op::Sub, true),
        141 => (Op::Mul, true),
        154 => (Op::Div, true),
        156 => (Op::Mod, true),
        65 | 467 | 474 | 852 => (Op::Eq, false),
        144 | 468 | 475 | 853 => (Op::Ne, false),
        66 | 469 | 476 | 854 => (Op::Lt, false),
        147 | 470 | 477 | 855 => (Op::Gt, false),
        149 | 471 | 478 | 856 => (Op::Le, false),
        150 | 472 | 479 | 857 => (Op::Ge, false),
        _ => return None,
    })
}

impl Ints {
    pub(super) fn of(func: &PlFunction, node: types_nodes::Node<'static>) -> Ints {
        let mut ops = Vec::new();
        let ret = push(func, node, 0, &mut ops);
        // a lone variable or constant is as quick on the general path, and may carry a type modifier
        let ops = if ret.is_some() && ops.len() > 1 {
            ops
        } else {
            Vec::new()
        };
        Ints {
            ops: ops.into(),
            ret: ret.unwrap_or(0),
        }
    }

    #[inline]
    pub(super) fn eval(&self, datums: &[DatumVal]) -> Option<Datum> {
        let (mut st, mut n) = ([0i64; DEPTH], 0usize);
        for op in &self.ops {
            let v = match *op {
                Op::Var4(d) | Op::Var8(d) => {
                    let DatumVal::Var {
                        value,
                        isnull: false,
                        exp: None,
                        ..
                    } = &datums[d as usize]
                    else {
                        return None;
                    };
                    n += 1;
                    if matches!(op, Op::Var4(_)) {
                        value.as_i32() as i64
                    } else {
                        value.as_i64()
                    }
                }
                Op::Lit(v) => {
                    n += 1;
                    v
                }
                Op::Not => (st[(n - 1) % DEPTH] == 0) as i64,
                Op::Fit4 => i32::try_from(st[(n - 1) % DEPTH]).ok()? as i64,
                _ => {
                    n -= 1;
                    let (a, b) = (st[(n - 1) % DEPTH], st[n % DEPTH]);
                    match *op {
                        Op::Add => a.checked_add(b)?,
                        Op::Sub => a.checked_sub(b)?,
                        Op::Mul => a.checked_mul(b)?,
                        Op::Div => a.checked_div(b)?,
                        Op::Mod => a.checked_rem(b)?,
                        Op::Eq => (a == b) as i64,
                        Op::Ne => (a != b) as i64,
                        Op::Lt => (a < b) as i64,
                        Op::Gt => (a > b) as i64,
                        Op::Le => (a <= b) as i64,
                        Op::Ge => (a >= b) as i64,
                        Op::And => a & b,
                        _ => a | b,
                    }
                }
            };
            st[(n - 1) % DEPTH] = v;
        }
        match self.ret {
            _ if n != 1 => None,
            INT8 => Some(Datum::from_i64(st[0])),
            INT4 => Some(Datum::from_i32(st[0] as i32)),
            _ => Some(Datum::from_bool(st[0] != 0)),
        }
    }
}

/// Appends `node`, whose value lands at stack position `at`; its type, or None where it is no such expression.
fn push(
    func: &PlFunction,
    node: types_nodes::Node<'static>,
    at: usize,
    ops: &mut Vec<Op>,
) -> Option<Oid> {
    if at >= DEPTH {
        return None;
    }
    let mut call = |f: Oid, ret: Oid, args: &[types_nodes::Node<'static>]| {
        for (i, &a) in args.iter().enumerate() {
            let t = push(func, a, at + i, ops)?;
            if t != INT4 && t != INT8 {
                return None;
            }
        }
        match (f, args.len()) {
            // int8(int4) and int4(int8)
            (481, 1) => {}
            (480, 1) => ops.push(Op::Fit4),
            (_, 2) => {
                let (op, fit) = op_of(f)?;
                ops.push(op);
                if fit {
                    ops.push(Op::Fit4);
                }
            }
            _ => return None,
        }
        Some(ret)
    };
    if let Some(c) = node.as_variant::<Const>() {
        let v = match c.consttype {
            _ if c.constisnull => return None,
            INT4 => c.constvalue.as_i32() as i64,
            INT8 => c.constvalue.as_i64(),
            BOOL => c.constvalue.as_bool() as i64,
            _ => return None,
        };
        ops.push(Op::Lit(v));
        Some(c.consttype)
    } else if let Some(p) = node.as_variant::<Param>() {
        let dno = (p.paramid - 1) as u32;
        let PlDatum::Var(v) = func.datums.get(dno as usize)? else {
            return None;
        };
        // a variable of the server's own (CASE) takes another type while it runs
        if v.datatype.typoid != p.paramtype || v.refname.starts_with("__") {
            return None;
        }
        ops.push(match p.paramtype {
            INT4 => Op::Var4(dno),
            INT8 => Op::Var8(dno),
            _ => return None,
        });
        Some(p.paramtype)
    } else if let Some(f) = node.as_variant::<FuncExpr>() {
        call(f.funcid, f.funcresulttype, f.args.as_slice())
    } else if let Some(o) = node.as_variant::<OpExpr>() {
        call(o.opfuncid, o.opresulttype, o.args.as_slice())
    } else if let Some(b) = node.as_variant::<BoolExpr>() {
        let op = match b.boolop {
            BoolExprType::AND_EXPR => Op::And,
            BoolExprType::OR_EXPR => Op::Or,
            BoolExprType::NOT_EXPR => Op::Not,
        };
        for (i, &a) in b.args.as_slice().iter().enumerate() {
            if push(func, a, at + i.min(1), ops)? != BOOL {
                return None;
            }
            if i > 0 || op == Op::Not {
                ops.push(op);
            }
        }
        Some(BOOL)
    } else {
        None
    }
}
