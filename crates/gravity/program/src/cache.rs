use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
use std::sync::Arc;

use crate::program::{ContentKey, Program};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Handle(pub u64);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Generation(pub u32);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct PlanKey {
    pub handle: Handle,
    pub generation: Generation,
}

impl PlanKey {
    /// The handle bit of a content park key (exec `park_key`: the program's content and its recipes' salt); a generic
    /// plan's key never carries it (exec glue `plan_key`).
    pub const CONTENT: u64 = 1 << 63;

    /// D3253: a content park key, whose parked Node any admission of that content may take (its recipes hold nothing of
    /// the admitting statement); else a plan key, whose Node only the admission that built it may take (`Entry::acquire`).
    pub const fn is_content(&self) -> bool {
        self.handle.0 & Self::CONTENT != 0
    }

    /// D3865 L5: the generation word's bit of an identity key: the plan key of a CURRENT-OF-eligible cursor's statement
    /// served over its identity copy (exec entry `current_of`), filed apart from the plain program of the same statement.
    /// The handle stays the plan's, so an invalidation by handle drops both. A plan key's generation keeps 23 bits (exec
    /// glue `plan_key`).
    pub const IDENTITY: u32 = 1 << 23;

    /// D3865 L5: this plan key's identity key.
    pub const fn identity(self) -> PlanKey {
        PlanKey { handle: self.handle, generation: Generation(self.generation.0 | Self::IDENTITY) }
    }

