use super::*;

fn image(cx: &mcx::MemoryContext, lit: &str) -> Vec<u8> {
    let (dim, e) = parse(lit.as_bytes(), -1).unwrap();
    build(cx.mcx(), dim, e.len(), e.iter().copied()).unwrap()[4..].to_vec()
}

fn refusal(lit: &str) -> String {
    parse(lit.as_bytes(), -1)
        .err()
        .unwrap()
        .message()
        .to_string()
}

#[test]
fn text_is_read_as_pgvector_reads_it() {
    let ok = |lit: &str| parse(lit.as_bytes(), -1).unwrap();
    assert_eq!(ok("{1:1.5,3:3.5}/5"), (5, vec![(0, 1.5), (2, 3.5)]));
    assert_eq!(ok(" { 3 : 2 , 1 : 1 } / 5 "), (5, vec![(0, 1.0), (2, 2.0)]));
    assert_eq!(ok("{}/5"), (5, vec![]));
    assert_eq!(ok("{1:0,2:-0}/5"), (5, vec![]));
    assert!(refusal("{1:1e-46}/1").contains("\"1e-46\" is out of range for type sparsevec"));
    assert!(refusal("{1:4e38}/1").contains("\"4e38\" is out of range"));
    assert!(refusal("{1:NaN}/1").contains("NaN not allowed in sparsevec"));
    assert_eq!(refusal("{0:1}/1"), "sparsevec index out of bounds");
    assert_eq!(
        refusal("{99999999999999999999:1}/5"),
        "sparsevec index out of bounds"
    );
    assert_eq!(
        refusal("{1:1,1:2}/2"),
        "sparsevec indices must not contain duplicates"
    );
    // Zeros count as elements until the indices are checked, and against the most elements never.
    assert_eq!(
        refusal("{1:0,1:1}/2"),
        "sparsevec indices must not contain duplicates"
    );
    let many = |value: u8| {
        let all: Vec<String> = (1..=17000).map(|i| format!("{i}:{value}")).collect();
        format!("{{{}}}/20000", all.join(","))
    };
    assert_eq!(ok(&many(0)), (20000, vec![]));
    assert_eq!(
        refusal(&many(1)),
        "sparsevec cannot have more than 16000 non-zero elements"
    );
    assert_eq!(refusal("{}/0"), "sparsevec must have at least 1 dimension");
    for bad in [
        "", "{", "{1}/1", "{1:}/1", "{1:1,}/1", "{1:1}", "{1:1}/", "{1:1}/1a", "1:1/1", "{1:1/1",
    ] {
        assert!(
            refusal(bad).starts_with("invalid input syntax for type sparsevec"),
            "{bad}"
        );
    }
}

#[test]
fn distances_meet_every_element_once() {
    let cx = mcx::MemoryContext::new("t");
    let (a, b) = (
        image(&cx, "{1:1,3:2,4:-3,9:1}/9"),
        image(&cx, "{2:5,3:4,4:1,5:1,7:2}/9"),
    );
    let (a, b) = (
        SparseView::from_payload(&a).unwrap(),
        SparseView::from_payload(&b).unwrap(),
    );
    for (x, y) in [(&a, &b), (&b, &a)] {
        assert_eq!(l2_squared(x, y), 1.0 + 25.0 + 4.0 + 16.0 + 1.0 + 4.0 + 1.0);
        assert_eq!(inner_product(x, y), 8.0 - 3.0);
        assert_eq!(
            sum_differences(x, y, f32::abs),
            1.0 + 5.0 + 2.0 + 4.0 + 1.0 + 2.0 + 1.0
        );
    }
}

#[test]
fn comparison_sees_the_zeros_between() {
    let cx = mcx::MemoryContext::new("t");
    let order =
        ["{1:-1}/2", "{}/1", "{2:-1}/2", "{}/2", "{2:1}/2", "{1:1}/2"].map(|l| image(&cx, l));
    for (i, x) in order.iter().enumerate() {
        for (j, y) in order.iter().enumerate() {
            let (x, y) = (
                SparseView::from_payload(x).unwrap(),
                SparseView::from_payload(y).unwrap(),
            );
            assert_eq!(compare(&x, &y), i.cmp(&j) as i32, "{i} {j}");
        }
    }
}

#[test]
fn a_damaged_value_is_refused() {
    let cx = mcx::MemoryContext::new("t");
    let good = image(&cx, "{1:1,3:2}/5");
    assert!(SparseView::from_payload(&good).is_ok());
    assert!(SparseView::from_payload(&good[..good.len() - 1]).is_err());
    for (at, v) in [(0, 0i32), (0, -1), (4, -1), (4, 3), (4, i32::MAX)] {
        let mut bad = good.clone();
        bad[at..at + 4].copy_from_slice(&v.to_ne_bytes());
        assert!(SparseView::from_payload(&bad).is_err(), "{at} {v}");
    }
}
