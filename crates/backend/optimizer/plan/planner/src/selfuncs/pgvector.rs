//! The cost estimates of pgvector's access methods.
use super::*;

/// A scan of an index may return fewer rows than there are: none where the planner expects that all are needed.
fn wants_all(run: &PlannerRun<'_>) -> bool {
    run.root.tuple_fraction <= 0.0 && crate::costsize::gucs::enable_seqscan()
}

// hnswcostestimate (pgvector hnsw.c).
// D4562: out of line, so amcostestimate (every index path) does not carry it inlined.
#[inline(never)]
pub(super) fn hnswcostestimate(
    run: &mut PlannerRun<'_>,
    path_id: types_pathnodes::PathId,
    loop_count: f64,
) -> PgResult<AmCostEstimate> {
    let (has_orderbys, index_tuples, indexoid, reltablespace, rel_pages) = {
        let PathNode::IndexPath(ip) = run.root.path(path_id) else {
            panic!("hnswcostestimate: not an IndexPath")
        };
        let index = ip.indexinfo.as_ref().expect("indexinfo set");
        let rel_pages = index
            .rel
            .as_ref()
            .map(|r| run.root.rel(*r).pages as f64)
            .unwrap_or(0.0);
        (
            !ip.indexorderbys.is_empty(),
            index.tuples,
            index.indexoid,
            index.reltablespace,
            rel_pages,
        )
    };

    if !has_orderbys || wants_all(run) {
        // "On disable_cost" (PG18).
        run.root.path_mut(path_id).base_mut().disabled_nodes = 2;
        return Ok(AmCostEstimate {
            index_startup_cost: f64::INFINITY,
            index_total_cost: f64::INFINITY,
            index_selectivity: 0.0,
            index_correlation: 0.0,
            index_pages: 0.0,
        });
    }

    let mut costs = GenericCosts {
        num_index_tuples: 0.0,
        num_sa_scans: 1.0,
        index_startup_cost: 0.0,
        index_total_cost: 0.0,
        index_selectivity: 0.0,
        index_correlation: 0.0,
        num_index_pages: 0.0,
    };
    genericcostestimate(run, path_id, loop_count, &mut costs)?;

    let m = {
        let mcx = run.mcx;
        let index_rel = indexam::index_open(mcx, indexoid, types_rel::NoLock)?;
        let meta = pgvector_hnsw::utils::read_meta(&index_rel)?;
        meta.m as f64
    };

    let hnsw_ef_search = guc_tables::vars::hnsw_ef_search.read() as f64;
    let ratio = if index_tuples > 0.0 {
        let scaling_factor = 0.55;
        let entry_level = (index_tuples.ln() * (1.0 / m.ln())) as i32;
        let layer0_tuples_max = (m * 2.0) * hnsw_ef_search;
        let layer0_selectivity =
            scaling_factor * index_tuples.ln() / (m.ln() * (1.0 + hnsw_ef_search.ln()));
        let r = (entry_level as f64 * m + layer0_tuples_max * layer0_selectivity) / index_tuples;
        r.min(1.0)
    } else {
        1.0
    };

    let (spc_random_page_cost, spc_seq_page_cost) =
        crate::costsize::get_tablespace_page_costs(run.mcx, reltablespace)?;

    costs.index_startup_cost += (costs.index_total_cost - costs.index_startup_cost) * ratio;
    let startup_pages = costs.num_index_pages * ratio;
    if startup_pages > rel_pages && ratio < 0.5 {
        costs.index_startup_cost -= startup_pages * (spc_random_page_cost - spc_seq_page_cost);
        costs.index_startup_cost -= (startup_pages - rel_pages) * spc_seq_page_cost;
    }

    Ok(AmCostEstimate {
        index_startup_cost: costs.index_startup_cost,
        index_total_cost: costs.index_total_cost,
        index_selectivity: costs.index_selectivity,
        index_correlation: costs.index_correlation,
        index_pages: costs.num_index_pages,
    })
}

// ivfflatcostestimate (pgvector ivfflat.c).
#[inline(never)]
pub(super) fn ivfflatcostestimate(
    run: &mut PlannerRun<'_>,
    path_id: types_pathnodes::PathId,
    loop_count: f64,
) -> PgResult<AmCostEstimate> {
    let (has_orderbys, indexoid, reltablespace, rel_pages) = {
        let PathNode::IndexPath(ip) = run.root.path(path_id) else {
            panic!("ivfflatcostestimate: not an IndexPath")
        };
        let index = ip.indexinfo.as_ref().expect("indexinfo set");
        let rel_pages = index
            .rel
            .as_ref()
            .map_or(0.0, |r| run.root.rel(*r).pages as f64);
        (
            !ip.indexorderbys.is_empty(),
            index.indexoid,
            index.reltablespace,
            rel_pages,
        )
    };
    if !has_orderbys || wants_all(run) {
        run.root.path_mut(path_id).base_mut().disabled_nodes = 2;
        return Ok(AmCostEstimate {
            index_startup_cost: f64::INFINITY,
            index_total_cost: f64::INFINITY,
            index_selectivity: 0.0,
            index_correlation: 0.0,
            index_pages: 0.0,
        });
    }

    let mut costs = GenericCosts {
        num_index_tuples: 0.0,
        num_sa_scans: 1.0,
        index_startup_cost: 0.0,
        index_total_cost: 0.0,
        index_selectivity: 0.0,
        index_correlation: 0.0,
        num_index_pages: 0.0,
    };
    genericcostestimate(run, path_id, loop_count, &mut costs)?;

    let lists = {
        let index = indexam::index_open(run.mcx, indexoid, types_rel::NoLock)?;
        pgvector_ivfflat::page::read_meta(&index)?.lists
    };
    // The share of the lists that a scan visits.
    let ratio = (f64::from(pgvector_ivfflat::probes(lists)) / f64::from(lists)).min(1.0);
    let (random_page_cost, seq_page_cost) =
        crate::costsize::get_tablespace_page_costs(run.mcx, reltablespace)?;
    let sequential = 0.5;
    let dearer = random_page_cost - seq_page_cost;
    costs.index_total_cost -= sequential * costs.num_index_pages * dearer;
    costs.index_startup_cost += (costs.index_total_cost - costs.index_startup_cost) * ratio;
    // A sequential scan's cost leaves out the TOAST table: what the index has more than the table does not count.
    let startup_pages = costs.num_index_pages * ratio;
    if startup_pages > rel_pages && ratio < 0.5 {
        costs.index_startup_cost -= (1.0 - sequential) * startup_pages * dearer;
        costs.index_startup_cost -= (startup_pages - rel_pages) * seq_page_cost;
    }

    Ok(AmCostEstimate {
        index_startup_cost: costs.index_startup_cost,
        index_total_cost: costs.index_total_cost,
        index_selectivity: costs.index_selectivity,
        index_correlation: costs.index_correlation,
        index_pages: costs.num_index_pages,
    })
}
