//! The baseline UMC voter: a naive from-scratch reference the tree vote is cross-checked against.

use std::sync::Arc;

use kaspa_hashes::Hash;
use num_traits::Zero;

use crate::{
    model::{
        services::reachability::{MTReachabilityService, ReachabilityService},
        stores::{headers::HeaderStoreReader, reachability::ReachabilityStoreReader},
    },
    processes::{
        dagknight::umc_tree_voter::umc_deficit_work,
        dagknight::umc_voting::{ForeignRedsSubgroup, SignedWork, UmcVoter, UmcVotingContext, VoteResult, foreign_reds, merged_blues},
        difficulty::calc_work,
    },
};

/// Baseline ordinary-UMC voter: naive reference implementation of the
/// work-weighted UMC test. Each blue's raw score is recomputed from scratch on
/// every call:
///
///   raw(B) = Σ work(blue ∈ future(B)) − Σ work(red ∈ future(B))
///
/// Grays (red blocks that have the subgroup's next chain ancestor as a chain
/// ancestor) do not vote. The zone qualifies when every blue's raw score stays
/// within the deficit; the root minimum is the lowest raw score.
pub struct BaselineUmcVoter<O: HeaderStoreReader + 'static, R: ReachabilityStoreReader + Clone> {
    headers_store: Arc<O>,
    reachability_service: MTReachabilityService<R>,
}

impl<O: HeaderStoreReader + 'static, R: ReachabilityStoreReader + Clone> BaselineUmcVoter<O, R> {
    /// Creates a baseline voter over the given header and reachability stores.
    pub fn new(headers_store: Arc<O>, reachability_service: MTReachabilityService<R>) -> Self {
        Self { headers_store, reachability_service }
    }

    /// Every blue's raw score, one `(block, score)` entry per zone blue, the conflict genesis included.
    pub fn raw_scores(&self, ctx: &UmcVotingContext<'_>) -> Vec<(Hash, SignedWork)> {
        let zone = self.zone_blues_and_reds(ctx);
        let is_ancestor = |a: Hash, b: Hash| self.reachability_service.is_dag_ancestor_of(a, b);
        BaselineScoresHelper::new(&zone.blues, &zone.reds, &is_ancestor).compute_all_scores()
    }

    /// The zone's voting blues and reds with their works, collected through the same merged-blues and foreign-reds view the tree's states build from: the virtual mergeset (gray-filtered for the subgroup), then every chain block's own arrivals walking the selected-parent chain down to the conflict genesis, which is a blue itself.
    fn zone_blues_and_reds(&self, ctx: &UmcVotingContext<'_>) -> ZoneVotingBlocks {
        let conflict_genesis = ctx.conflict_genesis;
        let virtual_cd = ctx.virtual_cd;
        let work = |hash: Hash| SignedWork::from(calc_work(self.headers_store.get_bits(hash).unwrap()));

        let mut blues: Vec<(Hash, SignedWork)> =
            merged_blues(virtual_cd, &work).map(|arrival| (arrival.block, arrival.work)).collect();
        let mut reds: Vec<(Hash, SignedWork)> = foreign_reds(
            virtual_cd,
            ForeignRedsSubgroup { subgroup_block: ctx.subgroup[0], conflict_genesis },
            &self.reachability_service,
            &work,
        )
        .into_iter()
        .map(|arrival| (arrival.block, arrival.work))
        .collect();
        let mut block = virtual_cd.selected_anchor;
        while block != conflict_genesis {
            let cd = ctx.coloring_reader.get_coloring_data(block);
            blues.push((block, work(block)));
            blues.extend(merged_blues(&cd, &work).map(|arrival| (arrival.block, arrival.work)));
            reds.extend(
                foreign_reds(&cd, ForeignRedsSubgroup { subgroup_block: block, conflict_genesis }, &self.reachability_service, &work)
                    .into_iter()
                    .map(|arrival| (arrival.block, arrival.work)),
            );
            block = cd.selected_anchor;
        }
        blues.push((conflict_genesis, work(conflict_genesis)));
        ZoneVotingBlocks { blues, reds }
    }
}

impl<O: HeaderStoreReader + 'static, R: ReachabilityStoreReader + Clone> UmcVoter for BaselineUmcVoter<O, R> {
    fn vote(&self, ctx: &UmcVotingContext<'_>) -> VoteResult {
        let zone = self.zone_blues_and_reds(ctx);
        let is_ancestor = |a: Hash, b: Hash| self.reachability_service.is_dag_ancestor_of(a, b);
        let scores = BaselineScoresHelper::new(&zone.blues, &zone.reds, &is_ancestor).compute_all_scores();

        // The zone qualifies while the lowest raw score stays within the deficit.
        let root_minimum = scores.iter().map(|&(_, score)| score).min().expect("the conflict genesis is always a blue");

        let deficit = umc_deficit_work(ctx.k, ctx.conflict_genesis, &self.headers_store);
        VoteResult {
            root_minimum,
            accepted: root_minimum >= -deficit,
            voting_blocks: (zone.blues.len() + zone.reds.len()) as u64,
            #[cfg(any(feature = "baseline-debugging", feature = "speculative-debugging"))]
            answered_state: None,
        }
    }
}

