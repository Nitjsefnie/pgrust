//! The writer's file-system seam.
//!
//! Every byte this crate persists goes through [`WriteVfs`]:
//!
//! - [`RealVfs`] calls the sanctioned `vfs::` free-function shims (the
//!   determinism-lint choke point — this crate owes zero ledger rows). Under
//!   `--cfg pgrust_sim` those shims dispatch to the tree's SimVfs, so M3-K's
//!   crash batteries (sector tearing, seeded dirent subsets) compose under
//!   this writer with no writer changes.
//! - [`MemVfs`] is the in-crate deterministic model used by this crate's own
//!   kill-9-shaped crash matrix in DEFAULT CI (no cfg): per-file
//!   volatile/durable content, per-directory volatile/durable dirents
//!   (namespace ops are volatile until the parent dir is fsync'd — the
//!   dirent-loss model), an op log for ordering witnesses, and a
//!   crash-at-op-N injector. [`crate::testkit::crash_and_revive`] drops everything
//!   not durable, exactly a `kill -9` at an op boundary.
//!
//! Method names deliberately avoid the determinism lint's name-based
//! patterns (`sync_all`/`sync_data`/`metadata`/`write_all_at`): the lint
//! flags those on ANY receiver.

pub use crate::memvfs::MemVfs;
use crate::{WriteError, WriteResult};
use pgrc_format::wal::SmallMasks;
use std::ffi::CString;

/// Opaque file handle: `raw` is the vfs-minted descriptor (RealVfs), `key`
/// the MemVfs open-table key; `path` rides for error reporting + op logs.
#[derive(Debug)]
pub struct WvFd {
    pub(crate) raw: i32,
    pub(crate) key: u64,
    pub(crate) path: String,
}

/// An error on the way to [`WriteVfs::close_file`]: the descriptor is not left open.
impl Drop for WvFd {
    fn drop(&mut self) {
        if self.raw >= 0 {
            write_governor::note_close(self.raw);
            vfs::close(self.raw);
        }
    }
}

impl WvFd {
    pub fn path(&self) -> &str {
        &self.path
    }
}

