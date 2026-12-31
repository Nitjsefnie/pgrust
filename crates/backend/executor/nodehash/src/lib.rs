// nodeHash.c serial build side, skew optimization included (the MCV skew buckets of nodeHash.c
// ExecHashBuildSkewHash & co., batch 0 only).
#![allow(non_snake_case)]

mod build;
pub use build::*;
mod batches;
pub use batches::*;
mod size;
pub use size::*;
mod skew;
use skew::*;

use core::ptr::NonNull;
use std::rc::Rc;

use ::execexpr::{exec_build_hash32_from_exprs, ExprState};
use ::executils::{AuxCxtId, EStateData, EcxtId, ExecSlotId};
use ::fd::buffile::BufFile;
use ::heaptuple::MinimalFormPlan;
use ::mcx::{vec_with_capacity_in, Mcx, PgBox, PgVec};
use ::types_core::instrument::HashInstrumentation;
use ::types_core::{InvalidOid, Oid};
use ::types_error::{PgError, PgResult};
use ::types_nodes::plannodes::Hash;
use ::types_slot::TupleSlotKind;
use ::types_tuple::{MinimalTupleData, SizeofMinimalTupleHeader, TupleDescData};

pub fn init_seams() {}

/// The build side pulls its tuples from this child (C's `outerPlan(hashNode)`).
pub trait HashBuildInput<'mcx> {
    fn exec_proc(&mut self, estate: &mut EStateData<'mcx>) -> PgResult<Option<ExecSlotId>>;

    /// `MultiExecHash` entry.
    fn multi_exec(
        &mut self,
        hs: &mut HashState<'mcx>,
        estate: &mut EStateData<'mcx>,
    ) -> PgResult<()>
    where
        Self: Sized,
    {
        multi_exec_hash(hs, self, estate)
    }
}

/// C `HashJoinTupleData` (16 = HJTUPLE_OVERHEAD; image at +16).
#[repr(C)]
pub struct HashJoinTupleHdr {
    next: *mut HashJoinTupleHdr,
    hashvalue: u32,
    _pad: u32,
}

impl HashJoinTupleHdr {
    #[inline(always)]
    pub fn next(&self) -> *mut HashJoinTupleHdr {
        self.next
    }

    #[inline(always)]
    pub fn hashvalue(&self) -> u32 {
        self.hashvalue
    }

    /// C `HJTUPLE_MINTUPLE`.
    /// # Safety
    /// `this` is a live header from `insert`.
    #[inline(always)]
    pub unsafe fn mintuple(this: *mut HashJoinTupleHdr) -> NonNull<MinimalTupleData> {
        // SAFETY: caller contract; the image starts HJTUPLE_OVERHEAD past the header.
        unsafe { NonNull::new_unchecked(this.cast::<u8>().add(HJTUPLE_OVERHEAD)).cast() }
    }
}

#[derive(Clone, Copy)]
struct ChunkMeta {
    next: u32,
    used: u32,
    maxlen: u32,
}

const END: u32 = u32::MAX;

/// C `HashSkewBucket` (hashjoin.h:113): one outer-MCV hash value's chain of
/// build tuples, served from batch 0 whatever their main-table batch is.
#[derive(Clone, Copy)]
struct HashSkewBucket {
    hashvalue: u32,
    tuples: *mut HashJoinTupleHdr,
}

/// C `INVALID_SKEW_BUCKET_NO` (hashjoin.h:120).
pub const INVALID_SKEW_BUCKET_NO: i32 = -1;
/// C `SKEW_MIN_OUTER_FRACTION` (hashjoin.h:122).
const SKEW_MIN_OUTER_FRACTION: f64 = 0.01;
/// pg_statistic.h STATISTIC_KIND_MCV.
const STATISTIC_KIND_MCV: i16 = 1;

