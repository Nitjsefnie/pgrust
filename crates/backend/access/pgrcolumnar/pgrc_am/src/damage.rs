//! A damaged table directory: the table does not load, and nobody takes it for empty.

use std::ffi::CString;

use pgrc_format::dirlayout::{CURRENT_FILE_NAME, ROWID_FILE_NAME, SEGEXT_FILE_NAME};
use pgrc_format::manifest::{segments, CommitPointer, Manifest};
use pgrc_format::wal::DirLoc;
use pgrc_write::publish::{effective_manifest, TxnProbe};
use pgrc_write::wvfs::{RealVfs, WriteVfs};
use pgrc_write::WriteError;
use types_error::{PgError, PgResult};
use types_rel::Relation;

use crate::catalog::{self, RelSlot};

/// A relation the catalog does not hold was never written, or the load at server start refused it: then that error.
pub fn refuse_unloaded(rel: &Relation<'_>) -> PgResult<()> {
    refuse_dir(
        rel.name(),
        &crate::dirpath::table_dir_path(rel.rd_locator.get(), rel.rd_backend),
    )
}

/// A directory the load refused is not written to either: a new `rowid` file would hide that the old one is lost.
pub(crate) fn refuse_dir(name: &str, dir: &str) -> PgResult<()> {
    catalog::load_failed(name, dir).map_or(Ok(()), Err)
}

pub(crate) fn refuse_unwritable(rel: &Relation<'_>) -> PgResult<()> {
    let l = rel.rd_locator.get();
    // a partitioned table's relam only names its partitions' default
    if l.relNumber == types_core::InvalidRelFileNumber {
        return Err(Box::new(
            PgError::error(format!("pgrc write: refused a publish on relation \"{}\" (relkind '{}'): it has no storage", rel.name(), rel.rd_rel.relkind as char))
                .with_sqlstate(types_error::ERRCODE_INTERNAL_ERROR),
        ));
    }
    match catalog::contains((l.spcOid, l.dbOid, l.relNumber as u64)) {
        true => Ok(()),
        false => refuse_unloaded(rel),
    }
}

/// The generation `CURRENT` names, 0 in a directory without one: the manifests tell whether the file was lost.
pub(crate) fn head(vfs: &mut RealVfs, dir: &str, probe: &dyn TxnProbe) -> PgResult<u64> {
    match vfs.read_full(&format!("{dir}/{CURRENT_FILE_NAME}")) {
        Ok(bytes) => Ok(CommitPointer::decode(&bytes)
            .map_err(|e| crate::read_error(pgrc_read::ReadError::Format(e)))?
            .gen),
        Err(WriteError::Io {
            errno: libc::ENOENT,
            ..
        }) => match effective_manifest(vfs, dir, probe, None) {
            Ok(_) => Ok(0),
            Err(WriteError::ManifestChain { .. }) => Err(crate::corrupt(&format!(
                "the file {dir}/{CURRENT_FILE_NAME} is missing"
            ))), // alloc: Cold
            Err(e) => Err(crate::write_error(e)),
        },
        Err(e) => Err(crate::write_error(e)),
    }
}

/// A segment's row IDs are reserved in both row ID files before a manifest names it.
pub(crate) fn row_id_files<'a>(
    vfs: &mut RealVfs,
    dir: &str,
    mut manifests: impl Iterator<Item = &'a Manifest>,
) -> PgResult<()> {
    let named = manifests.try_fold(false, |any, m| segments(m).map(|s| any || !s.is_empty()));
    if !named.map_err(|e| crate::read_error(pgrc_read::ReadError::Format(e)))? {
        return Ok(());
    }
    for f in [ROWID_FILE_NAME, SEGEXT_FILE_NAME] {
        if !vfs
            .exists_path(&format!("{dir}/{f}"))
            .map_err(crate::write_error)?
        {
            return Err(crate::corrupt(&format!("the file {dir}/{f} is missing")));
            // alloc: Cold
        }
    }
    Ok(())
}

