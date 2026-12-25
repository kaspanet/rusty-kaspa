//! The tree-based UMC vote: the virtual mergeset is applied over the published UMC tree states and the zone qualifies when the working tree's root minimum stays within the deficit. The vote resolves its view's content key first: a hit answers from the published state with zero applies, a miss registers the key and publishes the working tree at its id as the subgroup's speculative state, so the next vote for the same subgroup extends it instead of replaying the mergeset.
//!
//! A run extends the subgroup's previous run when it selects the same parent, every arrival of the previous run is among its own arrivals with the same color, and no arrival new to the run is an ancestor of one already applied. Only the arrivals new to the run are applied, in the new run's order, blues before reds within the run.
//!
//! The head of a valid extension equals a from-scratch application of the same arrivals over the committed state. The scorer's arithmetic is exact under the zone's K-cluster contract: every arrival's effect is the signed work of its strict descendants, so a leaf's score is a sum over the applied arrival multiset that does not depend on the arrangement of the leaves. The guards are the conditions under which the sums the extension accumulates equal that multiset: the same selected parent keeps the committed base, the membership and color conditions keep a previously applied arrival from applying twice or with a changed color, and the ancestry condition with the blues-before-reds order of a run keeps an applied arrival's write from missing a leaf appended after it. The ancestry condition covers what order alone does not: a block that was gray for the previous vote (own subgroup, so never an arrival) can turn blue later while an arrival descending from it stays in the mergeset.

use std::sync::Arc;

use kaspa_consensus_core::{BlockHashMap, KType};
use kaspa_core::debug;
use kaspa_database::prelude::StoreError;
use kaspa_hashes::{BlockHash, Hash};
use num_traits::Zero;

#[cfg(any(feature = "baseline-debugging", feature = "speculative-debugging"))]
use crate::processes::dagknight::DagknightCounters;
use crate::{
    model::{
        services::reachability::{MTReachabilityService, ReachabilityService},
        stores::{conflict_zone_coloring::ConflictZoneColoringKey, headers::HeaderStoreReader, reachability::ReachabilityStoreReader},
    },
    processes::{
        dagknight::{
            AncestryProbe, AppendableSegmentTreeApi, Arrival, DeltaOutcome, OpenTree,
            umc_tree::{SpeculativeEntry, SpeculativeKey, UmcTreeStore, UmcTreeStoreReader, UmcTreeStores},
            umc_voting::{ForeignRedsSubgroup, SignedWork, UmcVoter, UmcVotingContext, VoteResult, foreign_reds, merged_blues},
        },
        difficulty::calc_work,
    },
};

/// The vote's deficit parameter: `isqrt(k)` units of the conflict genesis's block work.
pub fn umc_deficit_work<O: HeaderStoreReader>(k: KType, conflict_genesis: Hash, headers: &Arc<O>) -> SignedWork {
    let bits = headers.get_bits(conflict_genesis).expect("conflict genesis header missing");
    SignedWork::from(calc_work(bits) * u64::from(k.isqrt()))
}

/// UMC voter over the UMC tree. Resolves the view's content key first, then resumes the virtual selected parent's published state, applies the virtual mergeset over it, qualifies the working tree at the deficit, and publishes the working tree as the subgroup's speculative state.
pub struct TreeUmcVoter<O: HeaderStoreReader, R: ReachabilityStoreReader + Clone> {
    /// Headers of the zone's blocks, for their work.
    headers_store: Arc<O>,
    /// Reachability behind the ancestry probes.
    reachability_service: MTReachabilityService<R>,
    /// The UMC tree the vote reads and publishes states through.
    store: Arc<UmcTreeStores<Hash, SignedWork>>,
    /// Work the root minimum may fall short of.
    deficit: SignedWork,
    /// Where the applied-arrival counter is recorded, when enabled.
    #[cfg(any(feature = "baseline-debugging", feature = "speculative-debugging"))]
    counters: Option<Arc<DagknightCounters>>,
    /// Skips the subgroups' speculative states entirely: every run builds pure committed, for isolating the incremental layer's contribution.
    no_speculative: bool,
}

