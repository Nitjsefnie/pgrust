//! A spilled join's partition in a consumed region's place.

use super::*;

const STAND_IN_ENTRIES: usize = 64;

pub(crate) struct StandIns {
    consumed: [*mut u8; 2],
    more: *mut gravity_abi::Word<*mut u8>,
    own: Vec<*mut u8>,
}

impl Inner {
    fn stand_ins(&self, n: usize) -> Option<StandIns> {
        // SAFETY: the node's own block and array, laid by `build`.
        unsafe {
            let p = &*self.partials;
            let more = p.more.ptr().cast_mut();
            (!more.is_null() && more != self.consumed_more).then(|| StandIns {
                consumed: [p.consumed[0].ptr(), p.consumed[1].ptr()],
                more,
                own: (0..n).map(|k| (*self.consumed_more.add(k)).ptr()).collect(), // alloc: Exec
            })
        }
    }

    fn stand_in(&self, s: &StandIns) {
        // SAFETY: as above; the call's owner keeps the tables.
        unsafe {
            let p = &mut *self.partials;
            for k in 0..s.own.len().min(2) {
                if s.consumed[k] != s.own[k] {
                    p.consumed[k] = gravity_abi::word(s.consumed[k]);
                }
            }
            p.more = gravity_abi::word(s.more.cast_const());
            let mut table = s.more;
            // bounded("one table per spilled join")
            while !table.is_null() && table != self.consumed_more {
                for (k, &own) in s.own.iter().enumerate().take(STAND_IN_ENTRIES) {
                    if (*table.add(k)).ptr() == own {
                        *table.add(k) = *self.consumed_more.add(k);
                    }
                }
                table = *table.sub(1).cast::<*mut gravity_abi::Word<*mut u8>>();
            }
        }
    }
}

impl Node {
    pub(crate) fn stood(&self, q: usize) -> Option<StandIns> {
        self.inner
            .stand_ins(self.program.pipelines[q].consumes.len())
    }

    pub(crate) fn point_back(&mut self, q: usize, stood: &Option<StandIns>) -> Result<()> {
        let pointed = self.point_at(q);
        if let Some(s) = stood {
            self.inner.stand_in(s);
        }
        pointed
    }
}
