//! The shared cache is bounded by bytes out of the box: entries as large as an ordinary role's names (a negative lookup of
//! a megabyte) leave it at its cap, not at their sum. Its own binary: the cap evicts every other test's entries too.

use std::any::Any;
use std::sync::Arc;

#[test]
fn megabyte_entries_stay_under_the_default_cap() {
    let megabyte = 1 << 20;
    for i in 0..1000u32 {
        let v: Arc<dyn Any + Send + Sync> = Arc::new(i);
        drop(l2cache::insert(l2cache::cat_key(1, 7, i.wrapping_mul(0x9E37_79B9)), 0, v, megabyte, |_| false));
    }
    let held = l2cache::stats().bytes;
    assert!(held > 0 && held <= 128 * megabyte, "{held} bytes held");
}
