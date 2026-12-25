//! The UMC scorer: one mutable working tree over any [`UmcTreeStore`],
//! navigated by an in-memory chain decomposition.
//!
//! The builder copies records on first edit (path copying), buffers them keyed
//! by coordinate, and publishes them as one immutable version. Child references
//! select exact records; updating one branch cannot alter another.
//!
//! Arrivals are scored exactly: leaves are grouped into chains, each an
//! ancestor-ordered path, so an arriving block's strict ancestors on a chain
//! form a contiguous prefix whose exclusive end one binary search finds; the
//! positions past that end are the block's non-ancestors there. The merged
//! non-ancestors of all chains are corrected out of one full-range addition,
//! so every leaf takes an arrival's signed work exactly when it is a strict
//! ancestor of the arriving block, whatever the blue set's shape. The
//! decomposition lives in memory only: it is derived from the anchor's
//! published leaves at open and rebuilt from published records every time.

use std::collections::{HashMap, HashSet};
use std::hash::Hash;

use kaspa_consensus_core::KType;
use kaspa_database::prelude::StoreResult;

use super::appendable_segment_tree_api::{AncestryProbe, AppendableSegmentTreeApi, Arrival, DeltaOutcome};
use super::umc_tree::PublishedVersion;
#[cfg(test)]
use super::umc_tree::{LeafScore, collect_scores};
use super::umc_tree::{NodeCoord, NodeRecord, NodeRef, Score, UmcTreeStore, VersionMetadata, bounds, child_of, min_opt};

/// The builder's ancestry oracle over leaf values: whether one leaf value is
/// a DAG ancestor of an arriving block. Oracles that answer reflexively are
/// handled; every strict search excludes the source explicitly.
type AncestryOracle<'a, T> = Box<dyn for<'p> Fn(AncestryProbe<'p, T>) -> bool + 'a>;

/// What a new builder extends and the id it publishes at: `extends` names the
/// published state to continue (`None` starts from scratch) and `publishes_at`
/// is the version id the caller resolved from the coloring registration or
/// reserved from the version map.
pub struct OpenTree {
    /// Published state to continue, or `None` for an initial state.
    pub extends: Option<u64>,
    /// Version id the builder's records publish at, trusted as given.
    pub publishes_at: u64,
}

/// One mutable working tree over any `UmcTreeStore`: copies records on first
/// edit, buffers them, and publishes them as one immutable version.
///
/// Reads through published records go to the store lazily, except the one
/// open-time pass that materializes the anchor's leaves to derive the chain
/// decomposition. Publishing consumes the builder. The version id is the one
/// passed at `begin`, so every record and reference the builder buffers
/// already carries the real published id.
pub struct TreeBuilder<'a, T: Clone + Eq + Hash, S: Score, St: UmcTreeStore<T, S> + ?Sized> {
    /// Store the builder reads published records from and publishes into.
    store: &'a St,
    /// K-partition of every store query this builder issues.
    k: KType,
    /// Version id under which this builder's records will be published.
    version: u64,
    /// Published state this builder extends, or `None` for an initial state.
    anchor_version: Option<u64>,
    /// Copy-on-write buffer of records edited or created by this builder.
    buffer: HashMap<NodeCoord, NodeRecord<T, S>>,
    /// Working root; `None` while the tree is empty.
    root: Option<NodeRef>,
    /// Height of the working root.
    root_height: u16,
    /// Number of leaves appended so far, inherited ones included.
    blue_count: u64,
    /// Ancestry oracle over leaf values, held for the builder's lifetime.
    is_ancestor: AncestryOracle<'a, T>,
    /// Leaf values by position, materialized from the anchor at open and grown by each append.
    values: Vec<T>,
    /// Leaf positions grouped by chain; each chain is an ancestor-ordered path.
    chains: Vec<Vec<u64>>,
    /// Values that already hold a leaf.
    leaf_set: HashSet<T>,
}

