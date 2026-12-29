//! Where a run's row holds each column (face/runs.rs `Shape`): in a datum word of its own, or in a sort key's word.
use gravity_decompose::catalog::typefacts::TypeFacts;
use gravity_decompose::ops::shared::sort::SortKey;
use gravity_ir::builder::FunctionBuilder;
use gravity_ir::{IntBinOp, IntCond, Type, Value};
use types_nodes::list::NodeList;

use crate::face::runs::{Col, Form, Shape};

/// A column's datum word by number, or the key whose word gives its value back (`turn`: the bits to flip).
#[derive(Clone, Copy)]
pub(crate) enum Slot {
    Word(u16),
    Key { key: u16, turn: u64 },
}

/// Whether the type's order word (`rep::word::order::int_order`) is the datum itself, widened to 64 bits.
fn is_datum(tf: &TypeFacts) -> bool {
    let wide = |signed| match tf.typlen {
        1 => tf.base == types_core::catalog::BOOLOID,
        2 | 4 => true,
        _ => signed,
    };
    tf.byval && tf.image.int_signed().is_some_and(wide)
}

/// Each column's place and the count of datum words. `by_cmp`: the columns a comparator reads as datums.
pub(crate) fn places(
    cols: &[Col],
    keys: &[SortKey],
    tlist: Option<&NodeList<'_>>,
    by_cmp: &[bool],
) -> (Vec<Slot>, u32) {
    let mut words = 0;
    let place = |(c, col): (usize, &Col)| {
        let own =
            |k: &SortKey| crate::rep::keylane::key_col(k, tlist, cols.len()) == Some(c as u16);
        let key = keys
            .iter()
            .position(own)
            .filter(|_| col.form == Form::Word && !by_cmp[c] && is_datum(&col.tf));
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

impl Shape {
    /// The offsets of column `c`'s datum word and null byte; none for a column read from its key.
    pub(crate) fn word_at(&self, c: usize) -> Option<(i32, i32)> {
        let datums = 16 * self.keys.len() as i32;
        match self.slots[c] {
            Slot::Word(w) => Some((
                datums + 8 * w as i32,
                datums + 8 * self.words as i32 + w as i32,
            )),
            Slot::Key { .. } => None,
        }
    }

    /// Column `c`'s number among the datum words, as the hosts' table names an image's or a varlena's.
    pub(crate) fn word_of(&self, c: usize) -> u32 {
        match self.slots[c] {
            Slot::Word(w) => w as u32,
            Slot::Key { .. } => unreachable!("only an integer lies in its key"),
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
        let Slot::Key { key, turn } = self.slots[c] else {
            let (datum, null) = self.word_at(c).expect("a column of its own word");
            let v = b.load(Type::I64, p, datum);
            let null = (!never).then(|| {
                let (nb, zero) = (b.load_zext(Type::I8, p, null), b.iconst(Type::I64, 0));
                b.icmp(IntCond::Ne, nb, zero)
            });
            return (v, null);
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
mod tests {
    use super::*;
    use crate::rep::word::order::{fold, int_order, Folded};
    use gravity_abi::breaker::KeyKind;
    use gravity_decompose::catalog::typefacts::{row_of, KeyColl};
    use gravity_decompose::ops::shared::sort::KeyImage;
    use gravity_interp::Interp;
    use gravity_ir::builder::ProgramBuilder;

    fn key(resno: i16, desc: bool, nulls_first: bool) -> SortKey {
        let (kind, image, coll) = (KeyKind::I64, KeyImage::Raw, KeyColl::NONE);
        SortKey {
            resno,
            opno: 0,
            desc,
            nulls_first,
            kind,
            image,
            scale: 0,
            coll,
            own_family: false,
            no_proc: None,
            eq_tie: false,
            hashed: false,
            apart: false,
            per_row: false,
        }
    }

    fn col(typid: u32) -> Col {
        Col {
            tf: *row_of(typid).expect("type facts"),
            form: Form::Word,
        }
    }

    /// The datum `v` of type `typid` (NULL when `null`) through its key pair and back.
    fn back(typid: u32, v: i64, null: bool, desc: bool, nulls_first: bool) -> (i64, bool) {
        let (cols, sk) = (vec![col(typid)], key(1, desc, nulls_first));
        let (slots, words) = places(&cols, &[sk], None, &[false]);
        assert_eq!(words, 0, "type {typid} lies in its key");
        let k = crate::rep::keylane::keys(0, &[sk], None, &[None], &|_, _| (0, false, false)).0;
        let s = Shape {
            cols,
            slots,
            words,
            keys: k,
            row_bytes: 16,
            spec: 0,
            rec_off: 16,
        };
        let tf = s.cols[0].tf;
        let mut pb = ProgramBuilder::new();
        let f = pb.declare_func("back", &[Type::I64, Type::I64], &[Type::I64, Type::I64]);
        let mut b = pb.define(f);
        let (v_in, n_in, zero) = (b.params()[0], b.params()[1], b.iconst(Type::I64, 0));
        let null_in = b.icmp(IntCond::Ne, n_in, zero);
        let w = int_order(
            &mut b,
            v_in,
            tf.typlen,
            tf.image.int_signed().expect("an integer"),
        );
        let Folded::Pair(pair) = fold(&mut b, w, Some(null_in), false, desc, nulls_first) else {
            panic!("a run's key is a pair")
        };
        let slot = b.declare_stack_slot(16, 8);
        let row = b.stack_addr(slot);
        b.store(row, 0, pair[0]);
        b.store(row, 8, pair[1]);
        let (got, n) = s.load(&mut b, row, 0, false);
        let one = b.iconst(Type::I64, 1);
        let n = b.select(n.expect("may be NULL"), one, zero);
        b.ret(&[got, n]);
        let out = Interp::new(&pb.finish())
            .run(f, &[v as u64, null as u64])
            .expect("runs");
        (out[0] as i64, out[1] != 0)
    }

    #[test]
    fn a_key_gives_its_column_back() {
        let (i2, i4) = (i16::MIN as i64, i32::MIN as i64);
        let types: [(u32, &[i64]); 8] = [
            (16, &[0, 1]),
            (21, &[i2, -1, 0, 7, !i2]),
            (23, &[i4, -1, 0, 7, !i4]),
            (1082, &[i4, -3, 9, !i4]),
            (26, &[0, 7, u32::MAX as i64]),
            (20, &[i64::MIN, -1, 0, i64::MAX]),
            (790, &[i64::MIN, 5, i64::MAX]),
            (1184, &[i64::MIN, 5, i64::MAX]),
        ];
        for (typid, vals) in types {
            for (desc, first) in [(false, false), (false, true), (true, false), (true, true)] {
                for &v in vals {
                    assert_eq!(
                        back(typid, v, false, desc, first),
                        (v, false),
                        "type {typid} desc {desc} first {first}"
                    );
                }
                assert_eq!(
                    back(typid, 0, true, desc, first),
                    (0, true),
                    "a NULL of type {typid}"
                );
            }
        }
    }

    /// A float (-0 and 0 are one key), a "char", an unsigned 8-byte word and a column a comparator reads keep a word.
    #[test]
    fn other_columns_keep_their_word() {
        let cols: Vec<Col> = [701, 23, 18, 5069, 20, 23].map(col).to_vec();
        let keys: Vec<SortKey> = (1..=5).map(|i| key(i, false, false)).collect();
        let (slots, words) = places(
            &cols,
            &keys,
            None,
            &[false, false, false, false, true, false],
        );
        let own: Vec<bool> = slots.iter().map(|s| matches!(s, Slot::Word(_))).collect();
        assert_eq!((own, words), (vec![true, false, true, true, true, true], 5));
    }
}
