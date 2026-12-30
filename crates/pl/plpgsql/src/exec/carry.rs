use super::LexSettings;

/// What C's in-place re-analysis (RevalidateCachedQuery) leaves standing in the expression and its source: carried from
/// the dropped entry to the one prepared in its stead, over every try that fails in between.
#[derive(Clone, Copy)]
pub(super) struct Carry {
    pub(super) simple: SimpleCarry,
    pub(super) lex: LexSettings,
    pub(super) past: Option<plancache::PlanHistory>,
}

/// expr_simple_expr / expr_simple_in_use / expr_simple_lxid. A simple expression is re-examined only if its replanning
/// succeeds (pl_exec.c:6072-6121).
#[derive(Clone, Copy)]
pub(super) enum SimpleCarry {
    Redetermine,
    NotSimple,
    InUse,
    Quarantined(u32),
}
