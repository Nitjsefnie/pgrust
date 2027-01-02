//! pgvector 1.0.0 (github.com/pgvector/pgvector): the types vector, halfvec and sparsevec, the distances of
//! bit, their functions and aggregates. Its access methods are the crates pgvector_hnsw and pgvector_ivfflat.

pub mod bit;
pub mod funcs;
pub mod half;
pub mod kind;
pub mod sparse;
pub mod vec;

use types_fmgr::PGFunction;

const LIBRARY: &str = "vector";

fn lookup(function: &str) -> Option<PGFunction> {
    use funcs::*;
    use kind::Kind;
    use vec::Half;
    Some(match function {
        "vector_in" => fc_in::<f32>,
        "vector_out" => fc_out::<f32>,
        "vector_typmod_in" => fc_typmod_in::<f32>,
        "vector_recv" => fc_recv::<f32>,
        "vector_send" => fc_send::<f32>,
        "vector" => fc_typmod::<f32>,
        "vector_to_float4" => fc_to_float4::<f32>,
        "vector_l2_squared_distance" => fc_l2_squared_distance::<f32>,
        "vector_negative_inner_product" => fc_negative_inner_product::<f32>,
        "vector_spherical_distance" => fc_spherical_distance::<f32>,
        "vector_add" => fc_add::<f32>,
        "vector_sub" => fc_sub::<f32>,
        "vector_mul" => fc_mul::<f32>,
        "vector_concat" => fc_concat::<f32>,
        "vector_lt" => fc_lt::<f32>,
        "vector_le" => fc_le::<f32>,
        "vector_eq" => fc_eq::<f32>,
        "vector_ne" => fc_ne::<f32>,
        "vector_ge" => fc_ge::<f32>,
        "vector_gt" => fc_gt::<f32>,
        "vector_cmp" => fc_cmp::<f32>,
        "vector_accum" => fc_accum::<f32>,
        "vector_avg" => fc_avg::<f32>,
        "l2_distance" => fc_l2_distance::<f32>,
        "inner_product" => fc_inner_product::<f32>,
        "cosine_distance" => fc_cosine_distance::<f32>,
        "l1_distance" => fc_l1_distance::<f32>,
        "vector_dims" => fc_dims::<f32>,
        "vector_norm" => fc_norm::<f32>,
        "l2_normalize" => fc_l2_normalize::<f32>,
        "binary_quantize" => fc_binary_quantize::<f32>,
        "subvector" => fc_subvector::<f32>,
        "array_to_vector" => fc_from_array::<f32>,
        "halfvec_in" => fc_in::<Half>,
        "halfvec_out" => fc_out::<Half>,
        "halfvec_typmod_in" => fc_typmod_in::<Half>,
        "halfvec_recv" => fc_recv::<Half>,
        "halfvec_send" => fc_send::<Half>,
        "halfvec" => fc_typmod::<Half>,
        "halfvec_to_float4" => fc_to_float4::<Half>,
        "halfvec_l2_squared_distance" => fc_l2_squared_distance::<Half>,
        "halfvec_negative_inner_product" => fc_negative_inner_product::<Half>,
        "halfvec_spherical_distance" => fc_spherical_distance::<Half>,
        "halfvec_add" => fc_add::<Half>,
        "halfvec_sub" => fc_sub::<Half>,
        "halfvec_mul" => fc_mul::<Half>,
        "halfvec_concat" => fc_concat::<Half>,
        "halfvec_lt" => fc_lt::<Half>,
        "halfvec_le" => fc_le::<Half>,
        "halfvec_eq" => fc_eq::<Half>,
        "halfvec_ne" => fc_ne::<Half>,
        "halfvec_ge" => fc_ge::<Half>,
        "halfvec_gt" => fc_gt::<Half>,
        "halfvec_cmp" => fc_cmp::<Half>,
        "halfvec_accum" => fc_accum::<Half>,
        "halfvec_avg" => fc_avg::<Half>,
        "halfvec_l2_distance" => fc_l2_distance::<Half>,
        "halfvec_inner_product" => fc_inner_product::<Half>,
        "halfvec_cosine_distance" => fc_cosine_distance::<Half>,
        "halfvec_l1_distance" => fc_l1_distance::<Half>,
        "halfvec_vector_dims" => fc_dims::<Half>,
        "halfvec_l2_norm" => fc_norm::<Half>,
        "halfvec_l2_normalize" => fc_l2_normalize::<Half>,
        "halfvec_binary_quantize" => fc_binary_quantize::<Half>,
        "halfvec_subvector" => fc_subvector::<Half>,
        "array_to_halfvec" => fc_from_array::<Half>,
        "vector_combine" => fc_vector_combine,
        "halfvec_to_vector" => fc_convert::<Half, f32>,
        "vector_to_halfvec" => fc_convert::<f32, Half>,
        "sparsevec_in" => sparse::fc_in,
        "sparsevec_out" => sparse::fc_out,
        "sparsevec_typmod_in" => sparse::fc_typmod_in,
        "sparsevec_recv" => sparse::fc_recv,
        "sparsevec_send" => sparse::fc_send,
        "sparsevec" => sparse::fc_typmod,
        "sparsevec_l2_distance" => sparse::fc_l2_distance,
        "sparsevec_l2_squared_distance" => sparse::fc_l2_squared_distance,
        "sparsevec_inner_product" => sparse::fc_inner_product,
        "sparsevec_negative_inner_product" => sparse::fc_negative_inner_product,
        "sparsevec_cosine_distance" => sparse::fc_cosine_distance,
        "sparsevec_l1_distance" => sparse::fc_l1_distance,
        "sparsevec_l2_norm" => sparse::fc_l2_norm,
        "sparsevec_l2_normalize" => sparse::fc_l2_normalize,
        "sparsevec_lt" => sparse::fc_lt,
        "sparsevec_le" => sparse::fc_le,
        "sparsevec_eq" => sparse::fc_eq,
        "sparsevec_ne" => sparse::fc_ne,
        "sparsevec_ge" => sparse::fc_ge,
        "sparsevec_gt" => sparse::fc_gt,
        "sparsevec_cmp" => sparse::fc_cmp,
        "sparsevec_vector_dims" => sparse::fc_dims,
        "array_to_sparsevec" => sparse::fc_from_array,
        "vector_to_sparsevec" => sparse::fc_from_vector::<f32>,
        "halfvec_to_sparsevec" => sparse::fc_from_vector::<Half>,
        "sparsevec_to_vector" => sparse::fc_to_vector::<f32>,
        "sparsevec_to_halfvec" => sparse::fc_to_vector::<Half>,
        "hamming_distance" => bit::fc_hamming_distance,
        "jaccard_distance" => bit::fc_jaccard_distance,
        "hnsw_halfvec_support" | "ivfflat_halfvec_support" => {
            kind::fc_support::<{ Kind::Halfvec as i32 }>
        }
        "hnsw_bit_support" | "ivfflat_bit_support" => kind::fc_support::<{ Kind::Bit as i32 }>,
        "hnsw_sparsevec_support" => kind::fc_support::<{ Kind::Sparsevec as i32 }>,
        "hnswhandler" | "ivfflathandler" => fc_handler,
        _ => return None,
    })
}

// CREATE FUNCTION validation target only; the closed AM set dispatches via
// IndexAmKind, never through fmgr.
fn fc_handler(
    _f: Option<&mut types_fmgr::FmgrInfo>,
    _fcinfo: &mut types_fmgr::FunctionCallInfoBaseData,
) -> types_error::PgResult<datum::Datum> {
    panic!("the closed AM set dispatches via IndexAmKind, never through fmgr")
}

pub fn init_seams() {
    dfmgr::register_builtin_library(dfmgr::BuiltinLibraryEntry {
        name: LIBRARY,
        lookup,
        pg_init: None,
    });
}
