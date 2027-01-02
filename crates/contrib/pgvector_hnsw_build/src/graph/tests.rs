use super::*;
use types_hnsw::Kind;

// C HnswUpdateConnection writes items[i].closer through pointers its candidate list shares with the array: the flags it
// computes, those of the new candidate included, must stand in the array afterwards instead of stale ones.

fn support() -> HnswSupport {
    let distance = pgvector::funcs::fc_l2_squared_distance::<f32>;
    HnswSupport {
        procinfo: types_fmgr::FmgrInfo::new(distance, 1, 2, true, false),
        normprocinfo: None,
        collation: 0,
        kind: Kind::Vector,
    }
}

fn graph_1d(xs: &[f32]) -> Graph {
    let owner = mcx::MemoryContext::new_bump("test");
    let mut graph = Graph::new(usize::MAX);
    graph.grow().unwrap();
    for &x in xs {
        let mut b = pgvector::vec::VecBuilder::<f32>::new(owner.mcx(), 1).unwrap();
        b.set(0, x);
        let element = Element::new(0, &b.image(), &ItemPointerData::invalid()).unwrap();
        graph.put(graph.take().unwrap(), element);
    }
    graph
}

fn candidate(element: u32, distance: f32, closer: bool) -> Candidate {
    Candidate {
        element,
        distance,
        closer,
    }
}

fn linked(graph: &Graph, items: [Candidate; 2], new: Candidate) -> Vec<(u32, bool)> {
    let mut neighbors = Neighbors {
        items: items.into(),
        closer_set: false,
    };
    update_connection(graph, &mut support(), &mut neighbors, new, 2).unwrap();
    assert!(neighbors.closer_set);
    neighbors
        .items
        .iter()
        .map(|n| (n.element, n.closer))
        .collect()
}

#[test]
fn each_search_meets_an_element_once() {
    let mut v = Visited {
        met: vec![7],
        search: u32::MAX - 1,
    };
    for elems in [1, 1, 3, 3] {
        v.begin(elems).unwrap();
        assert_eq!([v.insert(0), v.insert(0)], [true, false]);
    }
    assert!(v.insert(2));
}

// The owner is at 0. Selection keeps 0 and the new 2, closer to the owner than to 0; what is left over, 1, gives
// its place to the new one.
#[test]
fn a_new_neighbor_takes_the_place_of_the_pruned_one() {
    let graph = graph_1d(&[1.0, 1.1, -1.05]);
    let items = [candidate(0, 1.0, false), candidate(1, 1.21, false)];
    let flags = linked(&graph, items, candidate(2, 1.1025, false));
    assert_eq!(flags, [(0, true), (2, true)]);
}

// 1 and 2 are both closer to 0 than to the owner: 1 stays as the nearer one, with its flag found.
#[test]
fn a_pruned_new_neighbor_leaves_the_flags_found() {
    let graph = graph_1d(&[1.0, 1.1, 1.2]);
    let items = [candidate(0, 1.0, true), candidate(1, 1.21, true)];
    let flags = linked(&graph, items, candidate(2, 1.44, false));
    assert_eq!(flags, [(0, true), (1, false)]);
}

const ROWS: u32 = 2000;

/// Elements a search does not find in a graph of `ROWS` rows that `threads` have inserted, `value` naming each row's.
fn missed(threads: u32, value: fn(u32) -> u32) -> usize {
    let shared = RwLock::new(Graph::new(usize::MAX));
    pgsync::thread::scope(|s| {
        for t in 0..threads {
            let shared = &shared;
            s.spawn(move || {
                let owner = mcx::MemoryContext::new_bump("test");
                let mut inserter = Inserter::new(support(), 8, 32);
                for row in (t..ROWS).step_by(threads as usize) {
                    let mut b = pgvector::vec::VecBuilder::<f32>::new(owner.mcx(), 1).unwrap();
                    b.set(0, value(row) as f32);
                    let image = b.image();
                    let tid = ItemPointerData::new(row, 1);
                    let e = loop {
                        if let Some(e) = read(shared).take() {
                            break e;
                        }
                        write(shared).grow().unwrap();
                    };
                    let level = (row % 16 == 0) as u8 + (row % 256 == 0) as u8;
                    let graph = read(shared);
                    graph.put(e, Element::new(level, &image, &tid).unwrap());
                    inserter.insert(&graph, e).unwrap();
                }
            });
        }
    });
    let graph = read(&shared);
    let head = lock(&graph.head).clone();
    let rows: usize = head
        .iter()
        .map(|&e| read(&graph.elem(e).links).heaptids_len as usize)
        .sum();
    assert_eq!(rows, ROWS as usize);
    let entry = graph.entry_point().unwrap();
    let highest = head.iter().map(|&e| graph.elem(e).level).max();
    assert_eq!(Some(graph.elem(entry).level), highest);
    let mut search = Inserter::new(support(), 8, 32);
    let lost = head.iter().filter(|&&e| {
        let q = graph.elem(e).value.datum();
        let mut ep = Vec::from([(entry, f64::MAX)]);
        for lc in (0..=graph.elem(entry).level as i32).rev() {
            let ef = if lc == 0 { 64 } else { 1 };
            ep = search.search_layer(&graph, q, &ep, ef, lc).unwrap();
        }
        ep.iter().all(|&(_, d)| d != 0.0)
    });
    lost.count()
}

// Every row is a reachable element or its duplicate's. Ascending values leave two clusters.
#[test]
fn threads_share_one_graph() {
    let lost = missed(4, |row| row * 388 % 999);
    assert!(lost < ROWS as usize / 40, "{lost} elements nobody reaches");
}
