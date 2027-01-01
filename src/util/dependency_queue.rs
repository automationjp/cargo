//! A graph-like structure used to represent a set of dependencies and in what
//! order they should be built.
//!
//! This structure is used to store the dependency graph and dynamically update
//! it to figure out when a dependency should be built.
//!
//! Dependencies in this queue are represented as a (node, edge) pair. This is
//! used to model nodes which produce multiple outputs at different times but
//! some nodes may only require one of the outputs and can start before the
//! whole node is finished.

use std::cmp::Ordering;
use std::collections::BinaryHeap;
use std::collections::hash_map::Entry;
use std::hash::Hash;
use std::num::NonZeroUsize;

use cargo_util::collections::{HashMap, HashSet};

/// Each output is completed once, even if several nodes wait for it.
#[derive(Debug)]
struct Dependents<N> {
    /// Hold a lone consumer here until a distinct second one arrives.
    single: Option<N>,
    nodes: HashSet<N>,
    finished: bool,
}

impl<N> Dependents<N> {
    fn new() -> Self {
        Self {
            single: None,
            nodes: HashSet::default(),
            finished: false,
        }
    }

    fn iter(&self) -> impl Iterator<Item = &N> {
        self.single.iter().chain(&self.nodes)
    }
}

impl<N: Hash + Eq + Clone> Dependents<N> {
    fn insert(&mut self, node: &N) -> bool {
        if self.nodes.is_empty() {
            if self.single.as_ref() == Some(node) {
                return false;
            }
            let Some(first) = self.single.take() else {
                self.single = Some(node.clone());
                return true;
            };
            self.nodes.insert(first);
        } else if self.nodes.contains(node) {
            // Inserting a duplicate can grow a full set and change the order
            // of completion notifications passed to the timings collector.
            return false;
        }
        self.nodes.insert(node.clone())
    }
}

/// A producer may be awaited for just one artifact. Store that output
/// inline and allocate a map only if another artifact is requested.
#[derive(Debug)]
struct Outputs<N, E> {
    first: E,
    dependents: Dependents<N>,
    others: HashMap<E, Dependents<N>>,
}

impl<N, E: Eq + Hash> Outputs<N, E> {
    fn entry(source: Entry<'_, N, Self>, edge: E) -> &mut Dependents<N> {
        match source {
            Entry::Vacant(slot) => {
                let outputs = slot.insert(Self {
                    first: edge,
                    dependents: Dependents::new(),
                    others: HashMap::default(),
                });
                &mut outputs.dependents
            }
            Entry::Occupied(slot) => {
                let outputs = slot.into_mut();
                if outputs.first == edge {
                    &mut outputs.dependents
                } else {
                    outputs.others.entry(edge).or_insert_with(Dependents::new)
                }
            }
        }
    }

    fn get_mut(&mut self, edge: &E) -> Option<&mut Dependents<N>> {
        if &self.first == edge {
            Some(&mut self.dependents)
        } else {
            self.others.get_mut(edge)
        }
    }

    fn values(&self) -> impl Iterator<Item = &Dependents<N>> {
        std::iter::once(&self.dependents).chain(self.others.values())
    }
}

/// A one-based position lets `Option<Rank>` represent an absent waiting
/// job without storing a separate discriminant per graph node.
type Rank = (usize, NonZeroUsize);

/// The position in the original map makes every rank unique, so even a tie
/// on priority never needs to compare the nodes themselves.
#[derive(Debug)]
struct Ready<N> {
    rank: Rank,
    node: N,
}

impl<N> PartialEq for Ready<N> {
    fn eq(&self, other: &Self) -> bool {
        self.rank == other.rank
    }
}

impl<N> Eq for Ready<N> {}

impl<N> PartialOrd for Ready<N> {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl<N> Ord for Ready<N> {
    fn cmp(&self, other: &Self) -> Ordering {
        self.rank.cmp(&other.rank)
    }
}

#[derive(Debug)]
pub struct DependencyQueue<N: Hash + Eq, E: Hash + Eq, V> {
    /// Number of outstanding outputs and the value for each queued node.
    dep_map: HashMap<N, (usize, V)>,

