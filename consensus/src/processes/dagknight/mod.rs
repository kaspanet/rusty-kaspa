use std::sync::Arc;
use std::sync::atomic::AtomicU64;
use std::sync::atomic::Ordering;

use kaspa_consensus_core::KType;
use kaspa_hashes::Hash;

mod appendable_segment_tree_api;
mod appendable_segment_tree_impl;
pub use appendable_segment_tree_api::{AncestryProbe, AppendableSegmentTreeApi, Arrival, DeltaOutcome};
pub use appendable_segment_tree_impl::{OpenTree, TreeBuilder};
pub mod chain_coloring_iterator;
pub mod manager;
pub mod protocol;
pub mod rank_search;
pub mod stores;
pub mod tie_breaking;
pub mod topology_iterator;
#[cfg(any(test, feature = "baseline-debugging"))]
mod umc_baseline;
pub mod umc_tree;
mod umc_tree_voter;
pub mod umc_voting;

pub use stores::DagKnightStores;

pub struct GroupMetadata {
    /// The subgroup's next chain ancestor above the conflict genesis (its NCA).
    /// Also the tie-break discriminator as it's guaranteed unique per side, so the tie-break
    /// comparator is a total order.
    nca: Hash,
    subgroup: Arc<Vec<Hash>>,
    k: KType,
}

/// UMC voting performance counters.
#[derive(Default)]
pub struct DagknightCounters {
    /// Total UMC voting calls
    total_calls: AtomicU64,
    /// Total voting blocks (blues + reds, excluding grays) across all voting calls
    total_voting_blocks: AtomicU64,
    /// Total voting blocks the tree votes actually applied, beyond what the resumed speculative states already covered
    #[cfg(any(feature = "baseline-debugging", feature = "speculative-debugging"))]
    total_applied_blocks: AtomicU64,
    /// Total voting blocks of the voted zones, the effort a from-scratch vote would spend
    #[cfg(any(feature = "baseline-debugging", feature = "speculative-debugging"))]
    total_zone_blocks: AtomicU64,
    /// Votes answered from or extended on the subgroup's published speculative state
    #[cfg(any(feature = "baseline-debugging", feature = "speculative-debugging"))]
    total_from_speculative: AtomicU64,
    /// Votes rebuilt from the selected parent's committed state
    #[cfg(any(feature = "baseline-debugging", feature = "speculative-debugging"))]
    total_from_committed: AtomicU64,
    /// Votes answered from a content-key hit with zero applies
    #[cfg(feature = "speculative-debugging")]
    from_content_key: AtomicU64,
    /// Fallbacks forced by the extension checks failing on colors or membership: a parent move is a normal miss, a content-key hit is a reuse, and neither counts
    #[cfg(feature = "speculative-debugging")]
    rebuilds_by_reclassification: AtomicU64,
    /// Arrivals the shadow decides applied: what the pure committed path would have applied per vote
    #[cfg(feature = "speculative-debugging")]
    shadow_applied: AtomicU64,
    /// Baseline accepted, tree rejected
    #[cfg(feature = "baseline-debugging")]
    baseline_accepted_tree_rejected: AtomicU64,
    /// Baseline rejected, tree accepted
    #[cfg(feature = "baseline-debugging")]
    baseline_rejected_tree_accepted: AtomicU64,
}

impl DagknightCounters {
    /// A counters struct with every counter at zero.
    pub fn new() -> Self {
        Self {
            total_calls: AtomicU64::new(0),
            total_voting_blocks: AtomicU64::new(0),
            #[cfg(any(feature = "baseline-debugging", feature = "speculative-debugging"))]
            total_applied_blocks: AtomicU64::new(0),
            #[cfg(any(feature = "baseline-debugging", feature = "speculative-debugging"))]
            total_zone_blocks: AtomicU64::new(0),
            #[cfg(any(feature = "baseline-debugging", feature = "speculative-debugging"))]
            total_from_speculative: AtomicU64::new(0),
            #[cfg(any(feature = "baseline-debugging", feature = "speculative-debugging"))]
            total_from_committed: AtomicU64::new(0),
            #[cfg(feature = "speculative-debugging")]
            from_content_key: AtomicU64::new(0),
            #[cfg(feature = "speculative-debugging")]
            rebuilds_by_reclassification: AtomicU64::new(0),
            #[cfg(feature = "speculative-debugging")]
            shadow_applied: AtomicU64::new(0),
            #[cfg(feature = "baseline-debugging")]
            baseline_accepted_tree_rejected: AtomicU64::new(0),
            #[cfg(feature = "baseline-debugging")]
            baseline_rejected_tree_accepted: AtomicU64::new(0),
        }
    }

