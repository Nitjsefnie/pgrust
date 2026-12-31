//! Batches of a hash table: their growth and their files (nodeHash.c, nodeHashjoin.c).

use super::*;

impl<'mcx> HashJoinTable<'mcx> {
    // Cold.
    pub(super) fn chunk_walk_order(&self, mcx: Mcx<'mcx>) -> PgResult<PgVec<'mcx, u32>> {
        let mut chunks: PgVec<'mcx, ChunkMeta> = PgVec::new_in(mcx);
        let mut chunk_head = END;
        let mut chunk_of: PgVec<'mcx, u32> = vec_with_capacity_in(mcx, self.tuples.len())?;
        for &hdr in self.tuples.iter() {
            let size = maxalign(Self::tuple_size(hdr)) as u32;
            let id = if size as usize > HASH_CHUNK_THRESHOLD {
                let id = chunks.len() as u32;
                if chunk_head != END {
                    let head_next = chunks[chunk_head as usize].next;
                    chunks.push(ChunkMeta {
                        next: head_next,
                        used: size,
                        maxlen: size,
                    });
                    chunks[chunk_head as usize].next = id;
                } else {
                    chunks.push(ChunkMeta {
                        next: END,
                        used: size,
                        maxlen: size,
                    });
                    chunk_head = id;
                }
                id
            } else if chunk_head == END
                || chunks[chunk_head as usize].maxlen - chunks[chunk_head as usize].used < size
            {
                let id = chunks.len() as u32;
                chunks.push(ChunkMeta {
                    next: chunk_head,
                    used: size,
                    maxlen: HASH_CHUNK_SIZE as u32,
                });
                chunk_head = id;
                id
            } else {
                chunks[chunk_head as usize].used += size;
                chunk_head
            };
            chunk_of.push(id);
        }

        let nchunks = chunks.len();
        let mut pos: PgVec<'mcx, u32> = vec_with_capacity_in(mcx, nchunks)?;
        pos.resize(nchunks, 0);
        let mut npos = 0u32;
        let mut c = chunk_head;
        while c != END {
            pos[c as usize] = npos;
            npos += 1;
            c = chunks[c as usize].next;
        }
        let mut counts: PgVec<'mcx, u32> = vec_with_capacity_in(mcx, npos as usize + 1)?;
        counts.resize(npos as usize + 1, 0);
        for &cid in chunk_of.iter() {
            counts[pos[cid as usize] as usize + 1] += 1;
        }
        for i in 1..counts.len() {
            let prev = counts[i - 1];
            counts[i] += prev;
        }
        let mut order: PgVec<'mcx, u32> = vec_with_capacity_in(mcx, self.tuples.len())?;
        order.resize(self.tuples.len(), 0);
        for (ix, &cid) in chunk_of.iter().enumerate() {
            let p = pos[cid as usize] as usize;
            order[counts[p] as usize] = ix as u32;
            counts[p] += 1;
        }
        Ok(order)
    }
}

impl<'mcx> HashJoinTable<'mcx> {
    /// `ExecHashIncreaseNumBatches` + `ExecHashIncreaseBatchSize`.
    pub(super) fn increase_num_batches(&mut self, mcx: Mcx<'mcx>) -> PgResult<()> {
        if !self.grow_enabled {
            return Ok(());
        }
        let oldnbatch = self.nbatch;
        if oldnbatch as usize
            > (i32::MAX as usize / 2).min(MAX_ALLOC_SIZE / (core::mem::size_of::<usize>() * 2))
        {
            return Ok(());
        }
        let batch_space = self.nbatch as usize * 2 * BLCKSZ;
        if self.space_allowed <= batch_space {
            self.space_allowed *= 2;
            return Ok(());
        }
        let nbatch = oldnbatch * 2;
        if self.inner_batch_file.is_empty() {
            ::fd::buffile::PrepareTempTablespaces()?;
        }
        batch_files(&mut self.inner_batch_file, nbatch)?;
        batch_files(&mut self.outer_batch_file, nbatch)?;
        self.nbatch = nbatch;

        if self.nbuckets_optimal != self.nbuckets {
            debug_assert!(self.nbuckets_optimal > self.nbuckets);
            self.nbuckets = self.nbuckets_optimal;
            self.log2_nbuckets = self.log2_nbuckets_optimal;
        }
        self.buckets.clear();
        let n = self.nbuckets as usize;
        ::mcx::pgvec_resize(&mut self.buckets, n, core::ptr::null_mut())?;

        let order = self.chunk_walk_order(mcx)?;
        // Relisting kept tuples in walk order reproduces C's re-dense_alloc order.
        let mut kept: PgVec<'mcx, NonNull<HashJoinTupleHdr>> =
            vec_with_capacity_in(mcx, self.tuples.len())?;
        let ninmemory = order.len();
        let mut nfreed = 0usize;
        for &ix in order.iter() {
            let hdr = self.tuples[ix as usize];
            // SAFETY: headers/images live in the batch arena until reset.
            let hashvalue = unsafe { hdr.as_ref().hashvalue };
            let hash_tuple_size = Self::tuple_size(hdr);
            let (bucketno, batchno) = self.get_bucket_and_batch(hashvalue);
            if batchno == self.curbatch {
                // SAFETY: as above; bucketno < buckets.len() by mask.
                unsafe {
                    let head = &mut self.buckets[bucketno as usize];
                    (*hdr.as_ptr()).next = *head;
                    *head = hdr.as_ptr();
                }
                kept.push(hdr);
            } else {
                debug_assert!(batchno > self.curbatch);
                let tuple = unsafe { HashJoinTupleHdr::mintuple(hdr.as_ptr()) };
                let t_len = unsafe { (*tuple.as_ptr()).t_len };
                // SAFETY: entry images live in the batch arena until reset.
                let bytes = unsafe {
                    core::slice::from_raw_parts(tuple.as_ptr().cast::<u8>(), t_len as usize)
                };
                save_tuple(
                    &mut self.inner_batch_file[batchno as usize],
                    hashvalue,
                    bytes,
                    mcx,
                )?;
                self.space_used -= hash_tuple_size;
                nfreed += 1;
            }
            // nodeHash.c:1161 — the repartition walk stays cancellable.
            cfi()?;
        }
        self.tuples = kept;

        // All or none moved: more batches can't subdivide this key set.
        if nfreed == 0 || nfreed == ninmemory {
            self.grow_enabled = false;
        }
        Ok(())
    }

