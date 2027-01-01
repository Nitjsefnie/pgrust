//! The rows an execution lets its index walks read ahead of their consumer (D588 / D590): a parameter Limit's count and
//! offset (a generic plan's `LIMIT $1`) and, for a walk whose rows reach the statement's root one for one, the rows a
//! FETCH or an Execute asks for. PostgreSQL reads no row past either.
use crate::shapes::Admitted;
use types_portal::ParamListHandle;

/// Sets the run cells of `a`'s walks (`RunBound::cell`) for a step of `count` rows (0 or less, and FETCH ALL: every row),
/// the execution's `first` or a later one. Returns whether any walk is root-bound.
pub(crate) fn bind(a: &Admitted, params: ParamListHandle, first: bool, count: i64) -> bool {
    let param = |id: u32| -> Option<(u64, bool)> {
        if params.is_null() {
            return None;
        }
        types_portal::params::with(params, |ps| {
            ps.get(id as usize - 1)
                .map(|p| (p.value.as_u64(), p.isnull))
        })
    };
    let step = u64::try_from(count)
        .ok()
        .filter(|&c| c > 0 && count != types_portal::FETCH_ALL);
    let arms = a
        .graph
        .iter()
        .flat_map(|g| g.arms.iter().map(|x| &x.registry));
    let mut root = false;
    for r in core::iter::once(&a.registry)
        .chain(arms)
        .flat_map(|r| (0..r.len()).filter_map(|i| r.recipe(i)))
    {
        let b = r.run_bound();
        if let Some(rows) = b.cell(param, first, step) {
            r.set_run(rows);
        }
        root |= b.root;
    }
    root
}
