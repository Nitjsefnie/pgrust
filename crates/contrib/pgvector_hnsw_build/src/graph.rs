//! The graph of a build in memory. Participants of a parallel build share it: an element is complete before another can
//! reach it, and what changes afterwards stands behind the element's lock.

mod visited;

use datum::Datum;
use pgsync::atomic::{AtomicU64, AtomicUsize, Ordering::Relaxed};
use pgsync::{lock, Mutex, OnceLock, RwLock, RwLockReadGuard, RwLockWriteGuard};
use pgvector_hnsw::layout::{INVALID_BLOCK, INVALID_OFFSET};
use pgvector_hnsw::utils::{furthest_first, get_distance, nearest_first};
use types_core::BlockNumber;
use types_error::PgResult;
use types_hnsw::{hnsw_get_layer_m, HnswSupport, HNSW_HEAPTIDS};
use types_tuple::itemptr::ItemPointerData;

use visited::Visited;

const MEMORY: &str = "Hnsw build graph context";

pub fn read<T>(l: &RwLock<T>) -> RwLockReadGuard<'_, T> {
    l.read().unwrap_or_else(|e| e.into_inner())
}

pub fn write<T>(l: &RwLock<T>) -> RwLockWriteGuard<'_, T> {
    l.write().unwrap_or_else(|e| e.into_inner())
}

#[derive(Clone, Copy)]
pub struct Candidate {
    pub element: u32,
    pub distance: f32,
    pub closer: bool,
}

#[derive(Default)]
pub struct Neighbors {
    pub items: Vec<Candidate>,
    pub closer_set: bool,
}

/// What others change in an element.
pub struct Links {
    pub heaptids: [ItemPointerData; HNSW_HEAPTIDS],
    pub heaptids_len: u8,
    /// From the element's highest layer down to layer 0.
    pub layers: Vec<Neighbors>,
}

/// A value, aligned for the distance functions.
pub struct Value {
    words: Vec<u64>,
    size: usize,
}

impl Value {
    pub fn new(image: &[u8]) -> PgResult<Value> {
        let mut words = mcx::std_vec_with_capacity(MEMORY, image.len().div_ceil(8))?;
        words.extend(image.chunks(8).map(|c| {
            let mut word = [0; 8];
            word[..c.len()].copy_from_slice(c);
            u64::from_ne_bytes(word)
        }));
        Ok(Value {
            words,
            size: image.len(),
        })
    }

    pub fn bytes(&self) -> &[u8] {
        // SAFETY: the words hold `size` bytes.
        unsafe { core::slice::from_raw_parts(self.words.as_ptr().cast(), self.size) }
    }

    fn datum(&self) -> Datum {
        Datum::from_usize(self.words.as_ptr() as usize)
    }
}

pub struct Element {
    pub level: u8,
    pub value: Value,
    pub links: RwLock<Links>,
    /// Where the element and its neighbors stand in the index, set by the flush.
    pub at: (BlockNumber, u16),
    pub neighbors_at: (BlockNumber, u16),
}

impl Element {
    pub fn new(level: u8, image: &[u8], heaptid: &ItemPointerData) -> PgResult<Element> {
        let mut heaptids = [ItemPointerData::invalid(); HNSW_HEAPTIDS];
        heaptids[0] = *heaptid;
        let mut layers = mcx::std_vec_with_capacity(MEMORY, level as usize + 1)?;
        layers.extend((0..=level).map(|_| Neighbors::default()));
        Ok(Element {
            level,
            value: Value::new(image)?,
            links: RwLock::new(Links {
                heaptids,
                heaptids_len: 1,
                layers,
            }),
            at: (INVALID_BLOCK, INVALID_OFFSET),
            neighbors_at: (INVALID_BLOCK, INVALID_OFFSET),
        })
    }

    /// C counts the same parts by what its allocator gives.
    pub fn memory(level: u8, m: i32, image: &[u8]) -> usize {
        let neighbors: usize = (0..=level as i32)
            .map(|lc| hnsw_get_layer_m(m, lc) as usize * size_of::<Candidate>() + 16)
            .sum();
        size_of::<OnceLock<Element>>() + neighbors + image.len()
    }

    pub fn layer(&self, lc: i32) -> usize {
        (self.level as i32 - lc) as usize
    }
}

