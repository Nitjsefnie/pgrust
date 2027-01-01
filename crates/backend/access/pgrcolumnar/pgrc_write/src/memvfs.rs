use crate::wvfs::{WriteVfs, WvFd};
use crate::{WriteError, WriteResult};
use std::collections::BTreeMap;

#[derive(Debug, Default, Clone)]
pub(crate) struct MemFile {
    cur: Vec<u8>,
    durable: Vec<u8>,
}

impl MemFile {
    /// (volatile, durable) content: the test kit's crash reverts one to the other.
    pub(crate) fn sides(&mut self) -> (&mut Vec<u8>, &Vec<u8>) {
        (&mut self.cur, &self.durable)
    }
}

#[derive(Debug, Default, Clone)]
pub(crate) struct MemDir {
    /// name → inode.
    cur: BTreeMap<String, u64>,
    durable: BTreeMap<String, u64>,
}

impl MemDir {
    /// (volatile, durable) dirents: the test kit's crash reverts one to the other.
    pub(crate) fn sides(&mut self) -> (&mut BTreeMap<String, u64>, &BTreeMap<String, u64>) {
        (&mut self.cur, &self.durable)
    }

    pub(crate) fn cur(&self) -> &BTreeMap<String, u64> {
        &self.cur
    }
}

/// Deterministic in-memory file system that models a kill -9:
///
/// - file WRITES are volatile until `fsync_file` (content law);
/// - namespace ops (create/rename/unlink dirents) are volatile until the
///   parent directory's `fsync_dir` (dirent law — the SimVfs rule-3 model);
/// - [`crate::testkit::crash_and_revive`] discards every volatile state: dirents
///   revert to the durable set, surviving files revert to durable content,
///   files with no durable dirent vanish, open fds die;
/// - `crash_at_op(n)` kills the universe BEFORE the nth subsequent op
///   applies;
/// - every op appends a readable line to [`MemVfs::ops`], which the
///   ordering tests match.
#[derive(Debug, Default)]
pub struct MemVfs {
    pub(crate) files: BTreeMap<u64, MemFile>,
    pub(crate) dirs: BTreeMap<String, MemDir>,
    pub(crate) open: BTreeMap<u64, u64>,
    next_ino: u64,
    next_fd: u64,
    pub(crate) ops: Vec<String>,
    op_count: u64,
    pub(crate) crash_at: Option<u64>,
    full_at: Option<u64>,
    pub(crate) killed: bool,
}

fn split_path(path: &str) -> WriteResult<(&str, &str)> {
    match path.rsplit_once('/') {
        Some((dir, name)) if !dir.is_empty() && !name.is_empty() => Ok((dir, name)),
        _ => Err(WriteError::Contract {
            detail: "MemVfs paths are dir/name shaped",
        }),
    }
}

impl MemVfs {
    pub fn new() -> MemVfs {
        MemVfs::default()
    }

    /// The op log.
    pub fn ops(&self) -> &[String] {
        &self.ops
    }

    pub fn op_count(&self) -> u64 {
        self.op_count
    }

    /// Arm a crash BEFORE the `n`th subsequent op applies (1-based: `1`
    /// kills the very next op).
    pub fn crash_at_op(&mut self, n: u64) {
        self.crash_at = Some(self.op_count + n);
    }

    /// From the `n`th subsequent op on the disk is full: no file is made or grows.
    pub fn full_at_op(&mut self, n: u64) {
        self.full_at = Some(self.op_count + n);
    }

    fn room(&self, op: &'static str, path: &str) -> WriteResult<()> {
        match self.full_at.is_some_and(|n| self.op_count >= n) {
            true => Err(WriteError::Io {
                op,
                path: path.to_string(),
                errno: libc::ENOSPC,
            }),
            false => Ok(()),
        }
    }

    pub fn killed(&self) -> bool {
        self.killed
    }

    fn tick(&mut self, line: String) -> WriteResult<()> {
        if self.killed {
            return Err(WriteError::Io {
                op: "killed",
                path: line,
                errno: 0,
            });
        }
        self.op_count += 1;
        if self.crash_at == Some(self.op_count) {
            self.killed = true;
            return Err(WriteError::Io {
                op: "crash",
                path: line,
                errno: 0,
            });
        }
        self.ops.push(line);
        Ok(())
    }

