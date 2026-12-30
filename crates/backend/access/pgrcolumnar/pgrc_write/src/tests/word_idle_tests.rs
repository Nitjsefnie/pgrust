use crate::seal::Words;
use pgrc_format::geom::GRANULE_ROWS;

/// A verify arena that long texts grew past a granule's datums goes back to the allocator; one of a granule stays idle.
#[test]
fn a_large_arena_is_not_kept_idle() {
    let mut large = Words::arena(None);
    large.resize(4 * GRANULE_ROWS as usize, 0);
    drop(large);
    let most = Words::idle(true)
        .iter()
        .map(|(v, _)| v.capacity())
        .max()
        .unwrap_or(0);
    assert!(most <= GRANULE_ROWS as usize, "{most} words kept");
    drop(Words::datums(None));
    assert!(!Words::idle(false).is_empty());
}