    /// The reverse map already tracks each distinct (producer, output, consumer)
    /// relationship, so consumers only need a count of outstanding outputs.
    reverse_dep_map: HashMap<N, Outputs<N, E>>,

    /// Distinct (producer, output, consumer) edges held in `reverse_dep_map`.
    edge_count: usize,

    /// Scheduling keys for nodes still waiting for their final dependency,
    /// addressed by the same stable indices as `costs`.
    waiting: Vec<Option<Rank>>,

    /// Ready nodes ordered by priority and then by their position in `dep_map`.
    ready: BinaryHeap<Ready<N>>,

    /// Stable indices for the priority graph, including nodes already dequeued.
    indices: HashMap<N, usize>,

    /// Expected cost of each node, in index order.
    costs: Vec<usize>,
}

impl<N: Hash + Eq, E: Hash + Eq, V> Default for DependencyQueue<N, E, V> {
    fn default() -> DependencyQueue<N, E, V> {
        DependencyQueue::new()
    }
}

impl<N: Hash + Eq, E: Hash + Eq, V> DependencyQueue<N, E, V> {
    /// Creates a new dependency queue with 0 packages.
    pub fn new() -> DependencyQueue<N, E, V> {
        DependencyQueue {
            dep_map: HashMap::default(),
            reverse_dep_map: HashMap::default(),
            edge_count: 0,
            waiting: Vec::new(),
            ready: BinaryHeap::new(),
            indices: HashMap::default(),
            costs: Vec::new(),
        }
    }
}

impl<N: Hash + Eq + Clone, E: Eq + Hash, V> DependencyQueue<N, E, V> {
    /// Adds a new node and its dependencies to this queue.
    ///
    /// The `key` specified is a new node in the dependency graph, and the node
    /// depend on all the dependencies iterated by `dependencies`. Each
    /// dependency is a node/edge pair, where edges can be thought of as
    /// productions from nodes (aka if it's just `()` it's just waiting for the
    /// node to finish).
    ///
    /// An optional `value` can also be associated with `key` which is reclaimed
    /// when the node is ready to go.
    ///
    /// The cost parameter can be used to hint at the relative cost of building
    /// this node. This implementation does not care about the units of this value, so
    /// the calling code is free to use whatever they'd like. In general, higher cost
    /// nodes are expected to take longer to build.
    pub fn queue(
        &mut self,
        key: N,
        value: V,
        dependencies: impl IntoIterator<Item = (N, E)>,
        cost: usize,
    ) {
        assert!(!self.dep_map.contains_key(&key));

        let mut remaining = 0;
        for (dep, edge) in dependencies {
            let dependents = Outputs::entry(self.reverse_dep_map.entry(dep), edge);
            if dependents.insert(&key) {
                remaining += 1;
            }
        }
        self.edge_count += remaining;
        self.dep_map.insert(key.clone(), (remaining, value));
        let index = *self.indices.entry(key).or_insert(self.costs.len());
        if index == self.costs.len() {
            self.costs.push(cost);
        } else {
            self.costs[index] = cost;
        }
    }

