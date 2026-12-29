use super::cache::{opener, small_part, EPOCH_TESTS};
use crate::idle::Seen;
use crate::openpart::PartExpect;
use crate::partcache::statement_boundary;
use crate::registry::PartRegistry;

/// A part no statement uses for the idle time gives its contents back; one used meanwhile, or in use, keeps them.
#[test]
fn a_part_unused_for_the_idle_time_gives_its_contents_back() {
    let _epoch = EPOCH_TESTS.lock().unwrap_or_else(|e| e.into_inner());
    let b = small_part();
    let reg = PartRegistry::new(u64::MAX);
    let open = |ino| {
        reg.open_pinned(&PartExpect::none(), opener(&b, 7, ino))
            .expect("a part")
    };
    let (left, used) = (open(71), open(72));
    for p in [&left, &used] {
        p.part().prefault_all_sections().expect("warm");
        drop(p.part().use_part());
    }
    let (left, used) = (left.part(), used.part());
    let whole = left.cache_bytes();
    assert!(whole > 0 && used.cache_bytes() > 0);
    let mut seen = Seen::new();
    assert_eq!(reg.trim_idle(&mut seen, 100, 60), 0, "first seen");
    statement_boundary();
    drop(used.use_part());
    assert_eq!(reg.trim_idle(&mut seen, 159, 60), 0, "59 s");
    assert_eq!(reg.trim_idle(&mut seen, 160, 60), whole, "60 s unused");
    assert_eq!(left.cache_bytes(), 0);
    assert!(used.cache_bytes() > 0, "used at 100 to 159");

    let running = used.use_part();
    assert_eq!(reg.trim_idle(&mut seen, 400, 60), 0, "in use");
    assert_eq!(reg.trim_idle(&mut seen, 430, 60), 0, "still in use");
    drop(running);
    assert_eq!(reg.trim_idle(&mut seen, 489, 60), 0, "59 s after its use");
    assert!(reg.trim_idle(&mut seen, 490, 60) > 0 && used.cache_bytes() == 0);
}