impl<O: HeaderStoreReader, R: ReachabilityStoreReader + Clone> TreeUmcVoter<O, R> {
    /// Creates a voter over the given tree store, qualifying the working tree at `deficit`.
    pub fn new(
        headers_store: Arc<O>,
        reachability_service: MTReachabilityService<R>,
        store: Arc<UmcTreeStores<Hash, SignedWork>>,
        deficit: SignedWork,
    ) -> Self {
        Self {
            headers_store,
            reachability_service,
            store,
            deficit,
            #[cfg(any(feature = "baseline-debugging", feature = "speculative-debugging"))]
            counters: None,
            no_speculative: false,
        }
    }

    /// Records the applied-arrival counter of each vote into `counters`.
    #[cfg(any(feature = "baseline-debugging", feature = "speculative-debugging"))]
    pub fn with_counters(mut self, counters: Arc<DagknightCounters>) -> Self {
        self.counters = Some(counters);
        self
    }

    /// Selects pure committed runs: the subgroup's speculative state is never resumed, so a vote that builds applies its whole run over the selected parent's committed state; a view the zone already built still answers from the content key with zero applies.
    pub fn with_no_speculative(mut self, no_speculative: bool) -> Self {
        self.no_speculative = no_speculative;
        self
    }

    /// The vote's arrival run, oldest first: the virtual mergeset's blues
    /// beyond the selected parent and the reds of the other subgroups.
    fn zone_events(&self, ctx: &UmcVotingContext<'_>) -> Vec<Arrival<Hash, SignedWork>> {
        let work = |hash: Hash| SignedWork::from(calc_work(self.headers_store.get_bits(hash).expect("zone block header missing")));
        let mut events: Vec<Arrival<Hash, SignedWork>> = merged_blues(ctx.virtual_cd, &work).collect();
        events.extend(foreign_reds(
            ctx.virtual_cd,
            ForeignRedsSubgroup { subgroup_block: ctx.subgroup[0], conflict_genesis: ctx.conflict_genesis },
            &self.reachability_service,
            &work,
        ));
        events
    }

    /// Content key of a virtual vote view: the hash of the zone root, the k partition, the subgroup's next chain ancestor, the selected anchor, and the colored arrival multiset in block order. The multiset is the whole voting identity of the view: a block's work follows its header, and under exact arithmetic two views with the same multiset land on the same scores whatever their internal mergeset order, so identical views resolve the same key everywhere. The profile and the byte layout are part of the stored identity: a change re-registers every view.
    pub(crate) fn content_key(&self, ctx: &UmcVotingContext<'_>, events: &[Arrival<Hash, SignedWork>]) -> ConflictZoneColoringKey {
        let nca = self.reachability_service.get_next_chain_ancestor(ctx.subgroup[0], ctx.conflict_genesis);
        let mut pairs: Vec<(Hash, u8)> = events.iter().map(|arrival| (arrival.block, u8::from(arrival.blue))).collect();
        pairs.sort_unstable_by_key(|&(block, _)| block);
        let mut hasher = BlockHash::new();
        hasher.write(ctx.conflict_genesis.as_slice());
        hasher.write(ctx.k.to_be_bytes());
        hasher.write(nca.as_slice());
        hasher.write(ctx.virtual_cd.selected_anchor.as_slice());
        for &(block, color) in &pairs {
            hasher.write(block.as_slice());
            hasher.write([color]);
        }
        ConflictZoneColoringKey::new(ctx.conflict_genesis, hasher.finalize(), ctx.k, false)
    }