    /// All nodes have been added, calculate some internal metadata and prepare
    /// for `dequeue`.
    pub fn queue_finished(&mut self) {
        // With no edges, every job is ready and its priority is just
        // the doubled root cost. Collect in map order so ties follow
        // the same rule as in the traversal below.
        if self.edge_count == 0 {
            self.ready = self
                .dep_map
                .keys()
                .enumerate()
                .map(|(position, node)| {
                    let cost = self.costs[self.indices[node]];
                    Ready {
                        rank: (cost + cost, NonZeroUsize::new(position + 1).unwrap()),
                        node: node.clone(),
                    }
                })
                .collect();
            return;
        }

        // Use dense indices to share one traversal stack and one visit marker
        // per node instead of retaining the transitive closure of every node.
        // Keep one slice per producer in a shared allocation. Reserve for
        // every distinct edge, including producers with multiple outputs.
        // This is an upper bound if some producers were never queued.
        let mut ranges = vec![0..0; self.costs.len()];
        let mut dependents = Vec::with_capacity(self.edge_count);
        for (key, edges) in &self.reverse_dep_map {
            if let Some(&index) = self.indices.get(key) {
                let start = dependents.len();
                dependents.extend(
                    edges
                        .values()
                        .flat_map(Dependents::iter)
                        .map(|dep| self.indices[dep]),
                );
                ranges[index] = start..dependents.len();
            }
        }
        let mut visited = vec![usize::MAX; self.costs.len()];
        let mut stack = Vec::new();
        let mut ready = Vec::new();
        self.waiting.clear();
        // Capture the tie-breaker once, before any nodes are removed. The
        // previous max_by_key scan chose the last equally ranked node.
        for (position, (node, (remaining, _))) in self.dep_map.iter().enumerate() {
            // Preserve the root's extra weight. Count every dependent once
            // even if several paths or artifact types lead to it.
            let root = self.indices[node];
            let mut priority = self.costs[root];
            visited[root] = root;
            stack.push(root);
            let mut single_path = true;
            while let Some(index) = stack.pop() {
                priority += self.costs[index];
                let children = &dependents[ranges[index].clone()];
                // Until the first branch, all remaining work is reachable
                // through one consumer. Reuse its rank if already computed,
                // removing its extra root weight (even in wrapping builds).
                // After a branch, reachable sets can overlap.
                single_path &= children.len() == 1;
                if single_path && let Some(&Some((rank, _))) = self.waiting.get(children[0]) {
                    priority += rank.wrapping_sub(self.costs[children[0]]);
                    break;
                }
                for &next in children {
                    assert!(next != root, "cycle in DependencyQueue");
                    if visited[next] != root {
                        visited[next] = root;
                        stack.push(next);
                    }
                }
            }
            let rank = (priority, NonZeroUsize::new(position + 1).unwrap());
            if *remaining == 0 {
                ready.push(Ready {
                    rank,
                    node: node.clone(),
                });
            } else {
                if self.waiting.is_empty() {
                    self.waiting.resize(self.costs.len(), None);
                }
                self.waiting[root] = Some(rank);
            }
        }
        // Heapify the initial jobs in linear time. Later completions arrive
        // individually and only require a push.
        self.ready = ready.into();
    }

    /// Dequeues a package that is ready to be built.
    ///
    /// A package is ready to be built when it has 0 un-built dependencies. If
    /// `None` is returned then no packages are ready to be built.
    pub fn dequeue(&mut self) -> Option<(N, V, usize)> {
        let Ready {
            rank: (priority, _),
            node,
        } = self.ready.pop()?;
        let (_, data) = self.dep_map.remove(&node).unwrap();
        Some((node, data, priority))
    }

    /// Returns `true` if there are remaining packages to be built.
    pub fn is_empty(&self) -> bool {
        self.dep_map.is_empty()
    }

    /// Number of jobs that can be dequeued without another completion.
    pub(crate) fn ready_len(&self) -> usize {
        self.ready.len()
    }

    /// Returns the number of remaining packages to be built.
    pub fn len(&self) -> usize {
        self.dep_map.len()
    }

    /// Indicate that something has finished.
    ///
    /// Calling this function indicates that the `node` has produced `edge`. All
    /// remaining work items which only depend on this node/edge pair are now
    /// candidates to start their job.
    ///
    /// Returns the nodes that are now allowed to be dequeued as a result of
    /// finishing this node.
    pub fn finish(&mut self, node: &N, edge: &E) -> Vec<&N> {
        self.finish_inner(node, edge, true)
    }

    /// Release jobs without collecting a list for the timings report.
    pub(crate) fn finish_untracked(&mut self, node: &N, edge: &E) {
        self.finish_inner(node, edge, false);
    }

