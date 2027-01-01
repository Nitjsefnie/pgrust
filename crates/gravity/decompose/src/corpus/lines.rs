use crate::catalog::RelExt;
use crate::effects::FuncProps;

/// A `-- func <oid> ..` line; `node_arg`: an argument is polymorphic.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FuncLine {
    pub oid: u32,
    pub props: FuncProps,
    pub retset: bool,
    pub nargs: i16,
    pub lang: u32,
    pub node_arg: bool,
}

/// `-- relext <oid> ..`
pub(super) fn rel_ext<'w>(
    value: impl Fn(&str) -> Result<&'w str, String>,
) -> Result<RelExt, String> {
    let flag = |key| value(key).map(|v| v == "t");
    Ok(RelExt {
        has_triggers: flag("triggers")?,
        checks: flag("checks")?,
        is_partition: flag("partition")?,
        known: true,
        ..RelExt::UNKNOWN
    })
}
