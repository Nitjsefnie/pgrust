//! A table directory that lost a file or some of its bytes: a publisher never starts it over, and the end of recovery
//! removes only what a crash leaves of a generation that did not commit.

use super::*;
use crate::cleanup::cleanup_dir;
use crate::publish::{effective_manifest, freeze_scan};
use crate::walsink::NoWal;
use crate::WriteError;
use pgrc_format::dirlayout::{manifest_file_name, CURRENT_FILE_NAME};
use pgrc_format::manifest::CommitPointer;

fn bulk(vfs: &mut MemVfs, fxid: u64) {
    let mut kit = Kit::new();
    let mut w = open_writer(vec![int8_col(1)], stamp(fxid, 1));
    append_int8_rows(&mut w, vfs, &mut kit, 10, |i| Some(i as i64));
    finish_and_publish(&mut w, vfs, &mut kit, &Probe::new(TxnVerdict::Committed));
}

/// A table of `gens` generations, published by the transactions 51, 52...
fn table(gens: u64) -> MemVfs {
    let mut vfs = mem_with_dir();
    (1..=gens).for_each(|g| bulk(&mut vfs, 50 + g));
    vfs
}

fn change(vfs: &mut MemVfs, name: &str, f: impl FnOnce(&mut Vec<u8>)) {
    let p = format!("{DIR}/{name}");
    let mut b = vfs.read_full(&p).expect("read");
    f(&mut b);
    let fd = vfs.create_rw(&p).expect("create");
    vfs.pwrite_at(&fd, 0, &b).expect("write");
    vfs.close_file(fd).expect("close");
}

fn files(vfs: &mut MemVfs) -> Vec<(String, Vec<u8>)> {
    vfs.list_dir(DIR)
        .unwrap()
        .into_iter()
        .map(|n| (n.clone(), vfs.read_full(&format!("{DIR}/{n}")).unwrap()))
        .collect()
}

type Damage<'a, T> = &'a dyn Fn(&mut T);

fn flip(b: &mut [u8]) {
    b[60] ^= 16;
}

/// `CURRENT` as releases before its publisher wrote it.
fn old_current(b: &mut Vec<u8>) {
    b.truncate(pgrc_format::manifest::COMMIT_POINTER_LEN);
}

#[test]
fn a_publish_on_a_damaged_directory_is_refused() {
    let committed = Probe::new(TxnVerdict::Committed);
    let head = manifest_file_name(2);
    let lose = |v: &mut MemVfs, n: &str| v.unlink_path(&format!("{DIR}/{n}")).expect("unlink");
    let damages: [(&str, Damage<MemVfs>); 4] = [
        ("one bit of the manifest", &|v| {
            change(v, &head, |b| flip(b))
        }),
        ("no manifest", &|v| lose(v, &head)),
        ("one bit of CURRENT", &|v| {
            change(v, CURRENT_FILE_NAME, |b| b[3] ^= 1)
        }),
        ("no CURRENT", &|v| lose(v, CURRENT_FILE_NAME)),
    ];
    for (what, damage) in damages {
        let mut vfs = table(2);
        damage(&mut vfs);
        let before = files(&mut vfs);
        for own in [None, Some(60)] {
            let r = effective_manifest(&mut vfs, DIR, &committed, own);
            assert!(
                matches!(
                    r,
                    Err(WriteError::ManifestChain { .. } | WriteError::Format(_))
                ),
                "{what}: {r:?}"
            );
        }
        assert_eq!(
            freeze_scan(&mut vfs, DIR, &committed, 1000)
                .expect("scan")
                .floor,
            Some(0),
            "{what}: VACUUM keeps relfrozenxid"
        );
        assert_eq!(files(&mut vfs), before, "{what}");
    }
}

#[test]
fn what_cannot_be_read_is_not_absent() {
    let mut vfs = table(1);
    vfs.crash_at_op(1);
    assert!(matches!(
        crate::plan::read_manifest(&mut vfs, DIR, 1),
        Err(WriteError::Io { .. })
    ));
}