    fn finish_inner(&mut self, node: &N, edge: &E, collect_unblocked: bool) -> Vec<&N> {
        let Some(dependents) = self
            .reverse_dep_map
            .get_mut(node)
            .and_then(|map| map.get_mut(edge))
        else {
            return Vec::new();
        };
        // A repeated notification must not consume another output's count.
        assert!(!dependents.finished, "dependency output finished twice");
        dependents.finished = true;
        let mut result = Vec::new();
        for dep in dependents.iter() {
            let remaining = &mut self.dep_map.get_mut(dep).unwrap().0;
            *remaining -= 1;
            if *remaining == 0 {
                // Before queue_finished there is no rank yet. That pass will
                // enqueue all nodes that are already ready.
                if let Some(rank) = self
                    .waiting
                    .get_mut(self.indices[dep])
                    .and_then(Option::take)
                {
                    self.ready.push(Ready {
                        rank,
                        node: dep.clone(),
                    });
                }
                if collect_unblocked {
                    result.push(dep);
                }
            }
        }
        result
    }
}

#[cfg(test)]
mod test {
    use super::DependencyQueue;

    #[test]
    fn deep_first_equal_cost() {
        let mut q = DependencyQueue::new();

        q.queue(1, (), vec![], 1);
        q.queue(2, (), vec![(1, ())], 1);
        q.queue(3, (), vec![], 1);
        q.queue(4, (), vec![(2, ()), (3, ())], 1);
        q.queue(5, (), vec![(4, ()), (3, ())], 1);
        q.queue_finished();

        assert_eq!(q.dequeue(), Some((1, (), 5)));
        assert_eq!(q.dequeue(), Some((3, (), 4)));
        assert_eq!(q.dequeue(), None);
        q.finish(&3, &());
        assert_eq!(q.dequeue(), None);
        q.finish(&1, &());
        assert_eq!(q.dequeue(), Some((2, (), 4)));
        assert_eq!(q.dequeue(), None);
        q.finish(&2, &());
        assert_eq!(q.dequeue(), Some((4, (), 3)));
        assert_eq!(q.dequeue(), None);
        q.finish(&4, &());
        assert_eq!(q.dequeue(), Some((5, (), 2)));
    }

    #[test]
    fn a_second_artifact_unblocks_a_higher_priority_job() {
        let mut q = DependencyQueue::new();
        q.queue(0, "lib", [], 20);
        q.queue(1, "check", [(0, "metadata")], 2);
        q.queue(2, "link", [(0, "metadata"), (0, "objects")], 4);
        q.queue(3, "other", [], 1);
        q.queue_finished();

        assert_eq!(q.dequeue(), Some((0, "lib", 46)));
        assert_eq!(q.finish(&0, &"metadata"), [&1]);
        assert_eq!(q.dequeue(), Some((1, "check", 4)));
        assert_eq!(q.finish(&0, &"objects"), [&2]);
        assert_eq!(q.dequeue(), Some((2, "link", 8)));
        assert_eq!(q.dequeue(), Some((3, "other", 2)));
        assert!(q.is_empty());
    }

    #[test]
    fn tied_priorities_keep_the_last_candidate_in_map_order() {
        let mut q = DependencyQueue::new();
        q.queue(0, (), [], 1);
        for node in 1..=32 {
            let dep = (node % 2 == 0).then_some((0, ()));
            q.queue(node, (), dep, 0);
        }
        // The old max_by_key scan picked the last equal candidate, regardless
        // of when each node became ready.
        let expected: Vec<_> = q.dep_map.keys().copied().filter(|&key| key != 0).collect();
        q.queue_finished();
        assert_eq!(q.dequeue(), Some((0, (), 2)));
        assert_eq!(q.finish(&0, &()).len(), 16);
        for key in expected.into_iter().rev() {
            assert_eq!(q.dequeue(), Some((key, (), 0)));
        }
        assert_eq!(q.dequeue(), None);
    }

    #[test]
    fn shared_descendants_are_counted_once_per_root() {
        let mut q = DependencyQueue::new();
        q.queue(0, (), [], 1);
        q.queue(1, (), [(0, ())], 2);
        q.queue(2, (), [(0, ())], 4);
        q.queue(3, (), [(1, ()), (2, ())], 8);
        q.queue_finished();
        assert_eq!(q.dequeue(), Some((0, (), 16)));
        q.finish(&0, &());
        assert_eq!(q.dequeue(), Some((2, (), 16)));
        assert_eq!(q.dequeue(), Some((1, (), 12)));
    }

