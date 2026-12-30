use gravity_abi::breaker::BreakerKind;
use gravity_program::cost::breaker::{input_rows, record};
use gravity_program::protos::{cosplit_of, ProtoKind, NONE};
use gravity_program::Program;

use super::{ceiling_of, Grant, Share, Split};

/// A worker's `ceiling_of`, or a full sort's part of it: but for a co-split merge join's inner, cut only in memory.
pub fn worker_ceiling(program: &Program, p: usize, grant: Grant, width: u16) -> u64 {
    run_rooms(program, p, grant, width).0
}

/// What a sort's runs may hold in memory once put (`SpillTable::hold_runs`), beside its workers' own.
pub fn held_runs(program: &Program, p: usize, grant: Grant, width: u16) -> u64 {
    run_rooms(program, p, grant, width).1
}

fn run_rooms(program: &Program, p: usize, grant: Grant, width: u16) -> (u64, u64) {
    let pipe = &program.pipelines[p];
    let c = ceiling_of(grant, pipe);
    let sort = pipe.breaker().is_some_and(|b| b.kind == BreakerKind::Sort);
    if c == 0 || !grant.one_sort || !sort || pipe.top_rows != 0 || pipe.topk.is_some() {
        return (c, 0);
    }
    let protos = program.v4.as_deref().map_or(&[][..], |v| &v.protos);
    let cut_inner = protos.iter().any(|q| {
        q.kind == ProtoKind::CoSplit
            && program.producer_of_slot(q.pipeline as usize, cosplit_of(q.arg).0) == Some(p)
    });
    if cut_inner {
        return (c, 0);
    }
    // only a fixed row packs; its protocol names its keys
    let fixed = protos
        .iter()
        .any(|q| q.kind == ProtoKind::SortMerge && q.pipeline as usize == p && q.peer != NONE);
    let bytes = input_rows(pipe, true).saturating_mul(record(pipe));
    let bytes = if fixed { bytes } else { 0 };
    mempolicy::grow::run_rooms(c, width, bytes)
}

/// `s` with a worker's share at most `ceil` (0: none).
pub(crate) fn held_to(s: Split, ceil: u64) -> Split {
    let most = if ceil == 0 { u64::MAX } else { ceil };
    let bytes = (s.worker.bytes as u64).min(most) as u32 & !7;
    Split {
        worker: Share { bytes },
        ..s
    }
}
