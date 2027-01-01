use super::sealed_fixed_run;
use gravity_abi::breaker::SortRun;

/// Two 16-byte rows and `copy` bytes of var copies.
fn run(buf: &mut [u64; 512], copy: u32) -> *mut u8 {
    let p = buf.as_mut_ptr() as *mut u8;
    // SAFETY: an armed region of 4096 bytes
    unsafe {
        *(p.add(8) as *mut u32) = 4096;
        let r = SortRun::at_share(p, 16);
        r.len = 2;
        if copy != 0 {
            r.reserve_var(copy).expect("room for a copy");
        }
        r.pad[0] = super::super::ownspill::SORT_RUN_SEALED;
    }
    p
}

#[test]
fn a_run_with_var_copies_is_not_its_put_form() {
    let mut buf = [0u64; 512];
    assert!(
        sealed_fixed_run(run(&mut buf, 0), 4096),
        "a sealed run with no copy puts as it lies"
    );
    let mut buf = [0u64; 512];
    assert!(
        !sealed_fixed_run(run(&mut buf, 16), 4096),
        "a run holding var copies (var_bytes 0 until its kernel's put) is not"
    );
}