/// C's flushLock is the lock around it: inserting reads it, flushing and growing write it.
#[derive(Default)]
pub struct Graph {
    /// Duplicates stay here, but only elements in `head` are reachable.
    elems: Vec<OnceLock<Element>>,
    taken: AtomicUsize,
    /// The oldest first; C prepends, so the flush walks it from the end.
    pub head: Mutex<Vec<u32>>,
    /// Held while inserting. C's entryWaitLock lets a waiting writer go first, as this lock does itself.
    entry: RwLock<Option<u32>>,
    pub memory_used: AtomicUsize,
    pub memory_total: usize,
    pub flushed: bool,
    pub indtuples: AtomicU64,
}

impl Graph {
    pub fn new(memory_total: usize) -> Graph {
        Graph {
            memory_total,
            ..Graph::default()
        }
    }

    pub fn elem(&self, e: u32) -> &Element {
        self.elems[e as usize]
            .get()
            .expect("an element reached before it is complete")
    }

    pub fn elem_mut(&mut self, e: u32) -> &mut Element {
        self.elems[e as usize]
            .get_mut()
            .expect("an element reached before it is complete")
    }

    pub fn entry_point(&self) -> Option<u32> {
        *read(&self.entry)
    }

    /// The number of a new element; None when the graph has to grow first.
    pub fn take(&self) -> Option<u32> {
        let more = |n| (n < self.elems.len()).then_some(n + 1);
        self.taken
            .fetch_update(Relaxed, Relaxed, more)
            .ok()
            .map(|n| n as u32)
    }

    pub fn grow(&mut self) -> PgResult<()> {
        if *self.taken.get_mut() == self.elems.len() {
            let more = self.elems.len() / 4 + 1024;
            mcx::std_vec_reserve(MEMORY, &mut self.elems, more)?;
            self.elems.extend((0..more).map(|_| OnceLock::new()));
        }
        Ok(())
    }

    pub fn put(&self, e: u32, element: Element) {
        assert!(
            self.elems[e as usize].set(element).is_ok(),
            "an element's number taken twice"
        );
    }

    /// Frees the elements once they are written.
    pub fn clear(&mut self) {
        *self = Graph {
            flushed: true,
            memory_total: self.memory_total,
            indtuples: AtomicU64::new(*self.indtuples.get_mut()),
            ..Graph::default()
        };
    }
}

/// What a participant inserts with.
pub struct Inserter {
    pub support: HnswSupport,
    pub m: i32,
    pub ef_construction: i32,
    visited: Visited,
    unvisited: Vec<u32>,
}

impl Inserter {
    pub fn new(support: HnswSupport, m: i32, ef_construction: i32) -> Inserter {
        Inserter {
            support,
            m,
            ef_construction,
            visited: Visited::default(),
            unvisited: Vec::new(),
        }
    }

    /// InsertTupleInMemory + UpdateGraphInMemory.
    pub fn insert(&mut self, graph: &Graph, element: u32) -> PgResult<()> {
        let level = graph.elem(element).level;
        let higher = |entry: Option<u32>| entry.is_none_or(|e| level > graph.elem(e).level);
        let shared = read(&graph.entry);
        if !higher(*shared) {
            self.connect(graph, element, *shared)?;
            return Ok(());
        }
        // Nobody else inserts while the entry point is likely to change.
        drop(shared);
        let mut entry = write(&graph.entry);
        if self.connect(graph, element, *entry)? && higher(*entry) {
            *entry = Some(element);
        }
        Ok(())
    }

    /// Whether the element is in the graph now, and not a duplicate.
    fn connect(&mut self, graph: &Graph, element: u32, entry: Option<u32>) -> PgResult<bool> {
        if let Some(entry) = entry {
            self.find_neighbors(graph, element, entry)?;
        }
        if find_duplicate(graph, element) {
            return Ok(false);
        }
        lock(&graph.head).push(element);
        self.update_neighbors(graph, element)?;
        Ok(true)
    }

