//! What the access methods have to know about an indexed type: the type-info support function of an operator
//! class (hnsw's third, ivfflat's fifth) names it, and a class without one indexes the type vector.

use datum::Datum;
use mcx::{Mcx, PgVec};
use types_error::{PgError, PgResult};
use types_fmgr::{FmgrInfo, FunctionCallInfoBaseData as Fcinfo};

use crate::sparse::{self, SparseView};
use crate::vec::{Half, VecView};

pub use types_hnsw::Kind;

/// The support functions: where C hands out the address of a table of functions, this is the type's number.
pub fn fc_support<const KIND: i32>(_f: Option<&mut FmgrInfo>, _fcinfo: &mut Fcinfo) -> PgResult<Datum> {
    Ok(Datum::from_i32(KIND))
}

/// The kind that support function `proc` of an index names; 0 is no function.
pub fn of_proc(proc: types_core::Oid) -> PgResult<Kind> {
    if proc == 0 {
        return Ok(Kind::Vector);
    }
    let mut info = fmgr_seams::fmgr_info::call(proc)?;
    let number = types_fmgr::function_call0_coll(&mut info, 0)?.as_i32();
    [Kind::Vector, Kind::Halfvec, Kind::Bit, Kind::Sparsevec]
        .into_iter()
        .find(|k| *k as i32 == number)
        .ok_or_else(|| PgError::error("unknown type of an index of extension vector").into())
}

/// The length-1 image of a value's 4-byte-header image.
pub fn normalize<'m>(kind: Kind, mcx: Mcx<'m>, img: &[u8]) -> PgResult<PgVec<'m, u8>> {
    let payload = &img[4..];
    match kind {
        Kind::Vector => crate::funcs::normalize(mcx, &VecView::<f32>::from_payload(payload)?),
        Kind::Halfvec => crate::funcs::normalize(mcx, &VecView::<Half>::from_payload(payload)?),
        Kind::Sparsevec => sparse::normalize(mcx, &SparseView::from_payload(payload)?),
        Kind::Bit => Err(PgError::error("type bit has no norm").into()),
    }
}

/// The dimensions of a value's 4-byte-header image.
pub fn dim(kind: Kind, img: &[u8]) -> PgResult<i32> {
    let payload = &img[4..];
    Ok(match kind {
        Kind::Vector => VecView::<f32>::from_payload(payload)?.dim() as i32,
        Kind::Halfvec => VecView::<Half>::from_payload(payload)?.dim() as i32,
        Kind::Sparsevec => SparseView::from_payload(payload)?.dim(),
        Kind::Bit => i32::from_ne_bytes(
            *payload.first_chunk().ok_or_else(|| PgError::error("corrupt bit datum"))?,
        ),
    })
}

/// The image as the data type's own functions take it: detoasted, with a 4-byte header.
pub fn flat<'m>(mcx: Mcx<'m>, value: Datum) -> PgResult<PgVec<'m, u8>> {
    let p = value.as_usize() as *const u8;
    // SAFETY: callers pass a varlena datum that is not null.
    let raw = unsafe { core::slice::from_raw_parts(p, types_tuple::varatt::varsize_any(p)) };
    detoast::detoast_attr(mcx, raw)
}

/// HnswCheckDim and IvfflatCheckDim: a value has the dimensions of the index it meets.
pub fn check_dim(kind: Kind, expected: i32, img: &[u8]) -> PgResult<()> {
    let dim = dim(kind, img)?;
    if dim != expected {
        return Err(PgError::error(format!("expected {expected} dimensions, not {dim}"))
            .with_sqlstate(types_error::ERRCODE_DATA_EXCEPTION)
            .into());
    }
    Ok(())
}
