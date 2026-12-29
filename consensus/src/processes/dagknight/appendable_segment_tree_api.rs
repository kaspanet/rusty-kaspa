//! The scorer contract for the appendable segment tree: one working min-tree
//! over a version store, scoring block arrivals by strict descendant work.
//!
//! The caller keeps the blue set a K-cluster, sends arrivals topologically,
//! and fires each block once per state it extends. Under that contract every
//! arrival's signed work lands on exactly its strict-ancestor leaves, gained
//! for a blue and lost for a red; a leaf holding the arriving block's own
//! value never takes that block's event.

/// One reachability probe: the leaf value `leaf` tested for ancestry of the incoming `block`.
pub struct AncestryProbe<'a, T> {
    /// Candidate leaf value.
    pub leaf: &'a T,
    /// Incoming block under test.
    pub block: &'a T,
}

/// One supplied block arrival: the block itself, its color, and the work-weighted
/// vote it contributes to every strict-ancestor leaf's score.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Arrival<T, S> {
    /// The arriving block; a blue arrival appends it as the new leaf value.
    pub block: T,
    /// Supplied color: blue arrivals append a leaf and vote positively, red ones only vote.
    pub blue: bool,
    /// Weight added to (blue) or subtracted from (red) the score of each strict-ancestor leaf.
    pub work: S,
}

/// Result of applying a run of arrivals: whether the final state passes the
/// UMC test at the applied `deficit`, and the root minimum the test rests on.
pub struct DeltaOutcome<S> {
    /// Whether the state after the run passes the UMC test at `deficit`.
    pub accepted: bool,
    /// Root minimum of the state after the run, or `None` when it has no leaves.
    pub minimum: Option<S>,
}

/// Maintenance of one working tree over a version store, exact under the caller's K-cluster contract: scores only ever move by the signed work of arrivals.
pub trait AppendableSegmentTreeApi<T, S> {
    /// Appends `value` as a new leaf after all existing leaves, starting at score zero.
    /// The value must not already hold a leaf.
    fn append_leaf(&mut self, value: T);

    /// Add `delta` to every leaf score in `[a, b)`, lazily where whole
    /// subtrees are covered.
    fn range_add(&mut self, a: u64, b: u64, delta: S);

    /// Add `delta` at each leaf index in `holes` (sorted, duplicate-free) via
    /// one shared traversal.
    fn correct_holes(&mut self, holes: &[u64], delta: S);

    /// Visit `(leaf index, value)` pairs in `[a, b)` left to right, read-only.
    fn scan_leaves(&self, a: u64, b: u64, f: &mut impl FnMut(u64, &T));

    /// Apply one supplied arrival: a red with no strict-ancestor leaf is a no-op; a blue appends its leaf after its event, once per value.
    fn apply(&mut self, arrival: Arrival<T, S>);

    /// Apply a run of arrivals in order and return the final state's
    /// [`DeltaOutcome`]: its qualification at `deficit` and the root minimum
    /// the test rests on.
    fn apply_delta(&mut self, events: impl IntoIterator<Item = Arrival<T, S>>, deficit: S) -> DeltaOutcome<S>;

    /// Root minimum of the working tree; `None` when it has no leaves.
    fn minimum_score(&self) -> Option<S>;

    /// Whether the working state passes the UMC test at `deficit`: the root
    /// minimum is at least `-deficit`; a tree with no leaves qualifies
    /// vacuously.
    fn qualifies(&self, deficit: S) -> bool;
}
