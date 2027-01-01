//! A directory's effective generation (spec §13.2), also after a crash.

use pgrc_format::dirlayout::{manifest_file_name, parse_manifest_file_name, CURRENT_FILE_NAME};
use pgrc_format::manifest::{CommitPointer, Manifest, UnderEntry};
use pgrc_format::sections::{decode_front, read_front_bytes};
use pgrc_format::FormatError;

use crate::plan::{is_enoent, path};
use crate::publish::{stack_run, TxnProbe, TxnVerdict};
use crate::wvfs::WriteVfs;
use crate::{WriteError, WriteResult};

pub fn manifest_at(vfs: &mut dyn WriteVfs, dir: &str, gen: u64) -> WriteResult<Manifest> {
    let p = path(dir, &manifest_file_name(gen));
    let (bytes, _) = read_front_bytes(&mut |len| vfs.read_prefix(&p, len))?;
    Ok(decode_front(&bytes)?.0)
}

/// Generation `gen`'s manifest, `None` when missing or torn.
pub fn read_manifest(vfs: &mut dyn WriteVfs, dir: &str, gen: u64) -> WriteResult<Option<Manifest>> {
    match manifest_at(vfs, dir, gen) {
        Ok(m) => Ok(Some(m)),
        Err(e @ WriteError::Format(FormatError::OutOfMemory { .. })) => Err(e),
        Err(e) if matches!(e, WriteError::Format(_)) || is_enoent(&e) => Ok(None),
        Err(e) => Err(e),
    }
}

/// The newest committed generation, `None` for an empty table; an unreadable chain is an error. `own_fxid`: a publisher's,
/// which chains on its own generation in progress and gets [`WriteError::PublishBusy`] for a foreign one.
pub fn effective_manifest(
    vfs: &mut dyn WriteVfs,
    dir: &str,
    probe: &dyn TxnProbe,
    own_fxid: Option<u64>,
) -> WriteResult<Option<Manifest>> {
    Ok(effective_base(vfs, dir, probe, own_fxid)?.map(|(m, _)| m))
}

/// [`effective_manifest`], with the creators of the parts a stacking publisher chains over ([`stack_run`]).
pub fn effective_base(
    vfs: &mut dyn WriteVfs,
    dir: &str,
    probe: &dyn TxnProbe,
    own_fxid: Option<u64>,
) -> WriteResult<Option<(Manifest, Vec<UnderEntry>)>> {
    let Some(bytes) = read_current(vfs, dir)? else {
        return without_current(vfs, dir, probe, own_fxid);
    };
    match walk_chain(
        vfs,
        dir,
        CommitPointer::decode(&bytes)?.gen,
        probe,
        own_fxid,
    )? {
        Walk::Found(m, run) => Ok(Some((*m, run))),
        Walk::End => Ok(None),
        Walk::Unreadable(g) => Err(match manifest_at(vfs, dir, g) {
            Err(WriteError::Io {
                errno: libc::ENOENT,
                ..
            })
            | Ok(_) => WriteError::ManifestChain {
                at: "a manifest on CURRENT's chain is missing",
            },
            Err(e) => e,
        }),
    }
}

pub(crate) fn read_current(vfs: &mut dyn WriteVfs, dir: &str) -> WriteResult<Option<Vec<u8>>> {
    match vfs.read_full(&path(dir, CURRENT_FILE_NAME)) {
        Ok(b) => Ok(Some(b)),
        Err(WriteError::Io {
            errno: libc::ENOENT,
            ..
        }) => Ok(None),
        Err(e) => Err(e),
    }
}

/// A manifest without `CURRENT` is a failed publish's; a committed one was named, so `CURRENT` is lost.
pub(crate) fn without_current(
    vfs: &mut dyn WriteVfs,
    dir: &str,
    probe: &dyn TxnProbe,
    own_fxid: Option<u64>,
) -> WriteResult<Option<(Manifest, Vec<UnderEntry>)>> {
    for g in manifest_gens(vfs, dir)? {
        let Some(m) = read_manifest(vfs, dir, g)? else {
            continue;
        };
        let p = m.header.publisher_fxid;
        match probe.verdict(p) {
            TxnVerdict::Committed => {
                return Err(WriteError::ManifestChain {
                    at: "the CURRENT file is missing beside a committed generation",
                })
            }
            TxnVerdict::InProgress if own_fxid.is_some_and(|o| probe.is_own(p, o)) => {
                return Ok(Some((m, Vec::new())))
            }
            TxnVerdict::InProgress if own_fxid.is_some() => {
                return Err(WriteError::PublishBusy { holder_fxid: p })
            }
            _ => {}
        }
    }
    Ok(None)
}

