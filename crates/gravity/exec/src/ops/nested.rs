//! The pipelines a nested run belongs to.
use super::*;

/// Whether `reader` can run as a section, whose start runs its members ahead; any other runs them nested.
pub(crate) fn reader_runs_wide(program: &Program, reader: usize) -> bool {
    reader < program.pipelines.len() && !gravity_driver::is_emit(program, reader) && {
        let r = &program.pipelines[reader];
        r.is_eligible() && r.driving_site >= 0 && r.ends_in != gravity_program::End::Sink
    }
}

/// Per pipeline, whether it runs only nested, on the leader: the runner binds those at width 0.
pub fn nested_members(program: &Program, sections: bool) -> Vec<bool> {
    let protos = program.v4.as_deref().map_or(&[][..], |d| &d.protos[..]);
    let mut nested = vec![false; program.pipelines.len()]; // alloc: Exec
    loop {
        let mut grew = false;
        for p in protos {
            if sections && matches!(p.kind, ProtoKind::Rerun | ProtoKind::Init) {
                continue;
            }
            let set = match p.kind {
                ProtoKind::Rerun => {
                    if let Some(n) = nested.get_mut(p.pipeline as usize).filter(|n| !**n) {
                        *n = true;
                        grew = true;
                    }
                    continue;
                }
                ProtoKind::Init => subplan::initplan::init::runs_nested(p, program),
                ProtoKind::SubHash => subplan::hash::builds_nested(p, program),
                _ => gravity_program::protos::pulled(p),
            };
            let ahead = match p.kind {
                ProtoKind::Init => subplan::initplan::init::eager(p),
                ProtoKind::SubHash => subplan::hash::ahead(p),
                _ => false,
            };
            let set = set || ahead && nested.get(p.peer as usize).copied().unwrap_or(false);
            let cte = sections && p.kind == ProtoKind::Cte;
            if set && (p.pipeline as usize) < nested.len() {
                for m in program.members(p.pipeline as usize).members {
                    if cte && m != p.pipeline && program.pipelines[m as usize].lazy_for < 0 {
                        continue;
                    }
                    grew |= !core::mem::replace(&mut nested[m as usize], true);
                }
            }
        }
        if !grew {
            return nested;
        }
    }
}
