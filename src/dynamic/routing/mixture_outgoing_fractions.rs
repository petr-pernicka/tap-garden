use crate::network::{Network, NodeIndex};
use get_size2::GetSize;
use std::cmp::Ordering;
use std::ops::Range;

#[derive(GetSize)]
pub struct MixtureOutgoingFractions {
    destinations: usize,
    time_steps: usize,
    mof_nodes: Vec<MofNode>,
    used_nodes: Range<NodeIndex>,
}

impl MixtureOutgoingFractions {
    pub fn new(network: &Network, used_nodes: Range<NodeIndex>, time_steps: usize) -> Self {
        debug_assert!(used_nodes.end <= network.nodes().len());

        let mut mof_nodes = Vec::with_capacity(used_nodes.len());

        let destinations = network.zones().len();
        for n in used_nodes.clone() {
            let num_outgoing_links = network.outgoing_links(n).len();

            mof_nodes.push(MofNode {
                num_outgoing_links,
                destinations,
                time_steps,
                piecewise_constants: vec![vec![]; destinations],
                pool: VectorPool::new(num_outgoing_links),
            });
        }

        Self {
            destinations,
            time_steps,
            mof_nodes,
            used_nodes,
        }
    }

    pub fn set_fractions(&mut self, n: usize, tn: usize, d: usize, fractions: &[f64]) {
        debug_assert!(self.used_nodes.contains(&n));
        let n = n - self.used_nodes.start;

        debug_assert!(tn < self.time_steps);
        debug_assert!(d < self.destinations);
        debug_assert!(fractions.iter().all(|x| (0.0..=1.).contains(x)));
        debug_assert!((fractions.iter().sum::<f64>() - 1.0).abs() < 1e-8);

        self.mof_nodes[n].set_fractions(tn, d, fractions);
    }

    pub fn get_fractions(&self, n: usize, tn: usize, d: usize) -> &[f64] {
        debug_assert!(self.used_nodes.contains(&n));
        let n = n - self.used_nodes.start;

        debug_assert!(tn < self.time_steps);
        debug_assert!(d < self.destinations);

        self.mof_nodes[n].get_fractions(tn, d)
    }

    pub fn destinations(&self) -> usize {
        self.destinations
    }

    pub fn print_diagnostics(&self) {
        println!("-------------------------------");
        println!(
            "Using nodes {:?} for a total of {}",
            self.used_nodes,
            self.used_nodes.len()
        );
        println!("Total size: {} kB", self.get_size() / 1024);
        println!("Piecewise constant functions:");
        println!(
            "\tAverage length: {:.2}",
            self.mof_nodes
                .iter()
                .map(|x| x.piecewise_constants.iter().map(|y| y.len()).sum::<usize>())
                .sum::<usize>() as f64
                / (self.destinations * self.mof_nodes.len()) as f64
        );
        println!(
            "\tMax length: {}",
            self.mof_nodes
                .iter()
                .map(|x| x.piecewise_constants.iter().map(|y| y.len()).max().unwrap())
                .max()
                .unwrap()
        );
        println!(
            "\tTotal size: {} kB",
            self.mof_nodes
                .iter()
                .map(|x| x.piecewise_constants.get_size())
                .sum::<usize>()
                / 1024
        );
        println!(
            "\tOverhead of vectors: {} kB",
            (self.mof_nodes.len() * size_of::<Vec<Vec<(usize, usize)>>>()
                + self.mof_nodes.len() * self.destinations * size_of::<Vec<(usize, usize)>>())
                / 1024
        );
        println!("Vector pools:");
        println!(
            "\tAverage length (in vectors): {:.2}",
            self.mof_nodes
                .iter()
                .map(|x| x.pool.pool_indices.len())
                .sum::<usize>() as f64
                / self.mof_nodes.len() as f64
        );
        println!(
            "\tMax length (in vectors): {}",
            self.mof_nodes
                .iter()
                .map(|x| x.pool.pool_indices.len())
                .max()
                .unwrap()
        );
        println!(
            "\tTotal size: {} kB",
            self.mof_nodes
                .iter()
                .map(|x| x.pool.get_size())
                .sum::<usize>()
                / 1024
        );
        println!("-------------------------------");
    }
}

