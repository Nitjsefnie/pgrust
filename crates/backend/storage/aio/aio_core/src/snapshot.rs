//! pg_get_aios' view of a handle.

use super::*;

/// One handle rendered for pg_get_aios (aio_funcs.c:56-146): the fields C
/// copies out of the live handle, taken under C's no-lock protocol.
#[derive(Clone, Copy, Debug)]
pub struct PgAioHandleSnapshot {
    pub id: i32,
    pub generation: u64,
    pub state: u8,
    pub owner_procno: i32,
    /// Owner pid read before the generation re-check (aio_funcs.c:113-117).
    pub owner_pid: i32,
    pub op: u8,
    pub op_offset: u64,
    /// iov_byte_length(iov, iov_length): bytes the op covers.
    pub iov_bytes: i64,
    pub target: u8,
    pub handle_data_len: u8,
    pub result: i32,
    pub distilled_status: types_storage::aio::PgAioResultStatus,
    pub target_data: PgAioTargetData,
    pub flags: u8,
}

/// aio_funcs.c:71-136 — there is no lock that could prevent the IO from
/// advancing concurrently, so: 1) note state + generation, 2) copy the
/// handle (and its iovecs) to local memory, 3) re-check: a generation change
/// means the IO was recycled (don't display it); a state change means retry.
/// `None` for IDLE or recycled handles.
pub fn pgaio_io_snapshot(index: u32) -> Option<PgAioHandleSnapshot> {
    pgaio_io_snapshot_with(index, |procno| {
        lmgr_proc::GetPGProcByNumber(procno)
            .pid
            .load(Ordering::Relaxed)
    })
}

/// [`pgaio_io_snapshot`] with the owner-pid read injected: it runs between
/// the copy and the generation re-check, so an owner that exited (after
/// waiting for its IO) is caught by that check rather than reported as pid
/// 0 or a slot reuser.
pub fn pgaio_io_snapshot_with(
    index: u32,
    owner_pid_of: impl Fn(types_core::ProcNumber) -> i32,
) -> Option<PgAioHandleSnapshot> {
    use std::sync::atomic::fence;

    if !backend_slot((index as usize / io_handles_per_backend()) as i32)
        .handles_written
        .load(Ordering::Acquire)
    {
        return None;
    }
    let h = ioh(index);
    let start_generation = h.generation.load(Ordering::Relaxed);
    let combine = guc_tables::vars::io_max_combine_limit.read().max(0) as usize;

    loop {
        // pg_read_barrier()
        fence(Ordering::Acquire);
        let start_state = h.state();
        if start_state == PGAIO_HS_IDLE {
            return None;
        }

        // 2) C memcpy's the live handle while the owner/completer may still
        // be writing it; the generation + state re-check below is what
        // validates the copy. Volatile reads keep the copy a plain byte
        // copy like C's, with no assumption of exclusive access.
        // SAFETY: the pointers address the handle's own storage and its
        // reserved iovec region (per_backend_iovecs covers io_max_combine_limit
        // entries per handle).
        let (d, iov_len_sum) = unsafe {
            let d = std::ptr::read_volatile(h.d.get());
            let iov = iovec_region(h.iovec_off);
            let n = (d.op_data.iov_length as usize).min(combine);
            let mut sum: i64 = 0;
            for i in 0..n {
                sum += std::ptr::read_volatile(iov.add(i)).iov_len as i64;
            }
            (d, sum)
        };
        let flags = h.flags.load(Ordering::Relaxed);
        let result = h.result.load(Ordering::Relaxed);
        let owner_procno = h.owner_procno;
        let owner_pid = owner_pid_of(owner_procno);

        // 3) pg_read_barrier()
        fence(Ordering::Acquire);
        if h.generation.load(Ordering::Relaxed) != start_generation {
            return None;
        }
        if h.state() != start_state {
            continue;
        }

        return Some(PgAioHandleSnapshot {
            id: index as i32,
            generation: start_generation,
            state: start_state,
            owner_procno,
            owner_pid,
            op: d.op,
            op_offset: d.op_data.offset,
            iov_bytes: iov_len_sum,
            target: d.target,
            handle_data_len: d.handle_data_len,
            result,
            distilled_status: d.distilled_result.status,
            target_data: d.target_data,
            flags,
        });
    }
}
