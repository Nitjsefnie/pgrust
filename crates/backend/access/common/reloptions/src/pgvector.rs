//! The options of pgvector's access methods.
use types_rel::{HnswOptions, IvfflatOptions};

use super::*;

// hnswoptions (pgvector hnsw.c).
pub(super) fn hnswoptions<'mcx>(
    mcx: Mcx<'mcx>,
    options: Option<&[u8]>,
    validate: bool,
) -> PgResult<Option<RdOptions>> {
    let values = parseRelOptions(mcx, options, validate, RELOPT_KIND_HNSW)?;
    if values.is_empty() {
        return Ok(None);
    }
    let mut out = HnswOptions {
        m: 16,
        ef_construction: 64,
    };
    for v in values.iter() {
        match v.def.name {
            "m" => out.m = v.int_val(),
            "ef_construction" => out.ef_construction = v.int_val(),
            other => {
                if validate {
                    panic!("reloption \"{other}\" not found in parse table");
                }
            }
        }
    }
    Ok(Some(RdOptions::Hnsw(out)))
}

// ivfflatoptions (pgvector ivfflat.c): "lists" is the one there is.
pub(super) fn ivfflatoptions(
    mcx: Mcx<'_>,
    options: Option<&[u8]>,
    validate: bool,
) -> PgResult<Option<RdOptions>> {
    let values = parseRelOptions(mcx, options, validate, RELOPT_KIND_IVFFLAT)?;
    Ok(values.first().map(|lists| {
        RdOptions::Ivfflat(IvfflatOptions {
            lists: lists.int_val(),
        })
    }))
}