    /// `ExecHashIncreaseNumBuckets`.
    pub(super) fn increase_num_buckets(&mut self, mcx: Mcx<'mcx>) -> PgResult<()> {
        if self.nbuckets >= self.nbuckets_optimal {
            return Ok(());
        }
        self.nbuckets = self.nbuckets_optimal;
        self.log2_nbuckets = self.log2_nbuckets_optimal;
        self.buckets.clear();
        let n = self.nbuckets as usize;
        ::mcx::pgvec_resize(&mut self.buckets, n, core::ptr::null_mut())?;
        let order = self.chunk_walk_order(mcx)?;
        for &ix in order.iter() {
            let hdr = self.tuples[ix as usize];
            // SAFETY: headers live in the batch arena until reset.
            unsafe {
                let hashvalue = hdr.as_ref().hashvalue;
                let (bucketno, _batchno) = self.get_bucket_and_batch(hashvalue);
                let head = &mut self.buckets[bucketno as usize];
                (*hdr.as_ptr()).next = *head;
                *head = hdr.as_ptr();
            }
            // nodeHash.c:1645.
            cfi()?;
        }
        Ok(())
    }
}

/// `ExecHashJoinSaveTuple` (nodeHashjoin.c): hashvalue then the image.
pub fn save_tuple<'mcx>(
    fileptr: &mut Option<BufFile<'mcx>>,
    hashvalue: u32,
    tuple: &[u8],
    mcx: Mcx<'mcx>,
) -> PgResult<()> {
    if fileptr.is_none() {
        *fileptr = Some(::fd::buffile::BufFileCreateTemp(mcx, false)?);
    }
    let file = fileptr.as_mut().expect("batch file just ensured");
    file.write(&hashvalue.to_ne_bytes())?;
    file.write(tuple)?;
    Ok(())
}

/// `files` with a place for each of `nbatch` batches.
pub(crate) fn batch_files<'mcx>(
    files: &mut PgVec<'mcx, Option<BufFile<'mcx>>>,
    nbatch: i32,
) -> PgResult<()> {
    let grow = (nbatch as usize).saturating_sub(files.len());
    ::mcx::pgvec_reserve(files, grow)?;
    files.extend((0..grow).map(|_| None));
    Ok(())
}

/// `ExecHashJoinGetSavedTuple` (nodeHashjoin.c): None at EOF.
pub fn get_saved_tuple<'mcx>(
    file: &mut BufFile<'mcx>,
    scratch: &mut PgVec<'mcx, u64>,
) -> PgResult<Option<(u32, NonNull<MinimalTupleData>)>> {
    if init_small::globals::InterruptPending() {
        postgres_seams::check_for_interrupts::call()?;
    }
    let mut header = [0u8; 8];
    let nread = file.read_maybe_eof(&mut header, true)?;
    if nread == 0 {
        return Ok(None);
    }
    let hashvalue = u32::from_ne_bytes(header[0..4].try_into().unwrap());
    let t_len = u32::from_ne_bytes(header[4..8].try_into().unwrap());
    debug_assert!(t_len as usize >= SizeofMinimalTupleHeader);
    scratch.clear();
    ::mcx::pgvec_resize(scratch, (t_len as usize).div_ceil(8), 0)?;
    // SAFETY: u64 backing reinterpreted as bytes; length covers t_len.
    let image: &mut [u8] =
        unsafe { core::slice::from_raw_parts_mut(scratch.as_mut_ptr().cast(), t_len as usize) };
    image[0..4].copy_from_slice(&t_len.to_ne_bytes());
    file.read_exact(&mut image[4..])?;
    let ptr = NonNull::new(image.as_mut_ptr().cast::<MinimalTupleData>())
        .expect("scratch image is non-null");
    Ok(Some((hashvalue, ptr)))
}
