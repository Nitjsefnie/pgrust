//! Where a run's row holds each column (face/runs.rs `Shape`): in a word or a sort key's. Never NULL integer
//! keys share a pair: it compares as two words whatever they hold.
use gravity_decompose::catalog::typefacts::TypeFacts;
use gravity_decompose::ops::shared::sort::SortKey;
use gravity_ir::builder::FunctionBuilder;
use gravity_ir::{ConvOp, IntBinOp, IntCond, Type, Value};
use gravity_program::{LifeId, NumTypmod, Rep, Until};
use types_nodes::list::NodeList;

use crate::cell::{At, Cell, CellHome, CellLife, Nullable};
use crate::face::runs::{Col, Form, Shape};

/// A datum word by number, or the key whose word gives the value back (`turn`: bits to flip).
#[derive(Clone, Copy)]
pub(crate) enum Slot {
    Word(u16),
    Key { key: u16, turn: u64 },
    Part(Part),
}

/// An integer's low `bits` in its order, from bit `shift` of row word `at` on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Part {
    at: u16,
    shift: u32,
    bits: u32,
    signed: bool,
    turn: u64,
}

impl Part {
    fn new((bits, signed): (u32, bool), desc: bool, at: u16, shift: u32) -> Part {
        let turn = if signed { !0 << (bits - 1) } else { 0 };
        let turn = turn ^ if desc { !0 } else { 0 };
        let turn = if signed {
            turn
        } else {
            turn & u64::MAX >> (64 - bits)
        };
        Part {
            at,
            shift,
            bits,
            signed,
            turn,
        }
    }

    fn ty(&self) -> Type {
        match self.bits {
            8 => Type::I8,
            16 => Type::I16,
            32 => Type::I32,
            _ => Type::I64,
        }
    }

    fn put(&self, b: &mut FunctionBuilder<'_>, v: Value) -> Value {
        let turn = b.const_raw(Type::I64, self.turn);
        let w = b.int_bin(IntBinOp::Xor, v, turn);
        if self.bits == 64 {
            return w;
        }
        let (mask, shift) = (
            b.const_raw(Type::I64, u64::MAX >> (64 - self.bits)),
            b.iconst(Type::I64, self.shift as i64),
        );
        let w = b.int_bin(IntBinOp::And, w, mask);
        b.int_bin(IntBinOp::Shl, w, shift)
    }

    fn get(&self, b: &mut FunctionBuilder<'_>, p: Value) -> Value {
        let mut w = b.load(self.ty(), p, 8 * self.at as i32 + self.shift as i32 / 8);
        if self.bits < 64 {
            w = b.conv(
                if self.signed {
                    ConvOp::Sext
                } else {
                    ConvOp::Zext
                },
                Type::I64,
                w,
            );
        }
        let turn = b.const_raw(Type::I64, self.turn);
        b.int_bin(IntBinOp::Xor, w, turn)
    }
}