    /// D3865 L5: an identity key (`identity`); never a content key.
    pub const fn is_identity(&self) -> bool {
        !self.is_content() && self.generation.0 & Self::IDENTITY != 0
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CacheStats {
    pub l1_hits: u64,
    pub l2_hits: u64,
    pub misses: u64,
    pub evictions: u64,
}

struct L2Entry {
    program: Arc<Program>,
    last_use: u64,
    /// D2948: the code bytes `l2_bytes` counted when the entry was filed: a tier-0 program's code grows when it is promoted
    /// (`Code::bytes`), and subtracting its later size at eviction underflowed the count (a debug panic; in a release build
    /// a near-2^64 `l2_bytes`, after which every filing evicted the whole L2).
    bytes: usize,
}

pub struct ProgramCache {
    l1: HashMap<PlanKey, Arc<Program>>,
    l2: HashMap<ContentKey, L2Entry>,
    clock: u64,
    l2_bytes: usize,
    budget_bytes: usize,
    max_entries: usize,
    stats: CacheStats,
}

impl ProgramCache {
    /// D3620: the tables grow with their filings (up to `max_entries`): a backend level that files one program holds one
    /// entry's table, not `max_entries`' (every level of a deep SQL-function recursion builds its own cache).
    pub fn new(budget_bytes: usize, max_entries: usize) -> ProgramCache {
        ProgramCache { l1: HashMap::new(), l2: HashMap::new(), clock: 0, l2_bytes: 0, budget_bytes, max_entries, stats: CacheStats::default() }
    }

    pub fn l1(&mut self, key: PlanKey) -> Option<Arc<Program>> {
        let hit = self.l1.get(&key).cloned();
        if hit.is_some() {
            self.stats.l1_hits += 1;
        }
        hit
    }

    pub fn l2(&mut self, key: ContentKey) -> Option<Arc<Program>> {
        self.clock += 1;
        match self.l2.get_mut(&key) {
            Some(e) => {
                e.last_use = self.clock;
                self.stats.l2_hits += 1;
                Some(e.program.clone())
            }
            None => {
                self.stats.misses += 1;
                None
            }
        }
    }

    pub fn insert(&mut self, plan: Option<PlanKey>, program: Arc<Program>) {
        if let Some(k) = plan {
            self.l1.insert(k, program.clone());
        }
        let content = program.key;
        if let Some(e) = self.l2.get_mut(&content) {
            e.last_use = self.clock;
            return;
        }
        let bytes = program.code_bytes();
        while !self.l2.is_empty() && (self.l2.len() >= self.max_entries || self.l2_bytes + bytes > self.budget_bytes) {
            self.evict_one();
        }
        self.clock += 1;
        self.l2_bytes += bytes;
        self.l2.insert(content, L2Entry { program, last_use: self.clock, bytes });
    }

    /// File `program` under a front key (`Program::front_key`): a later `l2(front)` returns it. The
    /// entry is an L2 entry like any other (budget, eviction, `reset`).
    pub fn install(&mut self, front: ContentKey, program: Arc<Program>) {
        let bytes = program.code_bytes();
        while !self.l2.is_empty() && (self.l2.len() >= self.max_entries || self.l2_bytes + bytes > self.budget_bytes) {
            self.evict_one();
        }
        self.clock += 1;
        if let Some(old) = self.l2.insert(front, L2Entry { program, last_use: self.clock, bytes }) {
            self.l2_bytes -= old.bytes;
        }
        self.l2_bytes += bytes;
    }

    fn evict_one(&mut self) {
        let victim = self.l2.iter().min_by_key(|(_, e)| e.last_use).map(|(k, _)| *k);
        if let Some(k) = victim {
            let e = self.l2.remove(&k).expect("victim present");
            self.l2_bytes -= e.bytes;
            self.stats.evictions += 1;
        }
    }

    pub fn drop_for(&mut self, handle: Handle) -> usize {
        let before = self.l1.len();
        self.l1.retain(|k, _| k.handle != handle);
        before - self.l1.len()
    }

    pub fn reset(&mut self) {
        self.l1.clear();
        self.l2.clear();
        self.l2_bytes = 0;
    }

    pub fn stats(&self) -> CacheStats {
        self.stats
    }

    pub fn l1_len(&self) -> usize {
        self.l1.len()
    }

    pub fn l2_len(&self) -> usize {
        self.l2.len()
    }

    pub fn l2_bytes(&self) -> usize {
        self.l2_bytes
    }
}

/// Bytes of what the server's program caches hold now, the process-wide tier's and every backend's own (`Held`).
static HELD: AtomicUsize = AtomicUsize::new(0);

/// `HELD` now.
pub fn held_bytes() -> usize {
    HELD.load(Relaxed)
}

/// What one cached value holds, on `HELD` from the first cache that files it (`hold`) to its last drop, whichever cache
/// or statement holds it last.
#[derive(Default)]
pub struct Held(AtomicUsize);

impl Held {
    /// Counts `bytes`, once.
    pub fn hold(&self, bytes: usize) {
        if self.0.compare_exchange(0, bytes, Relaxed, Relaxed).is_ok() {
            HELD.fetch_add(bytes, Relaxed);
        }
    }

    /// The bytes counted (0: no cache filed it).
    pub fn bytes(&self) -> usize {
        self.0.load(Relaxed)
    }
}

impl Drop for Held {
    fn drop(&mut self) {
        HELD.fetch_sub(*self.0.get_mut(), Relaxed);
    }
}

/// The process-wide program tier (PROGCACHE, V4R-35): the values a
/// backend filed under a catalog-stamped graph key (exec admit.rs `shared_key`), shared read-only by every backend
/// thread behind its own `ProgramCache`. `SHARDS` shards under one LRU bounded by entries and bytes; a lookup takes
/// its shard's read lock and stamps the entry's use with one atomic store. Eviction drops the tier's `Arc` only: a
/// backend that took the value keeps it. Plan-shape keyed, never results.
pub struct SharedCache<V> {
    shards: Box<[pgsync::RwLock<HashMap<u128, SharedEntry<V>>>]>,
    clock: std::sync::atomic::AtomicU64,
    max_entries: usize,
    budget_bytes: AtomicUsize,
    /// The entries and their bytes over all shards.
    entries: AtomicUsize,
    used: AtomicUsize,
    hits: std::sync::atomic::AtomicU64,
    misses: std::sync::atomic::AtomicU64,
    inserts: std::sync::atomic::AtomicU64,
    evictions: std::sync::atomic::AtomicU64,
}

struct SharedEntry<V> {
    value: V,
    bytes: usize,
    last_use: std::sync::atomic::AtomicU64,
}

/// The tier's census (tests, the report line).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SharedStats {
    pub hits: u64,
    pub misses: u64,
    pub inserts: u64,
    pub evictions: u64,
    pub entries: usize,
    pub bytes: usize,
}

pub const SHARDS: usize = 16;
/// A value over this part of the budget is not filed: it would evict the shapes everyone else runs.
const LARGEST_PART: usize = 4;

impl<V: Clone> SharedCache<V> {
    /// `max_entries` / `budget_bytes` bound the whole tier.
    pub fn new(max_entries: usize, budget_bytes: usize) -> SharedCache<V> {
        use std::sync::atomic::AtomicU64;
        let shards = (0..SHARDS).map(|_| pgsync::RwLock::new(HashMap::new())).collect::<Vec<_>>().into_boxed_slice(); // alloc: Cold
        SharedCache { shards, clock: AtomicU64::new(0), max_entries, budget_bytes: AtomicUsize::new(budget_bytes), entries: AtomicUsize::new(0), used: AtomicUsize::new(0), hits: AtomicU64::new(0), misses: AtomicU64::new(0), inserts: AtomicU64::new(0), evictions: AtomicU64::new(0) }
    }

