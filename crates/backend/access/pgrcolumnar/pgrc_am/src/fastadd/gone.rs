use pgrc_format::class::{ClassHint, ColSchema, CollationClass, StorageClass, TypeSemantics};
use types_tuple::tupdesc::{FormData_pg_attribute, TupleDescData};

use super::{fill_of, fnv, schema_of, Fill, PgResult};

/// A column the transaction dropped, and its default.
pub(crate) type Gone = (ColSchema, Fill);

/// Those whose default `desc` keeps, of the ones `asked` names by `attno - 1`.
pub(crate) fn gone_columns(
    desc: &TupleDescData<'_>,
    asked: impl Fn(usize) -> bool,
) -> PgResult<Vec<Gone>> {
    let mut out = Vec::new();
    for (i, att) in desc.attrs.iter().enumerate() {
        if att.attisdropped && att.atthasmissing && asked(i) {
            let fill = fill_of(desc, i as u32 + 1)?;
            if let Some(col) = schema_by(att, &fill) {
                out.push((col, fill)); // alloc: Cold
            }
        }
    }
    Ok(out)
}

/// A schema that reads `fill` back.
fn schema_by(att: &FormData_pg_attribute, fill: &Fill) -> Option<ColSchema> {
    let signed = match (fill, att.attlen) {
        (Fill::Word(w), n @ 1..=7) => w >> (8 * n) != 0,
        _ => false,
    };
    let hint = if signed {
        ClassHint::Signed
    } else {
        ClassHint::None
    };
    let (typlen, typbyval, typalign) = (att.attlen, att.attbyval, att.attalign as u8);
    Some(ColSchema {
        attno: att.attnum as u32,
        class: StorageClass::derive(typlen, typbyval, typalign, hint).ok()?,
        typlen,
        typbyval,
        typalign,
        collation_class: CollationClass::C,
        semantics: TypeSemantics::Opaque,
    })
}

/// The places past `from` of those of `gone` a part of schema `part_fp` lacks (`None`: the reader's, which has none).
pub(super) fn lacked(
    gone: &[Gone],
    part_fp: Option<u64>,
    from: usize,
) -> impl Iterator<Item = u16> + '_ {
    let theirs = part_fp.and_then(schema_of);
    let held = move |c: &ColSchema| {
        theirs
            .iter()
            .flat_map(|t| t.iter())
            .any(|t| t.attno == c.attno)
    };
    let lacked = gone.iter().enumerate().filter(move |(_, g)| !held(&g.0));
    lacked.map(move |(i, _)| (from + i) as u16)
}

pub(super) fn digest(gone: &[Gone], start: u64) -> u64 {
    gone.iter()
        .fold(start, |h, (c, f)| f.digest(fnv(h, &c.attno.to_le_bytes())))
}
