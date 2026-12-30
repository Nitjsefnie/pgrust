use super::*;

#[test]
fn the_width_round_trips_past_a_byte() {
    let mut h = [0xA5u8; 192];
    for pay in [0, 1, 32, 255, 256, 1000, layout::MAX_PAY] {
        unsafe {
            set_pay(h.as_mut_ptr(), pay);
            assert_eq!(pay_of(h.as_ptr()), pay);
        }
    }
    const {
        assert!(
            layout::PAY_HI < 64
                && layout::PAY_HI != crate::ops::hashjoin::build::PAY
                && layout::PAY_HI != crate::ops::hashjoin::build::GUARD_BUCKETS
        )
    };
}
