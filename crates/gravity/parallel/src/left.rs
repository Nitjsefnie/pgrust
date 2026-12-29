use super::*;
use gravity_abi::status::UNSUPPORTED_SCRATCH;
use gravity_driver::{Left, Open};
use std::sync::atomic::AtomicBool;

/// Every partition folded: those full owners leave go to the owners with room, each on one thread; an overflow where none
/// has any.
pub(super) fn own(
    open: &Open<'_>,
    pool: &dyn Pool,
    merge: &dyn Merge,
    pbits: u8,
    opened: &[AtomicBool],
) -> core::result::Result<(), FirstError> {
    let left = Left::default();
    let fold = |o: u16, lo: u32, hi: u32| {
        open.own_or_leave(merge, o, pbits, lo, hi, &opened[o as usize], Some(&left))
    };
    let claim = |o: u16, r: MorselRange| -> Result<()> { fold(o, r.lo as u32, r.hi as u32) };
    pool.run(open.width(), &PartitionRange::new(1 << pbits, 1), &claim)?;
    let mut before = usize::MAX;
    while left.count() != 0 {
        if left.count() >= before {
            return Err(FirstError {
                claim_lo: 0,
                ordinal: 0,
                error: Error::Unsupported(UNSUPPORTED_SCRATCH),
            });
        }
        before = left.count();
        let rest = |_: u16, range: MorselRange| -> Result<()> {
            for o in range.lo as u16..range.hi as u16 {
                while let Some(p) = left.take(o) {
                    fold(o, p, p + 1)?;
                }
            }
            Ok(())
        };
        let owners = PartitionRange::new(open.width() as u64, 1);
        pool.run(open.width(), &owners, &rest)?;
    }
    Ok(())
}
