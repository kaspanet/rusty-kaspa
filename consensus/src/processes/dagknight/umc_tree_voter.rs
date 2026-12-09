//! The tree-based UMC vote: the virtual mergeset is applied over the published
//! UMC tree states and the zone qualifies when the working tree's root minimum
//! stays within the deficit. The working tree is published as a speculative
//! state that the next vote for the same side extends.

use std::sync::Arc;

use kaspa_consensus_core::KType;
use kaspa_core::debug;
use kaspa_hashes::Hash;
use num_traits::Zero;

use crate::{
    model::{
        services::reachability::{MTReachabilityService, ReachabilityService},
        stores::{conflict_zone_coloring::ColoringData, headers::HeaderStoreReader, reachability::ReachabilityStoreReader},
    },
    processes::{
        dagknight::{
            umc_tree::{
                AncestryProbe, Arrival, DeltaOutcome, OpenTree, SpeculativeEntry, SpeculativeKey, UmcTreeStoreReader, UmcTreeStores,
            },
            umc_voting::{ColoringReader, SignedWork, UmcVoter, UmcVotingContext, VoteResult},
        },
        difficulty::calc_work,
    },
};

/// The vote's deficit parameter: `isqrt(k)` units of the conflict genesis's block work.
pub fn umc_deficit_work<O: HeaderStoreReader>(k: KType, conflict_genesis: Hash, headers: &Arc<O>) -> SignedWork {
    let bits = headers.get_bits(conflict_genesis).expect("conflict genesis header missing");
    SignedWork::from(calc_work(bits) * u64::from(k.isqrt()))
}

/// The published state a vote resumes from.
struct ResumedState {
    /// Version id the working tree extends.
    id: u64,
    /// Leaf count of the resumed state: the effort the vote saves.
    blue_count: u64,
}

