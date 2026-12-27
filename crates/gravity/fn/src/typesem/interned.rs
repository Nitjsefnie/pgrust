//! What a lowered program names by a content id, a constant of its IR: the canonical form of a key (typesem `form`) and
//! a user key's support functions (keysem user.rs). The id is the same in every process, so IR pins stay exact, and a
//! catalog change's new value is a new id, so a later ALTER TYPE, or another session's uncommitted one, never changes
//! what a lowered program reads. A host resolves an id in any thread, a pool worker's included, which has no catalog.
//!
//! A value lives as long as a program that may name it: a lowering collects every value it interns (`Keeping`), its
//! programs hold them (gravity_program `Program::with_interned`), and the last holder's drop takes the value out of its
//! table. So a table is bounded as the program caches are, whatever key types and row layouts statements bring.

use core::any::Any;
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::sync::{Arc, Weak};

use memledger::charge::{release_of, Charge, Door};

use super::keysem::user::{Asked, UserKey};

const PROGRAM_CACHES: memledger::Owner = memledger::Owner::Cache(memledger::Holder::Of(memledger::Consumer::ProgramCaches));

/// The live values by id.
pub struct Table<T: 'static>(pgsync::RwLock<BTreeMap<u64, Weak<Interned<T>>>>);

/// One value, in its table until the last holder drops it.
#[derive(Debug)]
pub struct Interned<T: 'static> {
    /// First, so dropped first: the block's bytes move to the dropping thread's account, where the free lands.
    _own: Charge,
    id: u64,
    value: T,
    table: &'static Table<T>,
}

impl<T> Interned<T> {
    pub fn id(&self) -> u64 {
        self.id
    }
}

impl<T> core::ops::Deref for Interned<T> {
    type Target = T;

    fn deref(&self) -> &T {
        &self.value
    }
}

impl<T> Drop for Interned<T> {
    fn drop(&mut self) {
        let mut t = self.table.0.write().unwrap_or_else(|e| e.into_inner());
        // the id may already name a value interned again since the last holder let this one go
        if t.get(&self.id).is_some_and(|w| w.strong_count() == 0) {
            t.remove(&self.id);
        }
    }
}

impl<T> core::fmt::Debug for Table<T> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str("Table")
    }
}

impl<T: Eq + Send + Sync> Table<T> {
    pub const fn new() -> Table<T> {
        Table(pgsync::RwLock::new(BTreeMap::new()))
    }

    /// `value` under its content id `id`, one copy per distinct value, collected by the running lowering; `heap` the bytes
    /// it holds outside itself.
    pub fn intern(&'static self, id: u64, value: T, heap: usize) -> Arc<Interned<T>> {
        let bytes = memledger::arc_bytes::<Interned<T>>() as usize + heap;
        let mut t = self.0.write().unwrap_or_else(|e| e.into_inner());
        let held = match t.get(&id).and_then(Weak::upgrade) {
            Some(held) => {
                drop(t);
                assert!(held.value == value, "gravity_fn: two interned values with one id");
                held
            }
            None => {
                let own = Charge::open(PROGRAM_CACHES, release_of(PROGRAM_CACHES), memledger::Kind::Region, Door::Heap, bytes as u64);
                let held = Arc::new(Interned { _own: own, id, value, table: self }); // alloc: Program charged PROGRAM_CACHES (Interned::_own)
                t.insert(id, Arc::downgrade(&held)); // alloc: Cold
                held
            }
        };
        keep(&held, bytes);
        held
    }

    /// The value of id `id` while anything holds it (any thread, no catalog).
    pub fn get(&self, id: u64) -> Option<Arc<Interned<T>>> {
        self.0.read().unwrap_or_else(|e| e.into_inner()).get(&id)?.upgrade()
    }

    #[cfg(test)]
    pub(crate) fn holds(&self, id: u64) -> bool {
        self.0.read().unwrap_or_else(|e| e.into_inner()).contains_key(&id)
    }
}

/// The values one lowering interned, for its programs to hold.
#[derive(Clone, Default)]
pub struct Kept {
    pub values: Vec<Arc<dyn Any + Send + Sync>>,
    /// The bytes they hold (a value several programs hold counts in each).
    pub bytes: usize,
}