/// The writer-side Vfs contract. `&mut self` throughout: the writer is
/// single-threaded per table (R1–R6 worker confinement), so no interior
/// mutability and no sync types are needed.
pub trait WriteVfs {
    /// Create-or-truncate `path` for read/write.
    fn create_rw(&mut self, path: &str) -> WriteResult<WvFd>;
    /// Open an EXISTING file for read/write (publish-time part_no patch).
    fn open_rw(&mut self, path: &str) -> WriteResult<WvFd>;
    fn pwrite_at(&mut self, fd: &WvFd, off: u64, bytes: &[u8]) -> WriteResult<()>;
    fn fsync_file(&mut self, fd: &WvFd) -> WriteResult<()>;
    /// colload (k): fsync every descriptor of `fds`, the publish's per-part and per-sidecar barriers. When it returns
    /// `Ok`, every one is durable, as after [`Self::fsync_file`] on each in order (the default does exactly that).
    /// [`RealVfs`] issues them concurrently through the installed [`FsyncFanout`], so the filesystem can commit them
    /// together. On failure: the error of the
    /// first failing descriptor in `fds` order.
    fn fsync_files(&mut self, fds: &[WvFd]) -> WriteResult<()> {
        for fd in fds {
            self.fsync_file(fd)?;
        }
        Ok(())
    }
    fn close_file(&mut self, fd: WvFd) -> WriteResult<()>;
    fn read_full(&mut self, path: &str) -> WriteResult<Vec<u8>>;
    /// The first `max` bytes of the file (fewer at its end): the manifest's
    /// section-0 readers.
    fn read_prefix(&mut self, path: &str, max: usize) -> WriteResult<Vec<u8>> {
        let mut v = self.read_full(path)?;
        v.truncate(max);
        Ok(v)
    }
    /// `len` bytes at `off` (fewer at the file's end): redo's footer identity check.
    fn read_at(&mut self, path: &str, off: u64, len: usize) -> WriteResult<Vec<u8>> {
        let mut v = self.read_prefix(path, off as usize + len)?;
        v.drain(..(off as usize).min(v.len()));
        Ok(v)
    }
    fn rename_path(&mut self, from: &str, to: &str) -> WriteResult<()>;
    fn unlink_path(&mut self, path: &str) -> WriteResult<()>;
    fn fsync_dir(&mut self, dir: &str) -> WriteResult<()>;
    /// Deterministic (sorted) names, no "." / "..".
    fn list_dir(&mut self, dir: &str) -> WriteResult<Vec<String>>;
    fn mkdir_path(&mut self, dir: &str) -> WriteResult<()>;
    fn exists_path(&mut self, path: &str) -> WriteResult<bool>;
    /// Gives the first `len` bytes of the file blocks, so that writing them needs no more room. It may grow by zeros.
    fn make_room(&mut self, _fd: &WvFd, _len: u64) -> WriteResult<()> {
        Ok(())
    }
    /// Advisory: `[off, off + len)` of `path` is read soon. A missing file is ignored.
    fn willneed(&mut self, _path: &str, _off: u64, _len: u64) {}
    /// Parts by reference (WR): the byte ranges of the file behind `fd` that are patched after it is complete (a
    /// part's publish-time header and footer), so a reference's crc skips them. Called before the first write; only
    /// the logging vfs records them.
    fn note_ref_masks(&mut self, _fd: &WvFd, _masks: SmallMasks) -> WriteResult<()> {
        Ok(())
    }
    /// A second name for the file at `from` (a hard link). The default refuses; callers that can copy instead check
    /// [`WriteError::is_link_unsupported`].
    fn link_path(&mut self, _from: &str, _to: &str) -> WriteResult<()> {
        Err(WriteError::Contract { detail: LINK_UNSUPPORTED })
    }
    /// Whether `a` and `b` are on one file system (a hard link between them can work).
    fn same_device(&mut self, _a: &str, _b: &str) -> WriteResult<bool> {
        Ok(true)
    }
    /// How many names the file at `path` has (WR: a spool entry with another name is already linked elsewhere).
    fn link_count(&mut self, _path: &str) -> WriteResult<u64> {
        Ok(1)
    }
    /// A read handle on a part file, for the footer reads of a stats load or refold (`stats.rs`). The default reads
    /// the whole file into memory (the model vfs's); `RealVfs` opens it for positioned reads.
    fn part_io(&mut self, path: &str) -> WriteResult<Box<dyn pgrc_read::PartIo>> {
        Ok(Box::new(pgrc_read::MemPartIo::new(self.read_full(path)?, 0, 0)))
    }
}

/// The `Contract` detail of a vfs without hard links.
pub const LINK_UNSUPPORTED: &str = "this vfs makes no hard links";

impl WriteError {
    /// A `link_path` failure that a copy can stand in for: no hard links here, another file system, or the link
    /// count limit.
    pub fn is_link_unsupported(&self) -> bool {
        match self {
            WriteError::Contract { detail } => *detail == LINK_UNSUPPORTED,
            WriteError::Io { errno, .. } => [libc::EXDEV, libc::EPERM, libc::EMLINK, libc::ENOTSUP].contains(errno),
            _ => false,
        }
    }
}

// ---------------------------------------------------------------------------
// RealVfs — the production impl over the vfs:: shims
// ---------------------------------------------------------------------------

/// Production impl. ZST; all state is the kernel's (or SimVfs's under
/// `--cfg pgrust_sim`).
#[derive(Debug, Default, Clone, Copy)]
pub struct RealVfs;

