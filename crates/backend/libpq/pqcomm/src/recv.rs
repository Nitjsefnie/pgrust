//! The receive buffer: a session's own memory from its first read to its end.

use super::*;

/// The session's end: the buffer goes, with what was left to read in it.
pub(super) fn free() {
    PQ.with(|st| {
        st.recv_pointer.set(0);
        st.recv_length.set(0);
        let buf = st.recv_buffer.replace(core::ptr::null_mut());
        if !buf.is_null() {
            // SAFETY: pq_recvbuf's box; no reader is live at task-end teardown, and none finds bytes left.
            drop(unsafe { Box::from_raw(buf) });
        }
    });
}

pub(super) fn pq_recvbuf() -> PgResult<i32> {
    if PQ.with(|st| st.recv_buffer.get().is_null()) {
        register_send_teardown();
        let buf = Box::into_raw(Box::new([0; PQ_RECV_BUFFER_SIZE]));
        PQ.with(|st| st.recv_buffer.set(buf));
    }
    PQ.with(|st| {
        let rp = st.recv_pointer.get();
        if rp > 0 {
            let rl = st.recv_length.get();
            if rl > rp {
                // SAFETY: exclusive access confined to this closure.
                let buf = unsafe { &mut *st.recv_buffer.get() };
                buf.copy_within(rp..rl, 0);
                st.recv_length.set(rl - rp);
            } else {
                st.recv_length.set(0);
            }
            st.recv_pointer.set(0);
        }
    });

    socket_set_nonblocking(false)?;

    loop {
        let r = PQ.with(|st| {
            let rl = st.recv_length.get();
            // SAFETY: one backend = one thread; held across the seam call as C
            // shares its static buffer with secure_read — nothing reachable
            // from there touches the recv buffer (reentry would corrupt C too).
            let buf = unsafe { &mut *st.recv_buffer.get() };
            be_secure_seams::secure_read::call(&mut buf[rl..])
        })?;
        match r {
            Err(e) if e == libc::EINTR => continue,
            Err(e) => {
                // COMMERROR: a client-directed report would recurse here;
                // errno 0 is assumed EOF (the caller complains).
                if e != 0 {
                    let _ = ereport(COMMERROR)
                        .with_saved_errno(e)
                        .errcode_for_socket_access()
                        .errmsg(format!("could not receive data from client: {PCT_M}"))
                        .finish(loc("pq_recvbuf"));
                }
                return Ok(EOF);
            }
            Ok(0) => return Ok(EOF),
            Ok(r) => {
                PQ.with(|st| st.recv_length.set(st.recv_length.get() + r));
                return Ok(0);
            }
        }
    }
}
