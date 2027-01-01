//! The start a key's history gives.
use super::tests::*;
use super::*;

#[test]
fn under_five_clean_runs_the_start_is_their_max_and_from_five_their_p90() {
    let mut h = History::EMPTY;
    assert_eq!(h.start(T0), None, "no history: the estimate's path");
    for (i, p) in [100, 300, 200].into_iter().enumerate() {
        run(&mut h, p, 100, 0, T0 + i as u32);
    }
    assert_eq!(
        h.start(T0 + 9),
        Some(Start {
            kib: 300,
            source: Source::Max
        })
    );
    let mut h = History::EMPTY;
    for (i, p) in (1..=10).map(|k| k * 100).enumerate() {
        run(&mut h, p, 100, 0, T0 + i as u32);
    }
    assert_eq!(
        h.start(T0 + 99),
        Some(Start {
            kib: 900,
            source: Source::P90
        }),
        "the 9th of 10"
    );
    let mut h = History::EMPTY;
    for (i, p) in (1..=32).map(|k| k * 10).enumerate() {
        run(&mut h, p, 10, 0, T0 + i as u32);
    }
    assert_eq!(
        h.start(T0 + 99),
        Some(Start {
            kib: 290,
            source: Source::P90
        }),
        "ceil(0.9 x 32) = 29th"
    );
}

#[test]
fn p90_at_five_is_the_largest() {
    let mut h = History::EMPTY;
    for (i, p) in [10, 50, 20, 40, 30].into_iter().enumerate() {
        run(&mut h, p, 10, 0, T0 + i as u32);
    }
    assert_eq!(
        h.start(T0 + 9),
        Some(Start {
            kib: 50,
            source: Source::P90
        }),
        "ceil(4.5) = 5th of 5"
    );
}
