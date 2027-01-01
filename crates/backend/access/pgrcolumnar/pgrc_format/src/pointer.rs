//! The `CURRENT` file: which generation is the newest, and who published it.

use crate::manifest::{COMMIT_POINTER_LEN, CURRENT_MAGIC};
use crate::wire::{crc32c, put_u32, put_u64, Cur};
use crate::{FormatError, FormatResult, FORMAT_VERSION};

/// The `CURRENT` commit-pointer record (32 B, spec §13.2).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(C)]
pub struct CommitPointer {
    pub gen: u64,
    pub manifest_len: u64,
    pub magic: u32,
    pub version: u32,
    pub manifest_crc: u32,
    pub crc: u32,
}

impl CommitPointer {
    pub fn new(gen: u64, manifest_len: u64, manifest_crc: u32) -> CommitPointer {
        CommitPointer {
            gen,
            manifest_len,
            magic: CURRENT_MAGIC,
            version: FORMAT_VERSION,
            manifest_crc,
            crc: 0,
        }
    }

    pub fn encode(&self) -> [u8; COMMIT_POINTER_LEN] {
        let mut out = Vec::with_capacity(COMMIT_POINTER_LEN);
        put_u64(&mut out, self.gen);
        put_u64(&mut out, self.manifest_len);
        put_u32(&mut out, self.magic);
        put_u32(&mut out, self.version);
        put_u32(&mut out, self.manifest_crc);
        let crc = crc32c(&out);
        put_u32(&mut out, crc);
        out.try_into().expect("commit pointer is 32 bytes")
    }

    /// The `CURRENT` file: the record, the generation's publisher (which tells of an unreadable one whether it committed)
    /// and a crc32c over both.
    pub fn encode_by(&self, publisher_fxid: u64) -> Vec<u8> {
        let mut out = Vec::with_capacity(COMMIT_POINTER_LEN + 12);
        out.extend_from_slice(&self.encode());
        put_u64(&mut out, publisher_fxid);
        let crc = crc32c(&out);
        put_u32(&mut out, crc);
        out
    }

    /// The publisher a `CURRENT` file names; `None` in one written before it did.
    pub fn publisher(bytes: &[u8]) -> Option<u64> {
        let (body, crc) = bytes
            .get(..COMMIT_POINTER_LEN + 12)?
            .split_at(COMMIT_POINTER_LEN + 8);
        (crc32c(body).to_le_bytes() == crc)
            .then(|| u64::from_le_bytes(body[COMMIT_POINTER_LEN..].try_into().expect("8 bytes")))
    }

    pub fn decode(bytes: &[u8]) -> FormatResult<CommitPointer> {
        if bytes.len() < COMMIT_POINTER_LEN {
            return Err(FormatError::Truncated {
                at: "CommitPointer",
            });
        }
        let body = &bytes[..COMMIT_POINTER_LEN - 4];
        let mut c = Cur::new(bytes);
        let p = CommitPointer {
            gen: c.u64("CommitPointer")?,
            manifest_len: c.u64("CommitPointer")?,
            magic: c.u32("CommitPointer")?,
            version: c.u32("CommitPointer")?,
            manifest_crc: c.u32("CommitPointer")?,
            crc: c.u32("CommitPointer")?,
        };
        if p.magic != CURRENT_MAGIC {
            return Err(FormatError::BadMagic {
                at: "CommitPointer",
            });
        }
        if p.version != FORMAT_VERSION {
            return Err(FormatError::BadVersion {
                at: "CommitPointer",
                got: p.version,
            });
        }
        if p.crc != crc32c(body) {
            return Err(FormatError::CrcMismatch {
                at: "CommitPointer",
            });
        }
        Ok(p)
    }
}
