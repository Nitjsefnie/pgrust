//! `ops::agg::numeric` (v5 serial step, landing 5: module lines written by modexit.py).
pub(crate) mod class_num;
pub(crate) mod class_num_varlena;
pub(crate) mod class_num_wide;
pub(crate) mod num_carry;
pub(crate) mod num_datum;
pub(crate) mod num_dyn;
pub(crate) mod num_side;
pub(crate) mod num_wide;
pub(crate) mod num_word;
pub(crate) mod raw;
pub mod strategies;

pub(crate) fn scaled(gx: &crate::graph::Gx<'_, '_>) -> bool {
    let groups = gx.graph.groups.iter().chain(gx.graph.streams.iter());
    let steps = gx.pipelines().iter().flat_map(|p| p.ops.iter());
    let running = steps.filter_map(|o| match o {
        gravity_decompose::Op::Running(r) => Some(r.folds.iter().flatten()),
        _ => None,
    });
    groups
        .flat_map(|g| g.aggs.iter())
        .chain(running.flatten())
        .any(|a| a.scale != gravity_decompose::ops::shared::sort::NO_SCALE)
}

/// Whether the statement runs again without the columns' scales when a value has another one.
pub(crate) fn scale_licence(gx: &crate::graph::Gx<'_, '_>) -> bool {
    use gravity_decompose::effects::{licence, Departure, Effects};
    let e = Effects {
        acts: gx.graph.acts,
        ..Effects::RAISES
    };
    scaled(gx) && licence(e, Departure::Ahead).is_ok()
}
