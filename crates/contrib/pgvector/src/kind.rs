//! What the access methods have to know about an indexed type: the type-info support function of an operator
//! class (hnsw's third, ivfflat's fifth) names it, and a class without one indexes the type vector.

use datum::Datum;
use mcx::{Mcx, PgVec};
use types_error::{PgError, PgResult};
use types_fmgr::{FmgrInfo, FunctionCallInfoBaseData as Fcinfo};

use crate::sparse::{self, SparseView};
use crate::vec::{Elem, Half, VecView};

pub use types_hnsw::Kind;

/// The support functions: where C hands out the address of a table of functions, this is the type's number.
pub fn fc_support<const KIND: i32>(
    _f: Option<&mut FmgrInfo>,
    _fcinfo: &mut Fcinfo,
) -> PgResult<Datum> {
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
            *payload
                .first_chunk()
                .ok_or_else(|| PgError::error("corrupt bit datum"))?,
        ),
    })
}

/// Bytes of a value of `dim` dimensions with its 4-byte header (itemSize of IvfflatTypeInfo). Ivfflat's kinds alone: a
/// sparse vector has no such size.
pub fn item_size(kind: Kind, dim: usize) -> usize {
    match kind {
        Kind::Vector => 8 + 4 * dim,
        Kind::Halfvec => 8 + 2 * dim,
        Kind::Bit => 8 + dim.div_ceil(8),
        Kind::Sparsevec => unreachable!("ivfflat has no sparse vectors"),
    }
}

/// Adds the elements of a value to `sums`, one for each dimension (sumCenter of IvfflatTypeInfo).
pub fn add_to(kind: Kind, img: &[u8], sums: &mut [f32]) -> PgResult<()> {
    fn add(sums: &mut [f32], x: impl Iterator<Item = f32>) {
        for (sum, x) in sums.iter_mut().zip(x) {
            *sum += x;
        }
    }
    check_dim(kind, sums.len() as i32, img)?;
    let payload = &img[4..];
    match kind {
        Kind::Vector => add(sums, VecView::<f32>::from_payload(payload)?.iter()),
        Kind::Halfvec => add(sums, VecView::<Half>::from_payload(payload)?.iter()),
        Kind::Bit => add(
            sums,
            payload[4..]
                .iter()
                .flat_map(|b| (0..8).map(move |i| (b >> (7 - i) & 1) as f32)),
        ),
        Kind::Sparsevec => unreachable!("ivfflat has no sparse vectors"),
    }
    Ok(())
}

/// Makes `img`, of `item_size` bytes, the value whose elements are `x` (updateCenter of IvfflatTypeInfo); a bit is one
/// where its mean is above a half.
pub fn set_elements(kind: Kind, x: &[f32], img: &mut [u8]) {
    debug_assert!(img.len() == item_size(kind, x.len()));
    let header = (img.len() as u32) << 2;
    img[..4].copy_from_slice(&header.to_ne_bytes());
    let (dim, elements) = img[4..].split_at_mut(4);
    match kind {
        Kind::Vector | Kind::Halfvec => {
            dim[..2].copy_from_slice(&(x.len() as i16).to_ne_bytes());
            dim[2..].fill(0);
        }
        _ => dim.copy_from_slice(&(x.len() as i32).to_ne_bytes()),
    }
    match kind {
        Kind::Vector => elements
            .chunks_exact_mut(4)
            .zip(x)
            .for_each(|(e, x)| f32::store(e, *x)),
        Kind::Halfvec => elements
            .chunks_exact_mut(2)
            .zip(x)
            .for_each(|(e, x)| Half::store(e, *x)),
        Kind::Bit => elements.iter_mut().zip(x.chunks(8)).for_each(|(e, x)| {
            *e = x
                .iter()
                .enumerate()
                .fold(0, |byte, (i, x)| byte | u8::from(*x > 0.5) << (7 - i))
        }),
        Kind::Sparsevec => unreachable!("ivfflat has no sparse vectors"),
    }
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
        return Err(
            PgError::error(format!("expected {expected} dimensions, not {dim}"))
                .with_sqlstate(types_error::ERRCODE_DATA_EXCEPTION)
                .into(),
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    // A center is the mean of its values: what add_to reads of an image, set_elements writes back.
    #[test]
    fn a_center_written_is_the_center_read() {
        for kind in [Kind::Vector, Kind::Halfvec, Kind::Bit] {
            for dim in [1usize, 7, 8, 9, 20] {
                let x: Vec<f32> = (0..dim).map(|i| (i * 5 % 3 == 1) as u8 as f32).collect();
                let mut img = vec![0xFFu8; item_size(kind, dim)];
                set_elements(kind, &x, &mut img);
                assert_eq!(super::dim(kind, &img).unwrap(), dim as i32);
                let mut sums = vec![1.0; dim];
                add_to(kind, &img, &mut sums).unwrap();
                assert_eq!(sums, x.iter().map(|x| x + 1.0).collect::<Vec<_>>());
                assert!(add_to(kind, &img, &mut vec![0.0; dim + 1]).is_err());
            }
        }
        let mut img = [0u8; 9];
        set_elements(Kind::Bit, &[0.5, 0.51, 0.0, 1.0], &mut img);
        assert_eq!(img[8], 0b0101_0000);
    }
}
