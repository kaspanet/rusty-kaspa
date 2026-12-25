use std::collections::HashMap;
use std::hash::Hash as StdHash;
use std::ops::{AddAssign, Range};
use std::sync::Arc;

use kaspa_consensus_core::{BlueWorkType, KType};
use kaspa_core::debug;
use kaspa_database::prelude::StoreError;
use kaspa_hashes::Hash;
use kaspa_math::Uint192;
use num_traits::Zero;

use crate::model::services::reachability::{MTReachabilityService, ReachabilityService};
use crate::model::stores::headers::HeaderStoreReader;
use crate::model::stores::reachability::ReachabilityStoreReader;
use crate::processes::dagknight::umc_cascade_persistence::{
    ChainLeafEntry, Mergeset, UmcCascadeKey, UmcCascadePersistedState, UmcCascadeStore,
};
use crate::processes::dagknight::umc_voting::{CascadeResult, SignedWork, UmcVoter, UmcVotingContext};
use crate::processes::difficulty::calc_work;

// ============================================================================
// Bucketed Segment Tree
// ============================================================================

pub(super) const DEFAULT_INITIAL_CAPACITY: usize = 8;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Bucket {
    Positive,
    Negative,
}

/// Assigns non-negative scores to the positive bucket and negative scores to the negative bucket.
pub fn bucket_for_score<S: PartialOrd + Zero>(score: S) -> Bucket {
    if score >= S::zero() { Bucket::Positive } else { Bucket::Negative }
}

/// Public API for the appendable segment tree used by UMC cascade.
///
/// Runtime characteristics (where n is current tree size):
/// - `new`: O(1)
/// - `with_initial_capacity`: O(initial capacity)
/// - `bucket_for_score`: O(1)
/// - `append_leaf`: amortized O(log n) due to occasional growth and ancestor rebuild
/// - `prefix_add`: O(log n)
/// - `range_add`: O(log n)
/// - `has_positive_below_zero`: O(1)
/// - `has_negative_at_least_zero`: O(1)
/// - `extract_positive_below_zero`: O(1)
/// - `extract_negative_at_least_zero`: O(1)
/// - `flip_to_negative`: O(log n)
/// - `flip_to_positive`: O(log n)
/// - `score`: O(log n)
pub trait AppendableSegmentTreeApi<T, S = i64>
where
    S: Copy + PartialOrd + AddAssign + Zero,
{
    fn new() -> Self
    where
        Self: Sized,
    {
        Self::with_initial_capacity(DEFAULT_INITIAL_CAPACITY)
    }

    fn with_initial_capacity(initial_capacity: usize) -> Self
    where
        Self: Sized;

    /// Appends a leaf after all threshold crossings produced by earlier updates have been consumed.
    /// Implementations may reject an append while an unconsumed crossing remains.
    fn append_leaf(&mut self, leaf: T, initial_score: S);
    fn prefix_add(&mut self, prefix_length: usize, delta: S);
    fn range_add(&mut self, range: Range<usize>, delta: S);

    fn has_positive_below_zero(&self) -> bool;
    fn has_negative_at_least_zero(&self) -> bool;

    fn extract_positive_below_zero(&self) -> Option<T>;
    fn extract_negative_at_least_zero(&self) -> Option<T>;

    fn flip_to_negative(&mut self, leaf: T);
    fn flip_to_positive(&mut self, leaf: T);

    fn score(&mut self, leaf: T) -> S;

    /// Returns all leaves in left-to-right (position) order.
    fn leaves(&self) -> Vec<T>;
}

type LeafPosition = usize;
type NodeIndex = usize;

const ROOT_NODE: NodeIndex = 1;

/// Node relationships in the tree's one-based heap layout.
fn left_child(node: NodeIndex) -> NodeIndex {
    node * 2
}

fn right_child(node: NodeIndex) -> NodeIndex {
    node * 2 + 1
}

fn parent(node: NodeIndex) -> NodeIndex {
    debug_assert!(node > ROOT_NODE, "root node has no parent");
    node / 2
}

/// Half-open ranges that only touch at a boundary are disjoint.
fn ranges_are_disjoint(first: &Range<LeafPosition>, second: &Range<LeafPosition>) -> bool {
    first.end <= second.start || second.end <= first.start
}

/// Returns whether `outer` contains every position in `inner`.
fn range_fully_contains(outer: &Range<LeafPosition>, inner: &Range<LeafPosition>) -> bool {
    outer.start <= inner.start && inner.end <= outer.end
}

/// Splits a non-leaf range into its two contiguous child ranges.
fn split_range(range: &Range<LeafPosition>) -> (Range<LeafPosition>, Range<LeafPosition>) {
    debug_assert!(range.len() > 1, "cannot split a leaf range");
    let midpoint = range.start + range.len() / 2;
    (range.start..midpoint, midpoint..range.end)
}

#[derive(Clone, Copy, Debug)]
struct ScoreCandidate<T, S> {
    score: S,
    leaf: T,
}

#[derive(Clone, Debug)]
struct BucketExtrema<T, S> {
    min_positive: Option<ScoreCandidate<T, S>>,
    max_negative: Option<ScoreCandidate<T, S>>,
    pending_delta: S,
}

impl<T, S> BucketExtrema<T, S>
where
    T: Copy,
    S: Copy + PartialOrd + AddAssign + Zero,
{
    fn empty() -> Self {
        Self { min_positive: None, max_negative: None, pending_delta: S::zero() }
    }

    fn create_leaf_with_score(leaf: T, score: S) -> Self {
        let candidate = Some(ScoreCandidate { score, leaf });
        match bucket_for_score(score) {
            Bucket::Positive => Self { min_positive: candidate, max_negative: None, pending_delta: S::zero() },
            Bucket::Negative => Self { min_positive: None, max_negative: candidate, pending_delta: S::zero() },
        }
    }

    fn merge(left_child: &Self, right_child: &Self) -> Self {
        Self {
            min_positive: minimum_candidate(left_child.min_positive, right_child.min_positive),
            max_negative: maximum_candidate(left_child.max_negative, right_child.max_negative),
            pending_delta: S::zero(),
        }
    }

    fn apply_delta(&mut self, delta: S) {
        if let Some(candidate) = self.min_positive.as_mut() {
            candidate.score += delta;
        }
        if let Some(candidate) = self.max_negative.as_mut() {
            candidate.score += delta;
        }
        self.pending_delta += delta;
    }
}

fn minimum_candidate<T: Copy, S: Copy + PartialOrd>(
    left_candidate: Option<ScoreCandidate<T, S>>,
    right_candidate: Option<ScoreCandidate<T, S>>,
) -> Option<ScoreCandidate<T, S>> {
    match (left_candidate, right_candidate) {
        (Some(left_candidate), Some(right_candidate)) => {
            Some(if left_candidate.score <= right_candidate.score { left_candidate } else { right_candidate })
        }
        (candidate @ Some(_), None) | (None, candidate @ Some(_)) => candidate,
        (None, None) => None,
    }
}

