use super::*;

/// False where a completer has the node: `completed` is imminent.
pub(super) fn self_unlink(node: &FlushWaitNode) -> bool {
    PIPE.lck.with(|| {
        // SAFETY: under lck.
        unsafe {
            let linked = *node.linked.get();
            if linked {
                PIPE.unlink(node as *const FlushWaitNode as *mut FlushWaitNode);
                node.completed.store(true, Relaxed);
            }
            linked
        }
    })
}

/// A linked node of this frame: when the frame goes, no completer has it.
pub(super) struct Linked<'a>(pub(super) &'a FlushWaitNode);

impl Drop for Linked<'_> {
    fn drop(&mut self) {
        if self.0.completed.load(Acquire) || self_unlink(self.0) {
            return;
        }
        while !self.0.completed.load(Acquire) {
            std::thread::yield_now();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::{collect_covered, drain_all, mknode, LIST};
    use super::*;

    #[test]
    fn a_waiter_that_unwinds_leaves_the_list() {
        let _g = LIST.lock().unwrap();
        drain_all();
        let unwound = std::panic::catch_unwind(|| {
            let node = mknode(700, 7);
            PIPE.lck
                .with(|| unsafe { PIPE.link(&*node as *const _ as *mut _) });
            let _linked = Linked(&node);
            std::panic::resume_unwind(Box::new(()));
        });
        assert!(unwound.is_err());
        assert!(collect_covered(u64::MAX).is_empty());

        // a completer took the node
        let node = mknode(800, 8);
        PIPE.lck
            .with(|| unsafe { PIPE.link(&*node as *const _ as *mut _) });
        assert_eq!(collect_covered(u64::MAX), vec![800]);
        let at = &*node as *const FlushWaitNode as usize;
        let completer = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(50));
            // SAFETY: the guard waits for this store.
            unsafe {
                (*(at as *const FlushWaitNode))
                    .completed
                    .store(true, Release)
            };
        });
        drop(Linked(&node));
        assert!(node.completed.load(Acquire));
        completer.join().unwrap();
    }
}
