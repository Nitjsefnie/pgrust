//! The codec's kept zstd contexts go once no block has used one between two looks of the idle loop.

use pgrc_codec::wrapper::{meta_unwrap_body, meta_wrap_body, release_idle_contexts};

#[test]
fn a_context_unused_between_two_looks_is_freed() {
    let body = vec![7u8; 100_000];
    let wrapped = meta_wrap_body(&body).unwrap();
    assert_eq!(meta_unwrap_body(&wrapped).unwrap(), body);
    assert_eq!(release_idle_contexts(), 0, "used since the last look");
    assert_eq!(meta_unwrap_body(&wrapped).unwrap(), body);
    assert_eq!(release_idle_contexts(), 0, "used again");
    assert_eq!(
        release_idle_contexts(),
        2,
        "one of each kind, not used since"
    );
    assert_eq!(release_idle_contexts(), 0, "none is left");
    assert_eq!(
        meta_wrap_body(&body).unwrap(),
        wrapped,
        "a fresh context writes the same frame"
    );
}
