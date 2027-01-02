//! HnswLoadElementImpl.

use bufmgr::{LockBuffer, UnlockReleaseBuffer, BUFFER_LOCK_SHARE};
use datum::Datum;
use types_error::{PgError, PgResult};
use types_hnsw::{nearer, HnswSupport, HNSW_ELEMENT_TUPLE_TYPE};
use types_rel::Relation;
use types_storage::bufpage::PageRef;

use crate::layout::*;
use crate::utils::*;

/// Whose vectors a load keeps.
#[derive(Clone, Copy)]
pub enum Vectors {
    None,
    All,
    /// Not those of elements being deleted, which a repair only passes through.
    Live,
}

/// Whether the element was loaded: it is not where its distance is no less than `max_distance`.
#[allow(clippy::too_many_arguments)]
pub fn load_element(
    pool: &mut ElementPool<'_>,
    id: u32,
    distance: Option<&mut f64>,
    q: Option<Datum>,
    index: &Relation<'_>,
    support: &mut HnswSupport,
    vectors: Vectors,
    max_distance: Option<f64>,
) -> PgResult<bool> {
    let (blkno, offno) = {
        let e = pool.get(id);
        (e.blkno, e.offno)
    };
    let buf = read_index_buffer_checked(index, blkno)?;
    LockBuffer(buf, BUFFER_LOCK_SHARE)?;
    let page_bytes = buf_page_bytes(buf);
    // SAFETY: share lock held; PageRef borrows the locked page image.
    let page = unsafe {
        PageRef::from_raw(core::ptr::NonNull::new(page_bytes.as_ptr() as *mut u8).unwrap())
    };
    let etup = ElementTupleView {
        bytes: item_bytes(&page, offno),
    };
    if etup.tuple_type() != HNSW_ELEMENT_TUPLE_TYPE {
        damaged_item();
    }
    if etup.deleted() != 0 {
        UnlockReleaseBuffer(buf)?;
        return Err(PgError::error("cannot load deleted element").into());
    }

    let mut dist_val = 0.0f64;
    let have_distance = if distance.is_some() {
        match q {
            None => {
                dist_val = 0.0;
                true
            }
            Some(qd) => {
                let vd = Datum::from_usize(etup.value_image().as_ptr() as usize);
                dist_val = get_distance(support, qd, vd)?;
                true
            }
        }
    } else {
        false
    };

    let loaded =
        if !have_distance || max_distance.is_none() || nearer(dist_val, max_distance.unwrap()) {
            let load_vec = match vectors {
                Vectors::None => false,
                Vectors::All => true,
                Vectors::Live => itemptr_is_valid(etup.heaptid_bytes(0)),
            };
            load_element_from_tuple(pool, id, &etup, true, load_vec);
            true
        } else {
            false
        };

    if let Some(d) = distance {
        *d = dist_val;
    }
    UnlockReleaseBuffer(buf)?;
    Ok(loaded)
}
