//! `groups.names`: the table in which a statement's workers number their groups, free at each execution.
use gravity_kernels::table::names::names_words;
use gravity_program::protos::{Proto, ProtoKind};
use types_error::PgResult;

use crate::glue;
use crate::ops::{Live, Prepare, Protocol};

pub const PROTOCOLS: &[&dyn Protocol] = &[&GroupNames];

struct GroupNames;

impl Protocol for GroupNames {
    fn kind(&self) -> ProtoKind {
        ProtoKind::GroupNames
    }

    fn prepare(&self, p: &Proto, cx: &mut Prepare<'_>) -> PgResult<Option<Box<dyn Live>>> {
        let base = p.words.base as usize;
        if p.words.n != 1 || base >= cx.words.len().min(cx.nulls.len()) {
            return Err(glue::internal(
                "gravity: groups.names without its handle word",
            ));
        }
        let n = names_words(p.arg as usize);
        let mut table: mcx::PgVec<'static, u64> = mcx::reserved_in(n, cx.mcx);
        table.resize(n, 0);
        (cx.words[base], cx.nulls[base]) = (table.leak().as_mut_ptr() as u64, 0);
        *cx.nparams = (*cx.nparams).max(base + 1);
        Ok(None)
    }
}