fn maximum_candidate<T: Copy, S: Copy + PartialOrd>(
    left_candidate: Option<ScoreCandidate<T, S>>,
    right_candidate: Option<ScoreCandidate<T, S>>,
) -> Option<ScoreCandidate<T, S>> {
    match (left_candidate, right_candidate) {
        (Some(left_candidate), Some(right_candidate)) => {
            Some(if left_candidate.score >= right_candidate.score { left_candidate } else { right_candidate })
        }
        (candidate @ Some(_), None) | (None, candidate @ Some(_)) => candidate,
        (None, None) => None,
    }
}

/// Append-only segment tree keyed by a caller-defined leaf identifier.
///
/// Tracks extremal scores in two buckets:
/// positive bucket (minimum score) and negative bucket (maximum score).
///
/// The tree supports prefix range adds and extraction of threshold crossings:
/// - positive score dropping below 0
/// - negative score rising to at least 0
///
/// Invariant: callers must consume every crossing produced by prior updates before appending
/// another leaf. Consequently, all bucket memberships agree with their scores whenever growth
/// can occur.
pub struct AppendableSegmentTree<T, S = i64> {
    len: usize,
    leaf_capacity: usize,
    /// Stable logical positions, independent of the current heap layout in `nodes`.
    position_by_leaf: HashMap<T, LeafPosition>,
    nodes: Vec<BucketExtrema<T, S>>,
}

impl<T, S> AppendableSegmentTree<T, S>
where
    T: Copy + Eq + StdHash,
    S: Copy + PartialOrd + AddAssign + Zero,
{
    // ---------------------------------------------------------------------
    // Public API
    // ---------------------------------------------------------------------

    pub fn new() -> Self {
        Self::with_initial_capacity(DEFAULT_INITIAL_CAPACITY)
    }

    /// Creates an empty tree with room for at least `initial_capacity` leaves.
    /// The internal capacity is rounded up to the next power of two.
    pub fn with_initial_capacity(initial_capacity: usize) -> Self {
        assert!(initial_capacity > 0, "initial capacity must be positive");
        let leaf_capacity = initial_capacity.checked_next_power_of_two().expect("initial capacity is too large");
        let node_count = leaf_capacity.checked_mul(2).expect("initial capacity is too large");
        Self { len: 0, leaf_capacity, position_by_leaf: HashMap::new(), nodes: vec![BucketExtrema::empty(); node_count] }
    }

    /// Append a new leaf after every crossing produced by earlier updates has been consumed.
    /// The initial bucket is inferred from `initial_score`.
    pub fn append_leaf(&mut self, leaf: T, initial_score: S) {
        assert!(!self.position_by_leaf.contains_key(&leaf), "leaf already present");
        assert!(!self.has_unconsumed_crossings(), "consume all threshold crossings before appending a leaf");

        if self.len == self.leaf_capacity {
            self.grow();
        }

        let position = self.len;
        self.len += 1;
        self.position_by_leaf.insert(leaf, position);

        let node = self.leaf_node(position);
        self.nodes[node] = BucketExtrema::create_leaf_with_score(leaf, initial_score);
        self.recompute_ancestors_of(node);
    }

    pub fn prefix_add(&mut self, prefix_length: usize, delta: S) {
        self.range_add(0..prefix_length, delta);
    }

    /// Add `delta` to the half-open range of logical leaf positions.
    pub fn range_add(&mut self, update_range: Range<LeafPosition>, delta: S) {
        assert!(update_range.start <= update_range.end, "range start exceeds range end");
        assert!(update_range.end <= self.len, "range exceeds tree length");
        if update_range.is_empty() || delta.is_zero() {
            return;
        }
        self.add_to_range(ROOT_NODE, self.full_leaf_range(), &update_range, delta);
    }

    pub fn has_positive_below_zero(&self) -> bool {
        self.root().min_positive.is_some_and(|candidate| candidate.score < S::zero())
    }

    pub fn has_negative_at_least_zero(&self) -> bool {
        self.root().max_negative.is_some_and(|candidate| candidate.score >= S::zero())
    }

    pub fn extract_positive_below_zero(&self) -> Option<T> {
        self.root().min_positive.filter(|candidate| candidate.score < S::zero()).map(|candidate| candidate.leaf)
    }

    pub fn extract_negative_at_least_zero(&self) -> Option<T> {
        self.root().max_negative.filter(|candidate| candidate.score >= S::zero()).map(|candidate| candidate.leaf)
    }

    pub fn flip_to_negative(&mut self, leaf: T) {
        self.set_bucket(leaf, Bucket::Negative);
    }

    pub fn flip_to_positive(&mut self, leaf: T) {
        self.set_bucket(leaf, Bucket::Positive);
    }

    pub fn score(&mut self, leaf: T) -> S {
        let target_position = self.position_of(leaf);
        // The position identifies the physical leaf directly, but its score may not yet include
        // lazy deltas stored by ancestors. Descend from the root to propagate those deltas first.
        self.point_score(ROOT_NODE, self.full_leaf_range(), target_position)
    }

    /// Returns all leaves in left-to-right (position) order.
    pub fn leaves(&self) -> Vec<T> {
        (0..self.len)
            .map(|pos| {
                let leaf = &self.nodes[self.leaf_node(pos)];
                if let Some(candidate) = leaf.min_positive {
                    candidate.leaf
                } else {
                    leaf.max_negative.expect("occupied leaf must have a candidate").leaf
                }
            })
            .collect()
    }

    // ---------------------------------------------------------------------
    // Internal queries and bucket transitions
    // ---------------------------------------------------------------------

    fn has_unconsumed_crossings(&self) -> bool {
        self.has_positive_below_zero() || self.has_negative_at_least_zero()
    }

    fn point_score(&mut self, node: NodeIndex, node_range: Range<LeafPosition>, target_position: LeafPosition) -> S {
        if node_range.len() == 1 {
            debug_assert_eq!(node_range.start, target_position);
            debug_assert_eq!(node, self.leaf_node(target_position));
            self.bucketed_leaf_candidate_at(target_position).0.score
        } else {
            self.push_pending_delta(node);
            let (left_child_range, right_child_range) = split_range(&node_range);
            if left_child_range.contains(&target_position) {
                self.point_score(left_child(node), left_child_range, target_position)
            } else {
                self.point_score(right_child(node), right_child_range, target_position)
            }
        }
    }

    fn set_bucket(&mut self, leaf: T, new_bucket: Bucket) {
        let target_position = self.position_of(leaf);
        self.set_bucket_at_position(ROOT_NODE, self.full_leaf_range(), target_position, new_bucket);
    }

    fn set_bucket_at_position(
        &mut self,
        node: NodeIndex,
        node_range: Range<LeafPosition>,
        target_position: LeafPosition,
        new_bucket: Bucket,
    ) {
        if node_range.len() == 1 {
            debug_assert_eq!(node_range.start, target_position);
            debug_assert_eq!(node, self.leaf_node(target_position));
            let (candidate, current_bucket) = self.bucketed_leaf_candidate_at(target_position);
            assert_ne!(current_bucket, new_bucket, "leaf already belongs to the requested bucket");
            assert_eq!(new_bucket, bucket_for_score(candidate.score), "destination bucket does not match the leaf score");

            self.nodes[node] = BucketExtrema::create_leaf_with_score(candidate.leaf, candidate.score);
            return;
        }

        self.push_pending_delta(node);
        let (left_child_range, right_child_range) = split_range(&node_range);
        if left_child_range.contains(&target_position) {
            self.set_bucket_at_position(left_child(node), left_child_range, target_position, new_bucket);
        } else {
            self.set_bucket_at_position(right_child(node), right_child_range, target_position, new_bucket);
        }
        self.recompute_node(node);
    }

    // ---------------------------------------------------------------------
    // Range updates
    // ---------------------------------------------------------------------

    fn add_to_range(&mut self, node: NodeIndex, node_range: Range<LeafPosition>, update_range: &Range<LeafPosition>, delta: S) {
        // No overlap: this subtree lies entirely outside the requested update,
        // so neither its summary nor its descendants need to change.
        if ranges_are_disjoint(&node_range, update_range) {
            return;
        }

        // Full coverage: update the subtree summary and store the delta lazily;
        // descendants will receive it only when a later operation visits them.
        if range_fully_contains(update_range, &node_range) {
            self.apply_delta_to_node(node, delta);
            return;
        }

        // Partial overlap: materialize this node's existing lazy delta before
        // visiting both children, then rebuild the summary from their results.
        self.push_pending_delta(node);
        let (left_child_range, right_child_range) = split_range(&node_range);
        self.add_to_range(left_child(node), left_child_range, update_range, delta);
        self.add_to_range(right_child(node), right_child_range, update_range, delta);
        self.recompute_node(node);
    }

    // ---------------------------------------------------------------------
    // Lazy propagation
    // ---------------------------------------------------------------------

    fn apply_delta_to_node(&mut self, node: NodeIndex, delta: S) {
        self.nodes[node].apply_delta(delta);
    }

    fn push_pending_delta(&mut self, node: NodeIndex) {
        let delta = self.nodes[node].pending_delta;
        if delta.is_zero() {
            return;
        }

        self.apply_delta_to_node(left_child(node), delta);
        self.apply_delta_to_node(right_child(node), delta);
        self.nodes[node].pending_delta = S::zero();
    }

    fn materialize_subtree_deltas(&mut self, node: NodeIndex, node_range: Range<LeafPosition>) {
        if node_range.len() == 1 {
            self.nodes[node].pending_delta = S::zero();
            return;
        }

        self.push_pending_delta(node);
        let (left_child_range, right_child_range) = split_range(&node_range);
        self.materialize_subtree_deltas(left_child(node), left_child_range);
        self.materialize_subtree_deltas(right_child(node), right_child_range);
        self.recompute_node(node);
    }

    // ---------------------------------------------------------------------
    // Tree maintenance and growth
    // ---------------------------------------------------------------------

    fn root(&self) -> &BucketExtrema<T, S> {
        &self.nodes[ROOT_NODE]
    }

    fn position_of(&self, leaf: T) -> LeafPosition {
        *self.position_by_leaf.get(&leaf).expect("leaf not in tree")
    }

    fn leaf_node(&self, position: LeafPosition) -> NodeIndex {
        self.leaf_capacity + position
    }

    /// Returns the candidate and current bucket stored at an occupied logical leaf.
    fn bucketed_leaf_candidate_at(&self, position: LeafPosition) -> (ScoreCandidate<T, S>, Bucket) {
        debug_assert!(position < self.len);
        let leaf = &self.nodes[self.leaf_node(position)];
        debug_assert!(leaf.min_positive.is_some() ^ leaf.max_negative.is_some(), "occupied leaf must belong to exactly one bucket");

        if let Some(candidate) = leaf.min_positive {
            (candidate, Bucket::Positive)
        } else {
            (leaf.max_negative.expect("occupied leaf must have a candidate"), Bucket::Negative)
        }
    }

    fn full_leaf_range(&self) -> Range<LeafPosition> {
        0..self.leaf_capacity
    }

    fn recompute_node(&mut self, node: NodeIndex) {
        self.nodes[node] = BucketExtrema::merge(&self.nodes[left_child(node)], &self.nodes[right_child(node)]);
    }

    fn recompute_ancestors_of(&mut self, mut node: NodeIndex) {
        while node > ROOT_NODE {
            node = parent(node);
            self.recompute_node(node);
        }
    }

    fn grow(&mut self) {
        debug_assert!(!self.has_unconsumed_crossings(), "growth requires a crossingless tree");
        let leaves = self.materialized_leaves();
        self.leaf_capacity *= 2;
        self.nodes = vec![BucketExtrema::empty(); 2 * self.leaf_capacity];

        for (position, candidate) in leaves {
            let node = self.leaf_node(position);
            self.nodes[node] = BucketExtrema::create_leaf_with_score(candidate.leaf, candidate.score);
        }

        for node in (ROOT_NODE..self.leaf_capacity).rev() {
            self.recompute_node(node);
        }
    }

    /// Flush lazy updates and snapshot the occupied leaves with their stable logical positions.
    fn materialized_leaves(&mut self) -> Vec<(LeafPosition, ScoreCandidate<T, S>)> {
        self.materialize_subtree_deltas(ROOT_NODE, self.full_leaf_range());
        self.position_by_leaf
            .iter()
            .map(|(&leaf, &position)| {
                let (candidate, bucket) = self.bucketed_leaf_candidate_at(position);
                debug_assert!(candidate.leaf == leaf);
                debug_assert_eq!(bucket, bucket_for_score(candidate.score), "growth requires score-aligned buckets");
                (position, candidate)
            })
            .collect()
    }
}

