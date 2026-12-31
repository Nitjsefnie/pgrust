use super::*;

#[test]
fn the_kept_statement_context_resets_wholesale() {
    let mut k = kept_new();
    core::mem::forget(mcx::vec_with_capacity_in::<u64>(k.1.mcx(), 2).unwrap());
    assert_eq!(k.1.used(), 16);
    k.1.reset();
    assert_eq!(k.1.used(), 0);
}

#[test]
#[cfg(debug_assertions)]
#[should_panic(expected = "context \"GravitySimpleRoot\" reset with 16 bytes still charged")]
fn a_leak_in_the_kept_root_is_still_caught() {
    let mut k = kept_new();
    core::mem::forget(mcx::vec_with_capacity_in::<u64>(k.3.mcx(), 2).unwrap());
    k.3.reset();
}