    /// HnswSearchLayer, in-memory form.
    fn search_layer(
        &mut self,
        graph: &Graph,
        q: Datum,
        ep: &[(u32, f64)],
        ef: i32,
        lc: i32,
    ) -> PgResult<Vec<(u32, f64)>> {
        self.visited.begin(graph.elems.len())?;
        let (mut c_heap, mut w_heap) = (nearest_first(), furthest_first());
        let mut wlen: i32 = 0;
        for &(e, d) in ep {
            self.visited.insert(e);
            c_heap.add((d, e));
            w_heap.add((d, e));
            wlen += 1;
        }

        while let Some((c_dist, c_elem)) = c_heap.remove_first() {
            let &(f_dist, _) = w_heap.first().expect("W nonempty");
            if c_dist > f_dist {
                break;
            }
            let c_elem = graph.elem(c_elem);
            self.unvisited.clear();
            for hc in &read(&c_elem.links).layers[c_elem.layer(lc)].items {
                if self.visited.insert(hc.element) {
                    self.unvisited.push(hc.element);
                }
            }
            for &e in &self.unvisited {
                let element = graph.elem(e);
                let always_add = wlen < ef;
                let &(f_dist, _) = w_heap.first().expect("W nonempty");
                let e_distance = get_distance(&mut self.support, q, element.value.datum())?;
                if !(e_distance < f_dist || always_add) || (element.level as i32) < lc {
                    continue;
                }
                c_heap.add((e_distance, e));
                w_heap.add((e_distance, e));
                wlen += 1;
                if wlen > ef {
                    w_heap.remove_first();
                }
            }
        }

        let mut w = mcx::std_vec_with_capacity(MEMORY, wlen.min(ef).max(0) as usize)?;
        while let Some((d, e)) = w_heap.remove_first() {
            w.push((e, d));
        }
        Ok(w)
    }

    /// HnswFindElementNeighbors, in-memory form.
    fn find_neighbors(&mut self, graph: &Graph, element: u32, entry: u32) -> PgResult<()> {
        let new = graph.elem(element);
        let entry_element = graph.elem(entry);
        let q = new.value.datum();
        let (level, entry_level) = (new.level as i32, entry_element.level as i32);
        let distance = get_distance(&mut self.support, q, entry_element.value.datum())?;
        let mut ep = Vec::from([(entry, distance)]);
        for lc in (level + 1..=entry_level).rev() {
            ep = self.search_layer(graph, q, &ep, 1, lc)?;
        }
        for lc in (0..=level.min(entry_level)).rev() {
            ep = self.search_layer(graph, q, &ep, self.ef_construction, lc)?;
            let mut found = mcx::std_vec_with_capacity(MEMORY, ep.len())?;
            found.extend(ep.iter().map(|&(element, distance)| Candidate {
                element,
                distance: distance as f32,
                closer: false,
            }));
            let lm = hnsw_get_layer_m(self.m, lc);
            let neighbors = &mut write(&new.links).layers[new.layer(lc)];
            let set = &mut neighbors.closer_set;
            (neighbors.items, _) =
                select_neighbors(graph, &mut self.support, &mut found, lm, set, None)?;
        }
        Ok(())
    }

    /// UpdateNeighborsInMemory.
    fn update_neighbors(&mut self, graph: &Graph, e: u32) -> PgResult<()> {
        let new = graph.elem(e);
        for lc in (0..=new.level as i32).rev() {
            let lm = hnsw_get_layer_m(self.m, lc);
            let items =
                mcx::std_vec_from_slice(MEMORY, &read(&new.links).layers[new.layer(lc)].items)?;
            for hc in items {
                let neighbor = graph.elem(hc.element);
                let new = Candidate {
                    element: e,
                    distance: hc.distance,
                    closer: false,
                };
                let links = &mut write(&neighbor.links).layers[neighbor.layer(lc)];
                update_connection(graph, &mut self.support, links, new, lm)?;
            }
        }
        Ok(())
    }
}

/// CheckElementCloser.
fn is_closer(
    graph: &Graph,
    support: &mut HnswSupport,
    e: &Candidate,
    r: &[Candidate],
) -> PgResult<bool> {
    let value = graph.elem(e.element).value.datum();
    for ri in r {
        let distance = get_distance(support, value, graph.elem(ri.element).value.datum())? as f32;
        if distance <= e.distance {
            return Ok(false);
        }
    }
    Ok(true)
}

