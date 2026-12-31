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
