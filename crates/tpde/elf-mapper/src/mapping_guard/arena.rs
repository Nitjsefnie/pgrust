use super::platform;
use core::cell::UnsafeCell;
use core::ptr::NonNull;
use core::sync::atomic::{AtomicBool, Ordering};
use tpde_assembler::elf::SHF_WRITE;

const CHUNK: usize = 1 << 20;
/// What the last chunk keeps of its pages once every image in it is dropped: the next image finds them backed.
const KEPT: usize = 64 << 10;

struct Chunk {
    base: usize,
    size: usize,
    /// Bump offset of the next image.
    used: usize,
    /// Bytes ever handed out: pages below it may be executable.
    high: usize,
    live: usize,
    /// Bytes of dropped images whose pages went back beside the live ones (`release`), off `charge`.
    dead: usize,
    /// G1-A door 2 + C8 move 7: the chunk's pages handed out so far (`high` less `dead`), on the program caches' charge
    /// while it is mapped.
    charge: memledger::Charge,
}

impl Chunk {
    /// A dropped image's pages back to the kernel: they read zero until the emptied chunk hands the range out again.
    #[cfg(target_os = "linux")]
    fn give_back(&mut self, at: usize, size: usize) {
        // SAFETY: whole pages of the chunk's own private mapping; the image in them was dropped, no live one shares them.
        if unsafe { pagegive::give_back(at, size, pagegive::Mapping::Accounted { huge: false }) }
            == 0
        {
            self.charge.uncommit(size as u64);
            self.dead += size;
        }
    }

    #[cfg(not(target_os = "linux"))]
    fn give_back(&mut self, _at: usize, _size: usize) {}

    /// An emptied chunk's pages past `KEPT` back to the kernel, read-write again as pages no image has had.
    fn shrink(&mut self) {
        let Some(size) = self.high.checked_sub(KEPT).filter(|&n| n != 0) else {
            return;
        };
        let Some(base) = NonNull::new(self.base as *mut u8) else {
            return;
        };
        if platform::protect(base, KEPT, size, SHF_WRITE) {
            self.give_back(self.base + KEPT, size);
            if core::mem::take(&mut self.dead) != 0 {
                self.high = KEPT;
            }
        }
    }
}

struct State {
    chunks: alloc::vec::Vec<Chunk>,
}

struct Arena {
    lock: AtomicBool,
    state: UnsafeCell<Option<State>>,
}
// SAFETY: `state` is only touched while `lock` is held (`with`).
unsafe impl Sync for Arena {}

static ARENA: Arena = Arena {
    lock: AtomicBool::new(false),
    state: UnsafeCell::new(None),
};

fn with<R>(f: impl FnOnce(&mut State) -> R) -> R {
    while ARENA
        .lock
        .compare_exchange_weak(false, true, Ordering::Acquire, Ordering::Relaxed)
        .is_err()
    {
        core::hint::spin_loop();
    }
    // SAFETY: the lock is held; no other reference to the state exists.
    let state = unsafe { &mut *ARENA.state.get() };
    let r = f(state.get_or_insert_with(|| State {
        chunks: alloc::vec::Vec::new(),
    }));
    ARENA.lock.store(false, Ordering::Release);
    r
}

