//! A few rows of a granule, read without keeping the extent around them.
use pgrc_format::abi::{DecodeOut, KernelCtx, Selection};
use pgrc_format::enc::EncodingId;
use pgrc_format::geom::{FRAMES_PER_GRANULE, FRAME_VALUES, GRANULE_ROWS};
use pgrc_format::part::{StreamSectionHdr, STREAMF_HAS_OVERFLOW, STREAM_SECTION_HDR_LEN};
use pgrc_format::FormatError;

use super::{extent_image, payload_bounds, Residency, StreamCursor};
use crate::openpart::SegBuf;
use crate::{ReadError, ReadResult};

/// The extent a caller of [`StreamCursor::decode_rows`] read last, whole: the next granule may lie in it too.
pub struct WholeExtent {
    /// The part's address, the extent's offset in it.
    of: (usize, u64),
    bytes: SegBuf,
}

/// Bytes kept ahead of a granule's first frame: some encodings put the granule's own header there.
const AHEAD: usize = 16;

fn corrupt(at: &'static str) -> ReadError {
    ReadError::Format(FormatError::Corrupt { at })
}

/// Granule `gie` (`values` values) of a root stream's `section` as a section of one granule; `stride`: a value's bytes
/// where all are equally long, else 0. `None`: a layout this cannot cut.
fn granule_section(
    section: &[u8],
    gie: u32,
    values: u32,
    stride: usize,
) -> ReadResult<Option<Vec<u8>>> {
    let hdr = StreamSectionHdr::decode(section)?;
    let (p0, p1) = payload_bounds(&hdr, section.len())?;
    let payload = &section[p0 as usize..p1 as usize];
    if hdr.gcount_table_off != 0 || hdr.wrapper != 0 {
        return Ok(None);
    }
    if stride != 0 {
        let from = gie as usize * GRANULE_ROWS as usize * stride;
        let body = payload
            .get(from..from + values as usize * stride)
            .ok_or(corrupt("granule outside its extent"))?;
        return assemble(&section[..STREAM_SECTION_HDR_LEN], body, values, &[]).map(Some);
    }
    let Some(starts) = hdr.frame_table(section)? else {
        return Ok(None);
    };
    let first = gie as usize * FRAMES_PER_GRANULE as usize;
    let frames = starts
        .get(first..first + values.div_ceil(FRAME_VALUES) as usize)
        .ok_or(corrupt("granule's frames"))?;
    let from = if gie == 0 {
        0
    } else {
        (frames.first().map_or(0, |&f| f as usize)).saturating_sub(AHEAD) & !7
    };
    let to = starts
        .get(first + FRAMES_PER_GRANULE as usize)
        .map_or(payload.len(), |&f| f as usize);
    let body = payload.get(from..to).ok_or(corrupt("frame table order"))?;
    let mut table = pgrc_format::try_vec(frames.len(), "granule's frames")?;
    for &f in frames {
        let at = (f as usize)
            .checked_sub(from)
            .filter(|&at| at <= body.len())
            .ok_or(corrupt("frame table order"))?;
        table.push(at as u32);
    }
    assemble(&section[..STREAM_SECTION_HDR_LEN], body, values, &table).map(Some)
}

/// A section of `body` and frame table `table` (empty: none) under the header `hdr`, its counts and offsets renewed.
fn assemble(hdr: &[u8], body: &[u8], values: u32, table: &[u32]) -> ReadResult<Vec<u8>> {
    let table_off = (STREAM_SECTION_HDR_LEN + body.len()).next_multiple_of(8);
    let len = if table.is_empty() {
        STREAM_SECTION_HDR_LEN + body.len()
    } else {
        table_off + table.len() * 4
    };
    let mut out = Vec::new();
    out.try_reserve_exact(len)
        .map_err(|_| ReadError::Format(FormatError::OutOfMemory { bytes: len }))?;
    out.extend_from_slice(hdr);
    out[8..12].copy_from_slice(&(table.len() as u32).to_le_bytes());
    out[12..16].copy_from_slice(
        &(if table.is_empty() {
            0
        } else {
            table_off as u32
        })
        .to_le_bytes(),
    );
    out[24..28].copy_from_slice(&values.to_le_bytes());
    out.extend_from_slice(body);
    if !table.is_empty() {
        out.extend_from_slice(&[0; 8][..table_off - out.len()]);
        table
            .iter()
            .for_each(|t| out.extend_from_slice(&t.to_le_bytes()));
    }
    Ok(out)
}

impl StreamCursor<'_> {
    /// [`Self::decode_sel`] for a few rows of a large extent: the part cache keeps the granule, not the extent, which
    /// stays in `whole` for the caller's next granule.
    pub fn decode_rows(
        &mut self,
        g: u32,
        sel: &Selection<'_>,
        out: &mut DecodeOut<'_>,
        whole: &mut Option<WholeExtent>,
    ) -> ReadResult<u32> {
        let e = &self.values.entry;
        let framed = [
            EncodingId::Verbatim,
            EncodingId::ByteFor,
            EncodingId::FforInterleave,
            EncodingId::DeltaFor,
            EncodingId::PackedNumeric,
        ];
        if g >= self.granule_count()
            || e.flags & STREAMF_HAS_OVERFLOW != 0
            || !self.part.grain().is_default()
            || !framed.iter().any(|k| *k as u16 == e.encoding)
        {
            return self.decode_sel(g, sel, out);
        }
        let stride = if e.encoding == EncodingId::Verbatim as u16 {
            (e.width as usize).max(e.fixed_len as usize)
        } else {
            0
        };
        let (ei, rec) = self.values.extent_for_granule(g)?;
        let (rec, gie) = (*rec, g - rec.granule_start);
        if rec.granule_count == 1
            || self.vstate[ei as usize].is_loaded()
            || self.part.holds_extent(&rec)
        {
            return self.decode_sel(g, sel, out);
        }
        let values = self.rows_in_granule(g);
        sel.validate(values)?;
        let image = match self.part.granule_image(&rec, gie) {
            Some(b) => b,
            None => {
                let of = (std::sync::Arc::as_ptr(&self.part) as usize, rec.file_off);
                if whole.as_ref().is_none_or(|w| w.of != of) {
                    *whole = None;
                    let bytes = extent_image(
                        &self.part,
                        self.binding,
                        &self.values,
                        ei,
                        &rec,
                        Residency::Private,
                        self.read_owner(),
                    )?;
                    *whole = Some(WholeExtent { of, bytes });
                }
                let section = whole.as_ref().expect("just read").bytes.bytes();
                match self
                    .part
                    .keep_granule(&rec, gie, || granule_section(section, gie, values, stride))?
                {
                    Some(b) => b,
                    None => return self.decode_sel(g, sel, out),
                }
            }
        };
        let validity = self.ensure_validity_slice(g, values)?;
        let table = StreamSectionHdr::decode(image.bytes())?.frame_table(image.bytes())?;
        let ctx = KernelCtx {
            key: self.key,
            flags: self.values.entry.flags,
            fixed_len: self.values.entry.fixed_len,
            bytes: image.bytes(),
            frame_table: table.as_deref(),
            granule: g,
            granule_in_extent: 0,
            rows: values,
            values,
            validity_bytes: validity.map(|(at, b0, b1)| {
                &self.valstate[at]
                    .loaded()
                    .expect("validity extent loaded")
                    .payload()[b0 as usize..b1 as usize]
            }),
            overflow: None,
            dict: None,
        };
        (self.vt.decode_sel)(&ctx, sel, out).map_err(Into::into)
    }
}
