//! A phase-1 table's partitions against the region their directory lies in.
use crate::breaker::PARTITION_MIN_BITS;

/// The most partition bits, at most `bits`, whose directory (12 bytes a partition) takes an eighth of a `region`-byte
/// region or less: a group estimate alone opened more partitions than a small region has bytes for.
pub const fn directory_bits(bits: u8, region: u64) -> u8 {
    let mut b = bits;
    while b > PARTITION_MIN_BITS && 12u64 << b > region / 8 {
        b -= 1;
    }
    b
}

#[cfg(test)]
mod tests {
    use super::directory_bits;

    #[test]
    fn a_directory_takes_an_eighth_of_its_region_at_most() {
        assert_eq!([192 << 10, 191 << 10, 4096, 0].map(|r| directory_bits(11, r)), [11, 10, 5, 3]);
        assert_eq!(directory_bits(4, 1 << 20), 4);
    }
}
