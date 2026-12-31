//! The skew buckets: build tuples of the outer side's most common values, kept in memory (nodeHash.c).

use super::*;

impl<'mcx> HashJoinTable<'mcx> {
    /// `ExecHashBuildSkewHash`'s table half one bucket per hash value of `mcv_hashes`,
    /// the most common first, so that the least common are evicted first.
    pub(crate) fn build_skew_buckets(
        &mut self,
        mcx: Mcx<'mcx>,
        mcv_hashes: &[u32],
    ) -> PgResult<()> {
        let mcvs_to_use = mcv_hashes.len();
        let nbuckets = (nextpower2_32(mcvs_to_use as u32 + 1) << 2) as usize;

        self.skew_enabled = true;
        self.skew_bucket = vec_with_capacity_in(mcx, nbuckets)?;
        self.skew_bucket.resize(nbuckets, None);
        self.skew_bucket_nums = vec_with_capacity_in(mcx, mcvs_to_use)?;

        let arrays = nbuckets * SIZEOF_HASHJOINTUPLE + mcvs_to_use * core::mem::size_of::<i32>();
        self.space_used += arrays;
        self.space_used_skew += arrays;
        if self.space_used > self.space_peak {
            self.space_peak = self.space_used;
        }

        for &hashvalue in mcv_hashes {
            let mut bucket = (hashvalue as usize) & (nbuckets - 1);
            while self.skew_bucket[bucket].is_some_and(|b| b.hashvalue != hashvalue) {
                bucket = (bucket + 1) & (nbuckets - 1);
            }
            if self.skew_bucket[bucket].is_some() {
                continue;
            }
            self.skew_bucket[bucket] = Some(HashSkewBucket {
                hashvalue,
                tuples: core::ptr::null_mut(),
            });
            self.skew_bucket_nums.push(bucket as i32);
            self.n_skew_buckets += 1;
            self.space_used += SKEW_BUCKET_OVERHEAD;
            self.space_used_skew += SKEW_BUCKET_OVERHEAD;
            if self.space_used > self.space_peak {
                self.space_peak = self.space_used;
            }
        }
        Ok(())
    }

    /// `ExecHashGetSkewBucket`: INVALID_SKEW_BUCKET_NO when the value has none.
    #[inline]
    pub fn get_skew_bucket(&self, hashvalue: u32) -> i32 {
        if !self.skew_enabled {
            return INVALID_SKEW_BUCKET_NO;
        }
        let mask = self.skew_bucket.len() - 1;
        let mut bucket = (hashvalue as usize) & mask;
        while self.skew_bucket[bucket].is_some_and(|b| b.hashvalue != hashvalue) {
            bucket = (bucket + 1) & mask;
        }
        if self.skew_bucket[bucket].is_some() {
            bucket as i32
        } else {
            INVALID_SKEW_BUCKET_NO
        }
    }

    #[inline]
    pub fn skew_bucket_head(&self, bucketno: i32) -> *mut HashJoinTupleHdr {
        self.skew_bucket[bucketno as usize]
            .expect("active skew bucket")
            .tuples
    }

    #[inline]
    pub fn n_skew_buckets(&self) -> i32 {
        self.n_skew_buckets
    }

    #[inline]
    pub fn skew_bucket_num(&self, i: i32) -> i32 {
        self.skew_bucket_nums[i as usize]
    }

    #[inline]
    pub fn skew_enabled(&self) -> bool {
        self.skew_enabled
    }

    #[inline]
    pub fn skew_tuples(&self) -> f64 {
        self.skew_tuples
    }

    /// `ExecHashSkewTableInsert`: past its space the least valuable buckets go.
    pub fn skew_table_insert(
        &mut self,
        estate: &mut EStateData<'mcx>,
        slot_id: ExecSlotId,
        hashvalue: u32,
        bucketno: i32,
    ) -> PgResult<()> {
        let query_mcx = estate.es_query_cxt;
        let (slot, batch_mcx) = estate.slot_and_aux_mcx(slot_id, self.batch_cxt);
        let mut tup = match &self.form_plan {
            Some(plan) => exectuples::exec_copy_slot_minimal_tuple_planned(
                slot,
                query_mcx,
                batch_mcx,
                HJTUPLE_OVERHEAD,
                plan,
            )?,
            None => exectuples::exec_copy_slot_minimal_tuple(
                slot,
                query_mcx,
                batch_mcx,
                HJTUPLE_OVERHEAD,
            )?,
        };
        tup.data_mut().clear_match();
        let t_len = tup.t_len();
        let hdr = tup.forget_base().as_ptr().cast::<HashJoinTupleHdr>();
        let hash_tuple_size = HJTUPLE_OVERHEAD + t_len as usize;

        let bucket = self.skew_bucket[bucketno as usize]
            .as_mut()
            .expect("active skew bucket");
        // SAFETY: hdr = the forgotten allocation's prefix.
        unsafe {
            (*hdr).next = bucket.tuples;
            (*hdr).hashvalue = hashvalue;
        }
        bucket.tuples = hdr;

        self.space_used += hash_tuple_size;
        self.space_used_skew += hash_tuple_size;
        if self.space_used > self.space_peak {
            self.space_peak = self.space_used;
        }
        while self.space_used_skew > self.space_allowed_skew {
            self.remove_next_skew_bucket(query_mcx)?;
        }
        if self.space_used > self.space_allowed {
            self.increase_num_batches(query_mcx)?;
        }
        Ok(())
    }