    #[test]
    #[should_panic(expected = "cycle in DependencyQueue")]
    fn rejects_cycles() {
        let mut q = DependencyQueue::new();
        q.queue(0, (), [(1, ())], 1);
        q.queue(1, (), [(0, ())], 1);
        q.queue_finished();
    }

    #[test]
    fn repeated_edges_count_once_per_output_and_consumer() {
        #[derive(Hash, PartialEq, Eq)]
        struct Output(u8);

        let mut q = DependencyQueue::new();
        q.queue(0, (), [], 1);
        q.queue(1, (), [(0, Output(0)), (0, Output(0)), (0, Output(1))], 1);
        q.queue(2, (), [(0, Output(0)), (0, Output(0))], 1);
        q.queue_finished();
        assert_eq!(q.dequeue(), Some((0, (), 4)));
        assert!(q.finish(&0, &Output(2)).is_empty());
        assert_eq!(q.finish(&0, &Output(0)), [&2]);
        assert_eq!(q.dequeue(), Some((2, (), 2)));
        assert_eq!(q.dequeue(), None);
        assert_eq!(q.finish(&0, &Output(1)), [&1]);
        assert_eq!(q.dequeue(), Some((1, (), 2)));
        assert!(q.is_empty());
    }

    #[test]
    #[should_panic(expected = "dependency output finished twice")]
    fn repeated_completion_cannot_unblock_a_different_output() {
        let mut q = DependencyQueue::new();
        q.queue(0, (), [], 1);
        q.queue(1, (), [(0, "metadata"), (0, "objects")], 1);
        q.queue_finished();
        assert!(q.finish(&0, &"metadata").is_empty());
        q.finish(&0, &"metadata");
    }

    #[test]
    fn requeued_node_uses_the_updated_cost() {
        let mut q = DependencyQueue::new();
        q.queue(1, "first", [], 1);
        q.queue(2, "consumer", [(1, ())], 4);
        q.queue_finished();
        assert_eq!(q.dequeue(), Some((1, "first", 6)));

        q.queue(1, "retry", [], 5);
        q.queue_finished();
        assert_eq!(q.dequeue(), Some((1, "retry", 14)));
        assert_eq!(q.finish(&1, &()), [&2]);
        assert_eq!(q.dequeue(), Some((2, "consumer", 8)));
        assert!(q.is_empty());
    }

    #[test]
    fn disjoint_producers_do_not_share_dependents() {
        let mut q = DependencyQueue::new();
        q.queue(0, (), [], 2);
        q.queue(1, (), [], 3);
        for node in 2..=33 {
            q.queue(node, (), [(0, "metadata"), (0, "objects")], 1);
        }
        q.queue(34, (), [(1, "objects")], 5);
        q.queue_finished();

        assert_eq!(q.dequeue(), Some((0, (), 36)));
        assert_eq!(q.dequeue(), Some((1, (), 11)));
        assert!(q.finish(&0, &"metadata").is_empty());
        assert_eq!(q.finish(&1, &"objects"), [&34]);
        assert_eq!(q.dequeue(), Some((34, (), 10)));
        assert_eq!(q.finish(&0, &"objects").len(), 32);
        for _ in 0..32 {
            assert_eq!(q.dequeue().unwrap().2, 2);
        }
        assert!(q.is_empty());
    }

    #[test]
    fn ready_order_does_not_require_ordered_nodes() {
        #[derive(Debug, Clone, Hash, PartialEq, Eq)]
        struct Key(u8);

        let mut q = DependencyQueue::new();
        q.queue(Key(1), (), [], 4);
        q.queue(Key(2), (), [], 1);
        q.queue(Key(3), (), [(Key(1), ())], 2);
        q.queue_finished();
        assert_eq!(q.dequeue(), Some((Key(1), (), 10)));
        q.finish(&Key(1), &());
        assert_eq!(q.dequeue(), Some((Key(3), (), 4)));
        assert_eq!(q.dequeue(), Some((Key(2), (), 2)));
        assert!(q.is_empty());
    }