    /// Record voting performance statistics from a single vote.
    pub fn record_vote_stats(&self, voting_blocks: u64) {
        self.total_calls.fetch_add(1, Ordering::Relaxed);
        self.total_voting_blocks.fetch_add(voting_blocks, Ordering::Relaxed);
    }

    /// Record how much of a vote's run the tree actually applied (the arrivals beyond what the resumed speculative state already covered) and whether the run resumed the subgroup's published speculative state or rebuilt from the committed anchor.
    #[cfg(any(feature = "baseline-debugging", feature = "speculative-debugging"))]
    pub fn record_speculative_stats(&self, applied_blocks: u64, from_speculative: bool) {
        self.total_applied_blocks.fetch_add(applied_blocks, Ordering::Relaxed);
        if from_speculative {
            self.total_from_speculative.fetch_add(1, Ordering::Relaxed);
        } else {
            self.total_from_committed.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// Record the voted zone's voting blocks: the effort a from-scratch vote would spend on it.
    #[cfg(any(feature = "baseline-debugging", feature = "speculative-debugging"))]
    pub fn record_zone_blocks(&self, zone_blocks: u64) {
        self.total_zone_blocks.fetch_add(zone_blocks, Ordering::Relaxed);
    }

    /// Record a vote answered from a content-key hit with zero applies.
    #[cfg(feature = "speculative-debugging")]
    pub fn record_from_content_key(&self) {
        self.from_content_key.fetch_add(1, Ordering::Relaxed);
    }

    /// Record a fallback the extension checks forced by failing on colors or membership.
    #[cfg(feature = "speculative-debugging")]
    pub fn record_rebuilds_by_reclassification(&self, rebuilds: u64) {
        self.rebuilds_by_reclassification.fetch_add(rebuilds, Ordering::Relaxed);
    }

    /// Record the arrivals a shadow decide applied: the pure committed path's effort for the same votes.
    #[cfg(feature = "speculative-debugging")]
    pub fn record_shadow_applied(&self, applied: u64) {
        self.shadow_applied.fetch_add(applied, Ordering::Relaxed);
    }

    /// Record a directional disagreement between the baseline and the tree vote.
    #[cfg(feature = "baseline-debugging")]
    pub fn record_baseline_disagreement(&self, baseline_accepted: bool, tree_accepted: bool) {
        match (baseline_accepted, tree_accepted) {
            (true, false) => {
                self.baseline_accepted_tree_rejected.fetch_add(1, Ordering::Relaxed);
            }
            (false, true) => {
                self.baseline_rejected_tree_accepted.fetch_add(1, Ordering::Relaxed);
            }
            _ => {} // agreement: nothing to record
        }
    }

    /// Take a point-in-time snapshot of all counters.
    pub fn snapshot(&self) -> DagknightCountersSnapshot {
        DagknightCountersSnapshot {
            total_calls: self.total_calls.load(Ordering::Relaxed),
            total_voting_blocks: self.total_voting_blocks.load(Ordering::Relaxed),
            #[cfg(any(feature = "baseline-debugging", feature = "speculative-debugging"))]
            total_applied_blocks: self.total_applied_blocks.load(Ordering::Relaxed),
            #[cfg(any(feature = "baseline-debugging", feature = "speculative-debugging"))]
            total_zone_blocks: self.total_zone_blocks.load(Ordering::Relaxed),
            #[cfg(any(feature = "baseline-debugging", feature = "speculative-debugging"))]
            total_from_speculative: self.total_from_speculative.load(Ordering::Relaxed),
            #[cfg(any(feature = "baseline-debugging", feature = "speculative-debugging"))]
            total_from_committed: self.total_from_committed.load(Ordering::Relaxed),
            #[cfg(feature = "speculative-debugging")]
            from_content_key: self.from_content_key.load(Ordering::Relaxed),
            #[cfg(feature = "speculative-debugging")]
            rebuilds_by_reclassification: self.rebuilds_by_reclassification.load(Ordering::Relaxed),
            #[cfg(feature = "speculative-debugging")]
            shadow_applied: self.shadow_applied.load(Ordering::Relaxed),
            #[cfg(feature = "baseline-debugging")]
            baseline_accepted_tree_rejected: self.baseline_accepted_tree_rejected.load(Ordering::Relaxed),
            #[cfg(feature = "baseline-debugging")]
            baseline_rejected_tree_accepted: self.baseline_rejected_tree_accepted.load(Ordering::Relaxed),
        }
    }
}

/// Point-in-time snapshot of UMC voting counters.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct DagknightCountersSnapshot {
    pub total_calls: u64,
    pub total_voting_blocks: u64,
    /// Voting blocks the tree votes actually applied
    #[cfg(any(feature = "baseline-debugging", feature = "speculative-debugging"))]
    pub total_applied_blocks: u64,
    /// Voting blocks of the voted zones, the effort a from-scratch vote would spend
    #[cfg(any(feature = "baseline-debugging", feature = "speculative-debugging"))]
    pub total_zone_blocks: u64,
    /// Votes answered from or extended on the subgroup's published speculative state
    #[cfg(any(feature = "baseline-debugging", feature = "speculative-debugging"))]
    pub total_from_speculative: u64,
    /// Votes rebuilt from the selected parent's committed state
    #[cfg(any(feature = "baseline-debugging", feature = "speculative-debugging"))]
    pub total_from_committed: u64,
    /// Votes answered from a content-key hit with zero applies
    #[cfg(feature = "speculative-debugging")]
    pub from_content_key: u64,
    /// Fallbacks forced by the extension checks failing on colors or membership
    #[cfg(feature = "speculative-debugging")]
    pub rebuilds_by_reclassification: u64,
    /// Arrivals the shadow decides applied
    #[cfg(feature = "speculative-debugging")]
    pub shadow_applied: u64,
    /// Calls where the baseline accepted and the tree rejected
    #[cfg(feature = "baseline-debugging")]
    pub baseline_accepted_tree_rejected: u64,
    /// Calls where the baseline rejected and the tree accepted
    #[cfg(feature = "baseline-debugging")]
    pub baseline_rejected_tree_accepted: u64,
}

impl DagknightCountersSnapshot {
    /// Average voting blocks per voting call.
    pub fn avg_voting_blocks_per_call(&self) -> f64 {
        if self.total_calls == 0 { 0.0 } else { self.total_voting_blocks as f64 / self.total_calls as f64 }
    }

