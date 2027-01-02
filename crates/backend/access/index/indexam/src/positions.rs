//! ammarkpos and amrestrpos: btree's alone.
use super::*;

pub(super) fn am_markpos(scan: &mut IndexScanDescData<'_>) -> PgResult<()> {
    match scan.opaque {
        IndexScanOpaque::Btree(_) => nbtree::btmarkpos(scan),
        IndexScanOpaque::Hash(_) => unreachable!("hash lacks ammarkpos (guarded by has_ammarkpos)"),
        IndexScanOpaque::Gin(_) => unreachable!("gin lacks ammarkpos (guarded by has_ammarkpos)"),
        IndexScanOpaque::Gist(_) => Err(missing_procedure("ammarkpos", scan.index_rel())),
        IndexScanOpaque::Spgist(_) => unreachable!("has_ammarkpos gate"),
        IndexScanOpaque::Hnsw(_) => unreachable!("has_ammarkpos gate"),
        IndexScanOpaque::Ivfflat(_) => unreachable!("has_ammarkpos gate"),
        IndexScanOpaque::Bloom(_) => unreachable!("has_ammarkpos gate"),
        IndexScanOpaque::Brin(_) => unreachable!("has_ammarkpos gate"),
        #[cfg(any(test, feature = "mock"))]
        IndexScanOpaque::Mock(_) => {
            mock::markpos(scan);
            Ok(())
        }
        #[allow(unreachable_patterns)]
        _ => mock_outside_tests(),
    }
}

pub(super) fn am_restrpos(scan: &mut IndexScanDescData<'_>) -> PgResult<()> {
    match scan.opaque {
        IndexScanOpaque::Btree(_) => nbtree::btrestrpos(scan),
        IndexScanOpaque::Hash(_) => {
            unreachable!("hash lacks amrestrpos (guarded by has_amrestrpos)")
        }
        IndexScanOpaque::Gin(_) => unreachable!("gin lacks amrestrpos (guarded by has_amrestrpos)"),
        IndexScanOpaque::Gist(_) => Err(missing_procedure("amrestrpos", scan.index_rel())),
        IndexScanOpaque::Spgist(_) => unreachable!("has_amrestrpos gate"),
        IndexScanOpaque::Hnsw(_) => unreachable!("has_amrestrpos gate"),
        IndexScanOpaque::Ivfflat(_) => unreachable!("has_amrestrpos gate"),
        IndexScanOpaque::Bloom(_) => unreachable!("has_amrestrpos gate"),
        IndexScanOpaque::Brin(_) => unreachable!("has_amrestrpos gate"),
        #[cfg(any(test, feature = "mock"))]
        IndexScanOpaque::Mock(_) => unreachable!("Mock lacks amrestrpos"),
        #[allow(unreachable_patterns)]
        _ => mock_outside_tests(),
    }
}