    #[test]
    fn repeated_direct_edges_preserve_completion_order() {
        fn unblocked(repeat: bool) -> Vec<usize> {
            let mut q = DependencyQueue::new();
            for i in 1..=7 {
                let extra = (repeat && i == 7).then_some((0, ()));
                q.queue(i, (), [(0, ())].into_iter().chain(extra), 1);
            }
            q.queue_finished();
            q.finish(&0, &()).into_iter().copied().collect()
        }
        assert_eq!(unblocked(true), unblocked(false));
    }

    #[test]
    fn additional_outputs_after_early_completion_are_distinct() {
        let mut q = DependencyQueue::new();
        q.queue(1, "check", [(0, "metadata")], 1);
        assert_eq!(q.finish(&0, &"metadata"), [&1]);
        q.queue(2, "link", [(0, "objects"), (0, "symbols")], 3);
        q.queue(3, "debug", [(0, "symbols")], 2);
        q.queue_finished();

        assert!(q.finish(&0, &"unknown").is_empty());
        assert_eq!(q.finish(&0, &"symbols"), [&3]);
        assert_eq!(q.dequeue(), Some((3, "debug", 4)));
        assert_eq!(q.finish(&0, &"objects"), [&2]);
        assert_eq!(q.dequeue(), Some((2, "link", 6)));
        assert_eq!(q.dequeue(), Some((1, "check", 2)));
        assert!(q.is_empty());
    }

    #[test]
    fn a_second_consumer_promotes_the_first_without_duplicating_it() {
        let mut q = DependencyQueue::new();
        q.queue(0, (), [], 4);
        q.queue(1, (), [(0, ()), (0, ())], 1);
        q.queue(2, (), [(0, ()), (0, ())], 2);
        q.queue_finished();
        assert_eq!(q.dequeue(), Some((0, (), 11)));
        let mut ready = q.finish(&0, &());
        ready.sort_unstable();
        assert_eq!(ready, [&1, &2]);
        assert_eq!(q.dequeue(), Some((2, (), 4)));
        assert_eq!(q.dequeue(), Some((1, (), 2)));
        assert!(q.is_empty());
    }

    #[test]
    fn a_new_job_after_ranking_has_no_stale_rank() {
        let mut q = DependencyQueue::new();
        q.queue(0, "first", [], 4);
        q.queue(1, "second", [(0, ())], 2);
        q.queue_finished();
        assert_eq!(q.dequeue(), Some((0, "first", 10)));
        assert_eq!(q.finish(&0, &()), [&1]);
        assert_eq!(q.dequeue(), Some((1, "second", 4)));

        q.queue(1, "retry", [(3, ())], 5);
        q.queue(2, "new", [(4, ())], 3);
        assert_eq!(q.finish(&3, &()), [&1]);
        assert_eq!(q.finish(&4, &()), [&2]);
        assert_eq!(q.dequeue(), None);
        q.queue_finished();
        assert_eq!(q.dequeue(), Some((1, "retry", 10)));
        assert_eq!(q.dequeue(), Some((2, "new", 6)));
        assert!(q.is_empty());
    }

    #[test]
    fn graph_capacity_counts_distinct_edges_even_after_completion() {
        let mut q = DependencyQueue::new();
        q.queue(0, (), [], 1);
        q.queue(1, (), [(0, 0), (0, 0), (0, 1)], 1);
        q.queue(2, (), [(0, 1)], 1);
        assert_eq!(q.edge_count, 3);
        assert!(q.finish(&0, &0).is_empty());
        q.queue_finished();
        assert_eq!(q.dequeue(), Some((0, (), 4)));
        q.queue(0, (), [], 2);
        q.queue_finished();
        assert_eq!(q.edge_count, 3);
        assert_eq!(q.dequeue(), Some((0, (), 6)));
        assert_eq!(q.finish(&0, &1).len(), 2);
    }

