use gravity_lowerv4_it as common;

/// The bytes of a pair, and of its group's accumulator.
fn pair(name: &str) -> (u32, u32) {
    let p = common::manifest_dir().join("tests/group").join(name);
    let text = std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("{}: {e}", p.display()));
    let l = common::lower_fixture(&text)
        .expect("the fixture decomposes")
        .unwrap_or_else(|e| panic!("refused: {e:?}"));
    let mut owners = l.descs.pipelines.iter().filter_map(|p| p.owner.as_ref());
    let o = owners.find(|o| o.pair != 0).expect("a distinct owner");
    (o.layout.size(), o.acc.size())
}

#[test]
fn two_counts_alone_keep_no_count_beside_their_pairs() {
    let (bare, ridden) = (pair("bare-pair.plan"), pair("ridden-pair.plan"));
    // the group, the tag with its argument, the flags of the nullable columns
    assert_eq!(bare.0, 24);
    assert!(ridden.0 >= 40, "a sum and a count more: {ridden:?}");
}
