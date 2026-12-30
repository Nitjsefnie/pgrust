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
    // the group's number, the tag and its argument in one word
    assert_eq!(bare.0, 8);
    // the group, the tag with its argument, the flags of the nullable columns
    let again = gravity_decompose::effects::unscaled(|| pair("bare-pair.plan"));
    assert_eq!(again, (24, bare.1));
    assert!(ridden.0 >= 40, "a sum and a count more: {ridden:?}");
}

#[test]
fn pairs_of_texts_hold_their_groups_number() {
    let (one, two) = (pair("numbered-pair.plan"), pair("numbered-pairs.plan"));
    assert_eq!((one.0, two.0), (16, 8));
    let again = gravity_decompose::effects::unscaled(|| pair("numbered-pair.plan"));
    assert!(again.0 >= 64, "the texts' words: {again:?}");
    assert_eq!(one.1, again.1, "the accumulator the emit reads");
    let arm = pair("numbered-arm.plan");
    assert!(
        arm.0 >= 64,
        "no second run after another arm's rows: {arm:?}"
    );
}

#[test]
fn arms_of_one_group_hold_its_key() {
    let name = "numbered-union.plan";
    let again = gravity_decompose::effects::unscaled(|| pair(name));
    assert_eq!(
        pair(name),
        again,
        "each arm would number in a table of its own"
    );
}