pub struct HashJoinTable<'mcx> {
    nbuckets: u32,
    log2_nbuckets: u32,
    nbuckets_original: u32,
    nbuckets_optimal: u32,
    log2_nbuckets_optimal: u32,
    buckets: PgVec<'mcx, *mut HashJoinTupleHdr>,
    tuples: PgVec<'mcx, NonNull<HashJoinTupleHdr>>,
    pub nbatch: i32,
    pub curbatch: i32,
    pub nbatch_original: i32,
    pub nbatch_outstart: i32,
    grow_enabled: bool,
    total_tuples: f64,
    space_used: usize,
    space_peak: usize,
    space_allowed: usize,
    pub inner_batch_file: PgVec<'mcx, Option<BufFile<'mcx>>>,
    pub outer_batch_file: PgVec<'mcx, Option<BufFile<'mcx>>>,
    batch_cxt: AuxCxtId,
    form_plan: Option<MinimalFormPlan>,
    skew_enabled: bool,
    skew_bucket: PgVec<'mcx, Option<HashSkewBucket>>,
    skew_bucket_nums: PgVec<'mcx, i32>,
    n_skew_buckets: i32,
    skew_tuples: f64,
    space_used_skew: usize,
    space_allowed_skew: usize,
}

impl<'mcx> HashJoinTable<'mcx> {
    fn create(
        mcx: Mcx<'mcx>,
        estate: &mut EStateData<'mcx>,
        nbuckets: u32,
        nbatch: i32,
        space_allowed: usize,
        form_plan: Option<MinimalFormPlan>,
    ) -> PgResult<HashJoinTable<'mcx>> {
        debug_assert!(nbuckets.is_power_of_two());
        let mut buckets = vec_with_capacity_in(mcx, nbuckets as usize)?;
        buckets.resize(nbuckets as usize, core::ptr::null_mut());
        let mut table = HashJoinTable {
            nbuckets,
            log2_nbuckets: nbuckets.trailing_zeros(),
            nbuckets_original: nbuckets,
            nbuckets_optimal: nbuckets,
            log2_nbuckets_optimal: nbuckets.trailing_zeros(),
            buckets,
            tuples: PgVec::new_in(mcx),
            nbatch,
            curbatch: 0,
            nbatch_original: nbatch,
            nbatch_outstart: nbatch,
            grow_enabled: true,
            total_tuples: 0.0,
            space_used: 0,
            space_peak: 0,
            space_allowed,
            inner_batch_file: PgVec::new_in(mcx),
            outer_batch_file: PgVec::new_in(mcx),
            batch_cxt: estate.create_aux_context("HashBatchContext"),
            form_plan,
            skew_enabled: false,
            skew_bucket: PgVec::new_in(mcx),
            skew_bucket_nums: PgVec::new_in(mcx),
            n_skew_buckets: 0,
            skew_tuples: 0.0,
            space_used_skew: 0,
            space_allowed_skew: space_allowed * SKEW_HASH_MEM_PERCENT / 100,
        };
        if nbatch > 1 {
            batches::batch_files(&mut table.inner_batch_file, nbatch)?;
            batches::batch_files(&mut table.outer_batch_file, nbatch)?;
            ::fd::buffile::PrepareTempTablespaces()?;
        }
        Ok(table)
    }

    #[inline]
    fn tuple_size(hdr: NonNull<HashJoinTupleHdr>) -> usize {
        let t_len = unsafe { (*HashJoinTupleHdr::mintuple(hdr.as_ptr()).as_ptr()).t_len };
        HJTUPLE_OVERHEAD + t_len as usize
    }

    /// `ExecHashTableInsert`.
    pub fn insert(
        &mut self,
        estate: &mut EStateData<'mcx>,
        slot_id: ExecSlotId,
        scratch_ecxt: EcxtId,
        hashvalue: u32,
    ) -> PgResult<()> {
        let query_mcx = estate.es_query_cxt;
        let (bucketno, batchno) = self.get_bucket_and_batch(hashvalue);
        if batchno == self.curbatch {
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
            let ntuples = self.total_tuples - self.skew_tuples;
            if self.tuples.len() == self.tuples.capacity() {
                let add = self.tuples.capacity().max(256);
                self.tuples
                    .try_reserve(add)
                    .map_err(|_| oom_tuples(*self.tuples.allocator(), add))?;
            }
            // SAFETY: hdr = the forgotten allocation's prefix; bucketno masked.
            unsafe {
                let head = self.buckets.get_unchecked_mut(bucketno as usize);
                (*hdr).next = *head;
                (*hdr).hashvalue = hashvalue;
                *head = hdr;
                self.tuples.push(NonNull::new_unchecked(hdr));
            }
            if self.nbatch == 1
                && ntuples > (self.nbuckets_optimal as f64) * NTUP_PER_BUCKET
                && self.nbuckets_optimal <= i32::MAX as u32 / 2
                && (self.nbuckets_optimal as usize) * 2
                    <= MAX_ALLOC_SIZE / core::mem::size_of::<usize>()
            {
                self.nbuckets_optimal *= 2;
                self.log2_nbuckets_optimal += 1;
            }

            self.space_used += hash_tuple_size;
            if self.space_used > self.space_peak {
                self.space_peak = self.space_used;
            }
            if self.space_used + self.nbuckets_optimal as usize * core::mem::size_of::<usize>()
                > self.space_allowed
            {
                self.increase_num_batches(query_mcx)?;
            }
        } else {
            debug_assert!(batchno > self.curbatch);
            let (slot, scratch_mcx) = estate.slot_and_per_tuple_mcx(slot_id, scratch_ecxt);
            let fetched = exectuples::exec_fetch_slot_minimal_tuple(slot, query_mcx, scratch_mcx)?;
            let (ptr, t_len): (*const u8, u32) = match &fetched {
                exectuples::FetchedMinimalTuple::Slot(m, _) => {
                    // SAFETY: live stored image; header read.
                    (m.as_ptr().cast_const().cast(), unsafe { m.as_ref().t_len })
                }
                exectuples::FetchedMinimalTuple::Copied(t) => (t.as_ptr(), t.t_len()),
            };
            // SAFETY: a minimal tuple image is t_len readable bytes.
            let bytes = unsafe { core::slice::from_raw_parts(ptr, t_len as usize) };
            save_tuple(
                &mut self.inner_batch_file[batchno as usize],
                hashvalue,
                bytes,
                query_mcx,
            )?;
        }
        Ok(())
    }

    fn finish_build(&mut self, mcx: Mcx<'mcx>) -> PgResult<()> {
        if self.nbuckets != self.nbuckets_optimal {
            self.increase_num_buckets(mcx)?;
        }
        self.space_used += self.nbuckets as usize * core::mem::size_of::<usize>();
        if self.space_used > self.space_peak {
            self.space_peak = self.space_used;
        }
        Ok(())
    }

    /// `ExecHashTableReset`.
    pub fn reset(&mut self, estate: &mut EStateData<'mcx>) -> PgResult<()> {
        estate.reset_aux_context(self.batch_cxt);
        self.tuples.clear();
        self.buckets.clear();
        let n = self.nbuckets as usize;
        ::mcx::pgvec_resize(&mut self.buckets, n, core::ptr::null_mut())?;
        self.space_used = 0;
        Ok(())
    }

    /// `ExecHashTableDestroy`: batch 0 never has files.
    pub fn destroy(&mut self, estate: &mut EStateData<'mcx>) -> PgResult<()> {
        for i in 1..self.inner_batch_file.len() {
            if let Some(f) = self.inner_batch_file[i].take() {
                f.close()?;
            }
            if let Some(f) = self.outer_batch_file[i].take() {
                f.close()?;
            }
        }
        estate.reset_aux_context(self.batch_cxt);
        Ok(())
    }

    /// `ExecHashGetBucketAndBatch`.
    #[inline]
    pub fn get_bucket_and_batch(&self, hashvalue: u32) -> (u32, i32) {
        let nbuckets = self.nbuckets;
        let nbatch = self.nbatch as u32;
        if nbatch > 1 {
            (
                hashvalue & (nbuckets - 1),
                (hashvalue.rotate_right(self.log2_nbuckets) & (nbatch - 1)) as i32,
            )
        } else {
            (hashvalue & (nbuckets - 1), 0)
        }
    }

    #[inline]
    pub fn total_tuples(&self) -> f64 {
        self.total_tuples
    }

    #[inline]
    pub fn bucket_head(&self, bucketno: u32) -> *mut HashJoinTupleHdr {
        self.buckets[bucketno as usize]
    }

    #[inline]
    pub fn nbuckets(&self) -> u32 {
        self.nbuckets
    }

    pub fn instrumentation(&self) -> HashInstrumentation {
        HashInstrumentation {
            nbuckets: self.nbuckets as i32,
            nbuckets_original: self.nbuckets_original as i32,
            nbatch: self.nbatch,
            nbatch_original: self.nbatch_original,
            space_peak: self.space_peak as u64,
        }
    }

    /// `ExecHashTableResetMatchFlags`: main buckets, then the skew buckets (nodeHash.c:2377).
    pub fn reset_match_flags(&mut self) {
        for &head in self.buckets.iter() {
            let mut cur = head;
            while !cur.is_null() {
                // SAFETY: chain headers/images live in the batch arena.
                unsafe {
                    (*HashJoinTupleHdr::mintuple(cur).as_ptr()).clear_match();
                    cur = (*cur).next;
                }
            }
        }
        for i in 0..self.n_skew_buckets as usize {
            let j = self.skew_bucket_nums[i] as usize;
            let mut cur = self.skew_bucket[j].expect("active skew bucket").tuples;
            while !cur.is_null() {
                // SAFETY: as above.
                unsafe {
                    (*HashJoinTupleHdr::mintuple(cur).as_ptr()).clear_match();
                    cur = (*cur).next;
                }
            }
        }
    }
}