/// A page-aligned range of `size` bytes (`size` a multiple of the page),
/// readable and writable.
pub fn allocate(size: usize) -> Option<NonNull<u8>> {
    with(|st| {
        let mut idx = st.chunks.iter().position(|c| c.size - c.used >= size);
        if idx.is_none() {
            let csize = if size > CHUNK { size } else { CHUNK };
            let base = platform::allocate(csize)?;
            mempolicy::maps::name(base.as_ptr(), csize, c"pgrust:jit_code");
            // G1-A door 2: the process-wide code arena is the program caches' memory, charged as images take its pages
            let owner =
                memledger::Owner::Cache(memledger::Holder::Of(memledger::Consumer::ProgramCaches));
            let charge = memledger::Charge::open(
                owner,
                memledger::Release::Evict,
                memledger::Kind::Mapped,
                memledger::charge::Door::Mapped,
                0,
            );
            st.chunks.push(Chunk {
                base: base.as_ptr() as usize,
                size: csize,
                used: 0,
                high: 0,
                live: 0,
                dead: 0,
                charge,
            });
            idx = Some(st.chunks.len() - 1);
        }
        let c = &mut st.chunks[idx?];
        let off = c.used;
        let base = NonNull::new(c.base as *mut u8)?;
        if off < c.high {
            // Reused pages: back to read-write (the previous image left
            // them executable) and zeroed (the image writer assumes a
            // zero-filled range: the gaps between sections are never
            // written, and an image must not carry another's bytes).
            // Refuse the range rather than hand out pages that cannot
            // be written.
            let end = (off + size).min(c.high);
            if !platform::protect(base, off, end - off, SHF_WRITE) {
                return None;
            }
            // SAFETY: `[off, end)` is inside the chunk's mapping, now
            // read-write, and no image is live in it.
            unsafe { core::ptr::write_bytes(base.as_ptr().add(off), 0, end - off) };
        }
        c.used = off + size;
        if c.used > c.high {
            // The image is about to write them all: one call in place of a fault for each (a kernel without it
            // refuses, and they fault); the chunk's rest stays untouched.
            #[cfg(target_os = "linux")]
            // SAFETY: inside the chunk's mapping, read-write from `high` on.
            unsafe {
                libc::madvise(
                    (c.base + c.high) as *mut _,
                    c.used - c.high,
                    libc::MADV_POPULATE_WRITE,
                )
            };
            c.charge.commit((c.used - c.high) as u64);
            c.high = c.used;
        }
        c.live += 1;
        NonNull::new((c.base + off) as *mut u8)
    })
}

/// The pages of each chunk no image has had yet are not backed, and an empty chunk keeps `KEPT` at most.
#[cfg(all(test, target_os = "linux"))]
pub fn rest_is_untouched() -> bool {
    with(|st| {
        st.chunks.iter().all(|c| {
            let mut v = alloc::vec![0u8; (c.size - c.high).div_ceil(platform::page_size())];
            // SAFETY: the chunk's own pages, a status byte for each.
            let r = unsafe {
                libc::mincore((c.base + c.high) as *mut _, c.size - c.high, v.as_mut_ptr())
            };
            r == 0
                && v.iter().all(|b| b & 1 == 0)
                && (c.live != 0 || c.high <= KEPT)
                && c.charge.committed() == (c.high - c.dead) as u64
        })
    })
}

pub fn release(pointer: NonNull<u8>, size: usize) {
    let p = pointer.as_ptr() as usize;
    with(|st| {
        let Some(i) = st
            .chunks
            .iter()
            .position(|c| p >= c.base && p < c.base + c.size)
        else {
            return;
        };
        let only = st.chunks.len() == 1;
        let c = &mut st.chunks[i];
        c.live -= 1;
        if c.live != 0 {
            // one image that stays would keep every dropped one of its chunk in memory
            c.give_back(p, size.next_multiple_of(platform::page_size().max(1)));
        } else {
            c.used = 0;
            c.charge.commit(core::mem::take(&mut c.dead) as u64);
            if only {
                c.shrink();
            } else {
                let c = st.chunks.remove(i);
                let (at, size) = (c.base, c.size);
                drop(c.charge);
                if let Some(base) = NonNull::new(at as *mut u8) {
                    platform::release(base, size);
                }
            }
        }
    });
}

/// An image backs and charges its own pages alone, not the rest of the arena's chunk.
#[cfg(all(
    test,
    target_os = "linux",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
#[test]
fn an_image_backs_its_own_pages_alone() {
    // the last two: a chunk emptied of a large image hands the pages it gave back out again
    for size in [3 * platform::page_size(), 4 * KEPT, 4 * KEPT] {
        let p = allocate(size).unwrap();
        // SAFETY: the range just handed out, read-write.
        let own = unsafe { core::slice::from_raw_parts_mut(p.as_ptr(), size) };
        assert!(own.iter().all(|&b| b == 0));
        own.fill(1);
        assert!(rest_is_untouched());
        // as the mapper leaves an image's pages
        assert!(platform::protect(
            p,
            0,
            size,
            tpde_assembler::elf::SHF_EXECINSTR
        ));
        release(p, size);
        assert!(rest_is_untouched());
    }
}