/// This struct retains the compressed mixture fractions for a single node. The
/// uncompressed number of values is `time_steps * destinations * num_outgoing_links`.
/// The compression interprets the values as a `time_steps x destinations` **grid** of
/// **vectors**, each of length `num_outgoing_links`. The compression consists of 2 phases.
///
/// # Phase 1
/// We observe that many of the vectors has a 1 at some index and the rest are 0s. These
/// are called singletons. A singleton can be represented by a single integer - index of
/// the 1 in the vector. Furthermore, non-singleton vectors may have duplicates in the
/// grid.
///
/// Phase 1 compresses such that it replaces each vector with signed integer:
/// - if the vector is a singleton with 1 at index `i`, it is replaced by `i`,
/// - if the vector is not a singleton, we check if it is in a map
///   *non-singleton vector -> j*:
///     - if yes, the vector is replaced by `-(j + 1)`,
///     - if not, the vector is added to the map with new `j`.
///
/// The `j`s start from 0 and are incremented with each not-yet-encountered non-singleton
/// vector. The phase ends with creating the pool of unique non-singleton vectors from the
/// map - `j`s serve as indices into the pool. Values `i >= 0` in the grid now represent
/// singletons while values `j < 0` represent non-singletons.
///
/// Both the pool and the integer grid are stored in row-major order to further decrease
/// memory consumption.
///
/// # Phase 2
/// We now observe that there are long sequences of constant values across many time steps
/// in the grid
#[derive(GetSize)]
pub struct MofNode {
    num_outgoing_links: usize,
    destinations: usize,
    time_steps: usize,
    // Pair (index into pool, lowest time for which this index holds)
    piecewise_constants: Vec<Vec<(usize, usize)>>, // TODO preallocate and after DUE, shrink
    pool: VectorPool,
}

impl MofNode {
    fn set_fractions(&mut self, tn: usize, d: usize, fractions: &[f64]) {
        debug_assert!(self.piecewise_constants.len() == self.destinations);
        debug_assert!(match self.piecewise_constants[d].last() {
            None => tn + 1 == self.time_steps,
            Some(&(_, last_tn)) => tn + 1 == last_tn,
        });

        let index_in_pool = self.pool.find_or_insert(fractions);
        let piecewise_constant = &mut self.piecewise_constants[d];

        match piecewise_constant.last_mut() {
            Some((value, start)) if *value == index_in_pool => {
                // Same pool vector as the previous step: extend the constant part backwards.
                *start = tn;
            }
            _ => {
                // First step, or a different vector: start a new constant part.
                piecewise_constant.push((index_in_pool, tn));
            }
        }

        // Each time curve must have last.1 equal to 0 after all fractions are set.
    }

    fn get_fractions(&self, tn: usize, d: usize) -> &[f64] {
        let piecewise_constant = &self.piecewise_constants[d];
        let index = piecewise_constant.iter().find(|(_, t)| *t <= tn).unwrap().0;
        self.pool.get_vector(index)
    }
}

#[derive(GetSize)]
pub struct VectorPool {
    vecs_len: usize,
    pool: Vec<f64>,
    pool_indices: Vec<usize>,
}

impl VectorPool {
    pub fn new(vecs_len: usize) -> VectorPool {
        debug_assert!(vecs_len > 0);

        Self {
            vecs_len,
            pool: vec![],
            pool_indices: vec![],
        }
    }

    pub fn get_vector(&self, i: usize) -> &[f64] {
        &self.pool[i * self.vecs_len..(i + 1) * self.vecs_len]
    }

    pub fn find_or_insert(&mut self, v: &[f64]) -> usize {
        match self
            .pool_indices
            .binary_search_by(|&i| VectorPool::cmp_vec(self.get_vector(i), v))
        {
            Ok(i) => self.pool_indices[i],
            Err(pos) => {
                let i = self.pool.len() / self.vecs_len;
                self.pool.extend_from_slice(v);
                self.pool_indices.insert(pos, i);
                i
            }
        }
    }

    fn cmp_vec(this: &[f64], other: &[f64]) -> Ordering {
        debug_assert_eq!(this.len(), other.len());

        for i in 0..this.len() {
            if this[i] < other[i] {
                return Ordering::Less;
            }
            if this[i] > other[i] {
                return Ordering::Greater;
            }
        }

        Ordering::Equal
    }
}
