//! ambuildphasename.

pub(crate) fn bt_phasename(phasenum: i64) -> Option<&'static str> {
    match phasenum {
        1 => Some("initializing"),
        2 => Some("scanning table"),
        3 => Some("sorting live tuples"),
        4 => Some("sorting dead tuples"),
        5 => Some("loading tuples in tree"),
        _ => None,
    }
}

pub(crate) fn gin_phasename(phasenum: i64) -> Option<&'static str> {
    match phasenum {
        1 => Some("initializing"),
        2 => Some("scanning table"),
        3 => Some("sorting tuples (workers)"),
        4 => Some("merging tuples (workers)"),
        5 => Some("sorting tuples"),
        6 => Some("merging tuples"),
        _ => None,
    }
}

// hnswbuildphasename (pgvector hnsw.c).
pub(crate) fn hnsw_phasename(phasenum: i64) -> Option<&'static str> {
    match phasenum {
        1 => Some("initializing"),
        2 => Some("loading tuples"),
        _ => None,
    }
}

// ivfflatbuildphasename (pgvector ivfflat.c).
pub(crate) fn ivfflat_phasename(phasenum: i64) -> Option<&'static str> {
    match phasenum {
        1 => Some("initializing"),
        2 => Some("performing k-means"),
        3 => Some("assigning tuples"),
        4 => Some("loading tuples"),
        _ => None,
    }
}
