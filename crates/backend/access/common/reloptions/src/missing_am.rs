//! Options of an index whose access method is no builtin one.
use types_core::Oid;
use types_error::{PgError, PgResult, ERRCODE_FEATURE_NOT_SUPPORTED};
use types_rel::RdOptions;

// Extension AM (dynamic pg_am row): identify by the handler proc's C symbol.
pub(crate) fn extension_am_handler_symbol(amoid: Oid) -> Option<String> {
    let handler = syscache_seams::pg_am_amhandler::call(amoid).ok()??;
    let name = syscache_seams::pg_proc_proname::call(handler).ok()??;
    Some(String::from_utf8_lossy(name.name_str()).into_owned())
}

/// A missing access method's: none for the relcache build, which goes on to the error that names the handler.
pub(crate) fn amoptions(amoid: Oid, validate: bool) -> PgResult<Option<RdOptions>> {
    if validate {
        return Err(no_amoptions(amoid));
    }
    Ok(None)
}

#[track_caller]
#[cold]
#[inline(never)]
fn no_amoptions(amoid: Oid) -> Box<PgError> {
    Box::new(
        PgError::error(format!(
            "access method {amoid} is not supported by this server"
        ))
        .with_sqlstate(ERRCODE_FEATURE_NOT_SUPPORTED),
    )
}

#[cfg(test)]
mod tests {
    use super::ERRCODE_FEATURE_NOT_SUPPORTED;
    use crate::tests::def;
    use crate::{index_reloptions, transformRelOptions};
    use mcx::MemoryContext;
    use types_nodes::NodeList;

    /// The options of an index whose access method is not built in (pgvector's ivfflat): none for the relcache build, which
    /// goes on to the handler's error, and an error for a statement that sets them.
    #[test]
    fn options_of_a_missing_access_method_never_panic() {
        let cx = MemoryContext::new("t");
        let mcx = cx.mcx();
        syscache_seams::pg_am_amhandler::set(|_| Ok(None));
        let list = NodeList::make1(mcx, def(mcx, None, "lists", Some("10"))).unwrap();
        let img = transformRelOptions(mcx, None, &list, None, &[], false, false)
            .unwrap()
            .unwrap();
        assert!(index_reloptions(mcx, 16447, Some(&img), false)
            .unwrap()
            .is_none());
        let e = index_reloptions(mcx, 16447, Some(&img), true).unwrap_err();
        assert_eq!(e.sqlstate(), ERRCODE_FEATURE_NOT_SUPPORTED);
    }
}