    /// Resolve the vote over `events`: the view's content key first, so a view the zone has already built answers from its published state with zero applies; a view new to the zone registers its key, builds on what [`Self::speculative_resume`] picks and publishes at the registered id whatever the deficit says.
    /// A registration whose publish never committed rebuilds at the id the key already has.
    /// A publish that lost the id to a concurrent vote for the identical view answers from the state that won it.
    /// Returns the qualification, the root minimum it rests on, and the state the answer came from.
    fn decide(&self, ctx: &UmcVotingContext<'_>, events: &[Arrival<Hash, SignedWork>]) -> (bool, Option<SignedWork>, u64) {
        let is_ancestor = |probe: AncestryProbe<'_, Hash>| self.reachability_service.is_dag_ancestor_of(*probe.leaf, *probe.block);
        let tree = &self.store;
        let k = ctx.k;
        let sp = ctx.virtual_cd.selected_anchor;
        let content_key = self.content_key(ctx, events);
        if let Some(id) = tree.resolve_anchor(&content_key).expect("content key resolution failed")
            && tree.metadata(k, id).expect("content state metadata read failed").is_some()
        {
            // The zone built this exact view before: its published state answers.
            let accepted = tree.qualifies(k, id, self.deficit).expect("content state qualification read failed");
            let minimum = tree.minimum_score(k, id).expect("content state minimum read failed");
            #[cfg(feature = "speculative-debugging")]
            if let Some(counters) = &self.counters {
                counters.record_from_content_key();
            }
            return (accepted, minimum, id);
        }
        let committed_key = ConflictZoneColoringKey::new(ctx.conflict_genesis, sp, k, false);
        let committed = tree
            .resolve_anchor(&committed_key)
            .expect("anchor resolution failed")
            .expect("the virtual selected parent is a colored chain block, so it is registered");
        let nca = self.reachability_service.get_next_chain_ancestor(ctx.subgroup[0], ctx.conflict_genesis);
        let subgroup_key = SpeculativeKey::new(ctx.conflict_genesis, k, nca);
        let resume = self.speculative_resume(tree, &subgroup_key, sp, events, committed);
        #[cfg(any(feature = "baseline-debugging", feature = "speculative-debugging"))]
        if let Some(counters) = &self.counters {
            counters.record_speculative_stats(resume.run.len() as u64, resume.extends != committed);
        }

        if resume.run.is_empty() {
            // The subgroup's previous run already carries this vote's arrivals while the view's content key is not registered: the state the entry points at answers, and nothing publishes.
            let accepted = tree.qualifies(k, resume.extends, self.deficit).expect("speculative qualification read failed");
            let minimum = tree.minimum_score(k, resume.extends).expect("speculative minimum read failed");
            return (accepted, minimum, resume.extends);
        }
        // A view new to the zone registers its key; the idempotent registration answers a registered-but-unpublished key with the id it already has, so the crash window burns no id.
        let publishes_at = tree.register_version(content_key.clone()).expect("content key registration failed");
        let mut builder = tree.begin(k, OpenTree { extends: Some(resume.extends), publishes_at }, is_ancestor);
        let DeltaOutcome { accepted, minimum } = builder.apply_delta(resume.run.iter().copied(), self.deficit);
        let entry = SpeculativeEntry { id: publishes_at, sp, events: events.to_vec() };
        match tree.publish_speculative(k, builder.finish(), &subgroup_key, &entry, publishes_at) {
            Ok(_) => (accepted, minimum, publishes_at),
            // A concurrent vote for the identical view won this id's publish: the state it left there is this view's own answer, the identical colored arrival multiset lands on the same scores, so the losing vote answers from it and records its run against it.
            Err(StoreError::KeyAlreadyExists(_)) => {
                let id = tree
                    .resolve_anchor(&content_key)
                    .expect("content key resolution failed")
                    .expect("the key the vote registered resolves at its id");
                tree.record_speculative(&subgroup_key, &entry).expect("speculative row write failed");
                let accepted = tree.qualifies(k, id, self.deficit).expect("content state qualification read failed");
                let minimum = tree.minimum_score(k, id).expect("content state minimum read failed");
                (accepted, minimum, id)
            }
            Err(error) => panic!("speculative publish failed: {error:?}"),
        }
    }

