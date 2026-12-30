//! A table's free elements.

use super::*;
#[cfg(test)]
use crate::tests::{install_test_seams, search, shared_alloc, shared_ctl};

pub(super) fn element_size(entrysize: Size) -> Size {
    MAXALIGN(size_of::<HASHELEMENT>()) + MAXALIGN(entrysize)
}

/// A free element of list `idx`, null when it has none. The list's mutex is held where the table is partitioned.
#[inline]
pub(super) unsafe fn pop_free(hctl: *mut HASHHDR, idx: usize) -> *mut HASHELEMENT {
    let list = &mut (*hctl).freeList[idx];
    let el = list.freeList;
    if el.is_null() {
        return el;
    }
    list.freeList = (*el).link;
    if list.freeList.is_null() && list.nfresh > 0 {
        list.nfresh -= 1;
        if list.nfresh > 0 {
            list.freeList = el.byte_add(element_size((*hctl).entrysize));
            (*list.freeList).link = ptr::null_mut();
        }
    }
    el
}

pub(super) unsafe fn element_alloc(hashp: *mut HTAB, nelem: i32, freelist_idx: usize) -> bool {
    let hctl = (*hashp).hctl;

    if (*hashp).isfixed {
        return false;
    }

    let element_size = element_size((*hctl).entrysize);

    let first_element = hash_alloc(hashp, nelem as usize * element_size) as *mut HASHELEMENT;
    if first_element.is_null() {
        return false;
    }

    if IS_PARTITIONED(hctl) {
        SpinLockAcquire(&mut (*hctl).freeList[freelist_idx].mutex);
    }

    let list = &mut (*hctl).freeList[freelist_idx];
    if list.freeList.is_null() {
        (*first_element).link = ptr::null_mut();
        (list.freeList, list.nfresh) = (first_element, nelem);
    } else {
        // another backend refilled the list meanwhile
        for i in 0..nelem as usize {
            let el = first_element.byte_add(i * element_size);
            (*el).link = list.freeList;
            list.freeList = el;
        }
    }

    if IS_PARTITIONED(hctl) {
        SpinLockRelease(&mut (*hctl).freeList[freelist_idx].mutex);
    }

    true
}

// A shared table's elements are linked only as they are handed out, each once, and a returned one goes first.
#[cfg(test)]
#[test]
fn a_shared_tables_elements_wait_unlinked() {
    install_test_seams();
    let mut info = shared_ctl(4, 8, 4096);
    info.alloc = Some(shared_alloc);
    let table = hash_create(
        "shfresh",
        640,
        &info,
        HASH_ELEM | HASH_BLOBS | HASH_SHARED_MEM | HASH_ALLOC | HASH_DIRSIZE,
    )
    .unwrap();
    unsafe {
        let list = &raw mut (*(*table).hctl).freeList[0];
        assert_eq!(
            ((*list).nfresh, (*(*list).freeList).link.is_null()),
            (640, true)
        );
        let enter = |i: u32| {
            search(table, i.to_ne_bytes().as_ptr(), HASH_ENTER)
                .unwrap()
                .0
        };
        let mut at: Vec<*mut u8> = (0u32..600).map(enter).collect();
        assert_eq!((*list).nfresh, 40);
        for i in 0u32..100 {
            search(table, i.to_ne_bytes().as_ptr(), HASH_REMOVE).unwrap();
        }
        let again: Vec<*mut u8> = (1000u32..1100).map(enter).collect();
        assert_eq!(
            (again[0], (*list).nfresh),
            (at[99], 40),
            "the last one returned goes first"
        );
        at.extend((2000u32..2040).map(enter));
        assert_eq!(((*list).nfresh, (*list).freeList.is_null()), (0, true));
        enter(3000);
        at.sort_unstable();
        at.dedup();
        assert_eq!(at.len(), 640, "every element once");
        assert_eq!(hash_get_num_entries(table), 641);
    }
}