impl<'a, T: Clone + Eq + Hash, S: Score, St: UmcTreeStore<T, S> + ?Sized> TreeBuilder<'a, T, S, St> {
    /// Open a builder over `store` in partition `k`: from scratch, or
    /// extending the published state named by `open.extends`, publishing at
    /// `open.publishes_at` and consulting `is_ancestor` for all chain
    /// navigation.
    ///
    /// The open derives the chain decomposition from the anchor's published
    /// leaves in one pass; opening the same published state twice derives the
    /// same chains. Panics when `open.extends` names no published state of
    /// partition `k` (the builder expects anchor metadata to exist) or when
    /// the backing store read fails.
    pub(crate) fn begin(store: &'a St, k: KType, open: OpenTree, is_ancestor: impl Fn(AncestryProbe<'_, T>) -> bool + 'a) -> Self {
        let metadata = open
            .extends
            .map(|version| store.metadata(k, version).expect("anchor metadata read failed").expect("unknown anchor version"));
        let (root_height, blue_count, root) = match &metadata {
            None => (0, 0, None),
            Some(m) => (m.root_height, m.blue_count, m.root_version.map(|v| NodeRef { version: v, h: m.root_height, j: 0 })),
        };
        let mut builder = TreeBuilder {
            store,
            k,
            version: open.publishes_at,
            anchor_version: open.extends,
            buffer: HashMap::new(),
            root,
            root_height,
            blue_count,
            is_ancestor: Box::new(is_ancestor),
            values: Vec::new(),
            chains: Vec::new(),
            leaf_set: HashSet::new(),
        };
        builder.derive_chains();
        builder
    }

    /// Number of leaves appended so far, inherited ones included.
    /// Test scaffolding: production reads the blue count from a published state's metadata.
    #[cfg(test)]
    pub fn blue_count(&self) -> u64 {
        self.blue_count
    }

    /// Version id under which this builder's records will be published.
    /// Test scaffolding: callers chose the id before opening the builder.
    #[cfg(test)]
    pub fn version(&self) -> u64 {
        self.version
    }

    /// Materialize all leaf scores without editing records; costs O(n).
    /// Test scaffolding: production reads leaf scores of a published state through the store.
    #[cfg(test)]
    pub fn scores(&self) -> Vec<LeafScore<T, S>> {
        collect_scores(self.root, |r| Ok(self.load(r))).expect("loads inside one builder are infallible")
    }

    /// Derive the chain decomposition over the working tree's leaves in
    /// position order: each leaf joins the first chain whose tail is a DAG
    /// ancestor of it, else a fresh chain. Leaf positions are arrival order,
    /// so an open over a published state reproduces the decomposition that
    /// state's builder held. Read-only: nothing is loaded into the buffer.
    // ponytail: chain counts that degrade toward the leaf count degrade
    // per-arrival probes toward a flat scan and this derivation toward
    // O(L^2); the upgrade is a smarter open-time assignment, never new storage.
    fn derive_chains(&mut self) {
        if self.blue_count == 0 {
            return;
        }
        let mut leaves = Vec::with_capacity(self.blue_count as usize);
        self.scan_leaves(0, self.blue_count, &mut |position, value| leaves.push((position, value.clone())));
        for (position, value) in leaves {
            self.leaf_set.insert(value.clone());
            self.join_chain(position, &value);
            self.values.push(value);
        }
    }

    /// Chain id a new leaf with value `value` joins: the first chain whose
    /// tail is a DAG ancestor of the value, else a fresh chain.
    fn chain_for(&self, value: &T) -> usize {
        for (chain_id, chain) in self.chains.iter().enumerate() {
            let tail = &self.values[*chain.last().expect("a chain holds its tail") as usize];
            if (self.is_ancestor)(AncestryProbe { leaf: tail, block: value }) {
                return chain_id;
            }
        }
        self.chains.len()
    }

    /// Join the leaf at `position`, value `value`, to its chain: the first
    /// chain whose tail is a DAG ancestor of the value, else a fresh chain.
    fn join_chain(&mut self, position: u64, value: &T) {
        let chain_id = self.chain_for(value);
        if chain_id == self.chains.len() {
            self.chains.push(Vec::new());
        }
        self.chains[chain_id].push(position);
    }

    /// Exclusive end of `source`'s strict-ancestor prefix on `chain`, or
    /// `None` when the chain holds none of its strict ancestors. Chains are
    /// ancestor-ordered paths, so the ancestors form a contiguous prefix;
    /// the search excludes the source explicitly, wherever its own leaf sits.
    fn strict_ancestor_end(&self, chain: &[u64], source: &T) -> Option<usize> {
        let mut lo = 0usize;
        let mut hi = chain.len();
        while lo < hi {
            let mid = (lo + hi).div_ceil(2);
            let v_mid = &self.values[chain[mid - 1] as usize];
            if (self.is_ancestor)(AncestryProbe { leaf: v_mid, block: source }) {
                lo = mid;
            } else {
                hi = mid - 1;
            }
        }
        if lo > 0 && &self.values[chain[lo - 1] as usize] == source {
            lo -= 1;
        }
        (lo > 0).then_some(lo)
    }

    /// The UMC test at `deficit` over an already-read root minimum.
    fn meets_deficit(minimum: Option<S>, deficit: S) -> bool {
        minimum.is_none_or(|m| m >= -deficit)
    }

    /// Freeze the buffered records into the version to publish and close the
    /// builder. The caller publishes the result at the id passed at `begin`.
    pub fn finish(mut self) -> PublishedVersion<T, S> {
        let metadata = VersionMetadata {
            anchor_version: self.anchor_version,
            root_version: self.root.map(|r| r.version),
            root_height: self.root_height,
            blue_count: self.blue_count,
        };
        PublishedVersion { version: self.version, metadata, records: std::mem::take(&mut self.buffer) }
    }

    /// Publish the buffered records, close the builder, and return the version id,
    /// the one passed at `begin`. Fails with `KeyAlreadyExists` when that id
    /// already names a published state of this `k`; no new state is exposed
    /// either way.
    pub fn publish(self) -> StoreResult<u64> {
        let k = self.k;
        self.store.publish(k, self.finish())
    }

    /// Record at `r`, owned: buffered ones clone out, published ones come from
    /// the store. Panics on a missing record (an internal invariant).
    fn load(&self, r: NodeRef) -> NodeRecord<T, S> {
        if r.version == self.version {
            self.buffer.get(&NodeCoord { h: r.h, j: r.j }).expect("buffered record").clone()
        } else {
            self.store.get_node(self.k, r).expect("published record read failed").expect("published record")
        }
    }

    /// Minimum of the subtree at `r`; `None` when it has no leaves.
    fn minimum_of(&self, r: Option<NodeRef>) -> Option<S> {
        match r {
            None => None,
            Some(r) => match self.load(r) {
                NodeRecord::Leaf { minimum, .. } => Some(minimum),
                NodeRecord::Internal { minimum, .. } => minimum,
            },
        }
    }

    /// Copy-on-write edit: clone the record into the working buffer, apply `f`, return the fresh ref.
    fn edit(&mut self, r: NodeRef, f: impl FnOnce(&mut NodeRecord<T, S>)) -> NodeRef {
        let mut record = self.load(r);
        f(&mut record);
        self.buffer.insert(NodeCoord { h: r.h, j: r.j }, record);
        NodeRef { version: self.version, h: r.h, j: r.j }
    }

    /// Buffer a fresh record at a coordinate absent from the working tree.
    fn create(&mut self, h: u16, j: u64, record: NodeRecord<T, S>) -> NodeRef {
        debug_assert!(!self.buffer.contains_key(&NodeCoord { h, j }), "coordinate already created");
        let r = NodeRef { version: self.version, h, j };
        self.buffer.insert(NodeCoord { h, j }, record);
        r
    }

    /// Add `delta` to the subtree at `r` if present; a zero delta is a no-op.
    fn add(&mut self, r: Option<NodeRef>, delta: S) -> Option<NodeRef> {
        let r = r?;
        if delta.is_zero() {
            return Some(r);
        }
        Some(self.edit(r, |n| match n {
            NodeRecord::Leaf { minimum, .. } => *minimum = *minimum + delta,
            NodeRecord::Internal { minimum, pending_addition, .. } => {
                *minimum = minimum.map(|m| m + delta);
                *pending_addition = *pending_addition + delta;
            }
        }))
    }

    /// Move an internal node's pending addition into its existing children; absent children stay absent.
    fn push(&mut self, r: NodeRef) -> NodeRef {
        if r.h == 0 {
            return r;
        }
        let (delta, lv, rv) = match self.load(r) {
            NodeRecord::Internal { pending_addition, left_version, right_version, .. } => {
                (pending_addition, left_version, right_version)
            }
            _ => unreachable!("internal node expected"),
        };
        if delta.is_zero() {
            return r;
        }
        // Later leaves must not inherit votes from events before their insertion.
        let left = self.add(child_of(r, lv, 0), delta).map(|c| c.version);
        let right = self.add(child_of(r, rv, 1), delta).map(|c| c.version);
        self.edit(r, move |n| {
            let NodeRecord::Internal { pending_addition, left_version, right_version, .. } = n else {
                unreachable!("internal node expected")
            };
            *pending_addition = S::zero();
            *left_version = left;
            *right_version = right;
        })
    }

    /// Recompute an internal node's minimum from its children; requires a zero pending addition.
    fn pull(&mut self, r: NodeRef) -> NodeRef {
        let (lv, rv) = match self.load(r) {
            NodeRecord::Internal { pending_addition, left_version, right_version, .. } => {
                debug_assert!(pending_addition.is_zero());
                (left_version, right_version)
            }
            _ => unreachable!("internal node expected"),
        };
        let minimum = min_opt(self.minimum_of(child_of(r, lv, 0)), self.minimum_of(child_of(r, rv, 1)));
        self.edit(r, move |n| {
            let NodeRecord::Internal { minimum: m, .. } = n else { unreachable!("internal node expected") };
            *m = minimum;
        })
    }

    /// Recursive range addition of `delta` over `[a, b)` into the subtree at
    /// `r`. Returns the updated subtree ref, or `None` when the subtree is absent.
    fn range_add_ref(&mut self, r: Option<NodeRef>, a: u64, b: u64, delta: S) -> Option<NodeRef> {
        let r = r?;
        if a == b || delta.is_zero() {
            return Some(r);
        }
        let (lo, hi) = bounds(r);
        if b <= lo || hi <= a {
            return Some(r);
        }
        if a <= lo && hi <= b {
            return self.add(Some(r), delta);
        }
        let r = self.push(r);
        let (lv, rv) = match self.load(r) {
            NodeRecord::Internal { left_version, right_version, .. } => (left_version, right_version),
            _ => unreachable!("internal node expected"),
        };
        let left = self.range_add_ref(child_of(r, lv, 0), a, b, delta);
        let right = self.range_add_ref(child_of(r, rv, 1), a, b, delta);
        let r = self.edit(r, move |n| {
            let NodeRecord::Internal { left_version, right_version, .. } = n else { unreachable!("internal node expected") };
            *left_version = left.map(|c| c.version);
            *right_version = right.map(|c| c.version);
        });
        Some(self.pull(r))
    }

    /// Recursive hole correction: add `delta` at each leaf of `holes` (sorted,
    /// duplicate-free) through one shared traversal. The shared `cursor`
    /// advances as holes are consumed; a subtree starting past the current hole
    /// is returned untouched.
    fn visit_holes(&mut self, r: Option<NodeRef>, holes: &[u64], delta: S, cursor: &mut usize) -> Option<NodeRef> {
        let r = r?;
        if *cursor == holes.len() {
            return Some(r);
        }
        let (lo, hi) = bounds(r);
        if holes[*cursor] >= hi {
            return Some(r);
        }
        debug_assert!(holes[*cursor] >= lo);
        if r.h == 0 {
            *cursor += 1;
            return self.add(Some(r), delta);
        }
        let r = self.push(r);
        let (lv, rv) = match self.load(r) {
            NodeRecord::Internal { left_version, right_version, .. } => (left_version, right_version),
            _ => unreachable!("internal node expected"),
        };
        let left = self.visit_holes(child_of(r, lv, 0), holes, delta, cursor);
        let right = self.visit_holes(child_of(r, rv, 1), holes, delta, cursor);
        let r = self.edit(r, move |n| {
            let NodeRecord::Internal { left_version, right_version, .. } = n else { unreachable!("internal node expected") };
            *left_version = left.map(|c| c.version);
            *right_version = right.map(|c| c.version);
        });
        Some(self.pull(r))
    }

    /// Read-only hash traversal of the subtree at `r` restricted to `[a, b)`:
    /// visits `(leaf index, value)` pairs left to right without pushing lazy
    /// additions.
    fn scan_ref(&self, r: Option<NodeRef>, a: u64, b: u64, f: &mut impl FnMut(u64, &T)) {
        let r = match r {
            Some(r) if a < b => r,
            _ => return,
        };
        let (lo, hi) = bounds(r);
        if b <= lo || hi <= a {
            return;
        }
        match self.load(r) {
            // Hash-only traversal ignores lazy additions and never pushes.
            NodeRecord::Leaf { value, .. } => f(r.j, &value),
            NodeRecord::Internal { left_version, right_version, .. } => {
                self.scan_ref(child_of(r, left_version, 0), a, b, f);
                self.scan_ref(child_of(r, right_version, 1), a, b, f);
            }
        }
    }

    /// Value at the rightmost populated leaf of the subtree at `r`, owned.
    fn rightmost_value(&self, mut r: NodeRef) -> T {
        loop {
            if r.h == 0 {
                return match self.load(r) {
                    NodeRecord::Leaf { value, .. } => value,
                    NodeRecord::Internal { .. } => unreachable!("leaf expected"),
                };
            }
            let next = match self.load(r) {
                NodeRecord::Internal { left_version, right_version, .. } => {
                    child_of(r, right_version, 1).or_else(|| child_of(r, left_version, 0))
                }
                _ => unreachable!("internal node expected"),
            };
            r = next.expect("internal node has a child");
        }
    }

    /// Migration to a bigger tree: wrap the full old root as the left child of a fresh root one level higher.
    ///
    /// The fresh root carries no pending addition, so the tags held below it
    /// cannot reach leaves populated after the migration.
    fn grow_root(&mut self) {
        let old = self.root.expect("full tree has a root");
        let boundary = self.rightmost_value(old);
        let minimum = self.minimum_of(Some(old));
        self.root_height += 1;
        self.root = Some(self.create(
            self.root_height,
            0,
            NodeRecord::Internal {
                minimum,
                pending_addition: S::zero(),
                boundary: Some(boundary),
                left_version: Some(old.version),
                right_version: None,
            },
        ));
    }

    /// Insert leaf `i` (value `value`) under the node at `(h, j)`, creating the
    /// absent internals along the path; the boundary is set exactly when `i`
    /// lands at the left half's last position.
    fn insert_leaf(&mut self, r: Option<NodeRef>, h: u16, j: u64, i: u64, value: &T) -> NodeRef {
        debug_assert!((j << h) <= i && i < (j + 1) << h);
        if h == 0 {
            debug_assert!(r.is_none());
            return self.create(0, j, NodeRecord::Leaf { minimum: S::zero(), value: value.clone() });
        }
        let r = match r {
            Some(r) => r,
            None => self.create(
                h,
                j,
                NodeRecord::Internal {
                    minimum: None,
                    pending_addition: S::zero(),
                    boundary: None,
                    left_version: None,
                    right_version: None,
                },
            ),
        };
        // Push into existing children BEFORE creating the missing child.
        let r = self.push(r);
        let split = (2 * j + 1) << (h - 1);
        let (lv, rv) = match self.load(r) {
            NodeRecord::Internal { left_version, right_version, .. } => (left_version, right_version),
            _ => unreachable!("internal node expected"),
        };
        let (left_side, child) = if i < split {
            (true, self.insert_leaf(child_of(r, lv, 0), h - 1, 2 * j, i, value))
        } else {
            (false, self.insert_leaf(child_of(r, rv, 1), h - 1, 2 * j + 1, i, value))
        };
        let is_boundary = i == split - 1;
        let child_version = child.version;
        let r = self.edit(r, move |n| {
            let NodeRecord::Internal { boundary, left_version, right_version, .. } = n else { unreachable!("internal node expected") };
            if left_side {
                *left_version = Some(child_version);
            } else {
                *right_version = Some(child_version);
            }
            if is_boundary {
                *boundary = Some(value.clone());
            }
        });
        self.pull(r)
    }
}

