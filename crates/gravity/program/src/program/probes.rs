use super::*;

/// The last probe a lazy pipeline runs beside; `i` when it is not lazy.
pub fn lazy_probe(ps: &[Pipeline], i: usize) -> usize {
    let next = |q: usize| {
        usize::try_from(ps[q].lazy_for)
            .ok()
            .filter(|&next| next > q && next < ps.len())
    };
    let (mut last, mut seen, mut todo) = (i, Vec::new(), vec![i]); // alloc: Program
    while let Some(q) = todo.pop() {
        last = last.max(q);
        let Some(probe) = next(q).filter(|_| !seen.contains(&q)) else {
            continue;
        };
        seen.push(q); // alloc: Program
        todo.push(probe); // alloc: Program
        let Some(s) = ps[q].produces() else { continue };
        let mut read = false;
        for r in q + 1..ps.len() {
            if ps[r].consumes.contains(&s) {
                read = true;
                last = last.max(r);
                if next(r).is_some() {
                    todo.push(r); // alloc: Program
                }
            }
            // else it is the next arm of one production
            if (read || ps[r].lazy_for != ps[q].lazy_for) && ps[r].produces() == Some(s) {
                break;
            }
        }
    }
    last
}

pub(super) fn last_consumer_in(ps: &[Pipeline], producer: usize) -> usize {
    let Some(slot) = ps[producer].produces() else {
        return producer;
    };
    let next = (producer + 1..ps.len())
        .find(|&k| ps[k].produces() == Some(slot))
        .unwrap_or(ps.len());
    let held = usize::try_from(ps[producer].live_through)
        .map_or(producer, |k| k.min(next.saturating_sub(1)));
    let readers = || (producer + 1..next).filter(|&k| ps[k].consumes.contains(&slot));
    let last = readers().max().unwrap_or(producer).max(held);
    // a lazy build reads in its probe
    let probe = |k: usize| lazy_probe(ps, k).min(next - 1);
    match readers().filter(|&k| k < last).map(probe).max() {
        Some(q) if q >= probe(last) => q.max(last),
        _ => last,
    }
}
