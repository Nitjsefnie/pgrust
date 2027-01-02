//! pgvector 0.8.7's access method ivfflat (ivfutils.c, ivfinsert.c, ivfscan.c, ivfvacuum.c): lists of rows around
//! centers. The build is the crate pgvector_ivfflat_build. What both access methods of the extension do alike (support
//! functions, pages, the clean-up of a vacuum) is in pgvector_hnsw.

pub mod insert;
pub mod page;
pub mod scan;
pub mod sort;
pub mod vacuum;

pub use insert::ivfflatinsert;
pub use pgvector_hnsw::hnswvacuumcleanup as ivfflatvacuumcleanup;
pub use scan::{ivfflatbeginscan, ivfflatendscan, ivfflatgettuple, ivfflatrescan};
pub use vacuum::{ivfflatbulkdelete, ivfflatbulkdelete_collect};

use std::cell::Cell;

use types_error::{PgError, PgResult, ERRCODE_FEATURE_NOT_SUPPORTED};
use types_hnsw::{HnswSupport, Kind, HNSW_MAX_DIM};
use types_rel::Relation;

pub const IVFFLAT_KMEANS_DISTANCE_PROC: u16 = 3;
pub const IVFFLAT_KMEANS_NORM_PROC: u16 = 4;
pub const IVFFLAT_TYPE_INFO_PROC: u16 = 5;
pub const IVFFLAT_DEFAULT_LISTS: i32 = 100;

thread_local! {
    static PROBES: Cell<i32> = const { Cell::new(1) };
    static ITERATIVE_SCAN: Cell<i32> = const { Cell::new(0) };
    static MAX_PROBES: Cell<i32> = const { Cell::new(32768) };
}

/// The settings `ivfflat.*`.
pub fn init_seams() {
    use guc_tables::{vars, GucVarAccessors};
    vars::ivfflat_probes.install_if_absent(GucVarAccessors {
        get: || PROBES.get(),
        set: |v| PROBES.set(v),
    });
    vars::ivfflat_iterative_scan.install_if_absent(GucVarAccessors {
        get: || ITERATIVE_SCAN.get(),
        set: |v| ITERATIVE_SCAN.set(v),
    });
    vars::ivfflat_max_probes.install_if_absent(GucVarAccessors {
        get: || MAX_PROBES.get(),
        set: |v| MAX_PROBES.set(v),
    });
}

pub fn ivfflatvalidate(_opclassoid: types_core::Oid) -> PgResult<bool> {
    Ok(true)
}

/// The dimensions a column may have to be indexed.
pub fn max_dimensions(kind: Kind) -> i32 {
    match kind {
        Kind::Vector => HNSW_MAX_DIM,
        Kind::Halfvec => HNSW_MAX_DIM * 2,
        Kind::Bit => HNSW_MAX_DIM * 32,
        Kind::Sparsevec => 0,
    }
}

/// Distance, norm and type of an index.
pub fn support(index: &Relation<'_>) -> PgResult<HnswSupport> {
    let support = pgvector_hnsw::utils::init_support(index, IVFFLAT_TYPE_INFO_PROC)?;
    if support.kind == Kind::Sparsevec {
        return Err(PgError::error("type not supported for ivfflat index")
            .with_sqlstate(ERRCODE_FEATURE_NOT_SUPPORTED)
            .into());
    }
    Ok(support)
}