impl<T, S> Default for AppendableSegmentTree<T, S>
where
    T: Copy + Eq + StdHash,
    S: Copy + PartialOrd + AddAssign + Zero,
{
    fn default() -> Self {
        Self::new()
    }
}

impl<T, S> AppendableSegmentTreeApi<T, S> for AppendableSegmentTree<T, S>
where
    T: Copy + Eq + StdHash,
    S: Copy + PartialOrd + AddAssign + Zero,
{
    fn with_initial_capacity(initial_capacity: usize) -> Self
    where
        Self: Sized,
    {
        AppendableSegmentTree::with_initial_capacity(initial_capacity)
    }

    fn append_leaf(&mut self, leaf: T, initial_score: S) {
        AppendableSegmentTree::append_leaf(self, leaf, initial_score)
    }

    fn prefix_add(&mut self, prefix_length: usize, delta: S) {
        AppendableSegmentTree::prefix_add(self, prefix_length, delta)
    }

    fn range_add(&mut self, range: Range<usize>, delta: S) {
        AppendableSegmentTree::range_add(self, range, delta)
    }

    fn has_positive_below_zero(&self) -> bool {
        AppendableSegmentTree::has_positive_below_zero(self)
    }

    fn has_negative_at_least_zero(&self) -> bool {
        AppendableSegmentTree::has_negative_at_least_zero(self)
    }

    fn extract_positive_below_zero(&self) -> Option<T> {
        AppendableSegmentTree::extract_positive_below_zero(self)
    }

    fn extract_negative_at_least_zero(&self) -> Option<T> {
        AppendableSegmentTree::extract_negative_at_least_zero(self)
    }

    fn flip_to_negative(&mut self, leaf: T) {
        AppendableSegmentTree::flip_to_negative(self, leaf)
    }

    fn flip_to_positive(&mut self, leaf: T) {
        AppendableSegmentTree::flip_to_positive(self, leaf)
    }

    fn score(&mut self, leaf: T) -> S {
        AppendableSegmentTree::score(self, leaf)
    }

    fn leaves(&self) -> Vec<T> {
        AppendableSegmentTree::leaves(self)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_append_and_score() {
        let mut tree = AppendableSegmentTree::<u64>::new();
        tree.append_leaf(1, 5);
        tree.append_leaf(2, -3);
        tree.append_leaf(3, 0);

        assert_eq!(tree.score(1), 5);
        assert_eq!(tree.score(2), -3);
        assert_eq!(tree.score(3), 0);
    }

    #[test]
    fn test_prefix_add() {
        let mut tree = AppendableSegmentTree::<u64>::new();
        tree.append_leaf(1, 2);
        tree.append_leaf(2, 0);
        tree.append_leaf(3, -1);
        tree.append_leaf(4, -3);
        tree.append_leaf(5, 4);

        tree.prefix_add(4, -1);

        assert_eq!(tree.score(1), 1);
        assert_eq!(tree.score(2), -1);
        assert_eq!(tree.score(3), -2);
        assert_eq!(tree.score(4), -4);
        assert_eq!(tree.score(5), 4);
    }

    #[test]
    fn test_range_add() {
        let mut tree = AppendableSegmentTree::<u64>::new();
        for leaf in 0..5 {
            tree.append_leaf(leaf, leaf as i64);
        }

        tree.range_add(1..4, 10);

        assert_eq!(tree.score(0), 0);
        assert_eq!(tree.score(1), 11);
        assert_eq!(tree.score(2), 12);
        assert_eq!(tree.score(3), 13);
        assert_eq!(tree.score(4), 4);
    }

    #[test]
    fn test_crossing_detection_and_flip() {
        let mut tree = AppendableSegmentTree::<u64>::new();
        tree.append_leaf(1, 2);
        tree.append_leaf(2, 0);
        tree.append_leaf(3, -1);

        tree.prefix_add(3, -1);

        assert!(tree.has_positive_below_zero());
        let bad = tree.extract_positive_below_zero().unwrap();
        assert_eq!(bad, 2);

        tree.flip_to_negative(bad);

        assert!(!tree.has_positive_below_zero());
        assert!(!tree.has_negative_at_least_zero());
    }

    #[test]
    fn test_negative_flips_to_positive() {
        let mut tree = AppendableSegmentTree::<u64>::new();
        tree.append_leaf(1, -1);
        tree.append_leaf(2, -2);

        tree.prefix_add(2, 3);

        assert!(tree.has_negative_at_least_zero());
        let good = tree.extract_negative_at_least_zero().unwrap();
        assert_eq!(good, 1);

        tree.flip_to_positive(good);

        assert!(tree.has_negative_at_least_zero());
        assert!(!tree.has_positive_below_zero());

        let good2 = tree.extract_negative_at_least_zero().unwrap();
        assert_eq!(good2, 2);
        tree.flip_to_positive(good2);

        assert!(!tree.has_negative_at_least_zero());
        assert!(!tree.has_positive_below_zero());
    }

    #[test]
    fn test_grow_capacity() {
        let mut tree = AppendableSegmentTree::<u64>::with_initial_capacity(4);
        for i in 0..5u64 {
            tree.append_leaf(i, i as i64);
        }

        for i in 0..5u64 {
            assert_eq!(tree.score(i), i as i64);
        }

        tree.prefix_add(3, -2);
        assert_eq!(tree.score(0), -2);
        assert_eq!(tree.score(1), -1);
        assert_eq!(tree.score(2), 0);
        assert_eq!(tree.score(3), 3);
        assert_eq!(tree.score(4), 4);
    }

    #[test]
    fn test_prefix_add_zero() {
        let mut tree = AppendableSegmentTree::<u64>::new();
        tree.append_leaf(1, 5);
        tree.prefix_add(0, -100);
        assert_eq!(tree.score(1), 5);
    }

    #[test]
    #[should_panic(expected = "consume all threshold crossings before appending a leaf")]
    fn test_append_requires_crossingless_tree() {
        let mut tree = AppendableSegmentTree::<u64>::new();
        tree.append_leaf(1, 0);
        tree.prefix_add(1, -1);

        tree.append_leaf(2, 0);
    }

    #[test]
    fn test_grow_preserves_lazy_state() {
        let mut tree = AppendableSegmentTree::<u64>::with_initial_capacity(1);
        tree.append_leaf(1, 10);
        tree.prefix_add(1, 5);
        tree.append_leaf(2, 3);

        assert_eq!(tree.score(1), 15);
        assert_eq!(tree.score(2), 3);

        tree.prefix_add(2, -4);
        assert_eq!(tree.score(1), 11);
        assert_eq!(tree.score(2), -1);
        assert_eq!(tree.extract_positive_below_zero(), Some(2));
        tree.flip_to_negative(2);

        tree.append_leaf(3, 7);
        tree.append_leaf(4, -2);

        assert_eq!(tree.score(1), 11);
        assert_eq!(tree.score(2), -1);
        assert_eq!(tree.score(3), 7);
        assert_eq!(tree.score(4), -2);
    }

    #[test]
    fn test_append_infers_bucket_from_score() {
        let mut tree = AppendableSegmentTree::<u64>::new();
        tree.append_leaf(1, -5);
        tree.append_leaf(2, 0);

        assert!(!tree.has_negative_at_least_zero());
        assert!(!tree.has_positive_below_zero());
        assert_eq!(tree.score(1), -5);
        assert_eq!(tree.score(2), 0);
    }

    #[test]
    fn test_leaves_returns_in_position_order() {
        let mut tree = AppendableSegmentTree::<u64>::new();
        tree.append_leaf(10, 1);
        tree.append_leaf(20, 2);
        tree.append_leaf(30, 3);
        tree.append_leaf(40, 4);
        tree.append_leaf(50, 5);

        let leaves = tree.leaves();
        assert_eq!(leaves, vec![10, 20, 30, 40, 50]);
    }

    #[test]
    fn test_leaves_after_prefix_add() {
        let mut tree = AppendableSegmentTree::<u64>::new();
        tree.append_leaf(1, 10);
        tree.append_leaf(2, 20);
        tree.append_leaf(3, 30);

        tree.prefix_add(2, -5);

        // Leaves should still be in position order regardless of score changes
        let leaves = tree.leaves();
        assert_eq!(leaves, vec![1, 2, 3]);

        // Verify scores are correct after prefix add
        assert_eq!(tree.score(1), 5);
        assert_eq!(tree.score(2), 15);
        assert_eq!(tree.score(3), 30);
    }

    #[test]
    fn test_leaves_empty_tree() {
        let tree = AppendableSegmentTree::<u64>::new();
        assert!(tree.leaves().is_empty());
    }
}

// ============================================================================
// Cascade Maintainer
// ============================================================================

/// Maintains exact cascade scores for one fixed k using chain decomposition
/// and lazy segment trees with event-driven bucket-transition propagation.
pub struct CascadeMaintainer {
    blues_chains_decomposition: Vec<Vec<Hash>>,
    chains_score_trees: Vec<AppendableSegmentTree<BlockWithWork, SignedWork>>,
    blk_mapping_to_chains: HashMap<Hash, usize>,
    deficit_work: BlueWorkType,
    blue_work: BlueWorkType,
    red_work: BlueWorkType,
    negative_blue_work: BlueWorkType,
    /// Total bucket flips observed during cascade stabilization
    flip_count: u64,
}

/// A block identifier paired with that block's own proof-of-work contribution.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct BlockWithWork {
    pub hash: Hash,
    pub work: BlueWorkType,
}

