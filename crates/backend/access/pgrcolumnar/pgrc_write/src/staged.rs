//! What a record's apply writes, written before the record: after it a full disk ends the server.

use pgrc_format::dirlayout::{CURRENT_FILE_NAME, CURRENT_TMP_FILE_NAME};
use pgrc_format::manifest::{CommitPointer, ManifestHeader};
use pgrc_format::wal::PublishRec;
use pgrc_format::wire::crc32c;
use pgrc_format::FormatError;

use crate::plan::{path, trailing_crc};
use crate::wvfs::WriteVfs;
use crate::{WriteError, WriteResult};

/// A file's image under its temporary name, or the room for it in the file it is written over.
pub struct Staged<'a> {
    path: String,
    bytes: &'a [u8],
    tmp: Option<String>,
}

fn write(vfs: &mut dyn WriteVfs, fd: crate::wvfs::WvFd, bytes: &[u8]) -> WriteResult<()> {
    let w = vfs.pwrite_at(&fd, 0, bytes);
    let c = vfs.close_file(fd);
    w.and(c)
}

impl<'a> Staged<'a> {
    /// `bytes` as `tmp`, which [`Staged::put`] renames to `path`.
    pub fn whole(
        vfs: &mut dyn WriteVfs,
        tmp: String,
        path: String,
        bytes: &'a [u8],
    ) -> WriteResult<Staged<'a>> {
        let written = vfs.create_rw(&tmp).and_then(|fd| write(vfs, fd, bytes));
        let staged = Staged {
            path,
            bytes,
            tmp: Some(tmp),
        };
        match written {
            Ok(()) => Ok(staged),
            Err(e) => {
                staged.undo(vfs);
                Err(e)
            }
        }
    }

    /// `bytes` over the start of `path`, which is never truncated; the whole of it where there is no such file.
    pub fn over(vfs: &mut dyn WriteVfs, path: String, bytes: &'a [u8]) -> WriteResult<Staged<'a>> {
        match vfs.open_rw(&path) {
            Err(WriteError::Io {
                errno: libc::ENOENT,
                ..
            }) => Staged::whole(vfs, format!("{path}.pgrcx.tmp"), path, bytes),
            Err(e) => Err(e),
            Ok(fd) => {
                let room = vfs.make_room(&fd, bytes.len() as u64);
                let c = vfs.close_file(fd);
                room.and(c)?;
                Ok(Staged {
                    path,
                    bytes,
                    tmp: None,
                })
            }
        }
    }

    pub fn put(&mut self, vfs: &mut dyn WriteVfs) -> WriteResult<()> {
        match self.tmp.take() {
            Some(tmp) => vfs.rename_path(&tmp, &self.path),
            None => {
                let fd = vfs.open_rw(&self.path)?;
                write(vfs, fd, self.bytes)
            }
        }
    }

    /// Its record never got into WAL.
    pub fn undo(self, vfs: &mut dyn WriteVfs) {
        if let Some(tmp) = self.tmp {
            let _ = vfs.unlink_path(&tmp);
        }
    }
}

/// Point `CURRENT` at `header`'s generation (its manifest image is `mbytes`).
pub fn write_current(
    vfs: &mut dyn WriteVfs,
    dir: &str,
    header: &ManifestHeader,
    mbytes: &[u8],
) -> WriteResult<()> {
    write_pointer(
        vfs,
        dir,
        header,
        mbytes.len() as u64,
        crc32c(&mbytes[..mbytes.len() - 4]),
    )
}

pub(crate) fn write_pointer(
    vfs: &mut dyn WriteVfs,
    dir: &str,
    header: &ManifestHeader,
    len: u64,
    crc: u32,
) -> WriteResult<()> {
    stage_pointer(vfs, dir, &pointer_bytes(header, len, crc))?.put(vfs)
}

pub(crate) fn pointer_bytes(header: &ManifestHeader, len: u64, crc: u32) -> Vec<u8> {
    CommitPointer::new(header.gen, len, crc).encode_by(header.publisher_fxid)
}

pub(crate) fn stage_pointer<'a>(
    vfs: &mut dyn WriteVfs,
    dir: &str,
    bytes: &'a [u8],
) -> WriteResult<Staged<'a>> {
    Staged::whole(
        vfs,
        path(dir, CURRENT_TMP_FILE_NAME),
        path(dir, CURRENT_FILE_NAME),
        bytes,
    )
}

pub(crate) fn check_image(rec: &PublishRec, bytes: &[u8]) -> WriteResult<()> {
    match trailing_crc(bytes) == rec.manifest_crc {
        true => Ok(()),
        false => Err(WriteError::Format(FormatError::Corrupt {
            at: "PUBLISH manifest crc",
        })),
    }
}
