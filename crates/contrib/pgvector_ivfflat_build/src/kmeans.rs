//! ivfkmeans.c: the centers of the lists. Elkan's k-means (ICML 2003), which asks the distance function for the triangle
//! inequality: L2 distance itself for L2, and the angle for inner product and cosine distance (spherical k-means).

use datum::Datum;
use pgvector_hnsw::utils::get_distance;
use types_error::{PgError, PgResult, ERRCODE_PROGRAM_LIMIT_EXCEEDED};
use types_fmgr::function_call1_coll_in;
use types_hnsw::{HnswSupport, Kind};

/// Values of one size behind each other (VectorArray).
pub struct Values {
    words: Vec<u64>,
    stride: usize,
    /// Bytes of a value.
    size: usize,
    pub dim: usize,
}

impl Values {
    /// Room for `capacity` values, which are then added one by one.
    pub fn with_room(kind: Kind, dim: usize, capacity: usize) -> PgResult<Values> {
        let size = pgvector::kind::item_size(kind, dim);
        let stride = size.div_ceil(8);
        let words = mcx::std_vec_with_capacity("ivfflat build", capacity.saturating_mul(stride))?;
        Ok(Values {
            words,
            stride,
            size,
            dim,
        })
    }

    /// C's VECTOR_ARRAY_SIZE.
    pub fn bytes(kind: Kind, dim: usize, capacity: usize) -> usize {
        capacity
            .saturating_mul(pgvector::kind::item_size(kind, dim).next_multiple_of(8))
            .saturating_add(32)
    }

    pub fn len(&self) -> usize {
        self.words.len() / self.stride
    }

    pub fn is_empty(&self) -> bool {
        self.words.is_empty()
    }

    pub fn get(&self, i: usize) -> &[u8] {
        let words = &self.words[i * self.stride..][..self.stride];
        // SAFETY: the words of value `i`, of which `size` is at most all bytes.
        unsafe { core::slice::from_raw_parts(words.as_ptr().cast(), self.size) }
    }

    pub fn get_mut(&mut self, i: usize) -> &mut [u8] {
        let words = &mut self.words[i * self.stride..][..self.stride];
        // SAFETY: as in `get`, borrowed for writing.
        unsafe { core::slice::from_raw_parts_mut(words.as_mut_ptr().cast(), self.size) }
    }

    pub fn datum(&self, i: usize) -> Datum {
        Datum::from_usize(self.get(i).as_ptr() as usize)
    }

    /// Adds a value behind the others; the caller stays within the capacity.
    pub fn push(&mut self, value: &[u8]) -> PgResult<()> {
        debug_assert!(self.words.len() + self.stride <= self.words.capacity());
        let words = self.words.len() + self.stride;
        mcx::std_vec_resize("ivfflat build", &mut self.words, words, 0)?;
        self.set(self.len() - 1, value)
    }

    pub fn set(&mut self, i: usize, value: &[u8]) -> PgResult<()> {
        if value.len() != self.size {
            return Err(PgError::error("value of another size than its index holds").into());
        }
        self.get_mut(i).copy_from_slice(value);
        Ok(())
    }

    /// IvfflatNormVectors.
    pub fn normalize(&mut self, kind: Kind) -> PgResult<()> {
        let mut scratch = mcx::MemoryContext::new_wholesale("Ivfflat norm temporary context");
        for i in 0..self.len() {
            let value = pgvector::kind::normalize(kind, scratch.mcx(), self.get(i))?;
            self.set(i, &value)?;
            drop(value);
            scratch.reset();
        }
        Ok(())
    }
}

/// IvfflatCheckMemoryUsage.
pub fn check_memory(bytes: usize) -> PgResult<()> {
    let limit = init_small::globals::maintenance_work_mem();
    if bytes / 1024 > limit as usize {
        return Err(PgError::error(format!(
            "memory required is {} MB, maintenance_work_mem is {} MB",
            bytes / (1024 * 1024) + 1,
            limit / 1024
        ))
        .with_sqlstate(ERRCODE_PROGRAM_LIMIT_EXCEEDED)
        .into());
    }
    Ok(())
}

fn random() -> f64 {
    pg_prng::global_prng(|p| p.next_f64())
}