/// UMC voter over the UMC tree. Resumes the virtual selected parent's published
/// state, applies the virtual mergeset over it, and qualifies the working tree
/// at the deficit. A published state missing below the tip (a crash hole) walks
/// the chain down to the first published state and replays the skipped blocks'
/// mergesets before the virtual arrivals.
pub struct TreeUmcVoter<O: HeaderStoreReader, R: ReachabilityStoreReader + Clone> {
    headers_store: Arc<O>,
    reachability_service: MTReachabilityService<R>,
    store: Arc<UmcTreeStores<Hash, SignedWork>>,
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

/// The speculative resume decision for one vote: what the run builds on, how
/// much of its event list a previous run already applied, and whether a
/// previous run is being extended at all.
struct SpeculativeResume {
    /// Published state the run extends: the previous run's head, or the
    /// committed walk's resume state on a miss.
    extends: Option<u64>,
    /// Length of the event prefix a previous run already applied; the vote
    /// applies `events[applied..]`.
    applied: usize,
    /// Whether a previous run is being extended (`false` on a miss).
    hit: bool,
}

impl<O: HeaderStoreReader, R: ReachabilityStoreReader + Clone> UmcVoter for TreeUmcVoter<O, R> {
    fn vote(&self, ctx: &UmcVotingContext<'_>) -> VoteResult {
        let k = ctx.k;
        let conflict_genesis = ctx.conflict_genesis;
        let tree = &self.store;
        let work = |hash: Hash| SignedWork::from(calc_work(self.headers_store.get_bits(hash).expect("zone block header missing")));
        let is_ancestor = |probe: AncestryProbe<'_, Hash>| self.reachability_service.is_dag_ancestor_of(*probe.leaf, *probe.block);

        let (resumed, skipped) = self.resume_walk(ctx.coloring_reader, ctx.virtual_cd.selected_parent, k, conflict_genesis);
        let events = self.zone_events(&skipped, ctx, &work);

        let voting_blocks = events.len() as u64;
        let applied_blues = events.iter().filter(|arrival| arrival.blue).count() as u64;
        let estimated_effort_saved = resumed.as_ref().map_or(0, |state| state.blue_count);
        let resumed_from_tip = resumed.is_some() && skipped.is_empty();

        let nca = self.reachability_service.get_next_chain_ancestor(ctx.subgroup[0], conflict_genesis);
        let spec_key = SpeculativeKey::new(conflict_genesis, k, nca);
        let resume = self.speculative_resume(tree, &spec_key, ctx.virtual_cd.selected_parent, &events, resumed.map(|state| state.id));
        let (accepted, minimum) = self.decide(tree, k, resume, &spec_key, ctx.virtual_cd.selected_parent, &events, &is_ancestor);
        let root_minimum = minimum.unwrap_or_else(SignedWork::zero);

        debug!(
            "umc tree vote: k={} | deficit={} | accepted={} | resumed_from_tip={} | voting_blocks={} | effort_saved={} | effort_total={}",
            k,
            self.deficit,
            accepted,
            resumed_from_tip,
            voting_blocks,
            estimated_effort_saved,
            estimated_effort_saved + applied_blues
        );

        VoteResult {
            root_minimum,
            accepted,
            voting_blocks,
            resumed_from_tip,
            estimated_effort_saved,
            estimated_effort_total: estimated_effort_saved + applied_blues,
        }
    }
}

impl<O: HeaderStoreReader, R: ReachabilityStoreReader + Clone> TreeUmcVoter<O, R> {
    /// Walk the selected-parent chain from `sp` down past crash holes to the
    /// first published state, returning it with the blocks stepped over,
    /// newest first. The walk stops at `conflict_genesis`: with even the
    /// genesis state missing, nothing resumes and the whole zone replays.
    fn resume_walk(
        &self,
        reader: &dyn ColoringReader,
        sp: Hash,
        k: KType,
        conflict_genesis: Hash,
    ) -> (Option<ResumedState>, Vec<Hash>) {
        let tree = &self.store;
        let mut skipped: Vec<Hash> = Vec::new();
        let mut current = sp;
        // The resumed state, or `None` for a from-scratch replay.
        let resumed = loop {
            if let Some(id) = tree.resolve_anchor(&reader.anchor_key(current)).expect("anchor resolution failed")
                && let Some(metadata) = tree.metadata(k, id).expect("state metadata read failed")
            {
                break Some(ResumedState { id, blue_count: metadata.blue_count });
            }
            // A registration without a published state is a crash hole: step
            // over the block; its arrivals replay below.
            skipped.push(current);
            if current == conflict_genesis {
                break None;
            }
            current = reader.get_coloring_data(current).selected_parent;
        };
        (resumed, skipped)
    }

    /// The vote's arrival run, oldest first: each skipped block's mergeset
    /// arrivals (blues beyond its selected parent, the block itself, and the
    /// other sides' reds), then the virtual mergeset's blues beyond the
    /// selected parent and the reds of the sides the subgroup does not belong
    /// to.
    fn zone_events(
        &self,
        skipped: &[Hash],
        ctx: &UmcVotingContext<'_>,
        work: &impl Fn(Hash) -> SignedWork,
    ) -> Vec<Arrival<Hash, SignedWork>> {
        let reader = ctx.coloring_reader;
        let conflict_genesis = ctx.conflict_genesis;
        let mut events: Vec<Arrival<Hash, SignedWork>> = Vec::new();
        // Replay of the skipped blocks, oldest first: each block's arrivals
        // extend the state its selected parent left, so the down-walk's
        // newest-first skip order reverses here.
        for &block in skipped.iter().rev() {
            let cd = reader.get_coloring_data(block);
            for &blue in cd.mergeset_blues.iter().skip(1) {
                events.push(Arrival { block: blue, blue: true, work: work(blue) });
            }
            events.push(Arrival { block, blue: true, work: work(block) });
            events.extend(self.foreign_reds(&cd, block, conflict_genesis, work));
        }
        // The virtual mergeset: index 0 of its blues is the tip, already a leaf.
        for &blue in ctx.virtual_cd.mergeset_blues.iter().skip(1) {
            events.push(Arrival { block: blue, blue: true, work: work(blue) });
        }
        events.extend(self.foreign_reds(ctx.virtual_cd, ctx.subgroup[0], conflict_genesis, work));
        events
    }