    /// What this vote's run builds on: the subgroup's previous run when it can be
    /// extended (the module doc states the conditions), otherwise the selected
    /// parent's committed state with the whole run. A voter that skips the
    /// subgroup states never extends.
    fn speculative_resume(
        &self,
        tree: &UmcTreeStores<Hash, SignedWork>,
        subgroup_key: &SpeculativeKey,
        sp: Hash,
        events: &[Arrival<Hash, SignedWork>],
        committed: u64,
    ) -> SpeculativeResume {
        if self.no_speculative {
            return SpeculativeResume { extends: committed, run: events.to_vec() };
        }
        let previous = tree.speculative_entry(subgroup_key).expect("speculative entry read failed");
        let Some(entry) = previous else {
            return SpeculativeResume { extends: committed, run: events.to_vec() };
        };
        // An arrival counts as applied only with the color the previous run gave
        // its block: a new block can turn a mergeset block red.
        let applied: BlockHashMap<bool> = entry.events.iter().map(|arrival| (arrival.block, arrival.blue)).collect();
        let arrivals: BlockHashMap<bool> = events.iter().map(|arrival| (arrival.block, arrival.blue)).collect();
        let run: Vec<Arrival<Hash, SignedWork>> =
            events.iter().copied().filter(|arrival| applied.get(&arrival.block) != Some(&arrival.blue)).collect();
        // Topological order: an arrival new to the run may not be an ancestor of
        // one the run already applied. Every new arrival is checked, red ones
        // too: a needless rebuild costs a replay, a wrong extension a vote.
        let keeps_order = run
            .iter()
            .all(|fresh| entry.events.iter().all(|old| !self.reachability_service.is_dag_ancestor_of(fresh.block, old.block)));
        let same_parent = entry.sp == sp;
        let colors_hold = applied.iter().all(|(block, blue)| arrivals.get(block) == Some(blue));
        if !same_parent || !colors_hold || !keeps_order {
            // The reclassification counter: only a fallback the color or membership
            // checks forced counts. A parent move is a normal miss, and an order
            // guard failure costs a replay without invalidating the colors.
            #[cfg(feature = "speculative-debugging")]
            if same_parent
                && !colors_hold
                && let Some(counters) = &self.counters
            {
                counters.record_rebuilds_by_reclassification(1);
            }
            return SpeculativeResume { extends: committed, run: events.to_vec() };
        }
        SpeculativeResume { extends: entry.id, run }
    }

    /// The measurement's committed side: the same current events applied in full over the selected parent's committed state, in a scratch builder whose buffer is pure memory: no id is allocated, nothing reaches the store, the sidecar is never read and nothing publishes. Never runs when the production path itself builds pure committed.
    #[cfg(feature = "speculative-debugging")]
    fn shadow_decide(&self, ctx: &UmcVotingContext<'_>, events: &[Arrival<Hash, SignedWork>], answered_state: u64) {
        if self.no_speculative {
            return;
        }
        let tree = &self.store;
        let committed_key = ConflictZoneColoringKey::new(ctx.conflict_genesis, ctx.virtual_cd.selected_anchor, ctx.k, false);
        let committed = tree
            .resolve_anchor(&committed_key)
            .expect("anchor resolution failed")
            .expect("the virtual selected parent is a colored chain block, so it is registered");
        // The scratch id labels the buffer's own records and only has to differ from the id the builder extends: the answered state is exactly the committed one when an empty run fell back, and a shared id would pass the extended state's published records off as missing buffer entries.
        let scratch = if answered_state == committed { committed.wrapping_add(1) } else { answered_state };
        let is_ancestor = |probe: AncestryProbe<'_, Hash>| self.reachability_service.is_dag_ancestor_of(*probe.leaf, *probe.block);
        let mut builder = tree.begin(ctx.k, OpenTree { extends: Some(committed), publishes_at: scratch }, is_ancestor);
        builder.apply_delta(events.iter().copied(), self.deficit);
        if let Some(counters) = &self.counters {
            counters.record_shadow_applied(events.len() as u64);
        }
    }
}

impl<O: HeaderStoreReader, R: ReachabilityStoreReader + Clone> UmcVoter for TreeUmcVoter<O, R> {
    fn vote(&self, ctx: &UmcVotingContext<'_>) -> VoteResult {
        let events = self.zone_events(ctx);
        let (accepted, minimum, _answered_state) = self.decide(ctx, &events);
        let root_minimum = minimum.unwrap_or_else(SignedWork::zero);

        debug!(
            "umc tree vote: k={} | deficit={} | accepted={} | root_minimum={} | voting_blocks={}",
            ctx.k,
            self.deficit,
            accepted,
            root_minimum,
            events.len()
        );

        #[cfg(feature = "speculative-debugging")]
        self.shadow_decide(ctx, &events, _answered_state);

        VoteResult {
            root_minimum,
            accepted,
            voting_blocks: events.len() as u64,
            #[cfg(any(feature = "baseline-debugging", feature = "speculative-debugging"))]
            answered_state: Some(_answered_state),
        }
    }
}

/// What a vote's run builds on, and the arrivals it still has to apply.
struct SpeculativeResume {
    /// Published state the run extends: the subgroup's previous run, or the
    /// selected parent's committed state when there is nothing to extend.
    extends: u64,
    /// Arrivals to apply over `extends`, in order.
    run: Vec<Arrival<Hash, SignedWork>>,
}
