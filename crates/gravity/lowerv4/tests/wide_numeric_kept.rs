//! A pgrcolumnar `numeric(38, 10)` may hold values past an i64 mantissa, so what a hash join's build, a nested loop's inner
//! or a Memoize keeps of one is its image, never the mantissa word (src/rep/packednum/datum.rs `wide`). Fixtures
//! tests/wide_numeric/*.plan, their statements in them.
use gravity_lowerv4_it as common;

#[test]
fn a_wide_numeric_kept_past_its_row_is_never_a_word() {
    for name in ["join", "nest", "memoize"] {
        let p = common::manifest_dir().join(format!("tests/wide_numeric/{name}-wide-numeric.plan"));
        let text = std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("{}: {e}", p.display()));
        let l = common::lower_fixture(&text).expect("the fixture decomposes").unwrap_or_else(|e| panic!("{name}: refused: {e:?}"));
        let ir = common::pin_ir(&l);
        assert!(!ir.contains("call_host rep_num_mantissa"), "{name}: a value past the word is kept as one");
        assert!(ir.contains("call_host rep_num_image"), "{name}: a packed window's value is kept as its image");
    }
}
