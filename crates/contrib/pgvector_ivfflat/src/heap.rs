//! The binary heap of ivfscan.c: rows of equal distance come in the order its steps give.

use types_error::PgResult;
use types_hnsw::nearer;
use types_tuple::itemptr::ItemPointerData;

#[derive(Clone, Copy)]
pub struct Row {
    pub tid: ItemPointerData,
    pub distance: f64,
}

const MAX_ALLOC_SIZE: usize = 0x3fff_ffff;
const FIRST_ROWS: usize = 32 * 1024;

/// ComputeMaxHeapItems: the rows that `memory` bytes hold beside a sort of `sort` bytes.
pub fn most_rows(memory: usize, sort: usize) -> usize {
    let rows = memory.saturating_sub(sort).min(MAX_ALLOC_SIZE) / size_of::<Row>();
    rows.max(1)
}

pub struct Nearest {
    rows: Vec<Row>,
    most: usize,
}

impl Nearest {
    pub fn new(most: usize) -> Nearest {
        Nearest {
            rows: Vec::new(),
            most,
        }
    }

    pub fn clear(&mut self) {
        self.rows.clear();
    }

    pub fn rows(&self) -> &[Row] {
        &self.rows
    }

    /// Adds a row, in no order yet; false where it has no room.
    pub fn add(&mut self, row: Row) -> PgResult<bool> {
        let len = self.rows.len();
        if len == self.most {
            return Ok(false);
        }
        if len == self.rows.capacity() {
            let more = len.max(FIRST_ROWS).min(self.most - len);
            mcx::std_vec_reserve("ivfflat scan", &mut self.rows, more)?;
        }
        self.rows.push(row);
        Ok(true)
    }

    pub fn build(&mut self) {
        for at in (0..self.rows.len() / 2).rev() {
            self.sift_down(at);
        }
    }

    pub fn pop(&mut self) -> Option<ItemPointerData> {
        let last = self.rows.pop()?;
        let Some(first) = self.rows.first_mut() else {
            return Some(last.tid);
        };
        let first = core::mem::replace(first, last);
        self.sift_down(0);
        Some(first.tid)
    }

    fn sift_down(&mut self, mut at: usize) {
        let rows = &mut self.rows[..];
        let row = rows[at];
        loop {
            let (left, right) = (2 * at + 1, 2 * at + 2);
            if left >= rows.len() {
                break;
            }
            let least = if right < rows.len() && !nearer(rows[left].distance, rows[right].distance)
            {
                right
            } else {
                left
            };
            if nearer(row.distance, rows[least].distance) {
                break;
            }
            rows[at] = rows[least];
            at = least;
        }
        rows[at] = row;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn order(distances: &[f64]) -> Vec<u16> {
        let mut heap = Nearest::new(distances.len());
        for (i, &distance) in distances.iter().enumerate() {
            let tid = ItemPointerData::new(0, i as u16 + 1);
            assert!(heap.add(Row { tid, distance }).unwrap());
        }
        heap.build();
        core::iter::from_fn(|| heap.pop())
            .map(|tid| tid.ip_posid)
            .collect()
    }

    #[test]
    fn rows_come_by_distance_and_ties_as_in_pgvector() {
        assert_eq!(order(&[3.0, f64::NAN, 1.0, 2.0, -1.0]), [5, 3, 4, 1, 2]);
        // Seven rows of one distance: each step takes the right child where both are equal.
        assert_eq!(order(&[0.0; 7]), [7, 3, 6, 1, 2, 5, 4]);
    }

    #[test]
    fn a_heap_holds_what_work_mem_has_beside_the_sort() {
        assert_eq!(most_rows(64 << 10, 64 << 10), 1);
        assert_eq!(most_rows(4 << 20, 64 << 10), ((4 << 20) - (64 << 10)) / 16);
        assert_eq!(most_rows(1 << 40, 64 << 10), 0x3fff_ffff / 16);
        let mut heap = Nearest::new(1);
        let row = Row {
            tid: ItemPointerData::new(0, 1),
            distance: 0.0,
        };
        assert!(heap.add(row).unwrap());
        assert!(!heap.add(row).unwrap());
    }
}