impl BlockWithWork {
    pub fn new(hash: Hash, work: BlueWorkType) -> Self {
        Self { hash, work }
    }
}

fn work_delta(work: BlueWorkType, bucket: Bucket) -> SignedWork {
    let magnitude = SignedWork::from(work);
    match bucket {
        Bucket::Positive => magnitude,
        Bucket::Negative => SignedWork::zero() - magnitude,
    }
}

impl CascadeMaintainer {
    /// Initializes the cascade with `floor(sqrt(k))` conflict-genesis work as its voting deficit.
    pub fn new(conflict_genesis: BlockWithWork, k: KType) -> Self {
        let deficit_work = conflict_genesis.work * u64::from(k.isqrt());
        Self {
            blues_chains_decomposition: Vec::new(),
            chains_score_trees: Vec::new(),
            blk_mapping_to_chains: HashMap::new(),
            deficit_work,
            blue_work: BlueWorkType::ZERO,
            red_work: BlueWorkType::ZERO,
            negative_blue_work: BlueWorkType::ZERO,
            flip_count: 0,
        }
    }

    /// Insert a new blue block into the chain decomposition and stabilize cascade.
    pub fn add_blue(&mut self, block: BlockWithWork, reachability: &impl ReachabilityService) {
        let initial_score = SignedWork::from(self.deficit_work);
        let initial_bucket = bucket_for_score(initial_score);

        let chain_id = self.find_extendable_chain(block.hash, reachability).unwrap_or_else(|| {
            let id = self.blues_chains_decomposition.len();
            self.blues_chains_decomposition.push(Vec::new());
            self.chains_score_trees.push(AppendableSegmentTree::new());
            id
        });

        self.blue_work = self.blue_work + block.work;
        self.append_to_chain(chain_id, block, initial_score, initial_bucket);

        // A new blue block contributes according to its initial bucket.
        let initial_contribution = work_delta(block.work, initial_bucket);
        self.process_event(block.hash, initial_contribution, reachability);
    }