    #[test]
    fn single_consumer_chains_keep_their_own_cost_above_a_diamond() {
        let mut q = DependencyQueue::new();
        for i in 0..128 {
            q.queue(i, (), (i > 0).then(|| (i - 1, ())), i);
        }
        q.queue(128, (), [(127, ())], 10);
        q.queue(129, (), [(127, ())], 20);
        q.queue(130, (), [(128, ()), (129, ())], 40);
        q.queue_finished();

        for i in 0..128 {
            let priority = i + (i..128).sum::<usize>() + 70;
            assert_eq!(q.dequeue(), Some((i, (), priority)));
            q.finish(&i, &());
        }
        assert_eq!(q.dequeue(), Some((129, (), 80)));
        assert_eq!(q.dequeue(), Some((128, (), 60)));
    }

    #[test]
    fn untracked_completion_only_releases_jobs_with_all_outputs() {
        let mut q = DependencyQueue::new();
        q.queue(0, (), [], 3);
        q.queue(1, (), [(0, "metadata")], 1);
        q.queue(2, (), [(0, "metadata"), (0, "objects")], 4);
        q.queue_finished();
        assert_eq!(q.dequeue(), Some((0, (), 11)));

        q.finish_untracked(&0, &"unknown");
        q.finish_untracked(&0, &"metadata");
        assert_eq!(q.dequeue(), Some((1, (), 2)));
        assert_eq!(q.dequeue(), None);
        assert_eq!(q.finish(&0, &"objects"), [&2]);
        assert_eq!(q.dequeue(), Some((2, (), 8)));
        assert!(q.is_empty());
    }

    #[test]
    fn independent_jobs_keep_ties_and_can_gain_a_consumer() {
        let mut q = DependencyQueue::new();
        q.queue_finished();
        assert_eq!(q.dequeue(), None);
        for key in 0..16 {
            q.queue(key, (), [], 3);
        }
        let mut order: Vec<_> = q.dep_map.keys().copied().collect();
        q.queue_finished();
        while order.len() > 1 {
            assert_eq!(q.dequeue(), Some((order.pop().unwrap(), (), 6)));
        }

        let producer = order[0];
        q.queue(16, (), [(producer, ())], 7);
        q.queue_finished();
        assert_eq!(q.dequeue(), Some((producer, (), 13)));
        assert_eq!(q.dequeue(), None);
        assert_eq!(q.finish(&producer, &()), [&16]);
        assert_eq!(q.dequeue(), Some((16, (), 14)));
        assert!(q.is_empty());
    }

    #[test]
    fn ready_count_tracks_only_immediately_available_jobs() {
        let mut q = DependencyQueue::new();
        q.queue(0, (), [], 1);
        q.queue(1, (), [(0, "metadata")], 1);
        q.queue(2, (), [(0, "metadata"), (0, "objects")], 1);
        assert_eq!(q.ready_len(), 0);
        q.queue_finished();
        assert_eq!(q.ready_len(), 1);
        q.dequeue().unwrap();
        assert_eq!(q.ready_len(), 0);
        q.finish_untracked(&0, &"metadata");
        assert_eq!(q.ready_len(), 1);
        assert_eq!(q.finish(&0, &"objects"), [&2]);
        assert_eq!(q.ready_len(), 2);
        q.dequeue().unwrap();
        assert_eq!(q.ready_len(), 1);
        q.dequeue().unwrap();
        assert_eq!(q.ready_len(), 0);
        assert!(q.is_empty());
    }

    #[test]
    fn sort_by_highest_cost() {
        let mut q = DependencyQueue::new();

        q.queue(1, (), vec![], 1);
        q.queue(2, (), vec![(1, ())], 1);
        q.queue(3, (), vec![], 4);
        q.queue(4, (), vec![(2, ()), (3, ())], 1);
        q.queue_finished();

        assert_eq!(q.dequeue(), Some((3, (), 9)));
        assert_eq!(q.dequeue(), Some((1, (), 4)));
        assert_eq!(q.dequeue(), None);
        q.finish(&3, &());
        assert_eq!(q.dequeue(), None);
        q.finish(&1, &());
        assert_eq!(q.dequeue(), Some((2, (), 3)));
        assert_eq!(q.dequeue(), None);
        q.finish(&2, &());
        assert_eq!(q.dequeue(), Some((4, (), 2)));
        assert_eq!(q.dequeue(), None);
        q.finish(&4, &());
        assert_eq!(q.dequeue(), None);
    }
}
