//! The drains refused by name.
use super::*;

pub(super) fn conflict_refusal(gx: &Gx<'_, '_>, d: usize) -> Option<&'static str> {
    let ops = &gx.pipelines()[d].ops;
    let (j, w) = ops.iter().enumerate().find_map(|(j, o)| {
        if let Op::Write(w) = o {
            Some((j, w))
        } else {
            None
        }
    })?;
    let plain = w.cmd == Cmd::Insert
        && w.merge.is_none()
        && w.targets.len() == 1
        && w.targets[0].kind == TargetKind::Heap
        && w.route.is_none();
    let lone = plain
        && w.mark_descs.iter().all(|m| m.lock == LockKind::None)
        && !ops.iter().any(|o| matches!(o, Op::Lock(_)));
    if !lone || w.on_conflict.is_none() {
        return None;
    }
    crate::rerun::spool::upsert::order_free(gx, ops, j, w).err()
}

/// The write may read only the projection before it, nothing carried from a target scan.
pub(super) fn a2a_refusal(gx: &Gx<'_, '_>, d: usize) -> Option<&'static str> {
    let ops = &gx.pipelines()[d].ops;
    let j = gx.a2a_write(d)?;
    let Op::Write(w) = &ops[j] else {
        return Some(A2END);
    };
    let proj = ops[..j].iter().rev().find_map(|o| {
        if let Op::Project(l) = o {
            Some(*l)
        } else {
            None
        }
    });
    let item = |c: i16| {
        proj.is_some_and(|l| {
            l.iter()
                .any(|n| n.as_target_entry().is_some_and(|t| t.resno == c))
        })
    };
    // this old row comes from the drained build itself
    let carried = !w.old_cols.is_empty()
        && gx.drained_build_target(d).is_none()
        && gx.hashed_union_build(d).is_none();
    if carried
        || w.mark_descs
            .iter()
            .any(|m| m.ctid_col != 0 && !item(m.ctid_col))
    {
        return Some(A2END);
    }
    None
}