impl<'a, T: Clone + Eq + Hash, S: Score, St: UmcTreeStore<T, S> + ?Sized> AppendableSegmentTreeApi<T, S>
    for TreeBuilder<'a, T, S, St>
{
    /// The new leaf joins the chain decomposition: the first chain whose tail
    /// is a DAG ancestor of the value, else a fresh chain.
    fn append_leaf(&mut self, value: T) {
        debug_assert!(!self.leaf_set.contains(&value), "a value never leaves twice");
        let i = self.blue_count;
        if i == 0 {
            self.root = Some(self.create(0, 0, NodeRecord::Leaf { minimum: S::zero(), value: value.clone() }));
            self.root_height = 0;
        } else {
            if i == 1u64 << self.root_height {
                self.grow_root();
            }
            let root = self.root.expect("grown tree has a root");
            self.root = Some(self.insert_leaf(Some(root), self.root_height, 0, i, &value));
        }
        self.blue_count += 1;
        self.join_chain(i, &value);
        self.values.push(value.clone());
        self.leaf_set.insert(value);
    }

    fn range_add(&mut self, a: u64, b: u64, delta: S) {
        self.root = self.range_add_ref(self.root, a, b, delta);
    }

    fn correct_holes(&mut self, holes: &[u64], delta: S) {
        if holes.is_empty() || delta.is_zero() {
            return;
        }
        let mut cursor = 0usize;
        self.root = self.visit_holes(self.root, holes, delta, &mut cursor);
        debug_assert_eq!(cursor, holes.len());
    }

    fn scan_leaves(&self, a: u64, b: u64, f: &mut impl FnMut(u64, &T)) {
        self.scan_ref(self.root, a, b, f);
    }

    fn apply(&mut self, arrival: Arrival<T, S>) {
        let n = self.blue_count;
        // The merged non-ancestors of all chains: each chain contributes the
        // free suffix past the arrival's strict-ancestor prefix on it.
        let mut holes: Vec<u64> = Vec::new();
        let mut has_strict_ancestor = false;
        for chain in &self.chains {
            match self.strict_ancestor_end(chain, &arrival.block) {
                Some(end) => {
                    has_strict_ancestor = true;
                    holes.extend_from_slice(&chain[end..]);
                }
                None => holes.extend_from_slice(chain),
            }
        }
        if has_strict_ancestor {
            let sign = if arrival.blue { arrival.work } else { -arrival.work };
            self.range_add(0, n, sign);
            holes.sort_unstable();
            self.correct_holes(&holes, -sign);
        }
        if arrival.blue && !self.leaf_set.contains(&arrival.block) {
            self.append_leaf(arrival.block);
        }
    }

    fn apply_delta(&mut self, events: impl IntoIterator<Item = Arrival<T, S>>, deficit: S) -> DeltaOutcome<S> {
        for arrival in events {
            self.apply(arrival);
        }
        let minimum = self.minimum_score();
        DeltaOutcome { accepted: Self::meets_deficit(minimum, deficit), minimum }
    }

    fn minimum_score(&self) -> Option<S> {
        self.minimum_of(self.root)
    }

    fn qualifies(&self, deficit: S) -> bool {
        Self::meets_deficit(self.minimum_score(), deficit)
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::collections::BTreeSet;

    use kaspa_math::Uint192;

    use super::*;
    use kaspa_database::create_temp_db;
    use kaspa_database::prelude::ConnBuilder;
    use rand::rngs::SmallRng;
    use rand::seq::SliceRandom;
    use rand::{Rng, SeedableRng};

    use super::super::umc_tree::test_support::{AnchorInput, anchor_key};
    use super::super::umc_tree::{Capacities, MemoryUmcTreeStore, UmcTreeStoreReader, UmcTreeStores};
    use crate::processes::dagknight::umc_voting::SignedWork;
    use kaspa_database::prelude::{VersionMap, VersionNamespaces};

    type Store = MemoryUmcTreeStore<u64, i64>;

    fn leaf_scores(pairs: &[(u64, i64)]) -> Vec<LeafScore<u64, i64>> {
        pairs.iter().map(|&(value, score)| LeafScore { value, score }).collect()
    }

    /// Open a builder at a freshly allocated unanchored id, consulting
    /// `is_ancestor` for all chain navigation.
    fn begin_fresh<'a, St: UmcTreeStore<u64, i64>, F: Fn(AncestryProbe<'_, u64>) -> bool + 'a>(
        store: &'a St,
        k: KType,
        extends: Option<u64>,
        is_ancestor: F,
    ) -> TreeBuilder<'a, u64, i64, St> {
        let publishes_at = store.allocate().unwrap();
        TreeBuilder::begin(store, k, OpenTree { extends, publishes_at }, is_ancestor)
    }

    /// The empty ancestry: no leaf is an ancestor of anything, so every
    /// appended leaf starts a fresh chain. For tests that exercise tree
    /// mechanics and storage rather than scoring.
    fn never(_: AncestryProbe<'_, u64>) -> bool {
        false
    }

    /// A root-wide lazy addition adjusts the root only; leaf records stay untouched.
    #[test]
    fn lazy_root_addition_leaves_leaf_records_untouched() {
        let store = Store::new();
        let mut b = begin_fresh(&store, 0, None, never);
        for v in 0..4 {
            b.append_leaf(v);
        }
        // Scores [3,2,1,0].
        b.range_add(0, 1, 3);
        b.range_add(1, 2, 2);
        b.range_add(2, 3, 1);
        assert_eq!(b.scores(), leaf_scores(&[(0, 3), (1, 2), (2, 1), (3, 0)]));

        // A red under all four: one root-wide subtraction, leaf records unchanged.
        b.range_add(0, 4, -1);
        assert_eq!(b.scores(), leaf_scores(&[(0, 2), (1, 1), (2, 0), (3, -1)]));
        assert_eq!(b.minimum_score(), Some(-1));
        let NodeRecord::Internal { pending_addition, .. } = b.load(b.root.unwrap()) else { panic!("internal root") };
        assert_eq!(pending_addition, -1);
        let NodeRecord::Leaf { minimum, .. } = b.load(NodeRef { version: b.version(), h: 0, j: 2 }) else { panic!("leaf") };
        assert_eq!(minimum, 1);
    }

    /// Appending at capacity grows the root and pushes pendings into existing
    /// leaves only; the new leaf starts at zero.
    #[test]
    fn grow_root_migration_applies_pendings() {
        let store = Store::new();
        let mut b = begin_fresh(&store, 0, None, never);
        for v in 0..4 {
            b.append_leaf(v);
        }
        b.range_add(0, 1, 3);
        b.range_add(1, 2, 2);
        b.range_add(2, 3, 1);
        // Park a pending addition at the root before growing: effective [5,4,3,2].
        b.range_add(0, 4, 2);
        // Appending at capacity 4 triggers the migration to a height-3 tree.
        b.append_leaf(4);
        assert_eq!(b.blue_count(), 5);
        let NodeRecord::Internal { boundary, .. } = b.load(b.root.unwrap()) else { panic!("internal root") };
        assert_eq!(boundary, Some(3), "new root boundary is the old tree's rightmost value");
        // The migration pushed the pending addition into existing leaves only; the new leaf starts at zero.
        assert_eq!(b.scores(), leaf_scores(&[(0, 5), (1, 4), (2, 3), (3, 2), (4, 0)]));
        assert_eq!(b.minimum_score(), Some(0));
    }

    /// The K=1 worked example: subtract [0,3), undo the hole at 1.
    #[test]
    fn correct_holes_matches_spec_example() {
        let store = Store::new();
        let mut b = begin_fresh(&store, 0, None, never);
        for v in 0..4 {
            b.append_leaf(v);
        }
        // K=1 worked example: scores [3,1,1,0]; red x from c: subtract [0,3), undo the hole at 1.
        b.range_add(0, 1, 3);
        b.range_add(1, 2, 1);
        b.range_add(2, 3, 1);
        b.range_add(0, 3, -1);
        b.correct_holes(&[1], 1);
        assert_eq!(b.scores(), leaf_scores(&[(0, 2), (1, 1), (2, 0), (3, 0)]));
    }

    /// Publishing freezes an immutable version; a builder anchored at it
    /// inherits root, height and blue count, and the anchor's records stay
    /// unchanged.
    #[test]
    fn publish_and_anchor_inheritance() {
        let store = Store::new();
        let v0 = {
            let mut b = begin_fresh(&store, 0, None, never);
            b.append_leaf(10);
            b.append_leaf(11);
            b.range_add(0, 2, 5);
            let v0 = b.publish().unwrap();
            assert_eq!(v0, 0, "the first plain publish takes the first id");
            v0
        };
        assert_eq!(store.scores(0, v0).unwrap(), leaf_scores(&[(10, 5), (11, 5)]));
        assert_eq!(store.metadata(0, v0).unwrap().map(|m| m.blue_count), Some(2));

        let v1 = {
            let mut b = begin_fresh(&store, 0, Some(v0), never);
            b.append_leaf(12);
            assert_eq!(b.blue_count(), 3);
            b.publish().unwrap()
        };
        // The inherited pending addition reaches only the anchor's leaves.
        assert_eq!(store.scores(0, v1).unwrap(), leaf_scores(&[(10, 5), (11, 5), (12, 0)]));
        assert_eq!(store.minimum_score(0, v1).unwrap(), Some(0));

        // The inherited leaf is shared, not copied: v1 wrote no record at it, and
        // v0's published records are unchanged.
        assert_eq!(store.get_node(0, NodeRef { version: v1, h: 0, j: 0 }).unwrap(), None, "v1 wrote no record at the inherited leaf");
        assert!(matches!(store.get_node(0, NodeRef { version: v1, h: 0, j: 2 }).unwrap(), Some(NodeRecord::Leaf { value: 12, .. })));
        assert_eq!(store.scores(0, v0).unwrap(), leaf_scores(&[(10, 5), (11, 5)]));
    }

    /// A state publishes at the id its registration reserved, so a later
    /// builder opens it through `resolve_anchor`; nothing registers an
    /// uninserted conflict; two keys publish at independent ids.
    #[test]
    fn registered_anchor_publishes_at_its_id() {
        let store = Store::new();
        let v0 = {
            let mut b = begin_fresh(&store, 0, None, never);
            b.append_leaf(1);
            b.publish().unwrap()
        };
        let unregistered = anchor_key(AnchorInput { root: 1, pov: 1, k: 0 });
        assert_eq!(store.resolve_anchor(&unregistered).unwrap(), None, "nothing registers an uninserted conflict");
        assert_eq!(store.metadata(0, v0).unwrap().map(|m| m.blue_count), Some(1), "the earlier state stands");

        let first = anchor_key(AnchorInput { root: 1, pov: 2, k: 0 });
        let first_id = store.register_version(first.clone()).unwrap();
        let v1 = {
            let publishes_at = first_id;
            let mut b = TreeBuilder::begin(&store, 0, OpenTree { extends: Some(v0), publishes_at }, never);
            b.append_leaf(2);
            b.publish().unwrap()
        };
        let second = anchor_key(AnchorInput { root: 1, pov: 3, k: 0 });
        let second_id = store.register_version(second.clone()).unwrap();
        let v2 = {
            let publishes_at = second_id;
            let mut b = TreeBuilder::begin(&store, 0, OpenTree { extends: Some(v1), publishes_at }, never);
            b.append_leaf(3);
            b.publish().unwrap()
        };
        assert_eq!(store.resolve_anchor(&first).unwrap(), Some(v1));
        assert_eq!(store.resolve_anchor(&second).unwrap(), Some(v2));
        assert_eq!((v1, v2), (first_id, second_id), "each state publishes at the id its registration reserved");
        assert_eq!(store.scores(0, v1).unwrap(), leaf_scores(&[(1, 0), (2, 0)]), "the first registered state is unchanged");
        let resumed = store.resolve_anchor(&first).unwrap();
        let b = begin_fresh(&store, 0, resumed, never);
        assert_eq!(b.scores(), leaf_scores(&[(1, 0), (2, 0)]));
    }

    /// The hash-only range scan never pushes lazy additions.
    #[test]
    fn scan_leaves_reads_without_pushing() {
        let store = Store::new();
        let mut b = begin_fresh(&store, 0, None, never);
        for v in 0..4 {
            b.append_leaf(v);
        }
        b.range_add(0, 4, 7);
        let mut scanned = Vec::new();
        b.scan_leaves(1, 3, &mut |j, v| scanned.push((j, *v)));
        assert_eq!(scanned, vec![(1, 1), (2, 2)]);
    }

    /// The same algorithm runs unchanged over the facade backed by a temp DB,
    /// proving the `St: UmcTreeStore` abstraction end to end.
    #[test]
    fn algorithm_against_facade_over_temp_db() {
        let (_lifetime, db) = create_temp_db!(ConnBuilder::default().with_files_limit(10));
        let stores = UmcTreeStores::<u64, i64>::new(
            db.clone(),
            VersionMap::new(db, VersionNamespaces::CONFLICT_ZONES, 0),
            Capacities { nodes: 100, metadata: 100 },
        );
        let v0 = {
            let mut b = begin_fresh(&stores, 3, None, never);
            for v in 0..4 {
                b.append_leaf(v);
            }
            b.range_add(0, 1, 3);
            b.range_add(1, 2, 1);
            b.range_add(2, 3, 1);
            b.range_add(0, 3, -1);
            b.correct_holes(&[1], 1);
            b.publish().unwrap()
        };
        assert_eq!(stores.scores(3, v0).unwrap(), leaf_scores(&[(0, 2), (1, 1), (2, 0), (3, 0)]));
        let v1 = {
            let mut b = begin_fresh(&stores, 3, Some(v0), never);
            b.append_leaf(4);
            b.range_add(0, 5, 5);
            b.publish().unwrap()
        };
        assert_eq!(stores.scores(3, v1).unwrap(), leaf_scores(&[(0, 7), (1, 6), (2, 5), (3, 5), (4, 5)]));
        assert_eq!(stores.minimum_score(3, v1).unwrap(), Some(5));
    }

    /// Shortcut for building one recorded arrival.
    fn event(block: u64, blue: bool, work: i64) -> Arrival<u64, i64> {
        Arrival { block, blue, work }
    }

    /// Brute-force DAG oracle: it stores each block's full strict-ancestor set
    /// and recomputes every blue score by summing the signed work of its strict
    /// descendants. It shares no logic with the tree: no segment structure, no
    /// chain decomposition, no ancestor search.
    /// The oracle keeps its tables behind `RefCell` so a shared ancestry
    /// closure can stay alive across later `add` calls.
    #[derive(Default)]
    struct DagOracle {
        past: RefCell<Vec<Vec<u64>>>,
    }

    impl DagOracle {
        /// Admit the next block with `parents`: its strict ancestors are each parent
        /// plus each parent's ancestors.
        fn add(&self, parents: &[u64]) {
            let mut ancestors = BTreeSet::new();
            for &parent in parents {
                ancestors.insert(parent);
                ancestors.extend(self.past.borrow()[parent as usize].iter().copied());
            }
            self.past.borrow_mut().push(ancestors.into_iter().collect());
        }

        /// Id the next admitted block will carry.
        fn next_id(&self) -> u64 {
            self.past.borrow().len() as u64
        }

        /// Whether `ancestor` is a strict ancestor of `block`.
        fn is_ancestor(&self, ancestor: u64, block: u64) -> bool {
            self.past.borrow()[block as usize].contains(&ancestor)
        }

        /// Ancestry closure for the builder: maps the leaf and arrival values
        /// through the oracle.
        fn probe(&self) -> impl Fn(AncestryProbe<'_, u64>) -> bool + '_ {
            move |AncestryProbe { leaf, block }| self.is_ancestor(*leaf, *block)
        }

        /// Ancestry closure answering reflexively, the way the production
        /// reachability service does: every block counts as its own ancestor.
        fn reflexive_probe(&self) -> impl Fn(AncestryProbe<'_, u64>) -> bool + '_ {
            move |AncestryProbe { leaf, block }| *leaf == *block || self.is_ancestor(*leaf, *block)
        }

        /// Blue leaves in first-arrival order, one per distinct value, each
        /// scored by the signed work of its strict descendants: one
        /// contribution per event occurrence, none from the leaf's own value.
        fn scores(&self, events: &[Arrival<u64, i64>]) -> Vec<LeafScore<u64, i64>> {
            let mut seen = BTreeSet::new();
            events
                .iter()
                .filter(|e| e.blue && seen.insert(e.block))
                .map(|e| LeafScore {
                    value: e.block,
                    score: events
                        .iter()
                        .filter(|d| self.is_ancestor(e.block, d.block))
                        .map(|d| if d.blue { d.work } else { -d.work })
                        .sum(),
                })
                .collect()
        }

        /// Minimum blue score, or `None` while no blue has arrived.
        fn minimum(&self, events: &[Arrival<u64, i64>]) -> Option<i64> {
            self.scores(events).iter().map(|leaf| leaf.score).min()
        }
    }

    /// The parent set of `block` when it extends only `block - 1` in a chain;
    /// block 0 has no parents.
    fn chain_parents(block: u64) -> Vec<u64> {
        (block > 0).then(|| block - 1).into_iter().collect()
    }

    /// Ancestry closure over a chain DAG: a block is an ancestor of exactly the
    /// later blocks.
    fn chain_ancestry(AncestryProbe { leaf, block }: AncestryProbe<'_, u64>) -> bool {
        *leaf < *block
    }

    /// Compare the whole working state against the oracle: leaf count, score
    /// vector, root minimum, and qualification at several deficits. Reads must
    /// not edit or buffer any record.
    fn check_builder(b: &TreeBuilder<'_, u64, i64, Store>, oracle: &DagOracle, events: &[Arrival<u64, i64>]) {
        let expected = oracle.scores(events);
        let minimum = expected.iter().map(|leaf| leaf.score).min();
        assert_eq!(b.blue_count(), expected.len() as u64);
        let buffer_before = b.buffer.clone();
        assert_eq!(b.scores(), expected, "leaf scores diverged from direct sums");
        assert_eq!(b.minimum_score(), minimum);
        for deficit in [0, 1, 7] {
            assert_eq!(b.qualifies(deficit), minimum.is_none_or(|m| m >= -deficit), "deficit {deficit}");
        }
        assert_eq!(b.buffer, buffer_before, "reading pushed or rewrote a record");
    }

    /// Compare a published state against the oracle: scores, root minimum, blue
    /// count, and qualification at several deficits.
    fn check_published(store: &Store, k: KType, version: u64, oracle: &DagOracle, events: &[Arrival<u64, i64>]) {
        let expected = oracle.scores(events);
        let minimum = expected.iter().map(|leaf| leaf.score).min();
        assert_eq!(store.scores(k, version).unwrap(), expected, "version {version}");
        assert_eq!(store.minimum_score(k, version).unwrap(), minimum, "version {version}");
        assert_eq!(store.metadata(k, version).unwrap().map(|m| m.blue_count), Some(expected.len() as u64));
        for deficit in [0, 1, 7] {
            assert_eq!(
                store.qualifies(k, version, deficit).unwrap(),
                minimum.is_none_or(|m| m >= -deficit),
                "version {version} deficit {deficit}"
            );
        }
    }

    /// Apply one weighted arrival, record it, and check the working state
    /// against the oracle: the returned qualification must match the oracle
    /// minimum at `deficit`.
    fn process_weighted(
        b: &mut TreeBuilder<'_, u64, i64, Store>,
        oracle: &DagOracle,
        events: &mut Vec<Arrival<u64, i64>>,
        e: Arrival<u64, i64>,
        deficit: i64,
    ) -> bool {
        events.push(e);
        b.apply(e);
        let result = b.qualifies(deficit);
        let minimum = oracle.minimum(events);
        assert_eq!(result, minimum.is_none_or(|m| m >= -deficit), "block {} answered {result} at minimum {minimum:?}", e.block);
        check_builder(b, oracle, events);
        result
    }

    /// Randomized batches and forks across fixed seeds and k values, with every
    /// block carrying its own nonzero work and arrivals drawn freely: blue sets
    /// of any shape, duplicate winners and double classifications included.
    /// Every intermediate working tree and every published history matches
    /// direct descendant-work sums in scores, minimum, and qualification.
    #[test]
    fn randomized_batches_and_forks_match_direct_scores() {
        for &k in &[0u16, 1, 3, 8] {
            for seed in 0u64..6 {
                let mut rng = SmallRng::seed_from_u64(100 * u64::from(k) + seed);
                let oracle = DagOracle::default();
                let store = Store::new();
                let mut histories: HashMap<Option<u64>, Vec<Arrival<u64, i64>>> = HashMap::from([(None, Vec::new())]);
                let mut anchor = None;
                for batch in 0..12 {
                    if batch % 3 == 2 {
                        let keys: Vec<Option<u64>> = histories.keys().copied().collect();
                        anchor = keys[rng.gen_range(0..keys.len())];
                    }
                    let mut events = histories[&anchor].clone();
                    let mut b = begin_fresh(&store, k, anchor, oracle.probe());
                    check_builder(&b, &oracle, &events);
                    for _ in 0..rng.gen_range(0..=7) {
                        let visible: Vec<u64> = events.iter().map(|e| e.block).collect();
                        // Re-firing an existing block draws a duplicate winner
                        // or a double classification; its ancestry is fixed.
                        let refire = !visible.is_empty() && rng.gen_bool(0.25);
                        let block = if refire { visible[rng.gen_range(0..visible.len())] } else { oracle.next_id() };
                        let parents: Vec<u64> = if refire || visible.is_empty() {
                            Vec::new()
                        } else if rng.gen_bool(0.35) {
                            visible[visible.len().saturating_sub(6)..].to_vec()
                        } else {
                            let pool = &visible[visible.len().saturating_sub(8)..];
                            let count = rng.gen_range(1..=pool.len().min(3));
                            pool.choose_multiple(&mut rng, count).copied().collect()
                        };
                        if !refire {
                            oracle.add(&parents);
                        }
                        let work = rng.gen_range(1..=9i64);
                        let mut blue = rng.gen_bool(0.7);
                        // A first-blue re-fire creates its leaf late; an earlier
                        // event of any strict descendant fired against no leaf
                        // and never reaches the new one, a state the production
                        // arrival order never builds. Keep such a re-fire as
                        // the red half of a double classification.
                        if blue
                            && refire
                            && !events.iter().any(|e| e.blue && e.block == block)
                            && events.iter().any(|e| oracle.is_ancestor(block, e.block))
                        {
                            blue = false;
                        }
                        let deficit = rng.gen_range(0..=10i64);
                        process_weighted(&mut b, &oracle, &mut events, event(block, blue, work), deficit);
                    }
                    anchor = Some(b.publish().unwrap());
                    histories.insert(anchor, events);
                }
                for (version, events) in &histories {
                    if let Some(version) = version {
                        check_published(&store, k, *version, &oracle, events);
                    }
                }
            }
        }
    }

    /// An empty tree qualifies vacuously, a red-only run never grows a tree no
    /// matter the work its reds carry, and a blue over red-only history starts
    /// a fresh tree whose single leaf scores zero because earlier reds cannot
    /// be its ancestors. A red with no blue ancestor over that non-empty tree
    /// still changes nothing.
    #[test]
    fn empty_and_red_only_states_qualify() {
        let oracle = DagOracle::default();
        let store = Store::new();
        let mut events = Vec::new();
        let mut b = begin_fresh(&store, 0, None, oracle.probe());
        check_builder(&b, &oracle, &events);
        assert!(b.apply_delta(std::iter::empty(), 0).accepted);
        let empty = b.publish().unwrap();
        check_published(&store, 0, empty, &oracle, &events);
        assert_eq!(store.metadata(0, empty).unwrap().expect("empty metadata").root_version, None);

        let mut b = begin_fresh(&store, 0, Some(empty), oracle.probe());
        for block in 0..6u64 {
            oracle.add(&chain_parents(block));
            assert!(process_weighted(&mut b, &oracle, &mut events, event(block, false, 3 + block as i64), 0));
        }
        let red_only = b.publish().unwrap();
        assert_eq!(store.metadata(0, red_only).unwrap().expect("red-only metadata").root_version, None);
        check_published(&store, 0, red_only, &oracle, &events);

        // The first blue leaf is not an ancestor of the earlier reds, so the
        // tree starts fresh at zero.
        let mut b = begin_fresh(&store, 0, Some(red_only), oracle.probe());
        oracle.add(&[5]);
        assert!(process_weighted(&mut b, &oracle, &mut events, event(6, true, 7), 0));
        assert_eq!(b.scores(), leaf_scores(&[(6, 0)]));
        // A red whose only parent is an old red has no blue ancestor even over
        // a non-empty tree: nothing changes.
        oracle.add(&[5]);
        assert!(process_weighted(&mut b, &oracle, &mut events, event(7, false, 9), 0));
        assert_eq!(b.scores(), leaf_scores(&[(6, 0)]));
        let version = b.publish().unwrap();
        check_published(&store, 0, version, &oracle, &events);
    }

    /// A duplicate blue winner keeps one leaf: each of its arrivals pays its
    /// work to its strict ancestors once more, and its own leaf gains nothing
    /// either time. A block carries one fixed work, so both arrivals carry it.
    #[test]
    fn duplicate_blue_winner_keeps_one_leaf() {
        let oracle = DagOracle::default();
        oracle.add(&[]);
        oracle.add(&[0]);
        let probe = oracle.reflexive_probe();
        let store = Store::new();
        let mut events = Vec::new();
        let mut b = begin_fresh(&store, 0, None, probe);
        process_weighted(&mut b, &oracle, &mut events, event(0, true, 5), 0);
        process_weighted(&mut b, &oracle, &mut events, event(1, true, 3), 0);
        // Block 1 wins a second packet: its work reaches its ancestor per
        // occurrence, while the winner never leafs twice and never pays itself.
        process_weighted(&mut b, &oracle, &mut events, event(1, true, 3), 0);
        assert_eq!(b.scores(), leaf_scores(&[(0, 6), (1, 0)]));
    }

    /// A block blue in one coloring and red in a later one keeps its single
    /// leaf: its own red never hits it, and its ancestors net zero, both
    /// classifications carrying the block's one fixed work.
    #[test]
    fn recolored_block_never_hits_its_own_leaf() {
        let oracle = DagOracle::default();
        oracle.add(&[]);
        oracle.add(&[0]);
        let probe = oracle.reflexive_probe();
        let store = Store::new();
        let mut events = Vec::new();
        let mut b = begin_fresh(&store, 0, None, probe);
        process_weighted(&mut b, &oracle, &mut events, event(0, true, 5), 0);
        process_weighted(&mut b, &oracle, &mut events, event(1, true, 3), 0);
        process_weighted(&mut b, &oracle, &mut events, event(1, false, 3), 0);
        assert_eq!(b.scores(), leaf_scores(&[(0, 0), (1, 0)]));
    }

    /// Two DAG-incomparable winners: the later winner's work never reaches the
    /// earlier winner's leaf, and the empty k-partition answers exactly.
    #[test]
    fn incomparable_winners_never_pay_each_other() {
        let oracle = DagOracle::default();
        oracle.add(&[]);
        oracle.add(&[]);
        let probe = oracle.reflexive_probe();
        let store = Store::new();
        let mut events = Vec::new();
        let mut b = begin_fresh(&store, 0, None, probe);
        process_weighted(&mut b, &oracle, &mut events, event(0, true, 5), 0);
        process_weighted(&mut b, &oracle, &mut events, event(1, true, 3), 0);
        assert_eq!(b.scores(), leaf_scores(&[(0, 0), (1, 0)]));
    }

    /// Two opens of one published state derive the same chains: the same
    /// arrival applied over each lands on identical leaf scores and blue count,
    /// whatever the multi-chain shape the anchor holds.
    #[test]
    fn two_opens_of_one_state_derive_the_same_answer() {
        // A branching DAG: 0 roots two chains, 1 and 2 extend 0, 3 and 4 extend
        // each of them, 5 merges both tips.
        let oracle = DagOracle::default();
        for (_, parents) in [(0u64, vec![]), (1, vec![0]), (2, vec![0]), (3, vec![1]), (4, vec![2]), (5, vec![3, 4])] {
            oracle.add(&parents);
        }
        let store = Store::new();
        let anchor_events = vec![event(0, true, 2), event(1, true, 3), event(2, true, 3), event(3, true, 1), event(4, true, 1)];
        let anchor = {
            let mut b = begin_fresh(&store, 2, None, oracle.probe());
            b.apply_delta(anchor_events.iter().copied(), 0);
            b.publish().unwrap()
        };

        let first = {
            let mut b = begin_fresh(&store, 2, Some(anchor), oracle.probe());
            b.apply(event(5, true, 8));
            b.publish().unwrap()
        };
        let second = {
            let mut b = begin_fresh(&store, 2, Some(anchor), oracle.probe());
            b.apply(event(5, true, 8));
            b.publish().unwrap()
        };

        assert_ne!(first, second, "the two publishes take different ids");
        assert_eq!(store.scores(2, first).unwrap(), store.scores(2, second).unwrap());
        assert_eq!(store.metadata(2, first).unwrap().map(|m| m.blue_count), store.metadata(2, second).unwrap().map(|m| m.blue_count));
        let mut events = anchor_events.clone();
        events.push(event(5, true, 8));
        check_published(&store, 2, first, &oracle, &events);
        check_published(&store, 2, second, &oracle, &events);
    }

    /// A blue adds its work to every existing leaf, yet the appended leaf
    /// starts at zero: old leaves gain the work, the new leaf nothing, and the
    /// root grows one level exactly when the old tree was full.
    #[test]
    fn blue_root_addition_does_not_leak_into_the_appended_leaf() {
        for n in [1u64, 3, 4, 5, 8] {
            let oracle = DagOracle::default();
            let store = Store::new();
            let mut events = Vec::new();
            let mut b = begin_fresh(&store, 0, None, oracle.probe());
            for block in 0..n + 6 {
                oracle.add(&chain_parents(block));
                process_weighted(&mut b, &oracle, &mut events, event(block, block < n, 1 + block as i64), 0);
            }
            let anchor = b.publish().unwrap();
            let old_events = events.clone();
            let old_scores = store.scores(0, anchor).unwrap();
            let old_height = store.metadata(0, anchor).unwrap().expect("anchor metadata").root_height;

            let mut b = begin_fresh(&store, 0, Some(anchor), oracle.probe());
            let new_blue = n + 6;
            oracle.add(&[new_blue - 1]);
            let work = 4;
            process_weighted(&mut b, &oracle, &mut events, event(new_blue, true, work), 0);
            let mut expected: Vec<_> =
                old_scores.iter().map(|leaf| LeafScore { value: leaf.value, score: leaf.score + work }).collect();
            expected.push(LeafScore { value: new_blue, score: 0 });
            assert_eq!(b.scores(), expected, "n={n}");
            let updated = b.publish().unwrap();

            let grew = n & (n - 1) == 0;
            assert_eq!(
                store.metadata(0, updated).unwrap().expect("updated metadata").root_height,
                old_height + u16::from(grew),
                "n={n}"
            );
            check_published(&store, 0, anchor, &oracle, &old_events);
            check_published(&store, 0, updated, &oracle, &events);
        }
    }

    /// A red with no blue ancestor over a non-empty tree is a no-op: nothing is
    /// buffered, and the published state keeps the anchor's root and lineage.
    #[test]
    fn red_without_blue_ancestors_keeps_inherited_root() {
        let oracle = DagOracle::default();
        oracle.add(&[]);
        oracle.add(&[0]);
        oracle.add(&[0]);
        let events = vec![event(0, false, 5), event(1, true, 3)];
        let store = Store::new();
        let anchor = {
            let mut b = begin_fresh(&store, 0, None, oracle.probe());
            b.apply_delta(events.iter().copied(), 0);
            b.publish().unwrap()
        };

        let mut b = begin_fresh(&store, 0, Some(anchor), oracle.probe());
        let mut events = events.clone();
        process_weighted(&mut b, &oracle, &mut events, event(2, false, 7), 0);
        assert!(b.buffer.is_empty(), "a no-op red must not touch any record");
        let version = b.publish().unwrap();
        assert_eq!(
            store.metadata(0, version).unwrap().expect("version metadata").root_version,
            store.metadata(0, anchor).unwrap().expect("anchor metadata").root_version
        );
        assert_eq!(store.metadata(0, version).unwrap().expect("version metadata").anchor_version, Some(anchor));
        check_published(&store, 0, anchor, &oracle, &events);
        check_published(&store, 0, version, &oracle, &events);
    }

    /// Two builders extending the same anchor with divergent deltas put their
    /// own leaf values at the same coordinates and keep independent scores; the
    /// anchor's published state answers unchanged.
    #[test]
    fn forks_get_different_leaves_at_same_coordinates() {
        let oracle = DagOracle::default();
        for (_, parents) in [(0u64, vec![]), (1, vec![0]), (2, vec![1]), (3, vec![0]), (4, vec![2]), (5, vec![3])] {
            oracle.add(&parents);
        }
        let store = Store::new();
        let base = vec![event(0, true, 2), event(1, true, 3)];
        let anchor = {
            let mut b = begin_fresh(&store, 1, None, oracle.probe());
            b.apply_delta(base.iter().copied(), 0);
            b.publish().unwrap()
        };
        let mut left_events = base.clone();
        let left_version = {
            let mut b = begin_fresh(&store, 1, Some(anchor), oracle.probe());
            process_weighted(&mut b, &oracle, &mut left_events, event(2, true, 5), 0);
            process_weighted(&mut b, &oracle, &mut left_events, event(4, false, 4), 0);
            b.publish().unwrap()
        };
        let mut right_events = base.clone();
        let right_version = {
            let mut b = begin_fresh(&store, 1, Some(anchor), oracle.probe());
            process_weighted(&mut b, &oracle, &mut right_events, event(3, true, 6), 0);
            process_weighted(&mut b, &oracle, &mut right_events, event(5, false, 8), 0);
            b.publish().unwrap()
        };
        assert_ne!(left_version, right_version);
        assert_eq!(store.scores(1, left_version).unwrap()[2].value, 2);
        assert_eq!(store.scores(1, right_version).unwrap()[2].value, 3);
        check_published(&store, 1, anchor, &oracle, &base);
        check_published(&store, 1, left_version, &oracle, &left_events);
        check_published(&store, 1, right_version, &oracle, &right_events);
    }

    /// A negative root minimum is not terminal: a blue descendant restores its
    /// ancestors' scores. After a red drags the minimum to minus its own work,
    /// a blue child adds its work back to every ancestor leaf, and its own zero
    /// leaf lifts the minimum to zero.
    #[test]
    fn negative_root_recovers_on_blue_descendant() {
        let oracle = DagOracle::default();
        let store = Store::new();
        let mut events = Vec::new();
        let mut b = begin_fresh(&store, 1, None, oracle.probe());
        oracle.add(&[]);
        assert!(process_weighted(&mut b, &oracle, &mut events, event(0, true, 1), 0));
        assert_eq!(b.minimum_score(), Some(0));

        oracle.add(&[0]);
        assert!(!process_weighted(&mut b, &oracle, &mut events, event(1, false, 3), 0));
        assert_eq!(b.minimum_score(), Some(-3), "the red drags the root minimum to minus its work");

        oracle.add(&[1]);
        assert!(process_weighted(&mut b, &oracle, &mut events, event(2, true, 5), 0));
        assert_eq!(b.scores(), leaf_scores(&[(0, 2), (2, 0)]));
        assert_eq!(b.minimum_score(), Some(0), "the blue descendant restores the minimum");
    }

    /// `qualifies` is a pure query parameter: the same state answers
    /// differently per deficit without changing a single score, and a tree with
    /// no leaves qualifies vacuously at every deficit.
    #[test]
    fn qualifies_is_a_pure_query_parameter() {
        let oracle = DagOracle::default();
        let store = Store::new();
        let mut events = Vec::new();
        let mut b = begin_fresh(&store, 1, None, oracle.probe());
        oracle.add(&[]);
        oracle.add(&[0]);
        process_weighted(&mut b, &oracle, &mut events, event(0, true, 2), 0);
        process_weighted(&mut b, &oracle, &mut events, event(1, false, 5), 0);
        // The blue leaf scores -5: its own work never reaches it, the red's does.
        let scores = b.scores();
        let buffer = b.buffer.clone();
        assert_eq!(b.minimum_score(), Some(-5));
        assert!(!b.qualifies(0));
        assert!(!b.qualifies(4), "-5 is below the allowance -4");
        assert!(b.qualifies(5), "-5 exactly meets the allowance -5");
        assert!(b.qualifies(100));
        assert_eq!(b.scores(), scores, "qualification queries must not mutate the tree");
        assert_eq!(b.buffer, buffer, "qualification queries must not buffer records");
        drop(b);

        let b = begin_fresh(&store, 1, None, oracle.probe());
        for deficit in [0, 5, 1000] {
            assert!(b.qualifies(deficit), "an empty tree qualifies at deficit {deficit}");
        }
    }

    /// Feeding a run of arrivals through `apply_delta` lands on the same state
    /// as applying them one by one: a mid-run failed qualification does not
    /// stop maintenance, and a later blue descendant restores it.
    #[test]
    fn apply_delta_matches_stepwise_applications() {
        let oracle = DagOracle::default();
        for (_, parents) in [(0u64, vec![]), (1, vec![0]), (2, vec![0]), (3, vec![1, 2]), (4, vec![2]), (5, vec![3, 4])] {
            oracle.add(&parents);
        }
        let run =
            vec![event(0, true, 1), event(1, true, 2), event(2, true, 2), event(3, true, 2), event(4, false, 9), event(5, true, 8)];
        let store = Store::new();
        let (stepwise_scores, stepwise_minimum, stepwise_version) = {
            let mut b = begin_fresh(&store, 1, None, oracle.probe());
            let mut events = Vec::new();
            let mut results = Vec::new();
            for &e in &run {
                results.push(process_weighted(&mut b, &oracle, &mut events, e, 0));
            }
            assert_eq!(results, vec![true, true, true, true, false, true], "a failed qualification must not stop maintenance");
            let scores = b.scores();
            let minimum = b.minimum_score();
            (scores, minimum, b.publish().unwrap())
        };
        let batch_version = {
            let mut b = begin_fresh(&store, 1, None, oracle.probe());
            let outcome = b.apply_delta(run.iter().copied(), 0);
            assert!(outcome.accepted);
            assert_eq!(b.scores(), stepwise_scores);
            assert_eq!(outcome.minimum, stepwise_minimum);
            for deficit in [0, 1, 7] {
                assert_eq!(b.qualifies(deficit), stepwise_minimum.is_none_or(|m| m >= -deficit), "deficit {deficit}");
            }
            b.publish().unwrap()
        };
        check_published(&store, 1, stepwise_version, &oracle, &run);
        check_published(&store, 1, batch_version, &oracle, &run);
    }

    /// Signed 192-bit work arithmetic end to end: the path exercises negation
    /// through range additions and the negated zero allowance in the deficit
    /// comparison.
    #[test]
    fn signed_work_scores_negate_end_to_end() {
        let work = |n: u64| SignedWork::from(Uint192::from_u64(n));
        let store = MemoryUmcTreeStore::<u64, SignedWork>::new();
        let publishes_at = store.allocate().unwrap();
        let mut b = TreeBuilder::begin(&store, 1, OpenTree { extends: None, publishes_at }, chain_ancestry);
        b.apply(Arrival { block: 0, blue: true, work: work(7) });
        b.apply(Arrival { block: 1, blue: true, work: work(3) });
        assert!(b.qualifies(work(0)), "the two blues sit at zero");
        // A red over both blues subtracts its full work from each of them.
        b.apply(Arrival { block: 2, blue: false, work: work(5) });
        assert!(!b.qualifies(work(3)), "one blue sits below the allowance");
        assert_eq!(
            b.scores(),
            vec![LeafScore { value: 0, score: work(0) - work(2) }, LeafScore { value: 1, score: work(0) - work(5) }]
        );
        assert_eq!(b.minimum_score(), Some(work(0) - work(5)));
        assert!(!b.qualifies(work(3)));
        assert!(b.qualifies(work(5)));
    }
}
