//! The tree-based UMC vote: the virtual mergeset is applied over the published
//! UMC tree states and the zone qualifies when the working tree's root minimum
//! stays within the deficit. The vote publishes nothing.

use std::sync::Arc;

use kaspa_consensus_core::KType;
use kaspa_core::debug;
use kaspa_hashes::Hash;
use num_traits::Zero;
use parking_lot::Mutex;

use crate::{
    model::{
        services::reachability::{MTReachabilityService, ReachabilityService},
        stores::{headers::HeaderStoreReader, reachability::ReachabilityStoreReader},
    },
    processes::{
        dagknight::{
            umc_tree::{AncestryProbe, Arrival, OpenTree, UmcTreeStore, UmcTreeStoreReader, UmcTreeStores},
            umc_voting::{CascadeResult, SignedWork, UmcVoter, UmcVotingContext},
        },
        difficulty::calc_work,
    },
};

/// The vote's deficit parameter: `isqrt(k)` units of the conflict genesis's block work.
pub fn umc_deficit_work<O: HeaderStoreReader>(k: KType, conflict_genesis: Hash, headers: &Arc<O>) -> SignedWork {
    let bits = headers.get_bits(conflict_genesis).expect("conflict genesis header missing");
    SignedWork::from(calc_work(bits) * u64::from(k.isqrt()))
}

/// UMC voter over the UMC tree. Resumes the virtual selected parent's published
/// state, applies the virtual mergeset over it, and qualifies the working tree
/// at the deficit. A published state missing below the tip (a crash hole) walks
/// the chain down to the first published state and replays the skipped blocks'
/// mergesets before the virtual arrivals.
pub struct TreeUmcVoter<O: HeaderStoreReader, R: ReachabilityStoreReader + Clone> {
    headers_store: Arc<O>,
    reachability_service: MTReachabilityService<R>,
    store: Arc<Mutex<UmcTreeStores<Hash, SignedWork>>>,
    deficit: SignedWork,
}

impl<O: HeaderStoreReader, R: ReachabilityStoreReader + Clone> TreeUmcVoter<O, R> {
    /// Creates a voter over the given tree store, qualifying the working tree at `deficit`.
    pub fn new(
        headers_store: Arc<O>,
        reachability_service: MTReachabilityService<R>,
        store: Arc<Mutex<UmcTreeStores<Hash, SignedWork>>>,
        deficit: SignedWork,
    ) -> Self {
        Self { headers_store, reachability_service, store, deficit }
    }
}

impl<O: HeaderStoreReader, R: ReachabilityStoreReader + Clone> UmcVoter for TreeUmcVoter<O, R> {
    fn vote(&self, ctx: &UmcVotingContext<'_>) -> CascadeResult {
        let k = ctx.k;
        let conflict_genesis = ctx.conflict_genesis;
        let reader = ctx.coloring_reader;
        let work = |hash: Hash| SignedWork::from(calc_work(self.headers_store.get_bits(hash).expect("zone block header missing")));
        let is_ancestor = |probe: AncestryProbe<'_, Hash>| self.reachability_service.is_dag_ancestor_of(*probe.leaf, *probe.block);

        let mut tree = self.store.lock();

        // Walk down the selected-parent chain past holes to the first published
        // state; the blocks stepped over replay bottom-up before the virtual
        // arrivals, each one exactly the arrivals a state build applies. The
        // walk stops at the conflict genesis: with even the genesis state
        // missing, the whole zone replays from scratch.
        let mut skipped: Vec<Hash> = Vec::new();
        let mut current = ctx.virtual_cd.selected_parent;
        // The resumed state's id and its leaf count, or `None` for a from-scratch replay.
        let mut resumed: Option<(u64, u64)> = None;
        loop {
            let state = tree
                .resolve_anchor(&reader.anchor_key(current))
                .expect("anchor resolution failed")
                .and_then(|id| tree.metadata(k, id).expect("state metadata read failed").map(|metadata| (id, metadata.blue_count)));
            if let Some(state) = state {
                resumed = Some(state);
                break;
            }
            skipped.push(current);
            if current == conflict_genesis {
                break;
            }
            current = reader.get_coloring_data(current).selected_parent;
        }

        let mut events: Vec<Arrival<Hash, SignedWork>> = Vec::new();
        for &block in skipped.iter().rev() {
            let cd = reader.get_coloring_data(block);
            for &blue in cd.mergeset_blues.iter().skip(1) {
                events.push(Arrival { block: blue, blue: true, work: work(blue) });
            }
            events.push(Arrival { block, blue: true, work: work(block) });
            if !cd.mergeset_reds.is_empty() {
                let gray_bound = self.reachability_service.get_next_chain_ancestor(block, conflict_genesis);
                for &red in cd.mergeset_reds.iter() {
                    if !self.reachability_service.is_chain_ancestor_of(gray_bound, red) {
                        events.push(Arrival { block: red, blue: false, work: work(red) });
                    }
                }
            }
        }

        // The virtual mergeset's arrivals: the merged blues beyond the selected
        // parent (index 0 is the tip, already a leaf) and the reds the subgroup's
        // gray bound does not exclude.
        for &blue in ctx.virtual_cd.mergeset_blues.iter().skip(1) {
            events.push(Arrival { block: blue, blue: true, work: work(blue) });
        }
        let gray_bound = self.reachability_service.get_next_chain_ancestor(ctx.subgroup[0], conflict_genesis);
        for &red in ctx.virtual_cd.mergeset_reds.iter() {
            if !self.reachability_service.is_chain_ancestor_of(gray_bound, red) {
                events.push(Arrival { block: red, blue: false, work: work(red) });
            }
        }

        let voting_blocks = events.len() as u64;
        let applied_blues = events.iter().filter(|arrival| arrival.blue).count() as u64;
        let estimated_effort_saved = resumed.as_ref().map_or(0, |(_, blue_count)| *blue_count);
        let from_checkpoint = resumed.is_some() && skipped.is_empty();

        // The working tree builds at a transient id off the shared id image and
        // is dropped after the decision: no state is published, no durable id burned.
        let publishes_at = tree.reserve_transient_id().expect("transient id reservation failed");
        let mut builder = tree.begin(k, OpenTree { extends: resumed.map(|(id, _)| id), publishes_at });
        let accepted = builder.apply_delta(events, self.deficit, &is_ancestor);
        let virtual_score = builder.minimum_score().unwrap_or_else(SignedWork::zero);

        debug!(
            "umc tree vote: k={} | deficit={} | accepted={} | from_checkpoint={} | voting_blocks={} | effort_saved={} | effort_total={}",
            k,
            self.deficit,
            accepted,
            from_checkpoint,
            voting_blocks,
            estimated_effort_saved,
            estimated_effort_saved + applied_blues
        );

        CascadeResult {
            virtual_score,
            accepted,
            voting_blocks,
            from_checkpoint,
            estimated_effort_saved,
            estimated_effort_total: estimated_effort_saved + applied_blues,
        }
    }
}