    /// `ExecHashRemoveNextSkewBucket`: push the least valuable skew bucket's
    /// tuples into the main table (current batch) or their batch file, then retire the bucket.
    pub(super) fn remove_next_skew_bucket(&mut self, mcx: Mcx<'mcx>) -> PgResult<()> {
        let bucket_to_remove = self.skew_bucket_nums[self.n_skew_buckets as usize - 1];
        let bucket = self.skew_bucket[bucket_to_remove as usize].expect("active skew bucket");
        let hashvalue = bucket.hashvalue;
        let (bucketno, batchno) = self.get_bucket_and_batch(hashvalue);

        let mut hash_tuple = bucket.tuples;
        while !hash_tuple.is_null() {
            // SAFETY: skew chain headers/images live in the batch arena until reset.
            let next = unsafe { (*hash_tuple).next };
            let hdr = NonNull::new(hash_tuple).expect("non-null chain link");
            let tuple_size = Self::tuple_size(hdr);
            if batchno == self.curbatch {
                if self.tuples.len() == self.tuples.capacity() {
                    let add = self.tuples.capacity().max(256);
                    self.tuples
                        .try_reserve(add)
                        .map_err(|_| oom_tuples(*self.tuples.allocator(), add))?;
                }
                // SAFETY: bucketno < buckets.len() by mask; hdr live.
                unsafe {
                    let head = self.buckets.get_unchecked_mut(bucketno as usize);
                    (*hash_tuple).next = *head;
                    *head = hash_tuple;
                }
                self.tuples.push(hdr);
                self.space_used_skew -= tuple_size;
            } else {
                debug_assert!(batchno > self.curbatch);
                let tuple = unsafe { HashJoinTupleHdr::mintuple(hash_tuple) };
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
                self.space_used -= tuple_size;
                self.space_used_skew -= tuple_size;
            }
            hash_tuple = next;
            cfi()?;
        }

        self.skew_bucket[bucket_to_remove as usize] = None;
        self.n_skew_buckets -= 1;
        self.space_used -= SKEW_BUCKET_OVERHEAD;
        self.space_used_skew -= SKEW_BUCKET_OVERHEAD;

        if self.n_skew_buckets == 0 {
            self.skew_enabled = false;
            self.skew_bucket = PgVec::new_in(mcx);
            self.skew_bucket_nums = PgVec::new_in(mcx);
            self.space_used -= self.space_used_skew;
            self.space_used_skew = 0;
        }
        Ok(())
    }

    /// `ExecHashJoinNewBatch`'s end-of-first-batch reset: skew tuples are
    /// never needed after batch 0.
    pub fn end_skew_after_first_batch(&mut self) {
        let mcx = *self.tuples.allocator();
        self.skew_enabled = false;
        self.skew_bucket = PgVec::new_in(mcx);
        self.skew_bucket_nums = PgVec::new_in(mcx);
        self.n_skew_buckets = 0;
        self.space_used_skew = 0;
    }
}

/// `ExecHashBuildSkewHash`: buckets for the outer key's most common values, when they cover at least
/// SKEW_MIN_OUTER_FRACTION of its relation.
pub(super) fn exec_hash_build_skew_hash<'mcx>(
    hs: &HashState<'mcx>,
    table: &mut HashJoinTable<'mcx>,
    mcx: Mcx<'mcx>,
    mcvs_to_use: i32,
) -> PgResult<()> {
    let Some((hashfn, collation)) = hs.skew_hashfn else {
        return Ok(());
    };
    if mcvs_to_use <= 0 {
        return Ok(());
    }
    let Some(bundle) = syscache_seams::lookup_pg_statistic_bundle::call(
        mcx,
        hs.skew_table,
        hs.skew_column,
        hs.skew_inherit,
    )?
    else {
        return Ok(());
    };
    let Some(slot) = bundle.slots.iter().find(|s| s.kind == STATISTIC_KIND_MCV) else {
        return Ok(());
    };
    let values = slot.values()?;
    let numbers = slot.numbers()?;
    let mcvs_to_use = (mcvs_to_use as usize).min(values.len()).min(numbers.len());

    let mut frac = 0.0f64;
    for &n in &numbers[..mcvs_to_use] {
        frac += n as f64;
    }
    if frac < SKEW_MIN_OUTER_FRACTION {
        return Ok(());
    }

    let mut hashes: PgVec<'mcx, u32> = vec_with_capacity_in(mcx, mcvs_to_use)?;
    let mut finfo = ::fmgr_core::fmgr_info(hashfn)?;
    for &v in &values[..mcvs_to_use] {
        hashes.push(::fmgr_core::function_call1_coll_in(&mut finfo, collation, mcx, v)?.as_u32());
    }
    table.build_skew_buckets(mcx, &hashes)
}