    /// Share of the votes answered from the subgroup's published speculative state, in percent.
    #[cfg(any(feature = "baseline-debugging", feature = "speculative-debugging"))]
    pub fn speculative_hit_rate(&self) -> f64 {
        let total = self.total_from_speculative + self.total_from_committed;
        if total == 0 { 0.0 } else { 100.0 * self.total_from_speculative as f64 / total as f64 }
    }

    /// Estimated share of the zone effort the persisted states (committed chain plus speculative runs) saved the votes from applying, in percent.
    #[cfg(any(feature = "baseline-debugging", feature = "speculative-debugging"))]
    pub fn effort_saved(&self) -> f64 {
        if self.total_zone_blocks == 0 {
            0.0
        } else {
            100.0 * (self.total_zone_blocks - self.total_applied_blocks) as f64 / self.total_zone_blocks as f64
        }
    }

    /// Percentage of calls where the baseline accepted and the tree rejected.
    #[cfg(feature = "baseline-debugging")]
    pub fn baseline_accepted_tree_rejected_percentage(&self) -> f64 {
        if self.total_calls == 0 { 0.0 } else { self.baseline_accepted_tree_rejected as f64 / self.total_calls as f64 * 100.0 }
    }

    /// Percentage of calls where the baseline rejected and the tree accepted.
    #[cfg(feature = "baseline-debugging")]
    pub fn baseline_rejected_tree_accepted_percentage(&self) -> f64 {
        if self.total_calls == 0 { 0.0 } else { self.baseline_rejected_tree_accepted as f64 / self.total_calls as f64 * 100.0 }
    }
}