    fn shard(&self, key: u128) -> &pgsync::RwLock<HashMap<u128, SharedEntry<V>>> {
        let h = (key as u64) ^ ((key >> 64) as u64);
        &self.shards[gravity_abi::hash::phi_top(h, 4) as usize % SHARDS]
    }

    fn tick(&self) -> u64 {
        self.clock.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1
    }

    pub fn get(&self, key: u128) -> Option<V> {
        let s = self.shard(key).read().unwrap_or_else(|e| e.into_inner());
        match s.get(&key) {
            Some(e) => {
                e.last_use.store(self.tick(), Relaxed);
                self.hits.fetch_add(1, Relaxed);
                Some(e.value.clone())
            }
            None => {
                self.misses.fetch_add(1, Relaxed);
                None
            }
        }
    }

    /// The bytes the next filings keep the tier under.
    pub fn set_budget(&self, bytes: usize) {
        self.budget_bytes.store(bytes, Relaxed);
    }

    /// The bytes filed now.
    pub fn used(&self) -> usize {
        self.used.load(Relaxed)
    }

    /// Files `value` (`bytes` its footprint) under `key`: a key already filed keeps the first value (two backends that
    /// lowered one shape at once built equal programs) and returns it; else the value filed. A value over a
    /// `LARGEST_PART` of the budget is not filed.
    pub fn insert(&self, key: u128, value: V, bytes: usize) -> V {
        self.insert_filed(key, value, bytes).0
    }

    /// `insert`, and whether `value` itself was filed (false: the key's earlier value came back, or `value` is too large
    /// and came back unfiled).
    pub fn insert_filed(&self, key: u128, value: V, bytes: usize) -> (V, bool) {
        self.insert_over(key, value, bytes, |_| true)
    }

    /// `insert_filed`, where a value already filed is kept only while `live` holds of it (a stale one is replaced).
    pub fn insert_over(&self, key: u128, value: V, bytes: usize, live: impl Fn(&V) -> bool) -> (V, bool) {
        use std::sync::atomic::AtomicU64;
        let budget = self.budget_bytes.load(Relaxed);
        let stale = {
            let mut s = self.shard(key).write().unwrap_or_else(|e| e.into_inner());
            if let Some(e) = s.get(&key).filter(|e| live(&e.value)) {
                e.last_use.store(self.tick(), Relaxed);
                return (e.value.clone(), false);
            }
            let stale = self.unlink(&mut s, key);
            if bytes > budget / LARGEST_PART {
                return (value, false);
            }
            s.insert(key, SharedEntry { value: value.clone(), bytes, last_use: AtomicU64::new(self.tick()) }); // alloc: Program
            self.entries.fetch_add(1, Relaxed);
            self.used.fetch_add(bytes, Relaxed);
            stale
        };
        drop(stale);
        self.inserts.fetch_add(1, Relaxed);
        // bounded("the tier's entries: a pass takes one out, or finds none beside the new one")
        while self.entries.load(Relaxed) > self.max_entries || self.used() > budget {
            let Some(old) = self.oldest(key) else { break };
            drop(self.take(old));
        }
        (value, true)
    }

    /// The least recently used key over all shards but `keep`, each shard read alone.
    fn oldest(&self, keep: u128) -> Option<u128> {
        let mut old: Option<(u64, u128)> = None;
        for s in self.shards.iter() {
            let s = s.read().unwrap_or_else(|e| e.into_inner());
            let at = s.iter().filter(|(k, _)| **k != keep).map(|(k, e)| (e.last_use.load(Relaxed), *k)).min();
            old = old.into_iter().chain(at).min();
        }
        old.map(|o| o.1)
    }