/// SelectNeighbors: the neighbors kept of `c` and the one pruned, `new` being a new one's place in `c`. As in C, the
/// closer flags found go into `c`.
fn select_neighbors(
    graph: &Graph,
    support: &mut HnswSupport,
    c: &mut [Candidate],
    lm: i32,
    closer_set: &mut bool,
    new: Option<usize>,
) -> PgResult<(Vec<Candidate>, Option<Candidate>)> {
    let lm = lm as usize;
    if c.len() <= lm {
        return Ok((mcx::std_vec_from_slice(MEMORY, c)?, None));
    }

    let mut w = mcx::std_vec_with_capacity(MEMORY, c.len())?;
    w.extend(c.iter().copied().enumerate());
    if new.is_some() {
        w.sort_by(|(_, a), (_, b)| {
            b.distance
                .partial_cmp(&a.distance)
                // NaN (an overflowed distance) after every number: std's sort panics on an order that is not total
                .unwrap_or_else(|| b.distance.is_nan().cmp(&a.distance.is_nan()))
                // C compares addresses, which follow the allocator. The newest of equal vectors stays linked: it is the
                // one with room for a duplicate, and an index of the oldest ones takes three times the pages
                .then_with(|| a.element.cmp(&b.element))
        });
    }

    let must_calculate = !*closer_set;
    let mut r: Vec<Candidate> = mcx::std_vec_with_capacity(MEMORY, lm)?;
    let mut wd: Vec<Candidate> = mcx::std_vec_with_capacity(MEMORY, w.len())?;
    let mut added: Vec<Candidate> = Vec::new();
    let mut removed_any = false;
    while r.len() < lm {
        let Some((i, mut e)) = w.pop() else { break };
        if must_calculate {
            e.closer = is_closer(graph, support, &e, &r)?;
        } else if !added.is_empty() {
            if e.closer {
                e.closer = is_closer(graph, support, &e, &added)?;
                removed_any |= !e.closer;
            } else if removed_any {
                e.closer = is_closer(graph, support, &e, &r)?;
                if e.closer {
                    added.push(e);
                }
            }
        } else if new == Some(i) {
            e.closer = is_closer(graph, support, &e, &r)?;
            if e.closer {
                added.push(e);
            }
        }
        c[i].closer = e.closer;
        if e.closer {
            r.push(e)
        } else {
            wd.push(e)
        }
    }
    *closer_set = new.is_some();

    let kept = wd.len().min(lm - r.len());
    r.extend_from_slice(&wd[..kept]);
    let pruned = wd.get(kept).copied().or_else(|| w.first().map(|&(_, e)| e));
    Ok((r, pruned))
}

/// HnswUpdateConnection, in-memory form: links `new` into `neighbors`.
fn update_connection(
    graph: &Graph,
    support: &mut HnswSupport,
    neighbors: &mut Neighbors,
    new: Candidate,
    lm: i32,
) -> PgResult<()> {
    let Neighbors { items, closer_set } = neighbors;
    if items.len() < lm as usize {
        items.push(new);
        return Ok(());
    }
    let last = items.len();
    let mut c = mcx::std_vec_with_capacity(MEMORY, last + 1)?;
    c.extend_from_slice(items);
    c.push(new);
    let (_, pruned) = select_neighbors(graph, support, &mut c, lm, closer_set, Some(last))?;
    items.copy_from_slice(&c[..last]);
    if let Some(pruned) = pruned {
        if let Some(slot) = items.iter_mut().find(|i| i.element == pruned.element) {
            *slot = c[last];
        }
    }
    Ok(())
}

/// FindDuplicateInMemory + AddDuplicateInMemory.
fn find_duplicate(graph: &Graph, element: u32) -> bool {
    let new = graph.elem(element);
    let links = read(&new.links);
    for hc in &links.layers[new.layer(0)].items {
        let dup = graph.elem(hc.element);
        if new.value.bytes() != dup.value.bytes() {
            return false;
        }
        let mut dup = write(&dup.links);
        let n = dup.heaptids_len as usize;
        if n < HNSW_HEAPTIDS {
            dup.heaptids[n] = links.heaptids[0];
            dup.heaptids_len += 1;
            return true;
        }
    }
    false
}

#[cfg(test)]
mod tests;
