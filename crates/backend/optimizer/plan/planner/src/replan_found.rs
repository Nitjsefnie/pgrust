//! How the search among other plans (`again`) ended for a query, for every session: a service that connects for each
//! request would search each time. An outcome only says which plan to try first.

use core::hash::{Hash, Hasher};

use gravity_entry_seams::Fit;
use types_nodes::parsenodes::Query;

/// Uses of a first search; they double each time one ends the same.
const USES: u16 = 32;
const MOST_USES: u16 = 4096;
const PLACES: usize = 256;

#[derive(Clone, Copy)]
struct Found {
    key: u64,
    fit: Fit,
    cost: f64,
    set: Option<u8>,
    left: u16,
    uses: u16,
}

static FOUND: pgsync::Mutex<[Option<Found>; PLACES]> = pgsync::Mutex::new([None; PLACES]);

fn all() -> pgsync::MutexGuard<'static, [Option<Found>; PLACES]> {
    FOUND.lock().unwrap_or_else(|e| e.into_inner())
}

/// The query's text without its constants: a client that writes them into the text sends one query many times.
pub(crate) fn key(q: &Query<'_>, source: &str) -> u64 {
    let from = usize::try_from(q.stmt_location).unwrap_or(0);
    let text = source.as_bytes().get(from..).unwrap_or(&[]);
    let len = usize::try_from(q.stmt_len).ok().filter(|&n| n > 0);
    let mut h = std::hash::DefaultHasher::new();
    without_constants(text.get(..len.unwrap_or(text.len())).unwrap_or(text), |b| {
        b.hash(&mut h)
    });
    (q.commandType as u32, q.rtable.len(), q.resultRelation).hash(&mut h);
    h.finish()
}

/// Each byte of `text`, a number as one `0` and a quoted string as its opening quote. shortcut: an `E'..\'..'` or dollar-
/// quoted string is not told apart; such texts may be other queries.
fn without_constants(text: &[u8], mut byte: impl FnMut(u8)) {
    let (mut at, mut word) = (0, false);
    while let Some(&b) = text.get(at) {
        at += 1;
        if b == b'\'' {
            loop {
                at += text[at..]
                    .iter()
                    .position(|&b| b == b'\'')
                    .map_or(text.len() - at, |n| n + 1);
                if text.get(at) != Some(&b'\'') {
                    break;
                }
                // a doubled quote: the string goes on
                at += 1;
            }
        } else if b.is_ascii_digit() && !word {
            while text
                .get(at)
                .is_some_and(|b| b.is_ascii_digit() || *b == b'.')
            {
                at += 1;
            }
            byte(b'0');
            continue;
        }
        word = b.is_ascii_alphanumeric() || b == b'_' || b == b'$' || b >= 0x80;
        byte(b);
    }
}

fn place(key: u64) -> usize {
    key as usize % PLACES
}

/// The place in `SETTINGS`; `Some(None)`: no plan was better.
pub(crate) fn recall(key: u64, fit: Fit, cost: f64) -> Option<Option<usize>> {
    let mut all = all();
    let f = all[place(key)].as_mut().filter(|f| {
        f.key == key && f.fit == fit && f.left > 0 && cost <= f.cost * 2.0 && f.cost <= cost * 2.0
    })?;
    f.left -= 1;
    Some(f.set.map(usize::from))
}

pub(crate) fn keep(key: u64, fit: Fit, cost: f64, set: Option<usize>) {
    let set = set.and_then(|s| u8::try_from(s).ok());
    let place = &mut all()[place(key)];
    let uses = place
        .filter(|f| f.key == key && f.fit == fit && f.set == set)
        .map_or(USES, |f| (f.uses * 2).min(MOST_USES));
    *place = Some(Found {
        key,
        fit,
        cost,
        set,
        left: uses,
        uses,
    });
}

#[cfg(test)]
pub(crate) fn forget() {
    *all() = [None; PLACES];
}

#[cfg(test)]
mod tests {
    fn bare(text: &str) -> String {
        let mut out = Vec::new();
        super::without_constants(text.as_bytes(), |b| out.push(b));
        String::from_utf8(out).unwrap()
    }

    #[test]
    fn constants_leave_the_text_and_names_stay() {
        assert_eq!(
            bare("select a1 from t2 where b = 'x''y' and c > 12.5 limit 3"),
            "select a1 from t2 where b = ' and c > 0 limit 0"
        );
        assert_eq!(
            bare("where t = 'users'"),
            bare("where t = 'it''s an order'")
        );
        assert_eq!(bare("where a in ($1, $2)"), "where a in ($1, $2)");
        assert_ne!(bare("select a1"), bare("select a2"));
        assert_eq!(
            bare("where a = '' and b = 'never closed"),
            "where a = ' and b = '"
        );
    }
}