    fn ino_of(&self, path: &str) -> WriteResult<Option<u64>> {
        let (dir, name) = split_path(path)?;
        Ok(self.dirs.get(dir).and_then(|d| d.cur.get(name)).copied())
    }
}

impl WriteVfs for MemVfs {
    fn create_rw(&mut self, path: &str) -> WriteResult<WvFd> {
        self.tick(format!("create {path}"))?;
        let (dir, name) = split_path(path)?;
        let room = self.room("create_rw", path);
        let d = self.dirs.get_mut(dir).ok_or(WriteError::Io {
            op: "create_rw",
            path: path.to_string(),
            errno: libc::ENOENT,
        })?;
        let ino = match d.cur.get(name) {
            Some(&ino) => {
                // O_TRUNC semantics.
                self.files.get_mut(&ino).expect("live ino").cur.clear();
                ino
            }
            None => {
                room?;
                self.next_ino += 1;
                let ino = self.next_ino;
                d.cur.insert(name.to_string(), ino);
                self.files.insert(ino, MemFile::default());
                ino
            }
        };
        self.next_fd += 1;
        self.open.insert(self.next_fd, ino);
        Ok(WvFd {
            raw: -1,
            key: self.next_fd,
            path: path.to_string(),
        })
    }

    fn open_rw(&mut self, path: &str) -> WriteResult<WvFd> {
        self.tick(format!("open {path}"))?;
        let ino = self.ino_of(path)?.ok_or(WriteError::Io {
            op: "open_rw",
            path: path.to_string(),
            errno: libc::ENOENT,
        })?;
        self.next_fd += 1;
        self.open.insert(self.next_fd, ino);
        Ok(WvFd {
            raw: -1,
            key: self.next_fd,
            path: path.to_string(),
        })
    }

    fn pwrite_at(&mut self, fd: &WvFd, off: u64, bytes: &[u8]) -> WriteResult<()> {
        self.tick(format!(
            "pwrite {} off={} len={}",
            fd.path,
            off,
            bytes.len()
        ))?;
        let ino = *self.open.get(&fd.key).ok_or(WriteError::Io {
            op: "pwrite",
            path: fd.path.clone(),
            errno: libc::EBADF,
        })?;
        let end = off as usize + bytes.len();
        if self.files[&ino].cur.len() < end {
            self.room("pwrite", &fd.path)?;
        }
        let f = self.files.get_mut(&ino).expect("open ino live");
        if f.cur.len() < end {
            f.cur.resize(end, 0);
        }
        f.cur[off as usize..end].copy_from_slice(bytes);
        Ok(())
    }

    fn fsync_file(&mut self, fd: &WvFd) -> WriteResult<()> {
        self.tick(format!("fsync {}", fd.path))?;
        let ino = *self.open.get(&fd.key).ok_or(WriteError::Io {
            op: "fsync",
            path: fd.path.clone(),
            errno: libc::EBADF,
        })?;
        let f = self.files.get_mut(&ino).expect("open ino live");
        f.durable = f.cur.clone();
        Ok(())
    }

    fn make_room(&mut self, fd: &WvFd, len: u64) -> WriteResult<()> {
        match self.files[&self.open[&fd.key]].cur.len() as u64 >= len {
            true => Ok(()),
            false => self.pwrite_at(fd, len - 1, &[0]),
        }
    }

    fn close_file(&mut self, fd: WvFd) -> WriteResult<()> {
        self.tick(format!("close {}", fd.path))?;
        self.open.remove(&fd.key);
        Ok(())
    }

    fn read_full(&mut self, path: &str) -> WriteResult<Vec<u8>> {
        // Reads are not durability ops; still logged for completeness.
        self.tick(format!("read {path}"))?;
        let ino = self.ino_of(path)?.ok_or(WriteError::Io {
            op: "read_full",
            path: path.to_string(),
            errno: libc::ENOENT,
        })?;
        Ok(self.files.get(&ino).expect("live ino").cur.clone())
    }