    /// Add a new red block and propagate its negative work to ancestor blues.
    pub fn add_red(&mut self, block: BlockWithWork, reachability: &impl ReachabilityService) {
        self.red_work = self.red_work + block.work;
        self.process_event(block.hash, work_delta(block.work, Bucket::Negative), reachability);
    }

    /// Returns the aggregate score of the virtual block.
    pub fn virtual_score(&self) -> SignedWork {
        SignedWork::from(self.blue_work) + SignedWork::from(self.deficit_work)
            - SignedWork::from(self.red_work)
            - SignedWork::from(self.negative_blue_work * 2)
    }

    /// Check if the virtual block's aggregate cascade score is non-negative.
    pub fn virtual_accepts(&self) -> bool {
        self.virtual_score() >= SignedWork::zero()
    }

    /// Returns the total number of bucket flips observed during cascade stabilization.
    pub fn flip_count(&self) -> u64 {
        self.flip_count
    }

    // ----- Persistence -----

    /// Serialize the current cascade state for checkpoint persistence.
    pub fn to_persisted_state(&mut self, voting_blocks: u64) -> UmcCascadePersistedState {
        let mut chains_leaves: Vec<Vec<ChainLeafEntry>> = Vec::new();

        for (chain_id, _chain) in self.blues_chains_decomposition.iter().enumerate() {
            let tree = &mut self.chains_score_trees[chain_id];
            let leaves = tree.leaves();
            let mut chain_leaves = Vec::new();
            for block_with_work in leaves {
                let score = tree.score(block_with_work);
                let is_negative = score.negative();
                let abs_score: Uint192 = score.abs();
                chain_leaves.push(ChainLeafEntry {
                    hash: block_with_work.hash,
                    work: block_with_work.work,
                    score_abs: abs_score,
                    score_negative: is_negative,
                });
            }
            chains_leaves.push(chain_leaves);
        }

        UmcCascadePersistedState {
            blues_chains_decomposition: self.blues_chains_decomposition.clone(),
            chains_leaves,
            blk_mapping_to_chains: self.blk_mapping_to_chains.clone(),
            deficit_work: self.deficit_work,
            blue_work: self.blue_work,
            red_work: self.red_work,
            negative_blue_work: self.negative_blue_work,
            voting_blocks,
            flip_count: self.flip_count,
        }
    }

    /// Restore cascade state from a persisted checkpoint.
    pub fn from_persisted_state(persisted: &UmcCascadePersistedState, conflict_genesis: BlockWithWork, k: KType) -> Self {
        let mut maintainer = Self::new(conflict_genesis, k);

        // Override counters from persisted state
        maintainer.deficit_work = persisted.deficit_work;
        maintainer.blue_work = persisted.blue_work;
        maintainer.red_work = persisted.red_work;
        maintainer.negative_blue_work = persisted.negative_blue_work;
        maintainer.flip_count = persisted.flip_count;

        // Restore chains and trees
        maintainer.blues_chains_decomposition = persisted.blues_chains_decomposition.clone();
        maintainer.blk_mapping_to_chains = persisted.blk_mapping_to_chains.clone();

        for (chain_id, _chain) in maintainer.blues_chains_decomposition.iter().enumerate() {
            let leaves = &persisted.chains_leaves[chain_id];

            // Rebuild tree from checkpoint
            let mut temp_tree: AppendableSegmentTree<BlockWithWork, SignedWork> = AppendableSegmentTree::new();
            for leaf_entry in leaves {
                let block = BlockWithWork::new(leaf_entry.hash, leaf_entry.work);
                let score: SignedWork = if leaf_entry.score_negative {
                    SignedWork::zero() - SignedWork::from(leaf_entry.score_abs)
                } else {
                    SignedWork::from(leaf_entry.score_abs)
                };
                temp_tree.append_leaf(block, score);
            }

            maintainer.chains_score_trees.push(temp_tree);
        }

        maintainer
    }

    // ----- Chain operations -----

    fn find_extendable_chain(&self, block: Hash, reachability: &impl ReachabilityService) -> Option<usize> {
        for (chain_id, chain) in self.blues_chains_decomposition.iter().enumerate() {
            if let Some(&head) = chain.last()
                && reachability.is_dag_ancestor_of(head, block)
            {
                return Some(chain_id);
            }
        }
        None
    }

    fn append_to_chain(&mut self, chain_id: usize, block: BlockWithWork, initial_score: SignedWork, initial_bucket: Bucket) {
        self.blues_chains_decomposition[chain_id].push(block.hash);
        self.chains_score_trees[chain_id].append_leaf(block, initial_score);
        self.blk_mapping_to_chains.insert(block.hash, chain_id);

        if initial_bucket == Bucket::Negative {
            self.negative_blue_work = self.negative_blue_work + block.work;
        }
    }

    // ----- Event processing -----

