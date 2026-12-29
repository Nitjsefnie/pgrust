use super::*;

/// Whether an aggregate of `a` reads a column at a scale its values may not have: such a value would end the statement,
/// and one that writes, or has sent rows, cannot run again (`recheck`). It starts without the columns' scales.
pub fn off_scales(a: &Admitted) -> PgResult<bool> {
    let scaled = |p: &Program| p.pipelines.iter().any(|x| x.scaled);
    let reads = scaled(&a.program)
        || a.graph.as_ref().is_some_and(|g| {
            g.arms.iter().any(|x| scaled(&x.program)) || g.inits.iter().any(|x| scaled(&x.program))
        });
    if !reads || gravity_decompose::effects::unscaling() {
        return Ok(false);
    }
    let cx = mcx::MemoryContext::new("GravityScales");
    pg_cast::other_scales(cx.mcx())
}