    /// `key`'s entry out of its shard, for the caller to drop outside the shard's lock.
    fn take(&self, key: u128) -> Option<SharedEntry<V>> {
        self.unlink(&mut self.shard(key).write().unwrap_or_else(|e| e.into_inner()), key)
    }

    fn unlink(&self, shard: &mut HashMap<u128, SharedEntry<V>>, key: u128) -> Option<SharedEntry<V>> {
        let e = shard.remove(&key)?;
        self.entries.fetch_sub(1, Relaxed);
        self.used.fetch_sub(e.bytes, Relaxed);
        self.evictions.fetch_add(1, Relaxed);
        Some(e)
    }

    /// Evicts the least recently used entries until `want` of their bytes went. The bytes that went.
    pub fn trim(&self, want: usize) -> usize {
        let mut all = Vec::new(); // alloc: Cold
        for s in self.shards.iter() {
            let s = s.read().unwrap_or_else(|e| e.into_inner());
            all.extend(s.iter().map(|(k, e)| (e.last_use.load(Relaxed), *k))); // alloc: Cold
        }
        all.sort_unstable();
        let mut gone = 0;
        for (_, k) in all {
            if gone >= want {
                break;
            }
            gone += self.take(k).map_or(0, |e| e.bytes);
        }
        gone
    }

    pub fn contains(&self, key: u128) -> bool {
        self.shard(key).read().unwrap_or_else(|e| e.into_inner()).contains_key(&key)
    }

    /// D4579: takes out every entry whose value `doomed` names (one that can never be served again: its database dropped,
    /// a relation it read superseded) and hands each to `gone` outside the shard's lock, where the tier's `Arc` drops. Per
    /// shard: ONE read pass collects up to `PASS` doomed keys, ONE write lock takes them (`doomed` asked again there),
    /// then their values drop; a shard with nothing doomed is only read. Without allocating: the pass's keys and values are
    /// on the stack. The caller sizes `PASS` to a shard's share of the entry bound (the program tier: SHARED_ENTRIES /
    /// SHARDS), so a shard takes about one pass, O(entries) `doomed` calls; one over `PASS` takes one more per full one. The
    /// entries taken.
    pub fn remove_where<const PASS: usize>(&self, doomed: impl Fn(&V) -> bool, mut gone: impl FnMut(V)) -> usize {
        let mut n = 0;
        for s in self.shards.iter() {
            // bounded("a shard's doomed entries, PASS per pass: a pass that finds fewer, or takes none, ends the shard")
            loop {
                let mut keys = [0u128; PASS];
                let mut found = 0;
                {
                    let r = s.read().unwrap_or_else(|e| e.into_inner());
                    // bounded("a shard's entries, read once per pass")
                    for (k, e) in r.iter() {
                        if doomed(&e.value) {
                            keys[found] = *k;
                            found += 1;
                            if found == PASS {
                                break;
                            }
                        }
                    }
                }
                if found == 0 {
                    break;
                }
                let mut taken: [Option<V>; PASS] = std::array::from_fn(|_| None);
                let mut took = 0;
                {
                    let mut w = s.write().unwrap_or_else(|e| e.into_inner());
                    // bounded("the pass's keys, at most PASS")
                    for (k, slot) in keys[..found].iter().zip(taken.iter_mut()) {
                        if w.get(k).is_some_and(|e| doomed(&e.value)) {
                            *slot = self.unlink(&mut w, *k).map(|e| e.value);
                            took += 1;
                        }
                    }
                }
                // bounded("the pass's values, at most PASS")
                for v in taken.into_iter().flatten() {
                    n += 1;
                    gone(v);
                }
                if found < PASS || took == 0 {
                    break;
                }
            }
        }
        n
    }

    pub fn reset(&self) {
        for s in self.shards.iter() {
            let mut s = s.write().unwrap_or_else(|e| e.into_inner());
            self.entries.fetch_sub(s.len(), Relaxed);
            self.used.fetch_sub(s.values().map(|e| e.bytes).sum(), Relaxed);
            s.clear();
        }
    }

    pub fn stats(&self) -> SharedStats {
        SharedStats { hits: self.hits.load(Relaxed), misses: self.misses.load(Relaxed), inserts: self.inserts.load(Relaxed), evictions: self.evictions.load(Relaxed), entries: self.entries.load(Relaxed), bytes: self.used() }
    }
}
