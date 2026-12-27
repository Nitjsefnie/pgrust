//! Hand adapters over the array bodies: `array_dims` formats the bounds into a stack buffer
//! (the wrapper's temporary `String`) and copies the text into the region.

use core::fmt::Write;

use arrayfuncs::foundation::{read_dims_lbounds, MAXDIM};

use crate::{null_ret, region_payload, ErrSlot, Region, Ret, View};

/// The longest text of one dimension: two bounds of eleven characters (`i32::MIN`) between `[`, `:` and `]`.
const DIM_TEXT: usize = 2 * 11 + 3;

struct Buf {
    bytes: [u8; DIM_TEXT * MAXDIM],
    len: usize,
}

impl Write for Buf {
    fn write_str(&mut self, s: &str) -> core::fmt::Result {
        let end = self.len + s.len();
        if end > self.bytes.len() {
            return Err(core::fmt::Error);
        }
        self.bytes[self.len..end].copy_from_slice(s.as_bytes());
        self.len = end;
        Ok(())
    }
}

pub extern "C-unwind" fn array_dims(_e: *mut ErrSlot, r: *mut Region, a0: View) -> Ret {
    let (ndim, dims, lbs) = read_dims_lbounds(a0.bytes());
    if ndim <= 0 || ndim > MAXDIM as i32 {
        return null_ret();
    }
    let mut buf = Buf { bytes: [0; DIM_TEXT * MAXDIM], len: 0 };
    for i in 0..ndim as usize {
        write!(buf, "[{}:{}]", lbs[i], dims[i].wrapping_add(lbs[i]).wrapping_sub(1)).unwrap();
    }
    region_payload(r, &buf.bytes[..buf.len])
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Six dimensions whose bounds have eleven characters each: the longest text there is.
    #[test]
    fn array_dims_writes_the_longest_bounds() {
        let lb = -2147483647i32;
        let words = [0, 23].into_iter().chain([1; MAXDIM]).chain([lb; MAXDIM]).chain([7]);
        let mut image: Vec<u8> = [0; 4].into_iter().chain((MAXDIM as i32).to_ne_bytes()).chain(words.flat_map(i32::to_ne_bytes)).collect();
        let len = image.len() as u32;
        image[..4].copy_from_slice(&(len << 2).to_ne_bytes());
        let mut buf = [0u8; 512];
        let mut region = Region::over(&mut buf);
        let ret = array_dims(&mut ErrSlot::NONE, &mut region, View::of(&image));
        assert_eq!(ret.status, crate::OK);
        // SAFETY: an `OK` payload is a varlena image in `buf`.
        let text = unsafe { View::of_image(ret.val as usize as *const u8) };
        assert_eq!(text.bytes(), format!("[{lb}:{lb}]").repeat(MAXDIM).as_bytes()); // alloc: Cold
    }
}
