//! How the search among other plans (`again`) ended for a query.

use core::cell::Cell;
use core::hash::{Hash, Hasher};

use gravity_entry_seams::Fit;
use types_nodes::parsenodes::Query;

/// Then the search is made again: the cost shows no new index.
const USES: u8 = 32;
const PLACES: usize = 64;

#[derive(Clone, Copy)]
struct Found {
    key: u64,
    fit: Fit,
    cost: f64,
    set: Option<u8>,
    uses: u8,
}

thread_local! {
    static FOUND: [Cell<Option<Found>>; PLACES] = const { [const { Cell::new(None) }; PLACES] };
}

/// shortcut: other constants are another query, until such a client matters.
pub(super) fn key(q: &Query<'_>, source: &str) -> u64 {
    let from = usize::try_from(q.stmt_location).unwrap_or(0);
    let text = source.as_bytes().get(from..).unwrap_or(&[]);
    let len = usize::try_from(q.stmt_len).ok().filter(|&n| n > 0);
    let mut h = std::hash::DefaultHasher::new();
    text.get(..len.unwrap_or(text.len()))
        .unwrap_or(text)
        .hash(&mut h);
    (q.commandType as u32, q.rtable.len(), q.resultRelation).hash(&mut h);
    h.finish()
}

fn place(key: u64) -> usize {
    key as usize % PLACES
}

/// The place in `SETTINGS`; `Some(None)`: no plan was better.
pub(super) fn recall(key: u64, fit: Fit, cost: f64) -> Option<Option<usize>> {
    FOUND.with(|all| {
        let at = &all[place(key)];
        let f = at.get().filter(|f| {
            f.key == key
                && f.fit == fit
                && f.uses < USES
                && cost <= f.cost * 2.0
                && f.cost <= cost * 2.0
        })?;
        at.set(Some(Found {
            uses: f.uses + 1,
            ..f
        }));
        Some(f.set.map(usize::from))
    })
}

pub(super) fn keep(key: u64, fit: Fit, cost: f64, set: Option<usize>) {
    let set = set.and_then(|s| u8::try_from(s).ok());
    FOUND.with(|all| {
        all[place(key)].set(Some(Found {
            key,
            fit,
            cost,
            set,
            uses: 0,
        }))
    });
}

#[cfg(test)]
pub(crate) fn forget() {
    FOUND.with(|all| all.iter().for_each(|f| f.set(None)));
}