/// The fsync(2) calls [`pg_fsync`] made in this process (D4225's witness: a publish under fsync=off makes none).
static REAL_FSYNCS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Every pgrcolumnar fsync of a real descriptor ([`RealVfs`]'s file and directory fsyncs, pgrc_am's table-dir
/// fsyncs) goes through here, under PostgreSQL's pg_fsync policy (D4225): with fsync=off (`enableFsync` false) it
/// returns 0 and syncs nothing, as fd.c's pg_fsync_no_writethrough returns before its fsync(2); else one plain fsync(2)
/// through the vfs choke, -1 / errno as `vfs::fsync` gives them. A directory is still opened and closed by its caller,
/// as fsync_fname_ext opens it whatever fsync says. [`MemVfs`] and the crash matrices model their own fsyncs and never
/// come here; under `--cfg pgrust_sim` the sim's durability model keeps every fsync (the crash batteries run with
/// fsync=off in the test boot and model fsync on).
pub fn pg_fsync(raw: i32) -> i32 {
    #[cfg(not(pgrust_sim))]
    {
        if !init_small::globals::enableFsync() {
            return 0;
        }
    }
    REAL_FSYNCS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    vfs::fsync(raw)
}

/// The fsync(2) calls [`pg_fsync`] has made in this process.
pub fn real_fsyncs() -> u64 {
    REAL_FSYNCS.load(std::sync::atomic::Ordering::Relaxed)
}

fn cpath(path: &str, op: &'static str) -> WriteResult<CString> {
    CString::new(path).map_err(|_| WriteError::Io {
        op,
        path: path.to_string(), // alloc: Cold
        errno: 0,
    })
}

fn io_err(op: &'static str, path: &str) -> WriteError {
    WriteError::Io {
        op,
        path: path.to_string(), // alloc: Cold
        errno: vfs::get_errno(),
    }
}

/// colload (k): the fan-out face of [`RealVfs`]'s `fsync_files`. `fsync_fanout(raws, status)` fsyncs each raw
/// descriptor through [`fsync_counted`] (EINTR retried) and writes its outcome to the same index of `status`: 0
/// synced, an errno > 0 failed, [`FSYNC_NOT_RUN`] (as given) not reached. It returns only once no fsync of `raws` is
/// still running. The writer cannot reach the runtime (pgrc_am, which depends on this crate, is below it), so the
/// runtime binding (`pgrc_ingest_par`) installs it: the fsyncs run as morsels on the runtime pool, inside
/// blocking-I/O sections, with the calling thread taking its share. Not installed: serial `fsync_file` calls.
pub type FsyncFanout = fn(raws: &[i32], status: &mut [i32]);

/// colload (k): the status of a descriptor the fan-out did not reach.
pub const FSYNC_NOT_RUN: i32 = -1;

static FSYNC_FANOUT: pgsync::OnceLock<FsyncFanout> = pgsync::OnceLock::new();

/// colload (k): install the [`FsyncFanout`] (first install wins; later calls are no-ops).
pub fn install_fsync_fanout(f: FsyncFanout) {
    let _ = FSYNC_FANOUT.set(f);
}

/// colload (k): one fsync(2) of `raw`, counted in [`real_fsyncs`], WITHOUT the enableFsync check: for the
/// [`FsyncFanout`] on a pool worker, after the calling backend's `fsync_files` checked its policy. EINTR retried;
/// 0 or the errno.
pub fn fsync_counted(raw: i32) -> i32 {
    loop {
        REAL_FSYNCS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        if vfs::fsync(raw) == 0 {
            return 0;
        }
        let errno = vfs::get_errno();
        if errno != libc::EINTR {
            return errno.max(1);
        }
    }
}

/// colload (k): the most descriptors a publish holds open at once for one [`WriteVfs::fsync_files`] batch.
pub const FSYNC_BATCH: usize = 64;

impl RealVfs {
    fn open_flags(&mut self, path: &str, flags: libc::c_int, op: &'static str) -> WriteResult<WvFd> {
        let c = cpath(path, op)?;
        let raw = vfs::open(&c, flags, 0o600 as libc::mode_t);
        if raw < 0 {
            return Err(io_err(op, path));
        }
        Ok(WvFd {
            raw,
            key: 0,
            path: path.to_string(),
        })
    }
}

impl WriteVfs for RealVfs {
    fn create_rw(&mut self, path: &str) -> WriteResult<WvFd> {
        self.open_flags(
            path,
            libc::O_CREAT | libc::O_RDWR | libc::O_TRUNC,
            "create_rw",
        )
    }

    fn open_rw(&mut self, path: &str) -> WriteResult<WvFd> {
        self.open_flags(path, libc::O_RDWR, "open_rw")
    }

    /// vfs contract v2 `link` (link(2)); EXDEV across file systems.
    fn link_path(&mut self, from: &str, to: &str) -> WriteResult<()> {
        let cf = cpath(from, "link")?;
        let ct = cpath(to, "link")?;
        if vfs::link(&cf, &ct) < 0 {
            return Err(io_err("link", from));
        }
        Ok(())
    }

    fn link_count(&mut self, path: &str) -> WriteResult<u64> {
        let c = cpath(path, "stat")?;
        let mut info = vfs::FileInfo::zeroed();
        if vfs::stat(&c, &mut info) < 0 {
            return Err(io_err("stat", path));
        }
        Ok(info.nlink)
    }

    fn same_device(&mut self, a: &str, b: &str) -> WriteResult<bool> {
        let mut dev = [0u64; 2];
        for (i, p) in [a, b].into_iter().enumerate() {
            let c = cpath(p, "stat")?;
            let mut info = vfs::FileInfo::zeroed();
            if vfs::stat(&c, &mut info) < 0 {
                return Err(io_err("stat", p));
            }
            dev[i] = info.dev;
        }
        Ok(dev[0] == dev[1])
    }

    fn willneed(&mut self, path: &str, off: u64, len: u64) {
        if let Ok(fd) = self.open_flags(path, libc::O_RDONLY, "open_ro") {
            let _ = vfs::fadvise_willneed(fd.raw, off as libc::off_t, len as libc::off_t);
            let _ = self.close_file(fd);
        }
    }

    fn pwrite_at(&mut self, fd: &WvFd, off: u64, bytes: &[u8]) -> WriteResult<()> {
        let mut done = 0usize;
        while done < bytes.len() {
            let n = vfs::pwrite(fd.raw, &bytes[done..], (off + done as u64) as libc::off_t);
            if n < 0 {
                if vfs::get_errno() == libc::EINTR {
                    continue;
                }
                return Err(io_err("pwrite", &fd.path));
            }
            if n == 0 {
                return Err(io_err("pwrite(short)", &fd.path));
            }
            done += n as usize;
        }
        // GL-BULKWRITE-1 (#686): a sealed part is up to 256 MiB of dirty
        // page cache in one call; account it against the dirty-page
        // governor (no-op unless armed). WHAT is written is untouched —
        // parts stay byte-identical; only writeback timing changes.
        write_governor::note_write(fd.raw, off, bytes.len() as u64);
        // SEALSIZE fix 3: a paced seal starts each piece's writeback now (sync_file_range WRITE, no wait), so its
        // part does not reach the disk as one burst of page-cache writeback later
        if crate::walsink::pace::active() {
            let _ = vfs::flush_range(fd.raw, off as libc::off_t, bytes.len() as libc::off_t);
        }
        Ok(())
    }

    fn make_room(&mut self, fd: &WvFd, len: u64) -> WriteResult<()> {
        loop {
            return match vfs::fallocate(fd.raw, 0, len as libc::off_t) {
                libc::EINTR => continue,
                // a file system without it: the write finds out
                0 | libc::EOPNOTSUPP | libc::EINVAL => Ok(()),
                errno => Err(WriteError::Io { op: "fallocate", path: fd.path.to_string(), errno }), // alloc: Cold
            };
        }
    }

    fn fsync_file(&mut self, fd: &WvFd) -> WriteResult<()> {
        // EINTR retry (as the v1 segment files did).
        while pg_fsync(fd.raw) < 0 {
            if vfs::get_errno() != libc::EINTR {
                return Err(io_err("fsync", &fd.path));
            }
        }
        Ok(())
    }

    #[cfg(not(pgrust_sim))]
    fn fsync_files(&mut self, fds: &[WvFd]) -> WriteResult<()> {
        // Fan out only when the policy syncs at all: with fsync=off the serial loop is a run of no-op pg_fsync calls
        // (and enableFsync is the backend's setting, read here on its thread, not on a pool worker).
        let fanout = match FSYNC_FANOUT.get() {
            Some(f) if fds.len() > 1 && init_small::globals::enableFsync() => *f,
            _ => return fds.iter().try_for_each(|fd| self.fsync_file(fd)),
        };
        for batch in fds.chunks(FSYNC_BATCH) {
            let mut raws = [0i32; FSYNC_BATCH];
            for (r, fd) in raws.iter_mut().zip(batch) {
                *r = fd.raw;
            }
            let mut status = [FSYNC_NOT_RUN; FSYNC_BATCH];
            fanout(&raws[..batch.len()], &mut status[..batch.len()]);
            // In `fds` order: the first failure is the one reported; a descriptor the fan-out did not reach is
            // synced here, so `Ok` always means every one is durable.
            for (fd, st) in batch.iter().zip(&status) {
                match *st {
                    0 => {}
                    FSYNC_NOT_RUN => self.fsync_file(fd)?,
                    errno => return Err(WriteError::Io { op: "fsync", path: fd.path.to_string(), errno }), // alloc: Cold
                }
            }
        }
        Ok(())
    }

    fn close_file(&mut self, mut fd: WvFd) -> WriteResult<()> {
        // GL-BULKWRITE-1 (#686): kick + forget any pending governor window
        // before the descriptor number can be reused.
        let raw = std::mem::replace(&mut fd.raw, -1);
        write_governor::note_close(raw);
        if vfs::close(raw) < 0 {
            return Err(io_err("close", &fd.path));
        }
        Ok(())
    }

    fn read_full(&mut self, path: &str) -> WriteResult<Vec<u8>> {
        self.read_prefix(path, usize::MAX)
    }

    fn part_io(&mut self, path: &str) -> WriteResult<Box<dyn pgrc_read::PartIo>> {
        let c = cpath(path, "part open")?;
        pgrc_read::VfsPartIo::open(&c).map(|io| Box::new(io) as Box<dyn pgrc_read::PartIo>).map_err(|e| match e {
            pgrc_read::ReadError::Io { errno, .. } => WriteError::Io { op: "part open", path: path.to_string(), errno },
            pgrc_read::ReadError::Format(f) => WriteError::Format(f),
            _ => WriteError::Io { op: "part open", path: path.to_string(), errno: 0 },
        })
    }

    fn read_prefix(&mut self, path: &str, max: usize) -> WriteResult<Vec<u8>> {
        let fd = self.open_flags(path, libc::O_RDONLY, "open_ro")?;
        let mut out = Vec::new();
        let mut buf = [0u8; 64 * 1024];
        let mut off: u64 = 0;
        loop {
            let want = (max - out.len()).min(buf.len());
            if want == 0 {
                break;
            }
            let n = vfs::pread(fd.raw, &mut buf[..want], off as libc::off_t);
            if n < 0 {
                if vfs::get_errno() == libc::EINTR {
                    continue;
                }
                let e = io_err("pread", path);
                let _ = self.close_file(fd);
                return Err(e);
            }
            if n == 0 {
                break;
            }
            out.extend_from_slice(&buf[..n as usize]);
            off += n as u64;
        }
        self.close_file(fd)?;
        Ok(out)
    }

    fn read_at(&mut self, path: &str, off: u64, len: usize) -> WriteResult<Vec<u8>> {
        let fd = self.open_flags(path, libc::O_RDONLY, "open_ro")?;
        let mut out = match pgrc_format::try_filled(len, 0u8, "wvfs") {
            Ok(v) => v,
            Err(e) => {
                let _ = self.close_file(fd);
                return Err(e.into());
            }
        };
        let mut done = 0usize;
        while done < len {
            let n = vfs::pread(fd.raw, &mut out[done..], (off + done as u64) as libc::off_t);
            if n < 0 {
                if vfs::get_errno() == libc::EINTR {
                    continue;
                }
                let e = io_err("pread", path);
                let _ = self.close_file(fd);
                return Err(e);
            }
            if n == 0 {
                break;
            }
            done += n as usize;
        }
        out.truncate(done);
        self.close_file(fd)?;
        Ok(out)
    }

    fn rename_path(&mut self, from: &str, to: &str) -> WriteResult<()> {
        let cf = cpath(from, "rename")?;
        let ct = cpath(to, "rename")?;
        if vfs::rename(&cf, &ct) < 0 {
            return Err(io_err("rename", from));
        }
        Ok(())
    }

    fn unlink_path(&mut self, path: &str) -> WriteResult<()> {
        let c = cpath(path, "unlink")?;
        if vfs::unlink(&c) < 0 {
            return Err(io_err("unlink", path));
        }
        Ok(())
    }

    fn fsync_dir(&mut self, dir: &str) -> WriteResult<()> {
        let c = cpath(dir, "fsync_dir")?;
        let raw = vfs::open(&c, libc::O_RDONLY, 0);
        if raw < 0 {
            return Err(io_err("fsync_dir(open)", dir));
        }
        while pg_fsync(raw) < 0 {
            let e = vfs::get_errno();
            if e == libc::EINTR {
                continue;
            }
            // Some filesystems refuse dir fsync; tolerate exactly the
            // fd.c/fsync_fname_ext posture (EBADF/EINVAL non-fatal).
            if e == libc::EBADF || e == libc::EINVAL {
                break;
            }
            vfs::close(raw);
            return Err(WriteError::Io {
                op: "fsync_dir",
                path: dir.to_string(), // alloc: Cold
                errno: e,
            });
        }
        if vfs::close(raw) < 0 {
            return Err(io_err("fsync_dir(close)", dir));
        }
        Ok(())
    }

    fn list_dir(&mut self, dir: &str) -> WriteResult<Vec<String>> {
        let c = cpath(dir, "list_dir")?;
        let iter = vfs::read_dir(&c).map_err(|errno| WriteError::Io {
            op: "list_dir",
            path: dir.to_string(), // alloc: Cold
            errno,
        })?;
        let mut names: Vec<String> = Vec::new();
        for entry in iter {
            let entry = entry.map_err(|errno| WriteError::Io {
                op: "list_dir(entry)",
                path: dir.to_string(), // alloc: Cold
                errno,
            })?;
            names.push(String::from_utf8_lossy(entry.as_bytes()).into_owned());
        }
        // PosixVfs order is directory order; sort for determinism (SimVfs is
        // already BTree-ordered — sorting is idempotent there).
        names.sort();
        Ok(names)
    }

    fn mkdir_path(&mut self, dir: &str) -> WriteResult<()> {
        let c = cpath(dir, "mkdir")?;
        if vfs::mkdir(&c, 0o700 as libc::mode_t) < 0 {
            return Err(io_err("mkdir", dir));
        }
        Ok(())
    }

    fn exists_path(&mut self, path: &str) -> WriteResult<bool> {
        let c = cpath(path, "stat")?;
        let mut info = vfs::FileInfo::default();
        if vfs::stat(&c, &mut info) == 0 {
            return Ok(true);
        }
        if vfs::get_errno() == libc::ENOENT {
            return Ok(false);
        }
        Err(io_err("stat", path))
    }
}