pub struct HashState<'mcx> {
    hash_expr: PgBox<'mcx, ExprState<'mcx>>,
    pub table: Option<HashJoinTable<'mcx>>,
    pub hash_tuple_slot: ExecSlotId,
    pub ps_ExprContext: EcxtId,
    ntuples_est: f64,
    tupwidth: i32,
    inner_desc: Option<Rc<TupleDescData<'static>>>,
    /// C `OidIsValid(node->skewTable)`: the planner names the outer key's base column only for
    /// plain-Var keys (createplan.c).
    use_skew: bool,
    skew_table: Oid,
    skew_column: i16,
    skew_inherit: bool,
    /// C `skew_hashfunction` + `skew_collation` (nodeHashjoin.c:897-905): the outer side's hash
    /// function of the first key, with the first key's collation.
    skew_hashfn: Option<(Oid, Oid)>,
}

/// `ExecEndHash`: the table lives in the query arena (wholesale reset).
pub fn exec_end_hash(hs: &mut HashState<'_>) {
    hs.hash_expr.release_frames();
    hs.inner_desc = None;
}

#[inline]
const fn maxalign(n: usize) -> usize {
    (n + 7) & !7
}

/// `CHECK_FOR_INTERRUPTS()` (miscadmin.h): ProcessInterrupts only when a
/// signal handler has raised InterruptPending.
#[inline(always)]
fn cfi() -> PgResult<()> {
    if init_small::globals::InterruptPending() {
        return postgres_seams::check_for_interrupts::call();
    }
    Ok(())
}

#[track_caller]
#[cold]
#[inline(never)]
fn oom_tuples(mcx: Mcx<'_>, add: usize) -> Box<PgError> {
    Box::new(mcx.oom(add * core::mem::size_of::<NonNull<HashJoinTupleHdr>>()))
}

mcx::forget_safe_struct!(
    HashState<'_> { hash_tuple_slot, ps_ExprContext, ntuples_est, tupwidth, use_skew,
        skew_table, skew_column, skew_inherit, skew_hashfn;
        table, hash_expr, inner_desc },
);