/// The first key of each pair, and where the columns of shared pairs lie. `never`: the columns never NULL (exact_feed.rs `alone`).
pub(crate) fn pack(
    cols: &[Col],
    keys: &[SortKey],
    tlist: Option<&NodeList<'_>>,
    by_cmp: &[bool],
    never: u64,
) -> (Vec<SortKey>, Vec<Option<Part>>) {
    let mut parts = vec![None; cols.len()]; // alloc: Program
    let mut pairs: Vec<(SortKey, usize, u32)> = Vec::with_capacity(keys.len()); // alloc: Program
    for (i, k) in keys.iter().enumerate() {
        let col = |k: &SortKey| crate::rep::keylane::key_col(k, tlist, cols.len()).map(usize::from);
        let fits = |c: &usize| {
            *c < 64 && never >> c & 1 != 0 && !by_cmp[*c] && !k.hashed && int(&cols[*c]).is_some()
        };
        let c = col(k).filter(fits).filter(|c| {
            keys.iter()
                .enumerate()
                .all(|(j, x)| j == i || col(x) != Some(*c))
        });
        let Some((c, own)) = c.and_then(|c| Some((c, int(&cols[c])?))) else {
            pairs.push((*k, usize::MAX, 0)); // alloc: Program
            continue;
        };
        let bits = own.0;
        let open = pairs
            .last()
            .filter(|p| p.1 != usize::MAX && p.0.apart == k.apart)
            .map(|p| p.2.next_multiple_of(bits));
        let from = open.filter(|at| at + bits <= 128);
        let (pair, from) = match from {
            Some(at) => (pairs.len() - 1, at),
            None => (pairs.len(), 0),
        };
        parts[c] = Some(Part::new(
            own,
            k.desc,
            2 * pair as u16 + (from / 64) as u16,
            64 - from % 64 - bits,
        ));
        match pairs.get_mut(pair) {
            Some(p) => (p.1, p.2) = (cols.len(), from + bits),
            None => pairs.push((*k, c, bits)), // alloc: Program
        }
    }
    pairs
        .iter()
        .filter(|p| p.1 < cols.len())
        .for_each(|p| parts[p.1] = None);
    (pairs.iter().map(|p| p.0).collect(), parts) // alloc: Program
}

/// The bits of the integer `c` holds, and whether it is signed.
fn int(c: &Col) -> Option<(u32, bool)> {
    match c.form {
        Form::Word if is_datum(&c.tf) => Some((
            8 * c.tf.typlen as u32,
            c.tf.image.int_signed() == Some(true),
        )),
        Form::Num(_) => Some((64, true)),
        _ => None,
    }
}

/// Whether the type's order word (`int_order`) is the datum itself, widened to 64 bits.
fn is_datum(tf: &TypeFacts) -> bool {
    let wide = |signed| match tf.typlen {
        1 => tf.base == types_core::catalog::BOOLOID,
        2 | 4 => true,
        _ => signed,
    };
    tf.byval && tf.image.int_signed().is_some_and(wide)
}

/// Each column's place and the datum words' count. `by_cmp`: the columns a comparator reads.
pub(crate) fn places(
    cols: &[Col],
    keys: &[SortKey],
    tlist: Option<&NodeList<'_>>,
    by_cmp: &[bool],
    parts: &[Option<Part>],
) -> (Vec<Slot>, u32) {
    let mut words = 0;
    let place = |(c, col): (usize, &Col)| {
        if let Some(p) = parts[c] {
            return Slot::Part(p);
        }
        let own =
            |k: &SortKey| crate::rep::keylane::key_col(k, tlist, cols.len()) == Some(c as u16);
        let key = keys
            .iter()
            .position(own)
            .filter(|_| !by_cmp[c] && int(col).is_some());
        if let Some(i) = key {
            return Slot::Key {
                key: i as u16,
                turn: if keys[i].desc { !(1 << 63) } else { 1 << 63 },
            };
        }
        words += 1;
        Slot::Word(words as u16 - 1)
    };
    let slots = cols.iter().enumerate().map(place).collect(); // alloc: Program
    (slots, words)
}

pub(crate) fn null_byte(b: &mut FunctionBuilder<'_>, row: Value, at: Option<i32>, null: Value) {
    if let Some(at) = at {
        let nb = b.conv(ConvOp::Zext, Type::I8, null);
        b.store(row, at, nb);
    }
}

impl Shape {
    /// The offsets of column `c`'s datum word and null byte (none: `bare`); none for a column read from its key.
    pub(crate) fn word_at(&self, c: usize) -> Option<(i32, Option<i32>)> {
        let datums = 16 * self.keys.len() as i32;
        match self.slots[c] {
            Slot::Word(w) => Some((
                datums + 8 * w as i32,
                (!self.bare).then_some(datums + 8 * self.words as i32 + w as i32),
            )),
            Slot::Key { .. } | Slot::Part(_) => None,
        }
    }