/// A lowering that runs: what it interned, and its answers to the user keys it asked for (`user_key_once`).
#[derive(Default)]
struct Running {
    kept: Kept,
    keys: Vec<(Asked, Arc<Interned<UserKey>>)>,
}

leader_tls::leader_tls! {
    thread_local! {
        /// The running lowering; `None` outside one.
        static KEPT: RefCell<Option<Running>> = const { RefCell::new(None) };
    }
}

fn keep<T: Send + Sync>(held: &Arc<Interned<T>>, bytes: usize) {
    KEPT.with(|k| {
        let mut k = k.borrow_mut();
        let Some(Running { kept: k, .. }) = k.as_mut() else { return };
        if !k.values.iter().any(|v| core::ptr::addr_eq(Arc::as_ptr(v), Arc::as_ptr(held))) {
            k.values.push(held.clone()); // alloc: Program
            k.bytes += bytes;
        }
    });
}

/// The running lowering's one answer to request `asked`: its first, `made` when it is this one (always, outside a lowering).
pub(super) fn user_key_once(asked: Asked, made: impl FnOnce() -> Arc<Interned<UserKey>>) -> Arc<Interned<UserKey>> {
    let first = KEPT.with(|k| k.borrow().as_ref()?.keys.iter().find(|(a, _)| *a == asked).map(|(_, key)| key.clone()));
    first.unwrap_or_else(|| {
        let key = made();
        KEPT.with(|k| {
            if let Some(k) = k.borrow_mut().as_mut() {
                k.keys.push((asked, key.clone())); // alloc: Cold
            }
        });
        key
    })
}

/// One lowering's collection. A lowering inside another (a function its constants fold runs) has its own; one that ends
/// early lets its values go.
pub struct Keeping(Option<Running>);

impl Keeping {
    pub fn start() -> Keeping {
        Keeping(KEPT.with(|k| k.borrow_mut().replace(Running::default())))
    }

    pub fn finish(self) -> Kept {
        KEPT.with(|k| k.borrow_mut().take()).unwrap_or_default().kept
    }
}

impl Drop for Keeping {
    fn drop(&mut self) {
        let outer = self.0.take();
        let mine = KEPT.with(|k| core::mem::replace(&mut *k.borrow_mut(), outer));
        drop(mine);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    static NUMBERS: Table<u64> = Table::new();

    /// A value is in its table exactly while something holds it: a lowering's `Kept` (what its programs carry) does, a
    /// lowering that ends early and an intern outside one do not.
    #[test]
    fn a_value_leaves_its_table_with_its_last_holder() {
        let id = NUMBERS.intern(1, 1, 0).id();
        assert!(!NUMBERS.holds(id), "outside a lowering nothing keeps it");
        let l = Keeping::start();
        for _ in 0..3 {
            NUMBERS.intern(2, 2, 100);
        }
        let inner = Keeping::start();
        NUMBERS.intern(3, 3, 0);
        assert!(NUMBERS.holds(3));
        drop(inner);
        assert!(!NUMBERS.holds(3) && NUMBERS.holds(2), "an inner lowering's own, gone with it");
        let kept = l.finish();
        assert_eq!(kept.values.len(), 1, "one per distinct value");
        assert!(kept.bytes > 100);
        let program = kept.clone();
        drop(kept);
        assert_eq!(std::thread::spawn(|| NUMBERS.get(2).map(|v| **v)).join().unwrap(), Some(2), "any thread resolves it");
        drop(program);
        assert!(!NUMBERS.holds(2) && NUMBERS.get(2).is_none());
    }

    /// A stream of distinct values, each held by its own program, leaves the table as large as the programs that live.
    #[test]
    fn a_stream_of_distinct_values_leaves_only_what_is_held() {
        static STREAM: Table<u64> = Table::new();
        let mut programs = std::collections::VecDeque::new(); // alloc: Cold
        for n in 0..10_000 {
            let l = Keeping::start();
            STREAM.intern(n, n, 0);
            programs.push_back(l.finish());
            programs.drain(..programs.len().saturating_sub(64));
        }
        assert_eq!(STREAM.0.read().unwrap().len(), 64);
    }
}
