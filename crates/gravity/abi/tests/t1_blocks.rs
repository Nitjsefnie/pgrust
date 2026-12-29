use gravity_abi::breaker::{KeyKind, RecordLayout, SlotKind};

/// A pool of `T1_FOLD_FIRST` bytes has two blocks for each of many partitions, down to blocks of `BLOCK_LEAST`.
#[test]
fn the_blocks_of_many_partitions_are_smaller() {
    use gravity_abi::breaker::{
        t1_default_bytes, BLOCK_BYTES, BLOCK_LEAST, BLOCK_STAGGER, T1, T1_FOLD_FIRST,
    };
    let l = RecordLayout::new_nn(&[KeyKind::I64], &[SlotKind::Count]);
    let limit = 128u32 << 20;
    let mut region = vec![0u64; limit as usize / 8];
    let mut block = |pbits: u8| {
        region[..32].fill(0);
        let t = unsafe {
            T1::at(
                region.as_mut_ptr() as *mut u8,
                &l,
                pbits,
                t1_default_bytes(),
                limit,
            )
        };
        t.block_bytes as usize
    };
    let whole = |bytes: usize| bytes / l.size() as usize * l.size() as usize;
    assert_eq!(block(5), whole(BLOCK_BYTES as usize - BLOCK_STAGGER));
    assert_eq!(block(8), whole(T1_FOLD_FIRST as usize / 512));
    assert_eq!(block(11), whole(BLOCK_LEAST));
}