fn zeroed<T: Clone + Default>(n: usize) -> PgResult<Vec<T>> {
    mcx::std_vec_from_elem("ivfflat build", T::default(), n)
}

/// IvfflatKmeans: `lists` centers of the samples. `support` has the distance of k-means and, where the operator class
/// normalizes, the norm; `used` is the memory the build has taken already.
pub fn centers(
    support: &mut HnswSupport,
    samples: &Values,
    lists: usize,
    used: usize,
) -> PgResult<Values> {
    let kind = support.kind;
    let mut centers = Values::with_room(kind, samples.dim, lists)?;
    if samples.is_empty() {
        let mut x: Vec<f32> = zeroed(samples.dim)?;
        let mut value: Vec<u8> = zeroed(pgvector::kind::item_size(kind, samples.dim))?;
        for _ in 0..lists {
            x.fill_with(|| random() as f32);
            pgvector::kind::set_elements(kind, &x, &mut value);
            centers.push(&value)?;
        }
        if support.normprocinfo.is_some() {
            centers.normalize(kind)?;
        }
    } else {
        elkan(support, samples, &mut centers, lists, used)?;
    }
    check(kind, &centers)?;
    Ok(centers)
}

/// CheckElements. Its sibling CheckNorms is the build's, which has that function.
fn check(kind: Kind, centers: &Values) -> PgResult<()> {
    let mut x: Vec<f32> = zeroed(centers.dim)?;
    for i in 0..centers.len() {
        x.fill(0.0);
        pgvector::kind::add_to(kind, centers.get(i), &mut x)?;
        if x.iter().any(|x| x.is_nan()) {
            return Err(PgError::error("NaN detected. Please report a bug.").into());
        }
        if x.iter().any(|x| x.is_infinite()) {
            return Err(PgError::error("Infinite value detected. Please report a bug.").into());
        }
    }
    Ok(())
}

/// InitCenters, k-means++: each next center is a sample drawn with the weight of its squared distance to the nearest
/// center so far. Fills the distances of all samples to all centers.
fn first_centers(
    support: &mut HnswSupport,
    samples: &Values,
    centers: &mut Values,
    k: usize,
    lower: &mut [f32],
) -> PgResult<()> {
    let mut weight: Vec<f32> = mcx::std_vec_from_elem("ivfflat build", f32::MAX, samples.len())?;
    let first = pg_prng::global_prng(|p| p.next_u32()) as usize % samples.len();
    centers.push(samples.get(first))?;
    for i in 0..k {
        postgres_seams::check_for_interrupts::call()?;
        let mut sum = 0.0f64;
        for (j, weight) in weight.iter_mut().enumerate() {
            let distance = get_distance(support, samples.datum(j), centers.datum(i))?;
            lower[j * k + i] = distance as f32;
            let squared = distance * distance;
            if squared < *weight as f64 {
                *weight = squared as f32;
            }
            sum += *weight as f64;
        }
        if i + 1 == k {
            break;
        }
        let mut choice = sum * random();
        let last = samples.len() - 1;
        let next = weight[..last].iter().position(|w| {
            choice -= *w as f64;
            choice <= 0.0
        });
        centers.push(samples.get(next.unwrap_or(last)))?;
    }
    Ok(())
}