#[test]
fn recovery_keeps_a_committed_generation_it_cannot_read_and_drops_a_rolled_back_one() {
    let committed = Probe::new(TxnVerdict::Committed);
    let rolled_back = Probe::new(TxnVerdict::Committed)
        .set(51, TxnVerdict::Aborted)
        .set(52, TxnVerdict::Aborted);
    let prepared = Probe::new(TxnVerdict::Committed)
        .set(51, TxnVerdict::InProgress)
        .set(52, TxnVerdict::InProgress);
    for gens in [1, 2] {
        let head = manifest_file_name(gens);
        let damages: [Damage<Vec<u8>>; 2] = [&|b| b.clear(), &|b| flip(b)];
        for damage in damages {
            for probe in [&committed, &prepared] {
                let mut vfs = table(gens);
                change(&mut vfs, &head, damage);
                let before = files(&mut vfs);
                let r = cleanup_dir(&mut vfs, &mut NoWal, DIR, probe);
                assert!(
                    matches!(r, Err(WriteError::ManifestChain { .. })),
                    "{gens}: {r:?}"
                );
                assert_eq!(files(&mut vfs), before, "{gens}: its files stay");
            }
            // its PUBLISH never reached WAL
            let mut vfs = table(gens);
            change(&mut vfs, &head, damage);
            let rep = cleanup_dir(&mut vfs, &mut NoWal, DIR, &rolled_back).expect("crash residue");
            assert_eq!(rep.effective_gen, 0);
            assert!(
                files(&mut vfs)
                    .iter()
                    .all(|(n, _)| !n.starts_with("part-") && n != CURRENT_FILE_NAME),
                "{gens}"
            );
        }
    }
}

#[test]
fn a_current_without_its_publisher_is_read_as_before_but_never_as_an_empty_table() {
    let committed = Probe::new(TxnVerdict::Committed);
    let mut vfs = table(2);
    change(&mut vfs, CURRENT_FILE_NAME, old_current);
    assert_eq!(
        effective_manifest(&mut vfs, DIR, &committed, None)
            .expect("read")
            .expect("a generation")
            .header
            .gen,
        2
    );
    change(&mut vfs, &manifest_file_name(2), Vec::clear);
    assert_eq!(
        cleanup_dir(&mut vfs, &mut NoWal, DIR, &committed)
            .expect("falls back")
            .effective_gen,
        1
    );

    // every older generation reclaimed: nothing to fall back to
    let mut vfs = table(2);
    change(&mut vfs, CURRENT_FILE_NAME, old_current);
    vfs.unlink_path(&format!("{DIR}/{}", manifest_file_name(1)))
        .expect("unlink");
    change(&mut vfs, &manifest_file_name(2), Vec::clear);
    let before = files(&mut vfs);
    assert!(matches!(
        cleanup_dir(&mut vfs, &mut NoWal, DIR, &committed),
        Err(WriteError::ManifestChain { .. })
    ));
    assert_eq!(files(&mut vfs), before);

    // a table's first publish, lost with the crash
    let mut vfs = table(1);
    change(&mut vfs, CURRENT_FILE_NAME, old_current);
    change(&mut vfs, &manifest_file_name(1), Vec::clear);
    assert_eq!(
        cleanup_dir(&mut vfs, &mut NoWal, DIR, &committed)
            .expect("empty")
            .effective_gen,
        0
    );
}

#[test]
fn current_names_its_publisher_and_older_readers_still_read_it() {
    let mut vfs = table(2);
    let b = vfs
        .read_full(&format!("{DIR}/{CURRENT_FILE_NAME}"))
        .expect("CURRENT");
    assert_eq!(CommitPointer::publisher(&b), Some(52));
    let cp = CommitPointer::decode(&b).expect("the record");
    assert_eq!((cp.gen, CommitPointer::decode(&b[..32])), (2, Ok(cp)));
    for i in 32..b.len() {
        let mut bad = b.clone();
        bad[i] ^= 1;
        assert_eq!(CommitPointer::publisher(&bad), None, "byte {i}");
    }
}
