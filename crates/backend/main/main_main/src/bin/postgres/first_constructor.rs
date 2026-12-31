//! Huge pages are off before any other constructor writes static data.

unsafe extern "C" {
    static __init_array_start: [usize; 0];
}

#[test]
fn huge_pages_are_off_before_any_other_constructor() {
    // SAFETY: the linker's symbol for the binary's own constructors, of which there is at least `BASE_PAGES`.
    let first = unsafe { __init_array_start.as_ptr().read() };
    assert_eq!(
        first,
        main_main::base_pages::until_main as extern "C" fn() as usize,
        "another constructor runs first"
    );
}