    /// Column `c` of a row the run's reader fetched, valid until its next row; a code word renders through its producer's site.
    pub(crate) fn cell(&self, c: usize, never: bool) -> Cell {
        let col = &self.cols[c];
        let life = CellLife {
            until: Until::Row,
            home: CellHome::FrameSlot,
        };
        let null = if never {
            Nullable::Never
        } else {
            Nullable::Maybe
        };
        let (typid, mut num) = (col.tf.typid, NumTypmod::NONE);
        let rep = match col.form {
            Form::Word if col.tf.typlen == -2 => Rep::CstrPtr,
            Form::Word => Rep::Word {
                bytes: col.tf.typlen as u8,
            },
            Form::Num(facts) => {
                num = facts;
                crate::ops::sort::numbers::rep(facts)
            }
            Form::Image { .. } => Rep::FixedPtr {
                len: col.tf.typlen as u16,
            },
            Form::Var { .. } => Rep::VarlenaPtr,
            Form::Code { dict, producer } => {
                let (rep, life) = (Rep::Code { dict }, LifeId(producer));
                return Cell::of_record(rep, typid, num, life, c as u16, null);
            }
        };
        let at = At::Slot(c as u16);
        Cell {
            rep,
            typid,
            num,
            life,
            at,
            null,
        }
    }

    /// `pairs` with the shared ones laid from the columns' datum words `vals`.
    pub(crate) fn share(
        &self,
        b: &mut FunctionBuilder<'_>,
        vals: &[(Value, Value)],
        pairs: &mut [[Value; 2]],
    ) {
        for (i, pair) in pairs.iter_mut().enumerate() {
            let parts = || {
                self.slots.iter().zip(vals).filter_map(|(s, v)| {
                    if let Slot::Part(p) = s {
                        (p.at as usize / 2 == i).then_some((p, v.0))
                    } else {
                        None
                    }
                })
            };
            if parts().next().is_none() {
                continue;
            }
            for (j, w) in pair.iter_mut().enumerate() {
                let mut of_word = None;
                for (p, v) in parts().filter(|(p, _)| p.at as usize % 2 == j) {
                    let x = p.put(b, v);
                    of_word = Some(of_word.map_or(x, |w| b.int_bin(IntBinOp::Or, w, x)));
                }
                *w = of_word.unwrap_or_else(|| b.iconst(Type::I64, 0));
            }
        }
    }

    /// Column `c`'s number among the datum words, as the hosts' table names an image's or a varlena's.
    pub(crate) fn word_of(&self, c: usize) -> u32 {
        match self.slots[c] {
            Slot::Word(w) => w as u32,
            Slot::Key { .. } | Slot::Part(_) => unreachable!("only an integer lies in its key"),
        }
    }

    /// Column `c` of the row at `p` and whether it is NULL (`never`: it cannot be).
    pub(crate) fn load(
        &self,
        b: &mut FunctionBuilder<'_>,
        p: Value,
        c: usize,
        never: bool,
    ) -> (Value, Option<Value>) {
        let (key, turn) = match self.slots[c] {
            Slot::Key { key, turn } => (key, turn),
            Slot::Part(part) => return (part.get(b, p), None),
            Slot::Word(_) => {
                let (datum, null) = self.word_at(c).expect("a column of its own word");
                let v = b.load(Type::I64, p, datum);
                let null = null.filter(|_| !never).map(|null| {
                    let (nb, zero) = (b.load_zext(Type::I8, p, null), b.iconst(Type::I64, 0));
                    b.icmp(IntCond::Ne, nb, zero)
                });
                return (v, null);
            }
        };
        let at = 16 * key as i32;
        let (w, turn) = (b.load(Type::I64, p, at + 8), b.const_raw(Type::I64, turn));
        let v = b.int_bin(IntBinOp::Xor, w, turn);
        if never {
            return (v, None);
        }
        let (flags, one, zero) = (
            b.load(Type::I64, p, at),
            b.iconst(Type::I64, 1),
            b.iconst(Type::I64, 0),
        );
        let null = b.icmp(IntCond::Ne, flags, one);
        (b.select(null, zero, v), Some(null))
    }
}

#[cfg(test)]
mod tests;
