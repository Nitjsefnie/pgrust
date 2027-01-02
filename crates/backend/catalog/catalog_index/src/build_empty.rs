//! ambuildempty: the init fork of an unlogged index.
use types_error::PgResult;
use types_rel::Relation;

pub(super) fn build_empty(
    am_kind: types_relscan::IndexAmKind,
    indexRelation: &Relation<'_>,
) -> PgResult<()> {
    match am_kind {
                types_relscan::IndexAmKind::Btree => nbtsort::btbuildempty(indexRelation)?,
                types_relscan::IndexAmKind::Hash => hashsort::hashbuildempty(indexRelation)?,
                types_relscan::IndexAmKind::Gin => ginbuild::ginbuildempty(indexRelation)?,
                types_relscan::IndexAmKind::Gist => gistbuild::gistbuildempty(indexRelation)?,
                types_relscan::IndexAmKind::Spgist => spgist_build::spgbuildempty(indexRelation)?,
                types_relscan::IndexAmKind::Brin => brin_build::brinbuildempty(indexRelation)?,
                types_relscan::IndexAmKind::Hnsw => pgvector_hnsw_build::hnswbuildempty(indexRelation)?,
                types_relscan::IndexAmKind::Ivfflat => pgvector_ivfflat_build::ivfflatbuildempty(indexRelation)?,
                types_relscan::IndexAmKind::Bloom => bloom_build::blbuildempty(indexRelation)?,
                #[allow(unreachable_patterns)]
                _ => unreachable!("IndexAmKind match is exhaustive (relscan/src/lib.rs:31); every supported AM has ambuildempty ported"),
            }
    Ok(())
}
