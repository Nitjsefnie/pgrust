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

/// Whether the statement runs again without the columns' scales when a value has another one (`num_word::raise`).
pub(crate) fn scale_licence(gx: &crate::graph::Gx<'_, '_>) -> bool {
    use gravity_decompose::effects::{licence, Departure, Effects};
    let mut aggs = gx
        .graph
        .groups
        .iter()
        .chain(gx.graph.streams.iter())
        .flat_map(|g| g.aggs.iter());
    aggs.any(|a| a.scale != gravity_decompose::ops::shared::sort::NO_SCALE)
        && licence(
            Effects {
                acts: gx.graph.acts,
                ..Effects::RAISES
            },
            Departure::Ahead,
        )
        .is_ok()
}
