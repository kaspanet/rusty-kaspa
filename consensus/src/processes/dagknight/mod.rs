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
#[cfg(test)]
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
}

impl DagknightCounters {
    /// A counters struct with every counter at zero.
    pub fn new() -> Self {
        Self { total_calls: AtomicU64::new(0), total_voting_blocks: AtomicU64::new(0) }
    }

    /// Record voting performance statistics from a single vote.
    pub fn record_vote_stats(&self, voting_blocks: u64) {
        self.total_calls.fetch_add(1, Ordering::Relaxed);
        self.total_voting_blocks.fetch_add(voting_blocks, Ordering::Relaxed);
    }

    /// Take a point-in-time snapshot of all counters.
    pub fn snapshot(&self) -> DagknightCountersSnapshot {
        DagknightCountersSnapshot {
            total_calls: self.total_calls.load(Ordering::Relaxed),
            total_voting_blocks: self.total_voting_blocks.load(Ordering::Relaxed),
        }
    }
}

/// Point-in-time snapshot of UMC voting counters.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct DagknightCountersSnapshot {
    pub total_calls: u64,
    pub total_voting_blocks: u64,
}

impl DagknightCountersSnapshot {
    /// Average voting blocks per voting call.
    pub fn avg_voting_blocks_per_call(&self) -> f64 {
        if self.total_calls == 0 { 0.0 } else { self.total_voting_blocks as f64 / self.total_calls as f64 }
    }
}