    fn process_event(&mut self, source: Hash, delta: SignedWork, reachability: &impl ReachabilityService) {
        let mut queue = Vec::new();

        self.apply_event(source, delta, reachability);

        // Extract crossings and propagate
        let mut changed = true;
        while changed {
            changed = false;

            for tree in self.chains_score_trees.iter_mut() {
                while let Some(block) = tree.extract_positive_below_zero() {
                    tree.flip_to_negative(block);
                    self.negative_blue_work = self.negative_blue_work + block.work;
                    self.flip_count += 1;
                    queue.push((block.hash, work_delta(block.work * 2u64, Bucket::Negative)));
                    changed = true;
                }

                while let Some(block) = tree.extract_negative_at_least_zero() {
                    tree.flip_to_positive(block);
                    self.negative_blue_work = self.negative_blue_work - block.work;
                    self.flip_count += 1;
                    queue.push((block.hash, work_delta(block.work * 2u64, Bucket::Positive)));
                    changed = true;
                }
            }

            for (source, delta) in queue.drain(..) {
                self.apply_event(source, delta, reachability);
            }
        }
    }

    fn apply_event(&mut self, source: Hash, delta: SignedWork, reachability: &impl ReachabilityService) {
        for (chain, tree) in self.blues_chains_decomposition.iter().zip(self.chains_score_trees.iter_mut()) {
            if let Some(ancestor_index) = strict_ancestor_index(chain, source, reachability) {
                tree.prefix_add(ancestor_index, delta);
            }
        }
    }

    /// Serialize checkpoint state at the given chain block for persistence.
    /// and save it to the persistence store
    pub fn save_state(
        &mut self,
        conflict_genesis: Hash,
        k: KType,
        next_chain_ancestor: Hash,
        chain_block: Hash,
        voting_blocks: u64,
        cascade_store: Arc<dyn UmcCascadeStore>,
    ) -> Result<(), StoreError> {
        let persisted_state = self.to_persisted_state(voting_blocks);
        let key = UmcCascadeKey::new(conflict_genesis, k, next_chain_ancestor, chain_block);
        cascade_store.insert_checkpoint(key, persisted_state)
    }
}

/// Returns the exclusive end index of the strict-ancestor prefix, or `None` if it is empty.
fn strict_ancestor_index(chain: &[Hash], source: Hash, reachability: &impl ReachabilityService) -> Option<usize> {
    let mut lo = 0usize;
    let mut hi = chain.len();

    while lo < hi {
        let mid = (lo + hi).div_ceil(2);
        let v_mid = chain[mid - 1];
        if reachability.is_dag_ancestor_of(v_mid, source) {
            lo = mid;
        } else {
            hi = mid - 1;
        }
    }

    if lo == 0 {
        return None;
    }

    // `lo` is exclusive, so `lo - 1` is the last inclusive ancestor.
    // Reachability includes `source` itself; strict ancestry excludes it.
    if chain[lo - 1] == source {
        lo = lo.saturating_sub(1);
    }

    if lo == 0 {
        return None;
    }

    Some(lo)
}

// ============================================================================
// Checkpoint-Based Cascade Runner
// ============================================================================

/// Run cascade voting on mergesets from the virtual GD chain.
/// Each block's events propagate backward to already-processed strict ancestors.
///
/// `mergeset_stack` is ordered Virtual-first (top-down), so pop() gives CG first.
///
/// Within each mergeset, blocks are already in topological order:
/// - mergeset_blues[i] < mergeset_blues[i+1]
/// - mergeset_reds[i] < mergeset_reds[i+1]
/// - All blues are earlier than all reds
///
/// `next_chain_ancestor` is used to filter grays: a red block for which
/// `next_chain_ancestor` is a chain ancestor is a gray and is skipped.
///
/// `checkpoint_state` is the persisted cascade state loaded by the caller.
/// When `Some`, the cascade reloads from this state and processes only the
/// remaining mergesets above the checkpoint. When `None`, starts from scratch.
///
/// `from_checkpoint` indicates whether we started from a checkpoint (caller's responsibility).
/// `estimated_effort_saved` is the estimated number of blue blocks skipped by checkpointing
/// (caller's responsibility to calculate from virtual_cd.blue_score - checkpoint_blue_score).
/// `estimated_effort_total` is virtual_cd.blue_score (total blues in the conflict zone).
pub fn run_cascade(
    mut mergeset_stack: Vec<Mergeset>,
    conflict_genesis: BlockWithWork,
    k: KType,
    next_chain_ancestor: Hash,
    reachability: &impl ReachabilityService,
    cascade_store: Arc<dyn UmcCascadeStore>,
    checkpoint_state: Option<UmcCascadePersistedState>,
    estimated_effort_saved: u64,
    estimated_effort_total: u64,
) -> CascadeResult {
    let mut voting_blocks = 0u64;
    let from_checkpoint = checkpoint_state.is_some();

    // Restore from checkpoint or start fresh
    let mut maintainer = if let Some(persisted) = checkpoint_state {
        voting_blocks = persisted.voting_blocks;
        CascadeMaintainer::from_persisted_state(&persisted, conflict_genesis, k)
    } else {
        CascadeMaintainer::new(conflict_genesis, k)
    };

    // Process remaining mergesets (pop from bottom = CG-first, upward)
    while let Some(mergeset) = mergeset_stack.pop() {
        // Process blues first (already in topological order)
        for (hash, work) in mergeset.mergeset_blues {
            let block_with_work = BlockWithWork::new(hash, work);
            maintainer.add_blue(block_with_work, reachability);
            voting_blocks += 1;
        }

        // Then process reds (already in topological order, skip grays)
        for (hash, work) in mergeset.mergeset_reds {
            let is_gray = reachability.is_chain_ancestor_of(next_chain_ancestor, hash);
            if !is_gray {
                let block_with_work = BlockWithWork::new(hash, work);
                maintainer.add_red(block_with_work, reachability);
                voting_blocks += 1;
            }
        }

        // Checkpoint at chain block — persist to store (best-effort)
        if let Some(chain_block) = mergeset.merging_chain_block {
            let _ = maintainer.save_state(
                conflict_genesis.hash,
                k,
                next_chain_ancestor,
                chain_block,
                voting_blocks,
                cascade_store.clone(),
            );
        }
    }

    let virtual_score = maintainer.virtual_score();
    let accepted = virtual_score >= SignedWork::zero();

    CascadeResult {
        virtual_score,
        accepted,
        flips: maintainer.flip_count,
        voting_blocks,
        from_checkpoint,
        estimated_effort_saved,
        estimated_effort_total,
    }
}

// ============================================================================
// Segment Tree UMC Voter
// ============================================================================

/// UMC cascade voter using chain-based segment trees.
///
/// Dependencies: headers for proof-of-work, reachability for the merging-chain walk and
/// gray filtering, and the UMC cascade checkpoint store.
pub struct SegmentTreeUmcVoter<
    O: HeaderStoreReader + 'static,
    E: UmcCascadeStore + Clone + 'static,
    R: ReachabilityStoreReader + Clone,
> {
    headers_store: Arc<O>,
    reachability_service: MTReachabilityService<R>,
    umc_persistence_store: Arc<E>,
}

impl<O: HeaderStoreReader + 'static, E: UmcCascadeStore + Clone + 'static, R: ReachabilityStoreReader + Clone>
    SegmentTreeUmcVoter<O, E, R>
{
    pub fn new(headers_store: Arc<O>, umc_persistence_store: Arc<E>, reachability_service: MTReachabilityService<R>) -> Self {
        Self { headers_store, umc_persistence_store, reachability_service }
    }
}

