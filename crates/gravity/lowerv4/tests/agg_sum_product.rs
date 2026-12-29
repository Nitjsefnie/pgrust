//! A hashed group's sum or average of a numeric times an integer takes both factors into the group's record
//! (src/ops/agg/numeric/num_dyn.rs `factors`): no product is made as a numeric. Fixture tests/agg/sum-product.plan, whose
//! statement is in it. The same statement over a numeric(5, 2) column folds whole numbers at the column's scale, and in plan
//! order takes each value as it is stored.
use gravity_lowerv4_it as common;

fn lowered(typmod: i32) -> String {
    program("tests/agg/sum-product.plan", typmod).0
}

/// The program of a plan, and whether an error of it runs the statement again.
fn program(plan: &str, typmod: i32) -> (String, bool) {
    let p = common::manifest_dir().join(plan);
    let text = std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("{}: {e}", p.display()));
    let text = text.replace("typid=1700 typmod=-1", &format!("typid=1700 typmod={typmod}"));
    let l = common::lower_fixture(&text).expect("the fixture decomposes").unwrap_or_else(|e| panic!("refused: {e:?}"));
    (common::pin_ir(&l), l.descs.pipelines.iter().any(|p| p.recheck))
}

#[test]
fn a_value_of_another_scale_than_its_column_runs_the_statement_again_by_the_values_scales() {
    let typmod = ((5 << 16) | 2) + 4;
    assert!(lowered(typmod).contains("class_num::fold_error"));
    // max(ol_amount) without a group: nothing else in it lets the statement run again
    let (ir, again) = program("../decompose/tests/plans/oltpc-109.plan", typmod);
    assert!(ir.contains("class_num::fold_error") && again, "runs again: {again}");
    let ir = gravity_decompose::effects::deny_all(|| lowered(typmod));
    assert!(ir.contains("num_dyn::row") && !ir.contains("class_num::fold_error"), "the column's scale is taken");
}

#[test]
fn a_sum_of_products_takes_its_factors() {
    let ir = lowered(-1);
    assert!(ir.contains("num_dyn::times") && ir.contains("num_dyn::row"), "the sums are not the record's");
    assert!(!ir.contains("numeric_mul") && !ir.contains("int8_numeric") && !ir.contains("int4_numeric"), "a product is made");
}