/// A standby's unlinks a `RECLAIM` deferred, once what the directory keeps is on disk; false when that failed.
pub(crate) fn unlink_deferred(slot: RelSlot, dir: &str, names: &[String]) -> bool {
    if pgrc_wal_seams::sync_kept::is_installed() {
        if let Err(e) = pgrc_wal_seams::sync_kept::call(
            DirLoc {
                spc: slot.0,
                db: slot.1,
                relnumber: slot.2 as u32,
            },
            names,
        ) {
            catalog::log(
                true,
                format!(
                    "pgrcolumnar: deferred unlinks in {dir} left undone: {}",
                    e.message()
                ),
            ); // alloc: Cold
            return false;
        }
    }
    for n in names {
        let Ok(p) = CString::new(format!("{dir}/{n}")) else {
            continue;
        }; // alloc: Cold
        if vfs::unlink(&p) != 0 {
            let errno = vfs::get_errno();
            if errno != libc::ENOENT {
                catalog::log(
                    true,
                    format!(
                        "pgrcolumnar: deferred unlink of {dir}/{n}: {}",
                        std::io::Error::from_raw_os_error(errno)
                    ),
                ); // alloc: Cold
            }
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use crate::catalog;
    use crate::tests::catalog_load::{committed_dir, CommittedProbe};

    /// A file the directory must have is named when it is missing, and the table does not load.
    #[test]
    fn a_missing_current_or_row_id_file_refuses_the_load() {
        let slot: catalog::RelSlot = (1663, 5, 781);
        let load = |dir: &str| {
            catalog::load_dir_with(slot, dir, &CommittedProbe, &|_| panic!("no fold"), &|_| {
                Ok(None)
            })
        };
        let dir = committed_dir("no_current", 781);
        std::fs::remove_file(format!("{dir}/CURRENT")).expect("lose CURRENT");
        let err = load(&dir).expect_err("refused");
        assert_eq!(err.sqlstate(), types_error::ERRCODE_DATA_CORRUPTED);
        assert!(
            err.message().contains("CURRENT is missing"),
            "{}",
            err.message()
        );

        // the generation lists a live segment: its row IDs stand in `rowid` and `segext`
        let dir = committed_dir("no_segext", 781);
        let path = format!("{dir}/manifest-1.pgrcm");
        let m = pgrc_format::manifest::Manifest::decode(&std::fs::read(&path).expect("manifest"))
            .expect("decode");
        let seg = pgrc_format::manifest::SegmentRecord {
            slot: 0,
            part_no: m.header.next_part_no,
            relid: 9,
            state: pgrc_format::manifest::SegState::Active,
            fxid: 42,
        };
        let (mut m, mut ext) = (m.clone(), m.ext.clone());
        m.header.next_part_no += 1;
        pgrc_format::manifest::encode_segments(&[seg], &mut ext);
        let bytes = m.with_ext(ext).encode();
        std::fs::write(&path, &bytes).expect("write");
        for (missing, have) in [("rowid", "segext"), ("segext", "rowid")] {
            let _ = std::fs::remove_file(format!("{dir}/{missing}"));
            std::fs::write(format!("{dir}/{have}"), b"").expect("write");
            let err = load(&dir).expect_err("refused");
            assert!(
                err.message().contains(&format!("{missing} is missing")),
                "{}",
                err.message()
            );
        }
        assert!(!catalog::contains(slot));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_refused_directory_hands_out_no_row_ids() {
        use crate::rowid_alloc::{Counters, Io};
        use types_error::{PgError, PgResult};
        struct Untouched;
        impl Io for Untouched {
            fn load(&mut self, _: &str) -> PgResult<u64> {
                unreachable!("read")
            }
            fn persist(&mut self, _: &str, _: u64) -> PgResult<()> {
                unreachable!("written")
            }
            fn warn(&mut self, _: u64) -> PgResult<()> {
                Ok(())
            }
            fn load_extents(&mut self, _: &str) -> PgResult<Vec<pgrc_format::rowid::SegExtent>> {
                unreachable!("read")
            }
            fn persist_extents(&mut self, _: &str, _: &[u8]) -> PgResult<()> {
                unreachable!("written")
            }
            fn warn_wide(&mut self, _: u32, _: u32) -> PgResult<()> {
                Ok(())
            }
        }
        let dir = "base/5/pgrc_782";
        catalog::note_load_failed(dir, &PgError::error("the file is missing"), false);
        let r = Counters::new().reserve(dir, "ev", 1, &mut Untouched);
        let e = r.expect_err("refused");
        assert!(e
            .message()
            .contains("\"ev\" (base/5/pgrc_782) could not be loaded"));
    }
}