impl<O: HeaderStoreReader + 'static, E: UmcCascadeStore + Clone + 'static, R: ReachabilityStoreReader + Clone> UmcVoter
    for SegmentTreeUmcVoter<O, E, R>
{
    /// UMC Cascade Voting using chain-based segment tree
    ///
    /// inputs: G, U, d
    /// output: does U have a subset U' s.t. U' is d-UMC of G
    ///         where d-UMC means that each block in U' is majority covered by U' (up to d)
    fn vote(&self, ctx: &UmcVotingContext<'_>) -> CascadeResult {
        let conflict_genesis = ctx.conflict_genesis;
        let subgroup = ctx.subgroup;
        let virtual_cd = ctx.virtual_cd;
        let k = ctx.k;
        let coloring_reader = ctx.coloring_reader;

        let next_chain_ancestor_of_subgroup = self.reachability_service.get_next_chain_ancestor(subgroup[0], conflict_genesis);

        // Collect blues and reds by traversing virtual GD chain backward.
        // Build mergesets into a stack: Virtual first, then ChainN, ..., Chain1, CG last.
        let mut mergeset_stack: Vec<Mergeset> = Vec::new();
        let mut merging_chain_block: Option<Hash> = None;
        let mut checkpoint_state: Option<UmcCascadePersistedState> = None;

        let virtual_blue_score = virtual_cd.blue_score;
        let mut curr_cd = Arc::new(virtual_cd.clone());

        while merging_chain_block.is_none() || merging_chain_block.unwrap() != conflict_genesis {
            let blues: Vec<(Hash, BlueWorkType)> =
                curr_cd.blues.iter().map(|&h| (h, calc_work(self.headers_store.get_bits(h).unwrap()))).collect();

            let reds: Vec<(Hash, BlueWorkType)> =
                curr_cd.reds.iter().map(|&h| (h, calc_work(self.headers_store.get_bits(h).unwrap()))).collect();

            mergeset_stack.push(Mergeset { merging_chain_block, mergeset_blues: blues, mergeset_reds: reds });

            merging_chain_block = Some(curr_cd.selected_anchor);
            curr_cd = coloring_reader.get_coloring_data(curr_cd.selected_anchor);

            // Check if a checkpoint exists for the next chain block.
            // If found, break — run_cascade will reload from that state and skip
            // already-computed mergesets.
            if let Some(cb) = merging_chain_block {
                let state_key = UmcCascadeKey::new(conflict_genesis, k, next_chain_ancestor_of_subgroup, cb);
                if let Ok(Some(existing_state)) = self.umc_persistence_store.get_checkpoint(state_key) {
                    checkpoint_state = Some(existing_state);
                    break;
                }
            }
        }

        let from_checkpoint = checkpoint_state.is_some();
        let estimated_effort_total = virtual_blue_score;
        let estimated_effort_saved = if from_checkpoint {
            // Estimate effort saved: virtual_blue_score - checkpoint_block.blue_score
            // This represents the blue blocks we didn't need to visit.
            let checkpoint_block = merging_chain_block.unwrap();
            let checkpoint_cd = coloring_reader.get_coloring_data(checkpoint_block);
            checkpoint_cd.blue_score
        } else {
            0
        };

        let cg_work = calc_work(self.headers_store.get_bits(conflict_genesis).unwrap());
        let conflict_genesis_block = BlockWithWork::new(conflict_genesis, cg_work);

        debug!("k = {} | voting_deficit = {} | conflict_genesis_work = {}", k, cg_work * u64::from(k.isqrt()), cg_work);

        run_cascade(
            mergeset_stack,
            conflict_genesis_block,
            k,
            next_chain_ancestor_of_subgroup,
            &self.reachability_service,
            self.umc_persistence_store.clone(),
            checkpoint_state,
            estimated_effort_saved,
            estimated_effort_total,
        )
    }
}

#[cfg(test)]
mod checkpoint_tests {
    use super::*;
    use crate::model::services::reachability::MTReachabilityService;
    use crate::model::stores::reachability::{MemoryReachabilityStore, ReachabilityStore};
    use crate::processes::dagknight::umc_cascade_persistence::{MemoryUmcCascadeStore, UmcCascadeKey, UmcCascadeStoreReader};
    use crate::processes::reachability::interval::Interval;
    use kaspa_consensus_core::blockhash::ORIGIN;

    fn make_reachability()
    -> (MTReachabilityService<MemoryReachabilityStore>, std::sync::Arc<parking_lot::RwLock<MemoryReachabilityStore>>) {
        let store = MemoryReachabilityStore::new();
        let arc = std::sync::Arc::new(parking_lot::RwLock::new(store));
        (MTReachabilityService::new(arc.clone()), arc)
    }

    fn reach_insert(arc: &std::sync::Arc<parking_lot::RwLock<MemoryReachabilityStore>>, hash: Hash, parent: Hash, height: u64) {
        let mut store = arc.write();
        store.insert(hash, parent, Interval::new(height, height), height).unwrap();
    }

    fn work() -> BlueWorkType {
        BlueWorkType::from_u64(100)
    }

    #[test]
    fn test_checkpoint_reload_produces_identical_result() {
        // Build a simple DAG: 1→2→3→4→5, conflict genesis at 3
        let (reachability, arc) = make_reachability();
        reach_insert(&arc, Hash::from_u64_word(1), Hash::from_u64_word(0), 1);
        reach_insert(&arc, Hash::from_u64_word(2), Hash::from_u64_word(1), 2);
        reach_insert(&arc, Hash::from_u64_word(3), Hash::from_u64_word(2), 3);
        reach_insert(&arc, Hash::from_u64_word(4), Hash::from_u64_word(3), 4);
        reach_insert(&arc, Hash::from_u64_word(5), Hash::from_u64_word(4), 5);

        let store = Arc::new(MemoryUmcCascadeStore::new());
        let cg = BlockWithWork::new(Hash::from_u64_word(3), work());
        let k: KType = 0;
        let nca = Hash::from_u64_word(2);

        // Stack: Virtual → Chain4 → CG
        let stack: Vec<Mergeset> = vec![
            Mergeset { merging_chain_block: None, mergeset_blues: vec![(Hash::from_u64_word(5), work())], mergeset_reds: vec![] },
            Mergeset {
                merging_chain_block: Some(Hash::from_u64_word(4)),
                mergeset_blues: vec![(Hash::from_u64_word(4), work())],
                mergeset_reds: vec![],
            },
        ];

        // First run — from scratch
        let result1 = run_cascade(stack.clone(), cg, k, nca, &reachability, store.clone(), None, 0, 0);
        assert!(!result1.from_checkpoint);
        assert_eq!(result1.estimated_effort_saved, 0);

        // Second run — same zone, but the caller loads the checkpoint saved by the first run
        let checkpoint_key = UmcCascadeKey::new(cg.hash, k, nca, Hash::from_u64_word(4));
        let checkpoint_state = store.get_checkpoint(checkpoint_key).unwrap();
        assert!(checkpoint_state.is_some(), "checkpoint should have been saved");

        // Retain only mergesets above checkpoint (Virtual only)
        let stack_above_checkpoint: Vec<Mergeset> = stack[..1].to_vec();

        let result2 = run_cascade(
            stack_above_checkpoint,
            cg,
            k,
            nca,
            &reachability,
            store,
            checkpoint_state,
            1, // estimated_effort_saved estimate
            5, // estimated_effort_total
        );

        assert!(result2.from_checkpoint);
        assert_eq!(result2.estimated_effort_saved, 1);

        // Both should produce identical cascade results
        assert_eq!(result1.accepted, result2.accepted, "accepted mismatch");
        assert_eq!(result1.virtual_score, result2.virtual_score, "virtual score mismatch");
        assert_eq!(result1.flips, result2.flips, "flips mismatch");
    }

