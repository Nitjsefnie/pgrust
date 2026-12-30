use gravity_abi::breaker::BreakerKind;
use gravity_program::protos::{cosplit_of, ProtoKind};
use gravity_program::Program;

use super::{ceiling_of, Grant, Share, Split};

/// A worker's `ceiling_of`, or a full sort's part of it: but for a co-split merge join's inner, cut only in memory.
pub fn worker_ceiling(program: &Program, p: usize, grant: Grant, width: u16) -> u64 {
    let pipe = &program.pipelines[p];
    let c = ceiling_of(grant, pipe);
    let sort = pipe.breaker().is_some_and(|b| b.kind == BreakerKind::Sort);
    if c == 0 || !grant.one_sort || !sort || pipe.top_rows != 0 || pipe.topk.is_some() {
        return c;
    }
    let mut protos = program.v4.as_deref().map_or(&[][..], |v| &v.protos).iter();
    let cut_inner = protos.any(|q| {
        q.kind == ProtoKind::CoSplit
            && program.producer_of_slot(q.pipeline as usize, cosplit_of(q.arg).0) == Some(p)
    });
    if cut_inner {
        c
    } else {
        mempolicy::grow::run_ceiling(c, width)
    }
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
