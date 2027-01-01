//! A data-modifying CTE is pulled many rows at a time only where nothing sees the order of the statement's writes
//! (ops/ctescan/lower/writes.rs). The fixture deletes from `a` into `b`; each variant shows the order.
use gravity_lowerv4_it as common;

fn pulled_ahead(text: &str) -> bool {
    fires::set(true);
    let l = common::lower_fixture(text).expect("the fixture decomposes");
    let fired = fires::drain();
    fires::set(false);
    l.unwrap_or_else(|e| panic!("refused: {e:?}"));
    fired.split(',').any(|f| f == "lower.cte.writes")
}

#[test]
fn a_writing_cte_is_pulled_ahead_only_where_the_order_of_writes_is_unseen() {
    let p = common::manifest_dir().join("tests/ctescan/writes-apart.plan");
    let text = std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("{}: {e}", p.display()));
    let with = |from: &str, to: &str| {
        assert_eq!(text.matches(from).count(), 1, "the fixture's {from}");
        pulled_ahead(&text.replace(from, to))
    };
    assert!(pulled_ahead(&text), "two plain tables");
    for rel in [16384, 16389] {
        for carries in ["triggers", "checks", "partition"] {
            let line = format!("-- relext {rel} triggers=f checks=f partition=f");
            assert!(
                !with(
                    &line,
                    &line.replace(&format!("{carries}=f"), &format!("{carries}=t"))
                ),
                "{rel}: {carries}"
            );
        }
        assert!(
            !with(
                &format!("-- relext {rel} triggers=f checks=f partition=f\n"),
                ""
            ),
            "{rel}: nothing known"
        );
    }
    let index = "-- idx 16393 rel=16389 keys=1 opts=0 unique=t am=btree partial=f deferrable=f excl=f primary=t nkeyatts=1 opc=initdb";
    for (from, to) in [
        ("keys=1", "keys=0"),
        ("partial=f", "partial=t"),
        ("deferrable=f", "deferrable=t"),
        (" opc=initdb", ""),
    ] {
        assert!(
            !with(index, &index.replace(from, to)),
            "an index with {to:?} for {from:?}"
        );
    }
    // nextval for the abs() of the INSERT's select list
    assert!(!with(":funcid 1397", ":funcid 1574"), "a VOLATILE call");
    assert!(
        !pulled_ahead(&text.replace("16389", "16384").replace("16393", "16388")),
        "one table written twice"
    );
}