    #[test]
    fn test_checkpoint_with_grays_filtered() {
        // Test that gray filtering works correctly with checkpoint reload
        let (reachability, arc) = make_reachability();
        reach_insert(&arc, Hash::from_u64_word(1), Hash::from_u64_word(0), 1);
        reach_insert(&arc, Hash::from_u64_word(2), Hash::from_u64_word(1), 2);
        reach_insert(&arc, Hash::from_u64_word(3), Hash::from_u64_word(2), 3);
        reach_insert(&arc, Hash::from_u64_word(4), Hash::from_u64_word(3), 4);

        let store = Arc::new(MemoryUmcCascadeStore::new());
        let cg = BlockWithWork::new(Hash::from_u64_word(2), work());
        let k: KType = 0;
        let nca = Hash::from_u64_word(1);

        // Stack with gray block
        let stack: Vec<Mergeset> = vec![
            Mergeset { merging_chain_block: None, mergeset_blues: vec![(Hash::from_u64_word(4), work())], mergeset_reds: vec![] },
            Mergeset {
                merging_chain_block: Some(Hash::from_u64_word(3)),
                mergeset_blues: vec![(Hash::from_u64_word(3), work())],
                mergeset_reds: vec![(Hash::from_u64_word(1), work())], // Gray: it is the next chain ancestor
            },
        ];

        let result1 = run_cascade(stack.clone(), cg, k, nca, &reachability, store.clone(), None, 0, 0);

        // Reload from checkpoint
        let checkpoint_key = UmcCascadeKey::new(cg.hash, k, nca, Hash::from_u64_word(3));
        let checkpoint_state = store.get_checkpoint(checkpoint_key).unwrap();
        assert!(checkpoint_state.is_some());

        let result2 = run_cascade(
            stack[..1].to_vec(),
            cg,
            k,
            nca,
            &reachability,
            store.clone(),
            checkpoint_state,
            1,
            4, // estimated_effort_total
        );

        assert_eq!(result1.accepted, result2.accepted);
        assert_eq!(result1.virtual_score, result2.virtual_score);
        assert!(result2.from_checkpoint);
    }

    #[test]
    fn test_checkpoint_different_nca_different_key() {
        // Test that different NCA produces different checkpoint key
        let (reachability, arc) = make_reachability();
        reach_insert(&arc, Hash::from_u64_word(1), ORIGIN, 1);
        reach_insert(&arc, Hash::from_u64_word(2), Hash::from_u64_word(1), 2);
        reach_insert(&arc, Hash::from_u64_word(3), Hash::from_u64_word(1), 3);

        let store = Arc::new(MemoryUmcCascadeStore::new());
        let cg = BlockWithWork::new(Hash::from_u64_word(1), work());
        let k: KType = 0;

        // First subgroup: NCA = 2
        let nca_1 = Hash::from_u64_word(2);
        let stack_1: Vec<Mergeset> = vec![
            Mergeset { merging_chain_block: None, mergeset_blues: vec![], mergeset_reds: vec![] },
            Mergeset {
                merging_chain_block: Some(Hash::from_u64_word(2)),
                mergeset_blues: vec![(Hash::from_u64_word(2), work())],
                mergeset_reds: vec![(Hash::from_u64_word(3), work())],
            },
        ];

        let _result1 = run_cascade(stack_1, cg, k, nca_1, &reachability, store.clone(), None, 0, 0);

        // Second subgroup: NCA = 3 (different key, should not reuse checkpoint)
        let nca_2 = Hash::from_u64_word(3);
        let stack_2: Vec<Mergeset> = vec![
            Mergeset { merging_chain_block: None, mergeset_blues: vec![], mergeset_reds: vec![] },
            Mergeset {
                merging_chain_block: Some(Hash::from_u64_word(3)),
                mergeset_blues: vec![(Hash::from_u64_word(3), work())],
                mergeset_reds: vec![(Hash::from_u64_word(2), work())],
            },
        ];

        let _result2 = run_cascade(stack_2, cg, k, nca_2, &reachability, store.clone(), None, 0, 0);

        // Verify both checkpoints exist with different keys
        let key_1 = UmcCascadeKey::new(cg.hash, k, nca_1, Hash::from_u64_word(2));
        let key_2 = UmcCascadeKey::new(cg.hash, k, nca_2, Hash::from_u64_word(3));

        assert!(store.get_checkpoint(key_1).unwrap().is_some(), "checkpoint for NCA1 should exist");
        assert!(store.get_checkpoint(key_2).unwrap().is_some(), "checkpoint for NCA2 should exist");
    }
}

#[cfg(test)]
mod voter_tests {
    use std::sync::Arc;

    use super::*;
    use crate::processes::dagknight::{
        umc_cascade_persistence::MemoryUmcCascadeStore,
        umc_voting::{UmcVoter, test_fixtures::Fixture},
    };

    #[test]
    fn test_segment_tree_voter_vote() {
        let fixture = Fixture::new();
        let voter =
            SegmentTreeUmcVoter::new(fixture.headers.clone(), Arc::new(MemoryUmcCascadeStore::new()), fixture.reachability.clone());
        let ctx = fixture.context();

        let result = voter.vote(&ctx);

        assert_eq!(result.virtual_score, fixture.expected_score(), "virtual score mismatch");
        assert!(result.accepted, "zone should be accepted");
        assert_eq!(result.voting_blocks, 16, "blues 11, 10, 9, 7, 6, 5, 4, 3, 2 + CG + reds 12..17 (gray red 8 excluded)");
        assert_eq!(result.flips, 0, "segment tree cascade has no flips on this zone");
        assert!(!result.from_checkpoint);
    }

    #[test]
    fn test_segment_tree_voter_checkpoint_reload() {
        let fixture = Fixture::new();
        let store = Arc::new(MemoryUmcCascadeStore::new());
        let voter = SegmentTreeUmcVoter::new(fixture.headers.clone(), store, fixture.reachability.clone());
        let ctx = fixture.context();

        // First vote: computes from scratch and persists checkpoints
        let result1 = voter.vote(&ctx);
        // Second vote: finds the checkpoint saved at chain block 11 and reloads from it
        let result2 = voter.vote(&ctx);

        assert!(!result1.from_checkpoint, "first vote must start from scratch");
        assert!(result2.from_checkpoint, "second vote must reload the persisted checkpoint");

        // The cascade outcome must be identical regardless of the checkpoint
        assert_eq!(result1.virtual_score, result2.virtual_score, "virtual score mismatch");
        assert_eq!(result1.accepted, result2.accepted, "accepted mismatch");
        assert_eq!(result1.flips, result2.flips, "flips mismatch");
        assert_eq!(result1.voting_blocks, result2.voting_blocks, "voting blocks mismatch");
    }
}
