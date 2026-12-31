//! How large a hash table is planned (nodeHash.c, ExecChooseHashTableSize).

use super::*;

// C constants (hashjoin.h / htup_details.h), 64-bit build.
pub const HJTUPLE_OVERHEAD: usize = 16; // MAXALIGN(sizeof(HashJoinTupleData))

pub(super) const SIZEOF_HASHJOINTUPLE: usize = 8; // pointer

pub(super) const NTUP_PER_BUCKET: f64 = 1.0;

pub(super) const MAX_ALLOC_SIZE: usize = 0x3fff_ffff;

pub(super) const SKEW_HASH_MEM_PERCENT: usize = 2;

pub(super) const SKEW_BUCKET_OVERHEAD: usize = 16; // MAXALIGN(sizeof(HashSkewBucket))

pub(super) const HASH_CHUNK_SIZE: usize = 32 * 1024;

pub(super) const HASH_CHUNK_THRESHOLD: usize = HASH_CHUNK_SIZE / 4;

pub(super) const BLCKSZ: usize = 8192;

/// C `get_hash_memory_limit` (nodeHash.c): `work_mem * hash_mem_multiplier * 1024`.
pub fn get_hash_memory_limit() -> usize {
    let work_mem = guc_tables::vars::work_mem.read() as f64;
    let mult = guc_tables::vars::hash_mem_multiplier.read();
    let bytes = work_mem * mult * 1024.0;
    if bytes < usize::MAX as f64 {
        bytes as usize
    } else {
        usize::MAX
    }
}

/// `ExecChooseHashTableSize` -> (numbuckets, numbatches, num_skew_mcvs).
pub fn exec_choose_hash_table_size(
    ntuples: f64,
    tupwidth: i32,
    useskew: bool,
    try_combined_hash_mem: bool,
    parallel_workers: i32,
) -> (u32, i32, i32) {
    let (b, n, s, _) = exec_choose_hash_table_size_full(
        ntuples,
        tupwidth,
        useskew,
        try_combined_hash_mem,
        parallel_workers,
    );
    (b, n, s)
}

/// As above plus `*space_allowed`.
pub fn exec_choose_hash_table_size_full(
    ntuples: f64,
    tupwidth: i32,
    useskew: bool,
    try_combined_hash_mem: bool,
    parallel_workers: i32,
) -> (u32, i32, i32, usize) {
    let ntuples = if ntuples <= 0.0 { 1000.0 } else { ntuples };

    let tupsize =
        HJTUPLE_OVERHEAD + maxalign(SizeofMinimalTupleHeader) + maxalign(tupwidth as usize);
    let inner_rel_bytes = ntuples * tupsize as f64;

    let mut hash_table_bytes = get_hash_memory_limit();
    // Parallel hash pools every worker's hash_mem; if the combined budget
    // still needs batching, the recursive call falls back to per-worker.
    if try_combined_hash_mem {
        let newlimit = hash_table_bytes as f64 * (parallel_workers as f64 + 1.0);
        hash_table_bytes = newlimit.min(usize::MAX as f64) as usize;
    }
    let mut space_allowed = hash_table_bytes;

    let mut num_skew_mcvs: i64 = 0;
    if useskew {
        let bytes_per_mcv = tupsize
            + (8 * core::mem::size_of::<usize>())
            + core::mem::size_of::<i32>()
            + SKEW_BUCKET_OVERHEAD;
        let mut skew_mcvs = hash_table_bytes / bytes_per_mcv;
        skew_mcvs = (skew_mcvs * SKEW_HASH_MEM_PERCENT) / 100;
        skew_mcvs = skew_mcvs.min(i32::MAX as usize);
        num_skew_mcvs = skew_mcvs as i64;
        if skew_mcvs > 0 {
            hash_table_bytes -= skew_mcvs * bytes_per_mcv;
        }
    }

    let mut max_pointers = hash_table_bytes / SIZEOF_HASHJOINTUPLE;
    max_pointers = max_pointers.min(MAX_ALLOC_SIZE / SIZEOF_HASHJOINTUPLE);
    max_pointers = prevpower2(max_pointers);
    max_pointers = max_pointers.min(i32::MAX as usize / 2 + 1);

    let mut dbuckets = (ntuples / NTUP_PER_BUCKET).ceil();
    dbuckets = dbuckets.min(max_pointers as f64);
    let mut nbuckets = dbuckets as usize;
    nbuckets = nbuckets.max(1024);
    nbuckets = nextpower2_32(nbuckets as u32) as usize;

    let mut nbatch: i64 = 1;
    let bucket_bytes = SIZEOF_HASHJOINTUPLE * nbuckets;
    if inner_rel_bytes + bucket_bytes as f64 > hash_table_bytes as f64 {
        if try_combined_hash_mem {
            return exec_choose_hash_table_size_full(
                ntuples,
                tupwidth,
                useskew,
                false,
                parallel_workers,
            );
        }
        let bucket_size = tupsize * (NTUP_PER_BUCKET as usize) + SIZEOF_HASHJOINTUPLE;
        let mut sbuckets = if hash_table_bytes <= bucket_size {
            1
        } else {
            nextpower2_size(hash_table_bytes / bucket_size)
        };
        sbuckets = sbuckets.min(max_pointers);
        nbuckets = nextpower2_32(sbuckets as u32) as usize;
        let bucket_bytes2 = nbuckets * SIZEOF_HASHJOINTUPLE;
        let dbatch = (inner_rel_bytes / (hash_table_bytes - bucket_bytes2) as f64)
            .ceil()
            .min(max_pointers as f64);
        let minbatch = dbatch as i64;
        nbatch = nextpower2_32(2i64.max(minbatch) as u32) as i64;
    }

    while nbatch > 1 {
        if nbuckets > (MAX_ALLOC_SIZE / SIZEOF_HASHJOINTUPLE / 2) {
            break;
        }
        if space_allowed > usize::MAX / 2 {
            break;
        }
        if (nbatch as usize) < space_allowed / BLCKSZ {
            break;
        }
        nbuckets *= 2;
        num_skew_mcvs *= 2;
        space_allowed *= 2;
        nbatch /= 2;
    }

    (
        nbuckets as u32,
        nbatch as i32,
        num_skew_mcvs as i32,
        space_allowed,
    )
}

#[inline]
pub(super) fn nextpower2_32(n: u32) -> u32 {
    if n <= 1 {
        1
    } else {
        1u32 << (32 - (n - 1).leading_zeros())
    }
}

#[inline]
pub(super) fn nextpower2_size(n: usize) -> usize {
    if n <= 1 {
        1
    } else {
        1usize << (usize::BITS - (n - 1).leading_zeros())
    }
}

#[inline]
pub(super) fn prevpower2(n: usize) -> usize {
    if n == 0 {
        1
    } else {
        1usize << (usize::BITS - 1 - n.leading_zeros())
    }
}
