//! A disk that fills up at any point of a publish: an error before the record is in WAL, never one after it.

use super::*;
use crate::publish::effective_manifest;
use crate::staged::Staged;
use crate::walsink::{Apply, FileRef, NoWal, RefSync, WalSink};
use crate::{WriteError, WriteResult};
use pgrc_format::wal::{InstallRec, PublishRec, ReclaimRec};

/// The server's sink ends the server when an apply fails.
struct Critical(NoWal);

impl WalSink for Critical {
    fn logs(&self) -> bool {
        self.0.logs()
    }
    fn file_write(&mut self, name: &str, off: u64, bytes: &[u8], create: bool) -> WriteResult<()> {
        self.0.file_write(name, off, bytes, create)
    }
    fn file_done(
        &mut self,
        name: &str,
        fsync: &mut dyn FnMut() -> WriteResult<()>,
    ) -> WriteResult<()> {
        self.0.file_done(name, fsync)
    }
    fn publish(&mut self, _: &PublishRec, apply: Apply<'_>) -> WriteResult<()> {
        apply().expect("the record is in WAL");
        Ok(())
    }
    fn install(&mut self, rec: &InstallRec, apply: Apply<'_>) -> WriteResult<()> {
        self.0.install(rec, apply)
    }
    fn reclaim(&mut self, rec: &ReclaimRec, apply: Apply<'_>) -> WriteResult<()> {
        self.0.reclaim(rec, apply)
    }
    fn register(&mut self, name: &str) -> WriteResult<()> {
        self.0.register(name)
    }
    fn file_ref(
        &mut self,
        f: &FileRef<'_>,
        vfs: &mut dyn WriteVfs,
        fsync: RefSync<'_>,
    ) -> WriteResult<()> {
        self.0.file_ref(f, vfs, fsync)
    }
}

#[test]
fn a_publish_on_a_full_disk_fails_before_its_record() {
    let committed = Probe::new(TxnVerdict::Committed);
    let (mut refused, mut n) = (0, 1);
    loop {
        let mut vfs = mem_with_dir();
        let mut kit = Kit::new();
        let mut first = open_writer(vec![int8_col(1)], stamp(50, 1));
        append_int8_rows(&mut first, &mut vfs, &mut kit, 10, |i| Some(i as i64));
        finish_and_publish(&mut first, &mut vfs, &mut kit, &committed);
        let mut w =
            open_writer(vec![int8_col(1)], stamp(51, 1)).with_sink(Box::new(Critical(NoWal)));
        append_int8_rows(&mut w, &mut vfs, &mut kit, 10, |i| Some(i as i64));
        let sources: [&dyn crate::elect::CandidateSource; 1] = [&kit.cands];
        let mut env = SealEnv {
            vfs: &mut vfs,
            sources: &sources,
            resolver: &kit.resolver,
            shred: &mut kit.shred,
            shred_opts: &kit.opts,
        };
        w.finish(&mut env).expect("finish");
        let before = vfs.op_count();
        vfs.full_at_op(n);
        let r = w.publish(&mut vfs, &committed);
        let done = n > vfs.op_count() - before;
        let gen = effective_manifest(&mut vfs, DIR, &committed, None)
            .expect("read")
            .expect("a generation")
            .header
            .gen;
        match r {
            Ok(_) => assert_eq!(gen, 2, "op {n}"),
            Err(WriteError::Io { errno, .. }) => {
                assert_eq!((errno, gen), (libc::ENOSPC, 1), "op {n}");
                let left = vfs.list_dir(DIR).expect("list");
                assert!(
                    !left
                        .iter()
                        .any(|f| f == "CURRENT.tmp" || f == "manifest-2.pgrcm"),
                    "op {n}: {left:?}"
                );
                refused += 1;
            }
            Err(e) => panic!("op {n}: {e}"),
        }
        if done {
            break;
        }
        n += 1;
    }
    assert!(refused > 4, "{refused}");
}

#[test]
fn a_file_written_over_takes_its_room_first() {
    let mut vfs = mem_with_dir();
    let path = || format!("{DIR}/segext");
    vfs.full_at_op(1);
    assert!(Staged::over(&mut vfs, path(), &[1; 20]).is_err());
    assert!(vfs.list_dir(DIR).expect("list").is_empty());
    vfs.full_at_op(1000);
    Staged::over(&mut vfs, path(), &[1; 20])
        .expect("new")
        .put(&mut vfs)
        .expect("put");
    let mut longer = Staged::over(&mut vfs, path(), &[2; 30]).expect("room");
    vfs.full_at_op(1);
    longer.put(&mut vfs).expect("its room was taken");
    assert_eq!(vfs.read_full(&path()).expect("read"), [2; 30]);
    assert!(Staged::over(&mut vfs, path(), &[3; 40]).is_err());
    assert_eq!(vfs.read_full(&path()).expect("read"), [2; 30], "as it was");
}