    fn rename_path(&mut self, from: &str, to: &str) -> WriteResult<()> {
        self.tick(format!("rename {from} -> {to}"))?;
        let (fdir, fname) = split_path(from)?;
        let (tdir, tname) = split_path(to)?;
        // rename(2): two names of one inode stay as they are.
        if let (Some(a), Some(b)) = (self.ino_of(from)?, self.ino_of(to)?) {
            if a == b {
                return Ok(());
            }
        }
        let ino = self
            .dirs
            .get_mut(fdir)
            .and_then(|d| d.cur.remove(fname))
            .ok_or(WriteError::Io {
                op: "rename",
                path: from.to_string(),
                errno: libc::ENOENT,
            })?;
        let td = self.dirs.get_mut(tdir).ok_or(WriteError::Io {
            op: "rename",
            path: to.to_string(),
            errno: libc::ENOENT,
        })?;
        td.cur.insert(tname.to_string(), ino);
        Ok(())
    }

    fn unlink_path(&mut self, path: &str) -> WriteResult<()> {
        self.tick(format!("unlink {path}"))?;
        let (dir, name) = split_path(path)?;
        let removed = self.dirs.get_mut(dir).and_then(|d| d.cur.remove(name));
        if removed.is_none() {
            return Err(WriteError::Io {
                op: "unlink",
                path: path.to_string(), // alloc: Cold
                errno: libc::ENOENT,
            });
        }
        Ok(())
    }

    fn fsync_dir(&mut self, dir: &str) -> WriteResult<()> {
        self.tick(format!("fsyncdir {dir}"))?;
        let d = self.dirs.get_mut(dir).ok_or(WriteError::Io {
            op: "fsync_dir",
            path: dir.to_string(),
            errno: libc::ENOENT,
        })?;
        d.durable = d.cur.clone();
        Ok(())
    }

    fn list_dir(&mut self, dir: &str) -> WriteResult<Vec<String>> {
        self.tick(format!("listdir {dir}"))?;
        let d = self.dirs.get(dir).ok_or(WriteError::Io {
            op: "list_dir",
            path: dir.to_string(),
            errno: libc::ENOENT,
        })?;
        Ok(d.cur.keys().cloned().collect())
    }

    fn mkdir_path(&mut self, dir: &str) -> WriteResult<()> {
        self.tick(format!("mkdir {dir}"))?;
        self.dirs.entry(dir.to_string()).or_default();
        Ok(())
    }

    fn exists_path(&mut self, path: &str) -> WriteResult<bool> {
        self.tick(format!("stat {path}"))?;
        Ok(self.ino_of(path)?.is_some())
    }

    fn link_count(&mut self, path: &str) -> WriteResult<u64> {
        let ino = self.ino_of(path)?.ok_or(WriteError::Io {
            op: "stat",
            path: path.to_string(),
            errno: libc::ENOENT,
        })?;
        Ok(self
            .dirs
            .values()
            .flat_map(|d| d.cur.values())
            .filter(|&&i| i == ino)
            .count() as u64)
    }

    /// A second dirent for the same inode: a write through either name shows through both. Volatile until the new
    /// name's directory is fsynced, like any dirent.
    fn link_path(&mut self, from: &str, to: &str) -> WriteResult<()> {
        self.tick(format!("link {from} -> {to}"))?;
        let ino = self.ino_of(from)?.ok_or(WriteError::Io {
            op: "link",
            path: from.to_string(),
            errno: libc::ENOENT,
        })?;
        let (tdir, tname) = split_path(to)?;
        let td = self.dirs.get_mut(tdir).ok_or(WriteError::Io {
            op: "link",
            path: to.to_string(),
            errno: libc::ENOENT,
        })?;
        if td.cur.contains_key(tname) {
            return Err(WriteError::Io {
                op: "link",
                path: to.to_string(),
                errno: libc::EEXIST,
            });
        }
        td.cur.insert(tname.to_string(), ino);
        Ok(())
    }
}
