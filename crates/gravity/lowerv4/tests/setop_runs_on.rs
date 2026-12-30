use gravity_lowerv4_it as common;
use gravity_program::protos::ProtoKind;

#[test]
fn a_term_read_row_by_row_under_a_whole_reader_runs_on() {
    let runs_on = |name: &str| {
        let p = common::plans_dir().join(name).with_extension("plan");
        let text = std::fs::read_to_string(&p).expect(name);
        let l = common::lower_fixture(&text)
            .expect(name)
            .unwrap_or_else(|e| panic!("{name}: {e:?}"));
        let g = l
            .descs
            .v4
            .protos
            .iter()
            .find(|p| p.kind == ProtoKind::Generation)
            .expect(name);
        g.arg >> 32 & 0xffff != 0
    };
    for (name, on) in [
        ("cte-026", true),
        ("cte-027", true),
        ("setops-003", true),
        ("cte-029", false),
        ("cte-028", false),
    ] {
        assert_eq!(runs_on(name), on, "{name}");
    }
}