    /// The reds of `cd` beyond the chain side of `side_block` (a block of that
    /// side; the side roots at its next chain ancestor): own-side reds are
    /// grays and never vote.
    fn foreign_reds(
        &self,
        cd: &ColoringData,
        side_block: Hash,
        conflict_genesis: Hash,
        work: &impl Fn(Hash) -> SignedWork,
    ) -> Vec<Arrival<Hash, SignedWork>> {
        if cd.mergeset_reds.is_empty() {
            return Vec::new();
        }
        let own_side_root = self.reachability_service.get_next_chain_ancestor(side_block, conflict_genesis);
        let is_own_side = |hash: Hash| self.reachability_service.is_chain_ancestor_of(own_side_root, hash);
        cd.mergeset_reds
            .iter()
            .filter(|&red| !is_own_side(*red))
            .map(|&red| Arrival { block: red, blue: false, work: work(red) })
            .collect()
    }

    /// The side's speculative resume decision: extend the previous run's
    /// published state when this vote builds on the same selected parent and
    /// its event run starts with precisely that run's events; otherwise build
    /// on the committed walk's resume state. Scores are topological-order
    /// invariant, so the extension equals a from-scratch replay of the whole
    /// run.
    fn speculative_resume(
        &self,
        tree: &UmcTreeStores<Hash, SignedWork>,
        spec_key: &SpeculativeKey,
        sp: Hash,
        events: &[Arrival<Hash, SignedWork>],
        committed: Option<u64>,
    ) -> SpeculativeResume {
        let entry = tree.speculative_entry(spec_key).expect("speculative entry read failed");
        if let Some(entry) = entry
            && entry.sp == sp
            && entry.events.len() <= events.len()
            && entry.events == events[..entry.events.len()]
        {
            SpeculativeResume { extends: Some(entry.id), applied: entry.events.len(), hit: true }
        } else {
            SpeculativeResume { extends: committed, applied: 0, hit: false }
        }
    }

    /// Resolve the vote over `events`: build on `resume.extends`, apply the
    /// unapplied suffix, publish the state (the deficit outcome
    /// notwithstanding) and record the side's entry, or, on a pure repeat,
    /// answer from the published state. Returns the qualification and the root
    /// minimum it rests on.
    fn decide(
        &self,
        tree: &UmcTreeStores<Hash, SignedWork>,
        k: KType,
        resume: SpeculativeResume,
        spec_key: &SpeculativeKey,
        sp: Hash,
        events: &[Arrival<Hash, SignedWork>],
        is_ancestor: &impl Fn(AncestryProbe<'_, Hash>) -> bool,
    ) -> (bool, Option<SignedWork>) {
        if !resume.hit || resume.applied < events.len() {
            // Fresh run, or a suffix on top of the previous one: publish at a
            // fresh unanchored id so the next vote for the side can extend it.
            let publishes_at = tree.allocate_speculative_id().expect("speculative id allocation failed");
            let mut builder = tree.begin(k, OpenTree { extends: resume.extends, publishes_at });
            let DeltaOutcome { accepted, minimum } =
                builder.apply_delta(events[resume.applied..].iter().copied(), self.deficit, is_ancestor);
            builder.publish().expect("speculative publish failed");
            // ponytail: the publish and the sidecar row commit as two batches;
            // a crash between them orphans a state GC never discovers (the
            // sweep enumerates chains from sidecar rows only). Crash-only
            // garbage, bounded by one state per crash; fold both into one
            // batch if orphaned states ever show up in practice.
            tree.put_speculative_entry(spec_key, &SpeculativeEntry { id: publishes_at, sp, events: events.to_vec() })
                .expect("speculative entry write failed");
            (accepted, minimum)
        } else {
            // Pure repeat of the previous vote: the published state answers.
            let id = resume.extends.expect("a published speculative run holds an id");
            let accepted = tree.qualifies(k, id, self.deficit).expect("speculative qualification read failed");
            let minimum = tree.minimum_score(k, id).expect("speculative minimum read failed");
            (accepted, minimum)
        }
    }
}
