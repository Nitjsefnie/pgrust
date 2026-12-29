use super::denying;
use core::cell::Cell;

/// A stored numeric has another scale than its column.
pub const OFF_SCALE: [&str; 2] = [
    "gravity: a numeric value the mantissa fold cannot read (a toasted or unscaled image)",
    "gravity: a numeric value the mantissa fold cannot read (an unscaled image)",
];

leader_tls::leader_tls! {
    thread_local! {
        static UNSCALED: Cell<bool> = const { Cell::new(false) };
    }
}

pub fn unscaling() -> bool {
    UNSCALED.with(Cell::get) || denying()
}

/// `f` takes no scale from a column.
pub fn unscaled<T>(f: impl FnOnce() -> T) -> T {
    struct Restore(bool);
    impl Drop for Restore {
        fn drop(&mut self) {
            UNSCALED.with(|u| u.set(self.0));
        }
    }
    let _r = Restore(UNSCALED.with(|u| u.replace(true)));
    f()
}
