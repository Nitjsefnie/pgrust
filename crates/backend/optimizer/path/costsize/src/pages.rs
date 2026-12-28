use types_pathnodes::run::PlannerRun;

use crate::gucs;

// index_pages_fetched (costsize.c): the Mackert-Lohman formula.
pub fn index_pages_fetched(
    run: &PlannerRun<'_>,
    tuples_fetched: f64,
    pages: u32,
    index_pages: f64,
) -> f64 {
    pages_fetched_past(
        run,
        gucs::effective_cache_size(),
        tuples_fetched,
        pages,
        index_pages,
    )
}

/// Not in C: reads of pages shared buffers dropped and the kernel still caches. Only a walk whose order is used comes back
/// to a page; any other sorts its TIDs.
pub(crate) fn pages_read_again(
    run: &PlannerRun<'_>,
    tuples_fetched: f64,
    pages: u32,
    index_pages: f64,
) -> f64 {
    let past = |cache| pages_fetched_past(run, cache, tuples_fetched, pages, index_pages);
    (past(guc_tables::vars::NBuffers.read()) - past(gucs::effective_cache_size())).max(0.0)
}

fn pages_fetched_past(
    run: &PlannerRun<'_>,
    cache: i32,
    tuples_fetched: f64,
    pages: u32,
    index_pages: f64,
) -> f64 {
    let t = if pages > 1 { pages as f64 } else { 1.0 };
    let total_pages = (run.root.total_table_pages + index_pages).max(1.0);
    debug_assert!(t <= total_pages);

    let mut b = cache as f64 * t / total_pages;
    b = if b <= 1.0 { 1.0 } else { b.ceil() };

    if t <= b {
        let pf = (2.0 * t * tuples_fetched) / (2.0 * t + tuples_fetched);
        if pf >= t {
            t
        } else {
            pf.ceil()
        }
    } else {
        let lim = (2.0 * t * b) / (2.0 * t - b);
        let pf = if tuples_fetched <= lim {
            (2.0 * t * tuples_fetched) / (2.0 * t + tuples_fetched)
        } else {
            b + (tuples_fetched - lim) * (t - b) / t
        };
        pf.ceil()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_page_is_read_again_once_shared_buffers_dropped_it() {
        if !guc_tables::vars::NBuffers.installed() {
            init_small::init_seams();
        }
        gucs::set_effective_cache_size(524_288);
        let shared = guc_tables::vars::NBuffers.read();
        guc_tables::vars::NBuffers.write(16_384);
        let again = |tuples: f64, pages: u32| {
            let cx = mcx::MemoryContext::new_bump("again");
            let mut run = PlannerRun::new(cx.mcx());
            run.root.total_table_pages = pages as f64;
            pages_read_again(&run, tuples, pages, 0.0)
        };
        let (all, small, few) = (
            again(6e6, 115_000),
            again(6e6, 16_000),
            again(5_000.0, 115_000),
        );
        guc_tables::vars::NBuffers.write(shared);
        assert!((4.9e6..5.2e6).contains(&all), "{all}");
        assert_eq!((small, few), (0.0, 0.0));
    }
}
