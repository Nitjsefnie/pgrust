//! The server's start on base pages (`heap_thp_policy` decides what holds afterwards).

/// Huge pages off until `main` reads the host's policy. On a THP=always host the first write to the static data takes
/// 2 MiB for a flag, and so do the allocator's sparse tables. The binary runs it as its first constructor.
pub extern "C" fn until_main() {
    // SAFETY: integer-argument prctl, before any thread exists.
    unsafe {
        libc::prctl(
            libc::PR_SET_THP_DISABLE,
            1 as libc::c_ulong,
            0 as libc::c_ulong,
            0 as libc::c_ulong,
            0 as libc::c_ulong,
        )
    };
}

#[cfg(feature = "pagepool-global")]
unsafe extern "C" {
    // vendored export of mimalloc, prim/unix/prim.c
    fn mi_base_pages_keep();
}

/// All of `maps` off huge pages, and what the C allocator maps from here on.
#[cfg(feature = "pagepool-global")]
pub(crate) fn keep(maps: &str) {
    // SAFETY: sets a flag.
    unsafe { mi_base_pages_keep() };
    advise(maps);
}

/// MADV_NOHUGEPAGE over every private writable anonymous mapping of `maps` (/proc/self/maps).
#[cfg(feature = "pagepool-global")]
pub(crate) fn advise(maps: &str) {
    // bounded("other: the process's mappings at its start")
    for l in maps.lines() {
        let f: Vec<&str> = l.split_ascii_whitespace().collect();
        let [range, "rw-p", _, _, "0", ..] = f[..] else {
            continue;
        };
        let ends = range
            .split_once('-')
            .map(|(a, b)| (usize::from_str_radix(a, 16), usize::from_str_radix(b, 16)));
        if let Some((Ok(lo), Ok(hi))) = ends {
            // SAFETY: advice only, over a mapping of this process; a refusal leaves it as it was.
            unsafe { libc::madvise(lo as *mut libc::c_void, hi - lo, libc::MADV_NOHUGEPAGE) };
        }
    }
}

#[cfg(all(test, target_os = "linux", feature = "pagepool-global"))]
mod tests {
    /// Whether each mapping that touches `[p, p + len)` is off huge pages.
    fn off(p: usize, len: usize) -> Vec<bool> {
        let (mut v, mut inside) = (Vec::new(), false);
        for l in std::fs::read_to_string("/proc/self/smaps").unwrap().lines() {
            let range = l.split(' ').next().unwrap().split_once('-');
            if let Some((Ok(lo), Ok(hi))) =
                range.map(|(a, b)| (usize::from_str_radix(a, 16), usize::from_str_radix(b, 16)))
            {
                inside = lo < p + len && p < hi;
            } else if inside && l.starts_with("VmFlags:") {
                v.push(l.split(' ').any(|f| f == "nh"));
            }
        }
        v
    }

    #[test]
    fn what_the_c_allocator_gave_back_stays_off_huge_pages() {
        const LEN: usize = 16 << 20;
        super::keep(&std::fs::read_to_string("/proc/self/maps").unwrap());
        // SAFETY: a block of this test's own, written whole and freed once.
        let p = unsafe {
            let p = libmimalloc_sys::mi_malloc(LEN) as *mut u8;
            p.write_bytes(1, LEN);
            p as usize
        };
        assert!(off(p, LEN).iter().all(|x| *x), "taken");
        // SAFETY: as above; a forced collect gives freed ranges back at once.
        unsafe {
            libmimalloc_sys::mi_free(p as *mut _);
            libmimalloc_sys::mi_collect(true);
        }
        let left = off(p, LEN);
        assert!(
            !left.is_empty() && left.iter().all(|x| *x),
            "given back: {left:?}"
        );
    }
}