/// The zone's voting blocks with their works.
struct ZoneVotingBlocks {
    blues: Vec<(Hash, SignedWork)>,
    reds: Vec<(Hash, SignedWork)>,
}

/// Baseline scorer over the zone's voting blocks, each carrying its work.
struct BaselineScoresHelper<'a> {
    blues: &'a [(Hash, SignedWork)],
    reds: &'a [(Hash, SignedWork)],
    is_ancestor: &'a dyn Fn(Hash, Hash) -> bool,
}

impl<'a> BaselineScoresHelper<'a> {
    fn new(blues: &'a [(Hash, SignedWork)], reds: &'a [(Hash, SignedWork)], is_ancestor: &'a dyn Fn(Hash, Hash) -> bool) -> Self {
        Self { blues, reds, is_ancestor }
    }

    /// The raw score of every blue: the blue work of its strict future minus the red work of its strict future.
    fn compute_all_scores(&self) -> Vec<(Hash, SignedWork)> {
        self.blues
            .iter()
            .map(|&(blue, _)| {
                let is_future = |block: Hash| block != blue && (self.is_ancestor)(blue, block);
                let future_blue_work =
                    self.blues.iter().filter(|&&(other, _)| is_future(other)).fold(SignedWork::zero(), |acc, &(_, work)| acc + work);
                let future_red_work =
                    self.reds.iter().filter(|&&(red, _)| is_future(red)).fold(SignedWork::zero(), |acc, &(_, work)| acc + work);
                (blue, future_blue_work - future_red_work)
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::BaselineUmcVoter;
    use crate::processes::dagknight::umc_tree::{SpeculativeKey, UmcTreeStoreReader};
    use crate::processes::dagknight::umc_tree_voter::{TreeUmcVoter, umc_deficit_work};
    use crate::processes::dagknight::umc_voting::{SignedWork, UmcVoter, test_fixtures::Fixture};
    use kaspa_hashes::Hash;
    use num_traits::Zero;

    /// The fixture zone qualifies, with the tip blue's empty future holding the lowest raw score.
    #[test]
    fn test_baseline_voter_vote() {
        let fixture = Fixture::new();
        let voter = BaselineUmcVoter::new(fixture.headers.clone(), fixture.reachability.clone());
        let ctx = fixture.context();

        let result = voter.vote(&ctx);

        // The tip blue has an empty future, so it holds the lowest raw score: zero.
        assert_eq!(result.root_minimum, Zero::zero(), "root minimum mismatch");
        assert!(result.accepted, "zone should be accepted");
        assert_eq!(result.voting_blocks, 16, "blues 11, 10, 9, 7, 6, 5, 4, 3, 2 + CG + reds 12..17 (gray red 8 excluded)");
        #[cfg(any(feature = "baseline-debugging", feature = "speculative-debugging"))]
        assert_eq!(result.answered_state, None, "the baseline computes from scratch and names no answered state");
    }

    /// The baseline and the tree voter implement the same ordinary-UMC test: over the fixture zone both must agree on the decision, the root minimum, and every leaf score, the tree from its published states and the baseline from scratch.
    #[test]
    fn baseline_agrees_with_the_tree_vote_on_the_fixture() {
        let fixture = Fixture::new();
        let rig = fixture.tree_rig();
        let baseline = BaselineUmcVoter::new(fixture.headers.clone(), fixture.reachability.clone());
        let tree = TreeUmcVoter::new(
            fixture.headers.clone(),
            fixture.reachability.clone(),
            rig.tree_store.clone(),
            umc_deficit_work(fixture.k, fixture.conflict_genesis, &fixture.headers),
        );
        let ctx = fixture.context();

        let reference = baseline.vote(&ctx);
        let vote = tree.vote(&ctx);

        assert_eq!(reference.accepted, vote.accepted, "decision disagreement between baseline and tree vote");
        assert_eq!(reference.root_minimum, vote.root_minimum, "root minimum disagreement between baseline and tree vote");

        let key = SpeculativeKey::new(fixture.conflict_genesis, fixture.k, fixture.nca());
        let entry = rig.tree_store.speculative_entry(&key).unwrap().expect("the vote published its run");
        let mut tree_scores: Vec<(Hash, SignedWork)> =
            rig.tree_store.scores(fixture.k, entry.id).unwrap().iter().map(|leaf| (leaf.value, leaf.score)).collect();
        let mut reference_scores = baseline.raw_scores(&ctx);
        tree_scores.sort_by_key(|&(hash, _)| hash);
        reference_scores.sort_by_key(|&(hash, _)| hash);
        assert_eq!(tree_scores, reference_scores, "leaf score disagreement between baseline and tree vote");
    }
}
