use super::*;
use core::sync::atomic::{AtomicU32, Ordering::Relaxed};

/// The database a statement met such a value in that could not run again, `SEVERAL` for more than one: what a cast
/// stored stays when the cast is dropped, and nothing in the catalog tells.
/// shortcut: a restart forgets it, so one write fails again; a mark in the catalog when that matters.
static MET: AtomicU32 = AtomicU32::new(0);
const SEVERAL: u32 = u32::MAX;

pub fn off_scale_met() {
    let db = init_small::globals::MyDatabaseId();
    let _ = MET.fetch_update(Relaxed, Relaxed, |m| {
        Some(if m == 0 || m == db { db } else { SEVERAL })
    });
}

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
    if [init_small::globals::MyDatabaseId(), SEVERAL].contains(&MET.load(Relaxed)) {
        return Ok(true);
    }
    let cx = mcx::MemoryContext::new("GravityScales");
    pg_cast::other_scales(cx.mcx())
}