fn manifest_gens(vfs: &mut dyn WriteVfs, dir: &str) -> WriteResult<Vec<u64>> {
    let mut gens: Vec<u64> = vfs
        .list_dir(dir)?
        .iter()
        .filter_map(|n| parse_manifest_file_name(n))
        .collect();
    gens.sort_unstable_by(|a, b| b.cmp(a));
    Ok(gens)
}

/// [`effective_manifest`] at the end of crash recovery: `CURRENT` may name a generation whose `PUBLISH` never reached WAL,
/// its manifest torn or missing, and the newest committed one below is the table's. Any other loss is an error.
pub(crate) fn recovered_manifest(
    vfs: &mut dyn WriteVfs,
    dir: &str,
    probe: &dyn TxnProbe,
) -> WriteResult<Option<Manifest>> {
    let current = read_current(vfs, dir)?;
    let named = current
        .as_deref()
        .and_then(|b| CommitPointer::decode(b).ok())
        .map(|cp| cp.gen);
    if let Some(head) = named {
        match walk_chain(vfs, dir, head, probe, None)? {
            Walk::Found(m, _) => return Ok(Some(*m)),
            Walk::End => return Ok(None),
            Walk::Unreadable(_) => {}
        }
    }
    let publisher = current
        .as_deref()
        .and_then(CommitPointer::publisher)
        .map(|p| probe.verdict(p));
    let dead_head = named.filter(|_| publisher == Some(TxnVerdict::Aborted));
    let lost = WriteError::ManifestChain { at: "CURRENT or a manifest on its chain is damaged, and the generation it held is not known to be a rolled-back one" };
    let head_readable = match named {
        Some(g) => read_manifest(vfs, dir, g)?.is_some(),
        None => false,
    };
    if matches!(
        publisher,
        Some(TxnVerdict::Committed | TxnVerdict::InProgress)
    ) && !head_readable
    {
        return Err(lost);
    }
    let (mut found, mut unread) = (None, Vec::new());
    for g in manifest_gens(vfs, dir)? {
        match read_manifest(vfs, dir, g)? {
            Some(m) if probe.verdict(m.header.publisher_fxid) == TxnVerdict::Committed => {
                found = Some(m);
                break;
            }
            Some(_) => {}
            // above the head nothing ever named it
            None if current.is_some() && named.is_none_or(|h| g <= h) && dead_head != Some(g) => {
                unread.push(g)
            }
            None => {}
        }
    }
    for g in &unread {
        if !torn(&vfs.read_full(&path(dir, &manifest_file_name(*g)))?) {
            return Err(lost);
        }
    }
    // a CURRENT that names no publisher tells only a table's first publish from a lost table
    let first = || {
        unread.iter().all(|&g| g == 1)
            && named.is_none_or(|g| g == 1)
            && (named.is_some() || current.as_deref().is_none_or(blank))
    };
    match found.is_some() || dead_head.is_some() || current.is_none() || first() {
        true => Ok(found),
        false => Err(lost),
    }
}

fn blank(bytes: &[u8]) -> bool {
    bytes.iter().all(|&b| b == 0)
}

/// What a lost write leaves of a file, unlike damage: no bytes, a sector of zeros, or an end at a sector's edge.
fn torn(bytes: &[u8]) -> bool {
    bytes.len().is_multiple_of(512) || bytes.chunks(512).any(blank)
}

enum Walk {
    Found(Box<Manifest>, Vec<UnderEntry>),
    End,
    Unreadable(u64),
}

fn walk_chain(
    vfs: &mut dyn WriteVfs,
    dir: &str,
    mut gen: u64,
    probe: &dyn TxnProbe,
    own_fxid: Option<u64>,
) -> WriteResult<Walk> {
    while gen != 0 {
        let Some(m) = read_manifest(vfs, dir, gen)? else {
            return Ok(Walk::Unreadable(gen));
        };
        match probe.verdict(m.header.publisher_fxid) {
            TxnVerdict::Committed => return Ok(Walk::Found(Box::new(m), Vec::new())),
            TxnVerdict::InProgress
                if own_fxid.is_some_and(|o| probe.is_own(m.header.publisher_fxid, o)) =>
            {
                return Ok(Walk::Found(Box::new(m), Vec::new()))
            }
            TxnVerdict::InProgress if own_fxid.is_some() => {
                return match own_fxid
                    .filter(|_| probe.stacks())
                    .map(|o| stack_run(vfs, dir, &m, probe, o))
                    .transpose()?
                    .flatten()
                {
                    Some(run) => Ok(Walk::Found(Box::new(m), run)),
                    None => Err(WriteError::PublishBusy {
                        holder_fxid: m.header.publisher_fxid,
                    }),
                };
            }
            _ => {}
        }
        gen = m.header.prev_gen;
    }
    Ok(Walk::End)
}
