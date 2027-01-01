//! 18.7 keeps an attribute's version among its options.
use ::elog::ereport;
use ::mcx::{Mcx, PgVec};
use ::types_error::{PgResult, ERROR};
use ::types_nodes::parsenodes::{DefElem, DefElemAction};
use ::types_nodes::{Node, NodeList};

use crate::{parse_rel_options_raw, transformRelOptions, RELOPT_KIND_ATTRIBUTE};

/// `ATTRIBUTE_VERSION_ATTOPTION`
pub(crate) const NAME: &str = "pg_attver";

/// `attoptions_get_version`: 0 where `pg_attribute.attoptions` holds none.
pub fn attribute_version(mcx: Mcx<'_>, options: Option<&[u8]>) -> PgResult<u64> {
    let raw = parse_rel_options_raw(mcx, options, false, RELOPT_KIND_ATTRIBUTE, &[NAME])?.1;
    let Some(v) = raw.first().copied().flatten() else {
        return Ok(0);
    };
    v.parse().map_err(|_| {
        ereport(ERROR)
            .errmsg_internal(format!("could not parse attribute version \"{v}\""))
            .into_error()
            .into()
    })
}

/// `attoptions_set_version`: the options with this version.
pub fn with_attribute_version<'mcx>(
    mcx: Mcx<'mcx>,
    options: Option<&[u8]>,
    version: u64,
) -> PgResult<Option<PgVec<'mcx, u8>>> {
    let v = mcx::slice_borrow_in(mcx, format!("{version}").as_bytes())?;
    let sval = core::str::from_utf8(v).expect("digits");
    let def = DefElem {
        defnamespace: None,
        defname: Some(NAME),
        arg: Some(Node::mk(mcx, ::types_nodes::String { sval })?),
        defaction: DefElemAction::DEFELEM_UNSPEC,
        location: -1,
    };
    let list = NodeList::make1(mcx, Node::mk(mcx, def)?)?;
    transformRelOptions(mcx, options, &list, None, &[], false, false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::{def, texts_of};
    use ::mcx::MemoryContext;

    // PostgreSQL 18.7's attribute version stands among the other options, which come and go around it.
    #[test]
    fn attribute_versions() {
        let cx = MemoryContext::new("t");
        let mcx = cx.mcx();
        assert_eq!(attribute_version(mcx, None).unwrap(), 0);
        let list = NodeList::make1(mcx, def(mcx, None, "n_distinct", Some("5"))).unwrap();
        let plain = transformRelOptions(mcx, None, &list, None, &[], false, false)
            .unwrap()
            .unwrap();
        assert_eq!(attribute_version(mcx, Some(&plain)).unwrap(), 0);
        let first = with_attribute_version(mcx, Some(&plain), 25_000_000_000)
            .unwrap()
            .unwrap();
        assert_eq!(texts_of(&first), ["n_distinct=5", "pg_attver=25000000000"]);
        let then = with_attribute_version(mcx, Some(&first), u64::MAX)
            .unwrap()
            .unwrap();
        assert_eq!(
            texts_of(&then),
            [
                "n_distinct=5".to_string(),
                format!("pg_attver={}", u64::MAX)
            ]
        );
        assert_eq!(attribute_version(mcx, Some(&then)).unwrap(), u64::MAX);
        assert_eq!(
            crate::attribute_reloptions(mcx, Some(&then), true)
                .unwrap()
                .unwrap()
                .n_distinct,
            5.0
        );
    }
}
