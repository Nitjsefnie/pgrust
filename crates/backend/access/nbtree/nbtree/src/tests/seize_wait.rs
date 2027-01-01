use std::sync::{Once, OnceLock};
use std::thread::ThreadId;

use mcx::MemoryContext;

// fp-nbtree-nbtree#3: nbtree.c:927 sleeps under WAIT_EVENT_BTREE_PAGE while a
// participant waits for the advancing one.
#[test]
fn parallel_seize_park_reports_btree_page_wait_event() {
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::sync::Arc;

    use ::types_core::InvalidBlockNumber;
    use ::types_relscan::parallel::{BTParallelScanShared, BtParallelScanState, BtPsState};

    use crate::parallel::{bt_parallel_seize, WAIT_EVENT_BTREE_PAGE};

    // Tests beside this one park too: only its own thread counts.
    static COUNTED: OnceLock<ThreadId> = OnceLock::new();
    COUNTED.set(std::thread::current().id()).unwrap();
    static STARTS: AtomicU32 = AtomicU32::new(0);
    static LAST: AtomicU32 = AtomicU32::new(0);
    static ENDS: AtomicU32 = AtomicU32::new(0);
    static INSTALL: Once = Once::new();
    INSTALL.call_once(|| {
        waitevent_seams::pgstat_report_wait_start::set(|info| {
            if COUNTED.get() == Some(&std::thread::current().id()) {
                LAST.store(info, Ordering::SeqCst);
                STARTS.fetch_add(1, Ordering::SeqCst);
            }
        });
        waitevent_seams::pgstat_report_wait_end::set(|| {
            if COUNTED.get() == Some(&std::thread::current().id()) {
                ENDS.fetch_add(1, Ordering::SeqCst);
            }
        });
    });

    let cx = MemoryContext::new("seize-wait");
    let mcx = cx.mcx();
    let mut so = ::types_nbtree::BTScanOpaqueData::alloc_in(mcx).unwrap();
    let shared = Arc::new(BTParallelScanShared {
        state: pgsync::Mutex::new(BtParallelScanState {
            next_scan_page: InvalidBlockNumber,
            last_curr_page: InvalidBlockNumber,
            page_status: BtPsState::Advancing,
            arr_elems: Vec::new(),
        }),
        lot: pgsync::ParkLot::new(),
    });
    let advancer = {
        let shared = Arc::clone(&shared);
        std::thread::spawn(move || {
            let give_up = std::time::Instant::now() + core::time::Duration::from_secs(10);
            while STARTS.load(Ordering::SeqCst) == 0 && std::time::Instant::now() < give_up {
                std::thread::sleep(core::time::Duration::from_millis(1));
            }
            shared.state.lock().unwrap().page_status = BtPsState::Done;
            shared.lot.wake_all();
        })
    };
    let (status, _, _) = bt_parallel_seize("i", &mut so, &shared, true).unwrap();
    advancer.join().unwrap();
    assert!(!status, "the scan ended while we were parked");
    assert!(
        STARTS.load(Ordering::SeqCst) > 0,
        "the park reported a wait start"
    );
    assert_eq!(LAST.load(Ordering::SeqCst), WAIT_EVENT_BTREE_PAGE);
    assert_eq!(
        ENDS.load(Ordering::SeqCst),
        STARTS.load(Ordering::SeqCst),
        "every wait start is closed by a wait end"
    );
}
