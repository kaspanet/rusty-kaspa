//! The tree-based UMC vote: the virtual mergeset is applied over the published
//! UMC tree states and the zone qualifies when the working tree's root minimum
//! stays within the deficit. The vote publishes nothing.

use std::sync::Arc;

use kaspa_consensus_core::KType;
use kaspa_core::debug;
use kaspa_hashes::Hash;
use num_traits::Zero;

use crate::{
    model::{
        services::reachability::{MTReachabilityService, ReachabilityService},
        stores::{conflict_zone_coloring::ConflictZoneColoringKey, headers::HeaderStoreReader, reachability::ReachabilityStoreReader},
    },
    processes::{
        dagknight::{
            AncestryProbe, AppendableSegmentTreeApi, Arrival, DeltaOutcome, OpenTree,
            umc_tree::{UmcTreeStoreReader, UmcTreeStores},
            umc_voting::{SignedWork, UmcVoter, UmcVotingContext, VoteResult, foreign_reds, merged_blues},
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
/// at the deficit.
pub struct TreeUmcVoter<O: HeaderStoreReader, R: ReachabilityStoreReader + Clone> {
    /// Headers of the zone's blocks, for their work.
    headers_store: Arc<O>,
    /// Reachability behind the ancestry probes.
    reachability_service: MTReachabilityService<R>,
    /// The UMC tree the vote reads and publishes states through.
    store: Arc<UmcTreeStores<Hash, SignedWork>>,
    /// Work the root minimum may fall short of.
    deficit: SignedWork,
}

impl<O: HeaderStoreReader, R: ReachabilityStoreReader + Clone> TreeUmcVoter<O, R> {
    /// Creates a voter over the given tree store, qualifying the working tree at `deficit`.
    pub fn new(
        headers_store: Arc<O>,
        reachability_service: MTReachabilityService<R>,
        store: Arc<UmcTreeStores<Hash, SignedWork>>,
        deficit: SignedWork,
    ) -> Self {
        Self { headers_store, reachability_service, store, deficit }
    }
}

impl<O: HeaderStoreReader, R: ReachabilityStoreReader + Clone> UmcVoter for TreeUmcVoter<O, R> {
    fn vote(&self, ctx: &UmcVotingContext<'_>) -> VoteResult {
        let work = |hash: Hash| SignedWork::from(calc_work(self.headers_store.get_bits(hash).expect("zone block header missing")));
        let events = self.zone_events(ctx, &work);
        let is_ancestor = |probe: AncestryProbe<'_, Hash>| self.reachability_service.is_dag_ancestor_of(*probe.leaf, *probe.block);
        let (accepted, minimum) = self.decide(ctx, &events, &is_ancestor);
        let root_minimum = minimum.unwrap_or_else(SignedWork::zero);

        debug!(
            "umc tree vote: k={} | deficit={} | accepted={} | root_minimum={} | voting_blocks={}",
            ctx.k,
            self.deficit,
            accepted,
            root_minimum,
            events.len()
        );

        VoteResult { root_minimum, accepted, voting_blocks: events.len() as u64 }
    }
}

impl<O: HeaderStoreReader, R: ReachabilityStoreReader + Clone> TreeUmcVoter<O, R> {
    /// The vote's arrival run, oldest first: the virtual mergeset's blues
    /// beyond the selected parent and the reds of the sides the subgroup does
    /// not belong to.
    fn zone_events(&self, ctx: &UmcVotingContext<'_>, work: &impl Fn(Hash) -> SignedWork) -> Vec<Arrival<Hash, SignedWork>> {
        let mut events: Vec<Arrival<Hash, SignedWork>> = merged_blues(ctx.virtual_cd, work).collect();
        events.extend(foreign_reds(ctx.virtual_cd, ctx.subgroup[0], ctx.conflict_genesis, &self.reachability_service, work));
        events
    }

    /// Resolve the vote over `events`: resume the virtual selected parent's
    /// published state, apply the whole run over it and return the
    /// qualification and the root minimum it rests on.
    fn decide(
        &self,
        ctx: &UmcVotingContext<'_>,
        events: &[Arrival<Hash, SignedWork>],
        is_ancestor: &impl Fn(AncestryProbe<'_, Hash>) -> bool,
    ) -> (bool, Option<SignedWork>) {
        let tree = &self.store;
        let key = ConflictZoneColoringKey::new(ctx.conflict_genesis, ctx.virtual_cd.selected_anchor, ctx.k, false);
        let extends = tree
            .resolve_anchor(&key)
            .expect("anchor resolution failed")
            .expect("the virtual selected parent is a colored chain block, so it is registered");
        // The working tree builds at a transient id off the shared id image and
        // is dropped after the decision: no state is published, no id becomes durable.
        let publishes_at = tree.reserve_id().expect("transient id reservation failed");
        let mut builder = tree.begin(ctx.k, OpenTree { extends: Some(extends), publishes_at: publishes_at.get() }, is_ancestor);
        let DeltaOutcome { accepted, minimum } = builder.apply_delta(events.iter().copied(), self.deficit);
        (accepted, minimum)
    }
}
