use super::*;

/// `a` would end at a value of another scale than its column's, and may not run again.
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
