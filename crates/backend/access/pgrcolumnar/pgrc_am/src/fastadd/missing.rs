use pgrc_format::class::ColSchema;
use types_error::PgResult;
use types_tuple::tupdesc::TupleDescData;

use super::Fill;

enum Missing<'a> {
    Null,
    Word(u64),
    Image(&'a [u8]),
}

fn missing_of<'a>(desc: &'a TupleDescData<'_>, attno: u32) -> Missing<'a> {
    let i = attno as usize - 1;
    let Some(att) = desc
        .attrs
        .get(i)
        .filter(|a| a.atthasmissing && !a.attisdropped)
    else {
        return Missing::Null;
    };
    let Some(m) = desc
        .constr
        .as_ref()
        .and_then(|c| c.missing.get(i))
        .filter(|m| m.am_present)
    else {
        return Missing::Null;
    };
    if att.attbyval {
        return Missing::Word(m.am_value.as_u64());
    }
    let p = m.am_value.as_u64() as *const u8;
    // SAFETY: a present by-reference attmissingval addresses its image in the relcache entry, never toasted
    unsafe {
        let len = match att.attlen {
            -1 => types_tuple::varatt::varsize_any(p),
            -2 => core::ffi::CStr::from_ptr(p as *const core::ffi::c_char)
                .to_bytes_with_nul()
                .len(),
            n => n as usize,
        };
        Missing::Image(core::slice::from_raw_parts(p, len))
    }
}

/// Column `attno`'s fill under `desc`.
pub fn fill_of(desc: &TupleDescData<'_>, attno: u32) -> PgResult<Fill> {
    let image = match missing_of(desc, attno) {
        Missing::Null => return Ok(Fill::Null),
        Missing::Word(w) => return Ok(Fill::Word(w)),
        Missing::Image(b) => b,
    };
    let mut img =
        crate::alloc::try_filled(image.len().div_ceil(8), 0u64, "fastadd")?.into_boxed_slice(); // alloc: Cold
                                                                                                // SAFETY: `img` holds at least the image's bytes
    unsafe {
        core::ptr::copy_nonoverlapping(image.as_ptr(), img.as_mut_ptr() as *mut u8, image.len())
    };
    Ok(Fill::Image(std::sync::Arc::from(img), image.len()))
}

pub fn fills(desc: &TupleDescData<'_>, schemas: &[ColSchema]) -> PgResult<Vec<Fill>> {
    let mut out = crate::alloc::try_vec(schemas.len(), "fastadd")?;
    for s in schemas {
        out.push(fill_of(desc, s.attno)?);
    }
    Ok(out)
}

impl Fill {
    /// Whether column `attno` still reads this under `desc`: a ROLLBACK TO gives its number to another column.
    pub fn is_of(&self, desc: &TupleDescData<'_>, attno: u32) -> bool {
        match (self, missing_of(desc, attno)) {
            (Fill::Null, Missing::Null) => true,
            (Fill::Word(a), Missing::Word(b)) => *a == b,
            (Fill::Image(..), Missing::Image(b)) => self.bytes() == Some(b),
            _ => false,
        }
    }
}