fn elkan(
    support: &mut HnswSupport,
    samples: &Values,
    centers: &mut Values,
    k: usize,
    used: usize,
) -> PgResult<()> {
    let (n, dim, kind) = (samples.len(), samples.dim, support.kind);
    let floats = [
        k.saturating_mul(dim),
        k,
        n,
        n.saturating_mul(k),
        n,
        k,
        k.saturating_mul(k),
        k,
    ];
    let total = floats.iter().fold(
        used.saturating_add(Values::bytes(kind, dim, k)),
        |sum, floats| sum.saturating_add(floats.saturating_mul(4)),
    );
    check_memory(total)?;

    let mut sums: Vec<f32> = zeroed(k * dim)?;
    let mut counts: Vec<u32> = zeroed(k)?;
    let mut nearest: Vec<u32> = zeroed(n)?;
    // Bounds of each sample's distance: below for every center, above for its nearest one.
    let mut lower: Vec<f32> = zeroed(n * k)?;
    let mut upper: Vec<f32> = zeroed(n)?;
    // Half of each center's distance to its nearest neighbour, and to each other center.
    let mut half_least: Vec<f32> = zeroed(k)?;
    let mut half: Vec<f32> = zeroed(k * k)?;
    let mut moved: Vec<f32> = zeroed(k)?;
    let mut value: Vec<u8> = zeroed(pgvector::kind::item_size(kind, dim))?;
    let mut new_centers = Values::with_room(kind, dim, k)?;
    for _ in 0..k {
        new_centers.push(&value)?;
    }

    first_centers(support, samples, centers, k, &mut lower)?;
    for (j, lower) in lower.chunks_exact(k).enumerate() {
        let mut least = f32::MAX;
        for (c, distance) in lower.iter().enumerate() {
            if *distance < least {
                (least, nearest[j]) = (*distance, c as u32);
            }
        }
        upper[j] = least;
    }

    for iteration in 0..500 {
        // Step 1.
        for a in 0..k {
            postgres_seams::check_for_interrupts::call()?;
            for b in a + 1..k {
                let distance =
                    (0.5 * get_distance(support, centers.datum(a), centers.datum(b))?) as f32;
                half[a * k + b] = distance;
                half[b * k + a] = distance;
            }
        }
        for (a, row) in half.chunks_exact(k).enumerate() {
            let others = row.iter().enumerate().filter(|(b, _)| *b != a);
            half_least[a] = others.fold(
                f32::MAX,
                |least, (_, d)| if *d < least { *d } else { least },
            );
        }

        // Steps 2 and 3: the samples that another center may have come closer to.
        let mut changes = 0;
        for j in 0..n {
            let mut c = nearest[j] as usize;
            if upper[j] <= half_least[c] {
                continue;
            }
            postgres_seams::check_for_interrupts::call()?;
            let lower = &mut lower[j * k..][..k];
            // The bound above is no exact distance once the centers have moved.
            let mut stale = iteration != 0;
            for other in 0..k {
                if other == c || upper[j] <= lower[other] || upper[j] <= half[c * k + other] {
                    continue;
                }
                if stale {
                    let distance =
                        get_distance(support, samples.datum(j), centers.datum(c))? as f32;
                    lower[c] = distance;
                    upper[j] = distance;
                    stale = false;
                }
                if upper[j] > lower[other] || upper[j] > half[c * k + other] {
                    let distance =
                        get_distance(support, samples.datum(j), centers.datum(other))? as f32;
                    lower[other] = distance;
                    if distance < upper[j] {
                        c = other;
                        upper[j] = distance;
                        changes += 1;
                    }
                }
            }
            nearest[j] = c as u32;
        }

        // Step 4: each new center is the mean of its samples.
        sums.fill(0.0);
        counts.fill(0);
        for (j, c) in nearest.iter().enumerate() {
            let c = *c as usize;
            pgvector::kind::add_to(kind, samples.get(j), &mut sums[c * dim..][..dim])?;
            counts[c] += 1;
        }
        for (c, x) in sums.chunks_exact_mut(dim).enumerate() {
            if counts[c] > 0 {
                let count = counts[c] as f32;
                x.iter_mut()
                    .for_each(|x| *x = x.clamp(f32::MIN, f32::MAX) / count);
            } else {
                x.fill_with(|| random() as f32);
            }
            pgvector::kind::set_elements(kind, x, new_centers.get_mut(c));
        }
        if let Some(norm) = &mut support.normprocinfo {
            new_centers.normalize(kind)?;
            let scratch = mcx::MemoryContext::new_wholesale("Ivfflat norm temporary context");
            for c in 0..k {
                let center = new_centers.datum(c);
                let of = function_call1_coll_in(norm, support.collation, scratch.mcx(), center)?;
                // The samples cancel each other out: the center stays where it was.
                if of.as_f64().is_nan() || of.as_f64() <= 0.0 {
                    new_centers.set(c, centers.get(c))?;
                }
            }
        }

        // Steps 5 to 7: the bounds follow the centers.
        for (c, moved) in moved.iter_mut().enumerate() {
            *moved = get_distance(support, centers.datum(c), new_centers.datum(c))? as f32;
        }
        for (j, lower) in lower.chunks_exact_mut(k).enumerate() {
            for (bound, moved) in lower.iter_mut().zip(&moved) {
                let less = *bound - *moved;
                *bound = if less < 0.0 { 0.0 } else { less };
            }
            upper[j] += moved[nearest[j] as usize];
        }
        for c in 0..k {
            value.copy_from_slice(new_centers.get(c));
            centers.set(c, &value)?;
        }
        if changes == 0 && iteration != 0 {
            break;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn support(kind: Kind) -> HnswSupport {
        let distance = match kind {
            Kind::Halfvec => pgvector::funcs::fc_l2_distance::<pgvector::vec::Half>,
            _ => pgvector::funcs::fc_l2_distance::<f32>,
        };
        HnswSupport {
            procinfo: types_fmgr::FmgrInfo::new(distance, 1, 2, true, false),
            normprocinfo: None,
            collation: 0,
            kind,
        }
    }

    fn values(kind: Kind, rows: &[[f32; 2]]) -> Values {
        let mut values = Values::with_room(kind, 2, rows.len()).unwrap();
        let mut value = vec![0; pgvector::kind::item_size(kind, 2)];
        for row in rows {
            pgvector::kind::set_elements(kind, row, &mut value);
            values.push(&value).unwrap();
        }
        values
    }

    // Three far groups: k-means++ starts in each, and each center ends as its group's mean.
    #[test]
    fn a_center_is_the_mean_of_its_group() {
        init_small::globals::set_maintenance_work_mem(65536);
        if !postgres_seams::check_for_interrupts::is_installed() {
            postgres_seams::check_for_interrupts::set(|| Ok(()));
        }
        // A server seeds it at its start; before that every draw is 0.
        pg_prng::global_prng(|p| *p = pg_prng::PgPrng::seeded(1));
        for kind in [Kind::Vector, Kind::Halfvec] {
            let middles = [[0.0, 0.0], [1000.0, 0.0], [0.0, 1000.0]];
            let rows: Vec<[f32; 2]> = (0..90)
                .map(|i| {
                    let (m, d) = (middles[i % 3], (i / 3 % 2) as f32 * 2.0 - 1.0);
                    [m[0] + d, m[1] - d]
                })
                .collect();
            let samples = values(kind, &rows);
            let centers = centers(&mut support(kind), &samples, 3, 0).unwrap();
            let mut got: Vec<[f32; 2]> = (0..3)
                .map(|i| {
                    let mut x = [0.0; 2];
                    pgvector::kind::add_to(kind, centers.get(i), &mut x).unwrap();
                    x
                })
                .collect();
            got.sort_by(|a, b| a.partial_cmp(b).unwrap());
            assert_eq!(got, [[0.0, 0.0], [0.0, 1000.0], [1000.0, 0.0]]);
        }
    }

    // Opposite directions have no mean: normalized, it would be NaN, and no row would find its list.
    #[test]
    fn a_center_without_a_direction_stays_a_sample() {
        init_small::globals::set_maintenance_work_mem(65536);
        if !postgres_seams::check_for_interrupts::is_installed() {
            postgres_seams::check_for_interrupts::set(|| Ok(()));
        }
        let mut support = support(Kind::Vector);
        support.normprocinfo = Some(types_fmgr::FmgrInfo::new(
            pgvector::funcs::fc_norm::<f32>,
            2,
            1,
            true,
            false,
        ));
        let samples = values(Kind::Vector, &[[1.0, 0.0], [-1.0, 0.0]]);
        let centers = centers(&mut support, &samples, 1, 0).unwrap();
        let mut x = [0.0; 2];
        pgvector::kind::add_to(Kind::Vector, centers.get(0), &mut x).unwrap();
        assert!(x == [1.0, 0.0] || x == [-1.0, 0.0], "{x:?}");
    }

    #[test]
    fn what_does_not_fit_is_refused() {
        init_small::globals::set_maintenance_work_mem(1024);
        assert!(check_memory(1024 * 1024 + 1023).is_ok());
        let refused = check_memory(1024 * 1024 + 1024).unwrap_err();
        assert!(
            refused
                .to_string()
                .contains("memory required is 2 MB, maintenance_work_mem is 1 MB"),
            "{refused}"
        );
    }
}
