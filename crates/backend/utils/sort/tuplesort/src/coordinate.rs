use std::sync::Arc;

use crate::{SortCoordinate, Tuplesort, TuplesortData};

impl Tuplesort {
    pub fn coordinated(mut self, coordinate: &SortCoordinate) -> Tuplesort {
        self.0.with_mut(|st| st.set_coordinate(coordinate));
        self
    }
}

impl TuplesortData<'_> {
    /// tuplesort_begin_common's coordinate arms.
    pub(crate) fn set_coordinate(&mut self, coordinate: &SortCoordinate) {
        self.shared = Some(Arc::clone(&coordinate.sharedsort));
        if coordinate.is_worker {
            // worker_get_identifier: distinct, gapless ordinals.
            let mut st = coordinate.sharedsort.lock();
            self.worker = st.current_worker;
            st.current_worker += 1;
            self.n_participants = -1;
        } else {
            self.worker = -1;
            self.n_participants = coordinate.n_participants;
            debug_assert!(self.n_participants >= 1);
        }
    }
}
