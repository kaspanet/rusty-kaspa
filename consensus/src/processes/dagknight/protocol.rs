use std::{collections::HashMap, sync::Arc};

use itertools::Itertools;
use kaspa_consensus_core::{BlockHashMap, BlockHashSet, KType};
use kaspa_core::debug;
use kaspa_hashes::Hash;
use parking_lot::RwLock;

use crate::processes::dagknight::umc_voting::{SignedWork, UmcVoter, UmcVotingContext};

#[cfg(feature = "baseline-debugging")]
use crate::processes::dagknight::umc_baseline::BaselineUmcVoter;
#[cfg(feature = "baseline-debugging")]
use crate::processes::dagknight::umc_tree::UmcTreeStoreReader;

use crate::{
    model::{
        services::reachability::{MTReachabilityService, ReachabilityService},
        stores::{
            children::ChildrenStore,
            conflict_zone_coloring::{ColoringData, ConflictZoneColoringStore, ConflictZoneColoringStoreReader},
            headers::HeaderStoreReader,
            reachability::{MemoryReachabilityStore, ReachabilityStore, ReachabilityStoreReader},
            relations::{MemoryRelationsStore, RelationsStore, RelationsStoreReader},
        },
    },
    processes::{
        dagknight::{
            DagknightCounters, GroupMetadata,
            manager::ConflictZoneManager,
            rank_search::RankSearcher,
            tie_breaking::{DagknightTieBreaker, TieBreakContext, TieBreaker},
            umc_tree::UmcTreeStores,
            umc_tree_voter::{TreeUmcVoter, umc_deficit_work},
            umc_voting::VoteResult,
        },
        reachability::relations::FutureIntersectRelations,
    },
};

/*
    Task 0:
        Hierarchic conflict resolution

        input: set of parents P (|P| >= 1)
        output:  a selected parent p \in P
        pseudo:

        while |P| > 1:
            g = find the latest common chain ancestor of P // the genesis of the conflict
            split P into subgroups {P_1, ..., P_n} such that blocks within each subgroup agree about the chain ancestor above g // each such subgroup is "united" re the conflict zone induced by g
            run some deterministic black box protocol F to choose a winner group P_i // to start with, xor all hashes in each subgroup and rank the results by lexicographic hash order
            P = P_i
        p = P[0]
        return p

    Task 1:
        Goal: a more sophisticated F
        Possible idea: fix k, run GD over subdag = future(g) \cup past(P), select P_i which contains the GD selected parent from P
        Main challenge: adapt the GD protocol to run on such a subdag (defined by future and past constrains). We did something like this in the pruning proof by abstracting the relations store

    Task 2:
        Vanilla DK
        Implement F with basic DK logic, i.e., searching the k space
        TBD

    ------------

    Notation: the version of k-coloring where the set of parents you can inherit a blueset for is restricted to to those
              agreeing with you, should be named DK-committed coloring (megachain = DK-chain)

    There are 3 usages of GD coloring out of selected chain:
        1. coinbase rewards
        2. blue score (mainly for blue depth but also for client confirmation counting)
        3. blue work (mainly for topological sorting and related usages)

    Q. how do keep all these with DK?

    A.
        For 1. 2. the answer is to have an incremental coloring with a fixed k over the main DK chain (name: global incremental/committed coloring )
        For 3. it seems like we need a global free coloring (probably same fixed k)

    ------------

    Possible next steps:
        1. move code to correct place
        2. moving to DK storage objects
        3. switch GD/k-coloring to committed coloring
*/

/// A struct encapsulating the logic and algorithms of the DAGKNIGHT protocol
#[derive(Clone)]
pub struct DagknightExecutor<
    C: ConflictZoneColoringStore + ConflictZoneColoringStoreReader,
    O: HeaderStoreReader + 'static,
    D: RelationsStoreReader + Clone,
    R: ReachabilityStoreReader + Clone,
> {
    pub genesis_hash: Hash,
    pub coloring_store: Arc<C>,
    pub headers_store: Arc<O>,
    pub relations_store: Arc<RwLock<D>>,
    pub umc_tree_store: Arc<UmcTreeStores<Hash, SignedWork>>,
    pub reachability_service: MTReachabilityService<R>,
    pub counters: Arc<DagknightCounters>,
    /// Skips the subgroups' speculative states in every vote: the votes that build run pure committed, isolating the incremental layer's contribution; a view the zone already built still answers from the content key with zero applies.
    pub no_speculative: bool,
}

#[derive(Clone)]
pub struct DagknightData {
    pub selected_parent: Hash,               // The selected parent for this call
    pub conflict_ordered_parents: Vec<Hash>, // The rest of the parents, ordered by conflict hierarchy (parents from latest/topmost conflicts first)
}

impl<
    C: ConflictZoneColoringStore + ConflictZoneColoringStoreReader,
    O: HeaderStoreReader + 'static,
    D: RelationsStoreReader + Clone,
    R: ReachabilityStoreReader + Clone,
> DagknightExecutor<C, O, D, R>
{
    pub fn dagknight(&self, parents: &[Hash]) -> DagknightData {
        /*
            input: a set of block parents
            output: the selected parent + incremental metadata

            Algo scheme:
                Run DK from the bottom up per conflict, for each conflict search through k and find the minimal
                committed k-cluster which confirms to UMC cascade voting with parameter d=sqrt(k)

            High-level tasks/challenges:
                1. Incremental k-colouring -- known from GD
                2. Iterating through conflicts -- requires finding the common chain-ancestor which
                   is a simple operation, though it might require optimizing with an indexed chain
                   (and using logarithmic step searches)
                3. Representatives (alternatively: gray blocks)
                4. Tie-breaking rule
                5. Cascade voting -- requires most thought for making incremental
        */

        // g = find LCCA
        let mut conflict_genesis = self.common_chain_ancestor(parents);
        let mut curr_subgroup = Arc::new(parents.iter().unique().copied().collect_vec());
        let mut conflict_ordered_parents = vec![];
        debug!("conflict_genesis: {:#?}", conflict_genesis);

        while curr_subgroup.len() > 1 {
            let agreement_grouping: HashMap<Hash, Arc<Vec<Hash>>> = curr_subgroup
                .iter()
                .copied()
                .into_group_map_by(|&parent| self.reachability_service.get_next_chain_ancestor(parent, conflict_genesis))
                .into_iter()
                .map(|(k, v)| (k, Arc::new(v)))
                .collect();

            // Shortcut condition to avoid doing unnecessary work
            if agreement_grouping.len() == 1 {
                // There is exactly one group, we don't rank anymore.
                let (_, subgroup) = agreement_grouping.iter().next().unwrap();
                curr_subgroup = subgroup.clone();
                // Deduplication via `.unique()` may have reduced curr_subgroup to a single
                // element (e.g., [T1, T1] -> [T1]). In that case we're done.
                if curr_subgroup.len() <= 1 {
                    break;
                }
                let next_conflict_genesis = self.common_chain_ancestor(&curr_subgroup);
                assert_ne!(
                    next_conflict_genesis, conflict_genesis,
                    "Expected the conflict genesis to change after skipping a level of the conflict hierarchy but got {}",
                    conflict_genesis
                );
                conflict_genesis = next_conflict_genesis;
                continue;
            }

            // Pick a "winner" among these subgroups
            let (winning_nca, winning_subgroup) = {
                let (m, best_groups) = self.rank(conflict_genesis, &agreement_grouping, &curr_subgroup);

                #[allow(clippy::style)]
                let final_winner = if best_groups.len() > 1 {
                    self.tie_breaking(conflict_genesis, &curr_subgroup, &best_groups, m)
                } else {
                    let single_winner = best_groups.into_iter().next().expect("best_groups should be non-empty after filtering");
                    (single_winner.nca, single_winner.subgroup)
                };

                // This will always be Some since curr_subgroup.len() > 1 and thus there is at least one subgroup
                final_winner
            };

            // Add the non-winners to the ordered parents
            agreement_grouping.iter().for_each(|(&nca, subgroup)| {
                // TODO[DK]: Asserting here that order of the non-winning parents within a conflict hierarchy doesn't matter
                if nca != winning_nca {
                    conflict_ordered_parents.extend(subgroup.as_ref().iter().copied());
                }
            });

            curr_subgroup = winning_subgroup;
            // Skip to the top-most new common chain ancestor:
            conflict_genesis = self.common_chain_ancestor(&curr_subgroup);
        }
        assert_eq!(1, curr_subgroup.len(), "Expected dagknight to have only a single parent at the end");

        conflict_ordered_parents.reverse();

        debug!("dk::sp: {} | conflict_ordered_parents: {:?}", curr_subgroup[0], conflict_ordered_parents);

        DagknightData { selected_parent: curr_subgroup[0], conflict_ordered_parents }
    }

    fn common_chain_ancestor(&self, parents: &[Hash]) -> Hash {
        /*
           Notes:
               - ignore parents not agreeing on the pruning point as a chain block
               - optimize for shortest path
               - optimize with index
        */

        let start = parents[0];

        if start == self.genesis_hash {
            return self.genesis_hash;
        }

        for cb in self.reachability_service.default_backward_chain_iterator(start).skip(1) {
            if self.reachability_service.is_chain_ancestor_of_all(cb, &parents[1..]) {
                return cb;
            }
        }

        panic!("")
    }

    /// UMC voting over the UMC tree: the vote resumes the virtual selected
    /// parent's published state and applies the virtual mergeset over it.
    fn umc_tree_voting(
        &self,
        conflict_genesis: Hash,
        subgroup: &[Hash],
        virtual_cd: &ColoringData,
        k: KType,
        conflict_zone_manager: &ConflictZoneManager<C, O, D, R>,
    ) -> VoteResult {
        let voter = TreeUmcVoter::new(
            self.headers_store.clone(),
            self.reachability_service.clone(),
            self.umc_tree_store.clone(),
            umc_deficit_work(k, conflict_genesis, &self.headers_store),
        )
        .with_no_speculative(self.no_speculative);
        #[cfg(any(feature = "baseline-debugging", feature = "speculative-debugging"))]
        let voter = voter.with_counters(self.counters.clone());
        let ctx = UmcVotingContext { conflict_genesis, subgroup, virtual_cd, k, coloring_reader: conflict_zone_manager };
        voter.vote(&ctx)
    }

    /// Baseline UMC voting: the naive from-scratch reference the tree vote is cross-checked against (see the comparison in `select_parent_from_k_colouring`).
    #[cfg(feature = "baseline-debugging")]
    fn baseline_umc_voting(
        &self,
        conflict_genesis: Hash,
        subgroup: &[Hash],
        virtual_cd: &ColoringData,
        k: KType,
        conflict_zone_manager: &ConflictZoneManager<C, O, D, R>,
    ) -> VoteResult {
        let voter = BaselineUmcVoter::new(self.headers_store.clone(), self.reachability_service.clone());
        let ctx = UmcVotingContext { conflict_genesis, subgroup, virtual_cd, k, coloring_reader: conflict_zone_manager };
        voter.vote(&ctx)
    }

    /// Cross-checks the tree vote's own state, leaf by leaf, against the baseline's from-scratch scores: both implement the same ordinary-UMC test, so every leaf of the state the vote answered from must carry the raw score the baseline computes for that blue.
    #[cfg(feature = "baseline-debugging")]
    fn check_baseline_leaf_scores(
        &self,
        conflict_genesis: Hash,
        subgroup: &[Hash],
        virtual_cd: &ColoringData,
        k: KType,
        conflict_zone_manager: &ConflictZoneManager<C, O, D, R>,
        answered_state: Option<u64>,
    ) {
        let ctx = UmcVotingContext { conflict_genesis, subgroup, virtual_cd, k, coloring_reader: conflict_zone_manager };
        // The state the vote itself answered from: the id it published at, resolved from a content key, or read off the subgroup's run, so the comparison always names the state that actually answered.
        let state_id = answered_state.expect("the tree vote names the state it answered from");
        let mut tree_scores: Vec<(Hash, SignedWork)> = self
            .umc_tree_store
            .scores(k, state_id)
            .expect("leaf scores read failed")
            .iter()
            .map(|leaf| (leaf.value, leaf.score))
            .collect();
        let mut reference_scores =
            BaselineUmcVoter::new(self.headers_store.clone(), self.reachability_service.clone()).raw_scores(&ctx);
        tree_scores.sort_by_key(|&(hash, _)| hash);
        reference_scores.sort_by_key(|&(hash, _)| hash);
        assert_eq!(
            tree_scores, reference_scores,
            "BASELINE vs TREE LEAF SCORE DISAGREEMENT: k={}, conflict_genesis={}, subgroup={}",
            k, conflict_genesis, subgroup[0]
        );
    }

    /// Common-reference tiebreaking over the compared sides, spanning ranks m and m+1;
    /// m is the minimum qualifying rank driving the reference width.
    ///
    /// Returns the winning side's NCA and subgroup.
    fn tie_breaking(
        &self,
        conflict_genesis: Hash,
        all_tips: &[Hash],
        subgroups: &[GroupMetadata],
        m: KType,
    ) -> (Hash, Arc<Vec<Hash>>) {
        let winning_index = DagknightTieBreaker::new(
            self.coloring_store.clone(),
            self.headers_store.clone(),
            self.relations_store.clone(),
            self.reachability_service.clone(),
        )
        .tie_break(&TieBreakContext { conflict_genesis, all_tips, subgroups, k: m });

        let winning_nca = subgroups[winning_index].nca;
        let winning_subgroup = subgroups[winning_index].subgroup.clone();

        (winning_nca, winning_subgroup)
    }

    /// Follows the Calculate-Rank algorithm in the DK paper
    ///
    /// Currently returns the Rank plus the comparison domain (deviates from the paper) since
    /// the tie breaking logic in the caller breaks ties between subgroups by the side's NCA
    /// hash (unique per side).
    ///
    /// Returns the minimum qualifying rank m and the sides ranked at most m+1 (the tiebreaking comparison domain: a side ranked m+1 can still win). Each side carries its actual rank; the returned m drives the tiebreaking reference width.
    fn rank(
        &self,
        conflict_genesis: Hash,
        agreeing_subgroups: &HashMap<Hash, Arc<Vec<Hash>>>,
        all_tips: &[Hash],
    ) -> (KType, Vec<GroupMetadata>) {
        let mut groups: Vec<GroupMetadata> = agreeing_subgroups
            .iter()
            .map(|(&nca, subgroup)| GroupMetadata { nca, subgroup: subgroup.clone(), k: KType::MAX })
            .collect();

        // Evaluates every side in `groups` at width k, retaining only qualifying sides
        // and updating their rank in place.
        let evaluate_at = |groups: &mut Vec<GroupMetadata>, k: KType| -> bool {
            let reachability_service = self.reachability_service.clone();
            let relations_store = self.relations_store.read();
            let relations_service =
                FutureIntersectRelations::new(relations_store.clone(), reachability_service.clone(), conflict_genesis);
            let conflict_zone_manager = ConflictZoneManager::new(
                k,
                conflict_genesis,
                self.coloring_store.clone(),
                self.headers_store.clone(),
                relations_service,
                reachability_service.clone(),
                self.umc_tree_store.clone(),
            );

            // This fill will color from bottom-up, starting from last known tips (if any, else starting from CG).
            // Each coloring will be from the POV of each block and committed colorings are subject to each block's
            // committed coloring rule and may only have SP that agrees with it (if committed coloring).
            conflict_zone_manager.fill_zone_data(all_tips);

            let mut any_qualified = false;
            for g in groups.iter_mut() {
                if !self.select_parent_from_k_colouring(conflict_genesis, g, all_tips, k, &conflict_zone_manager) {
                    continue;
                }
                g.k = k;
                any_qualified = true;
            }
            // If any group qualified at k, keep only those winners; otherwise keep groups unchanged.
            if any_qualified {
                groups.retain(|g| g.k == k);
            }
            any_qualified
        };

        let result = RankSearcher::search(|k| if evaluate_at(&mut groups, k) { Some(()) } else { None })
            .expect("the k-search must always find a qualifying rank");

        // The k-search leaves `groups` holding exactly the rank-m survivors; the
        // m+1-only sides were dropped, so re-seed from the original grouping and
        // evaluate just those at m+1 to complete the comparison domain.
        let mut best_groups = groups;
        let mut wide_groups: Vec<GroupMetadata> = agreeing_subgroups
            .iter()
            .filter(|(nca, _)| best_groups.iter().all(|g| g.nca != **nca))
            .map(|(&nca, subgroup)| GroupMetadata { nca, subgroup: subgroup.clone(), k: KType::MAX })
            .collect();
        // All subgroups made it into the tiebreak when no side is left wide: skip the
        // m+1 pass (and its per-side colouring) entirely in that case
        if !wide_groups.is_empty() && evaluate_at(&mut wide_groups, result.rank.saturating_add(1)) {
            best_groups.extend(wide_groups);
        }
        (result.rank, best_groups)
    }

    /// Applies a coloring to the conflict zone, and determines if the
    /// coloring represents a majority over "g" (UMC vote over the UMC tree).
    fn select_parent_from_k_colouring(
        &self,
        conflict_genesis: Hash,
        group: &GroupMetadata,
        all_tips: &[Hash],
        k_to_check: KType,
        conflict_zone_manager: &ConflictZoneManager<C, O, D, R>,
    ) -> bool {
        // Select the virtual endpoint's anchor over all tips, filtered by agreement with this
        // group's NCA, so the anchor is constrained to the agreeing ancestors.
        let virtual_cd = conflict_zone_manager.find_selected_anchor(all_tips, k_to_check, Some(group.nca), None);

        let vote_result = self.umc_tree_voting(conflict_genesis, &group.subgroup, &virtual_cd, k_to_check, conflict_zone_manager);

        self.counters.record_vote_stats(vote_result.voting_blocks);

        // The baseline recomputes the vote from scratch: same ordinary-UMC test,
        // so the results and every leaf score must agree or one of them is wrong.
        #[cfg(feature = "baseline-debugging")]
        {
            let baseline_result =
                self.baseline_umc_voting(conflict_genesis, &group.subgroup, &virtual_cd, k_to_check, conflict_zone_manager);
            self.counters.record_zone_blocks(baseline_result.voting_blocks);
            if baseline_result.root_minimum != vote_result.root_minimum {
                panic!(
                    "BASELINE vs TREE SCORE DISAGREEMENT: k={}, conflict_genesis={:?}, baseline_root_minimum={}, \
                     tree_root_minimum={}, baseline_accepted={}, tree_accepted={}, voting_blocks={}",
                    k_to_check,
                    conflict_genesis,
                    baseline_result.root_minimum,
                    vote_result.root_minimum,
                    baseline_result.accepted,
                    vote_result.accepted,
                    vote_result.voting_blocks
                );
            }
            if baseline_result.accepted != vote_result.accepted {
                self.counters.record_baseline_disagreement(baseline_result.accepted, vote_result.accepted);
                panic!(
                    "BASELINE vs TREE ACCEPTANCE DISAGREEMENT: k={}, conflict_genesis={:?}, baseline_root_minimum={}, \
                     tree_root_minimum={}",
                    k_to_check, conflict_genesis, baseline_result.root_minimum, vote_result.root_minimum
                );
            }
            self.check_baseline_leaf_scores(
                conflict_genesis,
                &group.subgroup,
                &virtual_cd,
                k_to_check,
                conflict_zone_manager,
                vote_result.answered_state,
            );
        }

        vote_result.accepted
    }
}

mod ct {
    use super::*;
    use std::{
        cmp::Ordering,
        collections::{
            BTreeSet,
            hash_map::Entry::{Occupied, Vacant},
        },
    };

    /// BTree entry
    #[derive(Eq, Clone)]
    pub struct CascadeTreeEntry {
        pub hash: Hash,
        pub floor: i64,
    }

    impl CascadeTreeEntry {
        pub fn new(hash: Hash, floor: i64) -> Self {
            Self { hash, floor }
        }
    }

    impl PartialEq for CascadeTreeEntry {
        fn eq(&self, other: &Self) -> bool {
            self.floor == other.floor && self.hash == other.hash
        }
    }

    impl PartialOrd for CascadeTreeEntry {
        fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
            Some(self.cmp(other))
        }
    }

    impl Ord for CascadeTreeEntry {
        fn cmp(&self, other: &Self) -> Ordering {
            self.floor.cmp(&other.floor).then_with(|| self.hash.cmp(&other.hash))
        }
    }

    #[derive(Default)]
    pub struct CascadeTree {
        btree: BTreeSet<CascadeTreeEntry>,
        rev_index: BlockHashMap<i64>,

        // Exact counters
        past_blues: BlockHashMap<u64>,
        past_reds: BlockHashMap<u64>,
        anticone_blues: BlockHashMap<u64>,

        /// Anticone reds lower bound
        arlb: BlockHashMap<u64>,
    }

    impl CascadeTree {
        /// Insert a new block.
        pub fn insert(
            &mut self,
            hash: Hash,
            past_blues: u64,
            past_reds: u64,
            anticone_blues: u64,
            anticone_reds_lower_bound: u64,
        ) -> bool {
            match self.past_blues.entry(hash) {
                Occupied(_) => return false,
                Vacant(e) => e.insert(past_blues),
            };
            self.past_reds.insert(hash, past_reds).is_none().then_some(()).unwrap();
            self.anticone_blues.insert(hash, anticone_blues).is_none().then_some(()).unwrap();
            self.arlb.insert(hash, anticone_reds_lower_bound).is_none().then_some(()).unwrap();

            let floor = past_reds as i64 + anticone_reds_lower_bound as i64 - past_blues as i64 - anticone_blues as i64;
            self.btree.insert(CascadeTreeEntry::new(hash, floor)).then_some(()).unwrap();
            self.rev_index.insert(hash, floor).is_none().then_some(()).unwrap();

            true
        }

        /// Update `anticone_blues` of an existing block.
        ///
        /// TODO: Result
        pub fn _update_anticone_blues(&mut self, hash: Hash, anticone_blues: u64) {
            let prev_floor = self.rev_index[&hash];
            let prev_anticone_blues = self.anticone_blues.insert(hash, anticone_blues).unwrap();
            let new_floor = prev_floor - (anticone_blues as i64 - prev_anticone_blues as i64);
            self.btree.remove(&CascadeTreeEntry::new(hash, prev_floor)).then_some(()).unwrap();
            self.btree.insert(CascadeTreeEntry::new(hash, new_floor)).then_some(()).unwrap();
            self.rev_index.insert(hash, new_floor);
            assert!(anticone_blues > prev_anticone_blues);
        }

        /// Update `anticone_reds_lower_bound` of an existing block.
        ///
        /// TODO: Result
        pub fn _update_anticone_reds_lower_bound(&mut self, hash: Hash, anticone_reds_lower_bound: u64) {
            let prev_floor = self.rev_index[&hash];
            let prev_arlb = self.arlb.insert(hash, anticone_reds_lower_bound).unwrap();
            let new_floor = prev_floor + (anticone_reds_lower_bound as i64 - prev_arlb as i64);
            self.btree.remove(&CascadeTreeEntry::new(hash, prev_floor)).then_some(()).unwrap();
            self.btree.insert(CascadeTreeEntry::new(hash, new_floor)).then_some(()).unwrap();
            self.rev_index.insert(hash, new_floor);
            assert!(anticone_reds_lower_bound > prev_arlb);
        }

        // pub fn peek_min(&self) -> CascadeTreeEntry {
        //     self.btree.first().cloned().unwrap()
        // }
    }
}

use ct::CascadeTree;

/// Cascade related data structures
#[derive(Default)]
pub struct CascadeDast {
    /// TEMP: the full DAG (as of this processing point)
    g: BlockHashSet,

    /// Blue set
    blueset: BlockHashSet,

    // B tree ordered by floor values
    tree: CascadeTree,
}

pub struct TraversalContext<'a, T: ReachabilityStore + ?Sized, S: RelationsStore + ChildrenStore + ?Sized> {
    /// The reachability oracle
    _oracle: &'a T,
    /// The relations oracle (local DAG area)
    _relations: &'a S,
}

impl<'a, T: ReachabilityStore + ?Sized, S: RelationsStore + ChildrenStore + ?Sized> TraversalContext<'a, T, S> {
    pub fn new(reachability: &'a T, _relations: &'a S) -> Self {
        Self { _oracle: reachability, _relations }
    }
}

pub type MemTraversalContext<'a> = TraversalContext<'a, MemoryReachabilityStore, MemoryRelationsStore>;

pub enum BlockColouring {
    Blue { anticone_blues: u64, past: u64 },
    Red,
}

pub struct CascadeContext<'a> {
    /// Traversal ctx
    _ctx: MemTraversalContext<'a>,

    /// Cascade data structure
    dast: CascadeDast,

    /// The allowed deficit
    /// TODO: should this be measured by work units?
    _deficit_parameter: i64,

    /// Cached result of cascade voting
    cached_vote: bool,
}

impl<'a> CascadeContext<'a> {
    pub fn new(_ctx: MemTraversalContext<'a>, _deficit_parameter: i64) -> Self {
        let cached_vote = true; // The empty set is a d-UMC by definition
        Self { _ctx, dast: Default::default(), _deficit_parameter, cached_vote }
    }

    /// Insert a new block `hash` where `blue` indicates whether the block is blue or not.
    /// Returns whether the resulting blue cluster *contains* a subset of blocks which is
    /// a d-UMC (via incremental cascade voting)
    pub fn insert(&mut self, hash: Hash, colouring: BlockColouring) -> bool {
        self.dast.g.insert(hash).then_some(()).unwrap();
        if let BlockColouring::Blue { anticone_blues, past } = colouring {
            self.dast.blueset.insert(hash).then_some(()).unwrap();

            let total_blues = self.dast.blueset.len() as u64;
            let total_reds = self.dast.g.len() as u64 - total_blues;
            let past_blues = total_blues - 1 - anticone_blues; // -1 for this block; future is empty
            let past_reds = past - past_blues;
            let anticone_reds = total_reds - past_reds; // this block is not red, so there is no need to subtract 1; future is empty

            self.dast.tree.insert(hash, past_blues, past_reds, anticone_blues, anticone_reds).then_some(()).unwrap();

            if self.cached_vote {
                // A blue block preserves the positive vote
                return true;
            }
        } else if !self.cached_vote {
            // A red block preserves the negative votes
            return true;
        }

        self.cached_vote = self.vote();
        self.cached_vote
    }

    // fn peek_min(&self) -> CascadeTreeEntry {
    //     self.dast.tree.peek_min()
    // }

    pub fn vote(&mut self) -> bool {
        todo!()
    }
}

#[derive(Clone)]
pub struct DagPlan {
    genesis: u64,
    blocks: Vec<(u64, Vec<u64>)>, // All blocks other than genesis
}

impl DagPlan {
    /// Returns all block ids other than genesis
    pub fn ids(&self) -> impl Iterator<Item = u64> + '_ {
        self.blocks.iter().map(|(i, _)| *i)
    }

    pub fn genesis(&self) -> u64 {
        self.genesis
    }
}

#[cfg(test)]
#[allow(clippy::arc_with_non_send_sync)]
mod tests {
    use std::collections::HashMap;
    use std::fs::File;
    use std::str::FromStr;

    use kaspa_consensus_core::blockhash::ORIGIN;
    use kaspa_consensus_core::header::Header;
    use kaspa_consensus_core::{BlueWorkType, HashMapCustomHasher};
    use kaspa_math::Uint192;
    use parking_lot::lock_api::RwLock;

    use super::*;
    use crate::model::stores::conflict_zone_coloring::DbConflictZoneColoringStore;
    use crate::model::stores::ghostdag::{GhostdagStore, GhostdagStoreReader};
    use crate::model::stores::headers::MemoryHeaderStore;
    use crate::processes::dagknight::umc_tree::test_support::test_facade_with_coloring;
    use crate::processes::ghostdag::protocol::GhostdagManager;
    use crate::processes::reachability::tests::r#gen::generate_complex_dag;
    use crate::{
        model::stores::{ghostdag::MemoryGhostdagStore, reachability::MemoryReachabilityStore, relations::MemoryRelationsStore},
        processes::reachability::tests::{DagBlock, DagBuilder},
        test_helpers::generate_dot_with_chain,
    };
    use kaspa_database::utils::DbLifetime;

    /// Block data parsed from a JSON fixture for conflict zone tie-breaking tests.
    struct TestBlock {
        hash: Hash,
        parents: Vec<Hash>,
        blue_work: Uint192,
        bits: u32,
        blue_score: u64,
        daa_score: u64,
        selected_parent: Hash,
    }

    /// This is the main body of the test.
    /// 1. It sets up the necessary stores
    /// 2. Reads the DagPlan
    /// 3. Runs DK over the blocks on it, fills the global GD store with the results
    /// 4. Generates a DOT file over that GD store showing the SPC and blocks colored
    ///    according to the global GD store
    #[allow(clippy::arc_with_non_send_sync)]
    fn run_dagknight_test(k_max: KType, plan: DagPlan, base_name: &str) {
        let genesis_hash = plan.genesis.into();

        let mut reachability = MemoryReachabilityStore::new();
        let mut relations = MemoryRelationsStore::new();
        // Global GD store. To be used for global coloring:
        let coloring_ghostdag_store = Arc::new(MemoryGhostdagStore::new());
        let headers_store = Arc::new(MemoryHeaderStore::new());

        // Global GD store. To be used for topology:
        let topology_ghostdag_store = Arc::new(MemoryGhostdagStore::new());

        let topology_gd_manager = GhostdagManager::new(
            genesis_hash,
            k_max,
            topology_ghostdag_store.clone(),
            relations.clone(),
            headers_store.clone(),
            reachability.clone(),
        );

        topology_ghostdag_store.insert(genesis_hash, Arc::new(topology_gd_manager.genesis_ghostdag_data())).unwrap();

        let coloring_gd_manager = GhostdagManager::with_custom_topology_store(
            genesis_hash,
            k_max,
            coloring_ghostdag_store.clone(),
            relations.clone(),
            headers_store.clone(),
            reachability.clone(),
            topology_ghostdag_store.clone(),
        );

        coloring_ghostdag_store.insert(genesis_hash, Arc::new(coloring_gd_manager.genesis_ghostdag_data())).unwrap();

        let (_lt, tree_store, coloring_store, _db) = test_facade_with_coloring();
        let dk_executor = DagknightExecutor {
            genesis_hash,
            coloring_store: coloring_store.clone(),
            headers_store: headers_store.clone(),
            reachability_service: MTReachabilityService::new(Arc::new(RwLock::new(reachability.clone()))),
            relations_store: Arc::new(RwLock::new(relations.clone())),
            counters: Arc::new(DagknightCounters::new()),
            no_speculative: false,
            umc_tree_store: tree_store,
        };
        let mut builder = DagBuilder::new(&mut reachability, &mut relations);
        builder.init();
        let genesis = DagBlock::new(genesis_hash, vec![ORIGIN]);
        builder.add_block(genesis.clone());

        let mut tips = BlockHashSet::new();
        tips.insert(genesis.hash);

        let mut genesis_header = Header::from_precomputed_hash(genesis_hash, vec![]);
        genesis_header.bits = 0x207fffff;
        headers_store.insert(Arc::new(genesis_header));

        for block_data in &plan.blocks {
            let block_id: u64 = block_data.0;
            let block_hash = block_id.into();
            tips.insert(block_hash);

            let parent_hashes: Vec<Hash> = block_data.1.iter().map(|&a| Hash::from_u64_word(a)).collect();

            parent_hashes.iter().for_each(|ph| {
                tips.remove(ph);
            });

            let new_block = DagBlock::new(block_hash, parent_hashes.clone());

            // Pure GD for blue_work:
            let topology_gd_data = topology_gd_manager.ghostdag(&new_block.parents);

            let DagknightData { selected_parent, .. } = dk_executor.dagknight(&new_block.parents);

            // Maintain global coloring based on DK megachain selected parent:
            let gd_data = coloring_gd_manager.incremental_coloring(&new_block.parents, selected_parent);

            builder.add_block_with_selected_parent(new_block, selected_parent);

            let mut curr_header = Header::from_precomputed_hash(block_hash, parent_hashes);
            curr_header.bits = 0x207fffff;
            curr_header.daa_score = gd_data.blue_score;
            curr_header.blue_score = gd_data.blue_score;
            curr_header.blue_work = topology_gd_data.blue_work;

            topology_ghostdag_store.insert(block_hash, Arc::new(topology_gd_data)).unwrap();
            coloring_ghostdag_store.insert(block_hash, Arc::new(gd_data)).unwrap();

            headers_store.insert(Arc::new(curr_header));
        }

        let tip_hashes = tips.iter().copied().collect_vec();
        let virtual_hash = Hash::from_u64_word(plan.blocks.last().unwrap().0 + 1);
        let virtual_block = DagBlock::new(virtual_hash, tip_hashes.clone());
        let DagknightData { selected_parent, .. } = dk_executor.dagknight(&virtual_block.parents.clone());
        // let selected_parent = dk_data.selected_parent;
        let gd_data = coloring_gd_manager.incremental_coloring(&tip_hashes, selected_parent);
        println!("virtual_block: {} | sp: {}", virtual_block.hash, selected_parent);
        builder.add_block_with_selected_parent(virtual_block, selected_parent);
        coloring_ghostdag_store.insert(virtual_hash, Arc::new(gd_data)).unwrap();

        // let blues = BlockHashSet::new();
        let mut reds = BlockHashSet::new();

        // Collect chain nodes during VSPC traversal
        let mut chain_nodes = BlockHashSet::new();
        let mut curr = virtual_hash;
        chain_nodes.insert(curr);

        while curr != genesis.hash {
            let mergeset_reds = coloring_ghostdag_store.get_mergeset_reds(curr).unwrap();
            mergeset_reds.iter().for_each(|mrr| {
                reds.insert(*mrr);
            });

            let chain_parent = reachability.get_chain_parent(curr);
            println!("{} <- {}", chain_parent.to_le_u64()[3], curr.to_le_u64()[3]);
            chain_nodes.insert(chain_parent);
            curr = chain_parent;
        }

        // Generate DOT file with chain nodes as double circles
        let mut all_blocks = vec![(plan.genesis, vec![])];
        all_blocks.extend(plan.blocks.clone());
        all_blocks.push((virtual_hash.to_le_u64()[3], tips.iter().map(|h| h.to_le_u64()[3]).collect_vec()));
        generate_dot_with_chain(&all_blocks, &chain_nodes, reds, base_name).expect("Failed to generate DOT file");
    }

    #[test]
    fn test_dag_dk_sample() {
        let plan = DagPlan {
            genesis: 1,
            blocks: vec![
                (2, vec![1]),
                (3, vec![2]),
                (4, vec![3]),
                (5, vec![4]),
                (6, vec![5]),
                (7, vec![6]),
                (8, vec![7]),
                (9, vec![7]),
                (10, vec![8, 9]),
                (11, vec![10]),
                (12, vec![1]),
                (13, vec![12]),
                (14, vec![13]),
                (15, vec![14]),
                (16, vec![15]),
                (17, vec![6, 16]),
            ],
        };

        run_dagknight_test(0, plan, "dag_bps_whitepaper_sample");
    }

    #[test]
    fn test_dag_from_json() {
        // Test the Task 0 implementation here
        let json_filename = "dag_bps_2.json";
        let file = File::open(json_filename).expect("Unable to open JSON file");
        let json_data: serde_json::Value = serde_json::from_reader(file).expect("Unable to parse JSON");

        let genesis = json_data["genesis"].as_u64().expect("Genesis is not a number");
        let blocks = json_data["blocks"].as_array().expect("Blocks is not an array");

        // Construct DagPlan from JSON data
        let dag_plan = DagPlan {
            genesis,
            blocks: blocks
                .iter()
                .map(|block| {
                    let id = block["id"].as_u64().unwrap();
                    let parents = block["parents"].as_array().unwrap().iter().map(|p| p.as_u64().unwrap()).collect();
                    (id, parents)
                })
                .chain(vec![(60, vec![1]), (61, vec![1]), (62, vec![60, 61]), (63, vec![60, 61]), (70, vec![50, 51, 63])])
                .collect(),
        };

        // print the data
        println!("Genesis: {}", dag_plan.genesis);
        println!("Blocks: {}", dag_plan.blocks.len());

        // Sample here is 2BPS. K = 31
        run_dagknight_test(31, dag_plan, "dag_bps_2");
    }

    #[test]
    fn test_complex_dag() {
        let (genesis, mut blocks) = generate_complex_dag(0.1, 10.0, 50);
        let (_, attacker_blocks) = generate_complex_dag(0.1, 10.0, 40);

        // Make the attacker blocks still point to the original genesis and adjust their labels
        let mut attacker_blocks = attacker_blocks
            .iter()
            .map(|(block, parents)| {
                let block = if *block == genesis { *block } else { block + 100 };
                let parents = parents.iter().map(|&p| if p == genesis { p } else { p + 100 }).collect_vec();

                (block, parents)
            })
            .collect_vec();

        blocks.append(&mut attacker_blocks);

        let plan = DagPlan { genesis, blocks };

        run_dagknight_test(5, plan, "dag_complex");
    }

    #[test]
    fn test_monitonicity_simple() {
        // SETUP:
        let genesis_hash = 1.into();

        let mut reachability = MemoryReachabilityStore::new();
        let mut relations = MemoryRelationsStore::new();

        let headers_store = Arc::new(MemoryHeaderStore::new());
        let mut genesis_header = Header::from_precomputed_hash(genesis_hash, vec![]);
        genesis_header.bits = 0x207fffff;
        headers_store.insert(Arc::new(genesis_header));
        // Global GD store. To be used for topology:
        let topology_ghostdag_store = Arc::new(MemoryGhostdagStore::new());

        let topology_gd_manager = GhostdagManager::new(
            genesis_hash,
            5,
            topology_ghostdag_store.clone(),
            relations.clone(),
            headers_store.clone(),
            reachability.clone(),
        );

        topology_ghostdag_store.insert(genesis_hash, Arc::new(topology_gd_manager.genesis_ghostdag_data())).unwrap();

        let (_lt, tree_store, coloring_store, _db) = test_facade_with_coloring();
        let dk_executor = DagknightExecutor {
            genesis_hash,
            coloring_store: coloring_store.clone(),
            headers_store: headers_store.clone(),
            reachability_service: MTReachabilityService::new(Arc::new(RwLock::new(reachability.clone()))),
            relations_store: Arc::new(RwLock::new(relations.clone())),
            counters: Arc::new(DagknightCounters::new()),
            no_speculative: false,
            umc_tree_store: tree_store,
        };
        let mut builder = DagBuilder::new(&mut reachability, &mut relations);
        builder.init();
        let genesis = DagBlock::new(genesis_hash, vec![ORIGIN]);
        builder.add_block(genesis.clone());

        // Add blocks 2 and 3 and insert headers/ghostdag entries.
        // We'll use a small helper closure to reduce repetition when adding a block and its header.
        let mut add_block_with_header = |id: u64, parents: Vec<Hash>| {
            let current_hash = id.into();
            let DagknightData { selected_parent, .. } = dk_executor.dagknight(&parents);
            builder.add_block_with_selected_parent(DagBlock::new(current_hash, parents.clone()), selected_parent);
            let gd = topology_gd_manager.ghostdag(&parents);

            let mut header = Header::from_precomputed_hash(current_hash, parents);
            header.bits = 0x207fffff;
            header.daa_score = gd.blue_score;
            header.blue_score = gd.blue_score;
            header.blue_work = gd.blue_work;
            headers_store.insert(Arc::new(header));
            topology_ghostdag_store.insert(current_hash, Arc::new(gd)).unwrap();

            current_hash
        };

        // TEST BEGINS HERE:
        // This test follows the example described in the DK paper section 2.6.6
        //     1
        //    ↙ ↘
        //   2   3
        //   |   |\ \ \ \
        //   ↓   ↓ ↓ ↓ ↓ ↓
        //   9   4 5 6 7 8
        //
        let hash_of_2 = add_block_with_header(2, vec![genesis_hash]);
        let hash_of_3 = add_block_with_header(3, vec![genesis_hash]);

        let DagknightData { selected_parent: virtual_sp, .. } = dk_executor.dagknight(&[hash_of_2, hash_of_3]);
        println!("virtual sp: {}", virtual_sp);

        let other_tip = if hash_of_2 == virtual_sp { hash_of_3 } else { hash_of_2 };
        let mut tips = vec![];

        // Raise the rank of the selected tip of previos selected parent by pointing multiple blocks to it
        for i in 4..9 {
            let current_hash = add_block_with_header(i, vec![virtual_sp]);
            tips.push(current_hash);
        }

        // Add just one tip to previously unselected parent
        let hash_of_9 = add_block_with_header(9, vec![other_tip]);
        tips.push(hash_of_9);

        let DagknightData { selected_parent: new_sp_virtual, .. } = dk_executor.dagknight(&tips);
        println!("new virtual sp: {}", new_sp_virtual);

        assert!(
            reachability.is_chain_ancestor_of(virtual_sp, new_sp_virtual),
            "The selected parent chain changed after attacker raised the rank of previously selected tip"
        )
    }

    #[test]
    fn test_parent_ordering_stability() {
        let genesis_hash = Hash::from_u64_word(1);
        let mut reachability = MemoryReachabilityStore::new();
        let mut relations = MemoryRelationsStore::new();
        let headers_store = Arc::new(MemoryHeaderStore::new());

        let (_lt, tree_store, coloring_store, _db) = test_facade_with_coloring();
        let dk_executor = DagknightExecutor {
            genesis_hash,
            coloring_store: coloring_store.clone(),
            headers_store: headers_store.clone(),
            reachability_service: MTReachabilityService::new(Arc::new(RwLock::new(reachability.clone()))),
            relations_store: Arc::new(RwLock::new(relations.clone())),
            counters: Arc::new(DagknightCounters::new()),
            no_speculative: false,
            umc_tree_store: tree_store,
        };

        let mut builder = DagBuilder::new(&mut reachability, &mut relations);
        builder.init();
        let mut add_block = |hash, parents: Vec<Hash>, blue_work, bits, blue_score, daa_score, selected_parent: Hash| -> Hash {
            let mut header = Header::from_precomputed_hash(hash, parents.clone());
            header.bits = bits;
            header.blue_work = blue_work;
            header.blue_score = blue_score;
            header.daa_score = daa_score;
            headers_store.insert(Arc::new(header));

            builder.add_block_with_selected_parent(DagBlock::new(hash, parents.clone()), selected_parent);
            hash
        };

        let json_filename = "test_parent_ordering_stability.json";
        let file = File::open(json_filename).expect("Unable to open JSON file");
        let json_data: serde_json::Value = serde_json::from_reader(file).expect("Unable to parse JSON");

        let tips: Vec<Hash> = json_data["tips"].as_array().unwrap().iter().map(|t| prefixed_hash(t.as_str().unwrap())).collect();

        let blocks = json_data["blocks"].as_array().expect("Blocks is not an array");

        let test_blocks: Vec<TestBlock> = blocks
            .iter()
            .map(|block| {
                let hash = prefixed_hash(block["id"].as_str().unwrap());
                let parents: Vec<Hash> = if block["parents"].as_array().map(|a| a.is_empty()).unwrap_or(false) {
                    vec![ORIGIN]
                } else {
                    block["parents"].as_array().unwrap().iter().map(|p| prefixed_hash(p.as_str().unwrap())).collect()
                };
                let blue_work = Uint192::from_u64(block["blue_work"].as_str().unwrap().parse::<u64>().unwrap());
                let bits = u32::from_str_radix(block["bits"].as_str().unwrap(), 16).unwrap();
                let blue_score = block["blue_score"].as_u64().unwrap();
                let daa_score = block["daa_score"].as_u64().unwrap();
                let selected_parent = if block["selected_parent"].is_null() {
                    ORIGIN
                } else {
                    prefixed_hash(block["selected_parent"].as_str().unwrap())
                };
                TestBlock { hash, parents, blue_work, bits, blue_score, daa_score, selected_parent }
            })
            .collect();

        let mut test_blocks = test_blocks;

        test_blocks.sort_by_key(|block| block.blue_work);

        for block in &test_blocks {
            add_block(
                block.hash,
                block.parents.clone(),
                block.blue_work,
                block.bits,
                block.blue_score,
                block.daa_score,
                block.selected_parent,
            );
        }

        let mut parents = tips.clone();
        let base_result = dk_executor.dagknight(&parents);

        parents.sort();
        let sorted_result = dk_executor.dagknight(&parents);

        assert_eq!(
            base_result.selected_parent, sorted_result.selected_parent,
            "Selected parent must be the same regardless of parent order"
        );
    }

    fn prefixed_hash(s: &str) -> Hash {
        let mut hex = [b'0'; 64];
        hex[..s.len()].copy_from_slice(s.as_bytes());
        Hash::from_str(std::str::from_utf8(&hex).unwrap()).expect("Invalid hash string")
    }

    /// Duplicate parents [T1, T1] must NOT panic the DagKnight algorithm.
    ///
    /// Before the fix: this panics at the `assert_ne!` in `dagknight_pure` because
    /// `common_chain_ancestor([T1, T1])` returns the same conflict_genesis in the shortcut
    /// path's single-group case, violating the "conflict genesis must strictly advance" invariant.
    #[test]
    fn test_duplicate_parents_two_same() {
        // genesis -> T1
        let genesis_hash = Hash::from_u64_word(1);
        let t1_hash = Hash::from_u64_word(2);

        let mut reachability = MemoryReachabilityStore::new();
        let mut relations = MemoryRelationsStore::new();
        let mut builder = DagBuilder::new(&mut reachability, &mut relations);
        builder.init();
        builder.add_block(DagBlock::new(genesis_hash, vec![ORIGIN]));
        builder.add_block(DagBlock::new(t1_hash, vec![genesis_hash]));

        let headers_store = Arc::new(MemoryHeaderStore::new());
        let mut genesis_header = Header::from_precomputed_hash(genesis_hash, vec![]);
        genesis_header.bits = 0x207fffff;
        headers_store.insert(Arc::new(genesis_header));
        let mut t1_header = Header::from_precomputed_hash(t1_hash, vec![genesis_hash]);
        t1_header.bits = 0x207fffff;
        t1_header.daa_score = 1;
        headers_store.insert(Arc::new(t1_header));

        let (_lt, tree_store, coloring_store, _db) = test_facade_with_coloring();
        let dk_executor = DagknightExecutor {
            genesis_hash,
            coloring_store,
            headers_store,
            reachability_service: MTReachabilityService::new(Arc::new(RwLock::new(reachability))),
            relations_store: Arc::new(RwLock::new(relations)),
            counters: Arc::new(DagknightCounters::new()),
            no_speculative: false,
            umc_tree_store: tree_store,
        };

        // Two identical parents: [T1, T1]
        let duplicate_parents: Vec<Hash> = vec![t1_hash, t1_hash];
        let result = dk_executor.dagknight(&duplicate_parents);
        assert_eq!(result.selected_parent, t1_hash);
    }

    /// Duplicate parents [T1, T1, T2] must NOT panic the DagKnight algorithm.
    ///
    /// T1 and T2 are independent tips (both children of genesis), so they are in the anticone.
    /// `.unique()` deduplicates [T1, T1, T2] to [T1, T2], which forms two agreement groups,
    /// so the shortcut path is not taken.
    #[test]
    fn test_duplicate_parents_three_with_one_dup() {
        // genesis -> T1, genesis -> T2 (independent tips, in anticone)
        let genesis_hash = Hash::from_u64_word(1);
        let t1_hash = Hash::from_u64_word(2);
        let t2_hash = Hash::from_u64_word(3);

        let mut reachability = MemoryReachabilityStore::new();
        let mut relations = MemoryRelationsStore::new();
        let mut builder = DagBuilder::new(&mut reachability, &mut relations);
        builder.init();
        builder.add_block(DagBlock::new(genesis_hash, vec![ORIGIN]));
        builder.add_block(DagBlock::new(t1_hash, vec![genesis_hash]));
        builder.add_block(DagBlock::new(t2_hash, vec![genesis_hash]));

        let headers_store = Arc::new(MemoryHeaderStore::new());
        let mut genesis_header = Header::from_precomputed_hash(genesis_hash, vec![]);
        genesis_header.bits = 0x207fffff;
        headers_store.insert(Arc::new(genesis_header));
        let mut t1_header = Header::from_precomputed_hash(t1_hash, vec![genesis_hash]);
        t1_header.bits = 0x207fffff;
        t1_header.daa_score = 1;
        headers_store.insert(Arc::new(t1_header));
        let mut t2_header = Header::from_precomputed_hash(t2_hash, vec![genesis_hash]);
        t2_header.bits = 0x207fffff;
        t2_header.daa_score = 1;
        headers_store.insert(Arc::new(t2_header));

        let (_lt, tree_store, coloring_store, _db) = test_facade_with_coloring();
        let dk_executor = DagknightExecutor {
            genesis_hash,
            coloring_store,
            headers_store,
            reachability_service: MTReachabilityService::new(Arc::new(RwLock::new(reachability))),
            relations_store: Arc::new(RwLock::new(relations)),
            counters: Arc::new(DagknightCounters::new()),
            no_speculative: false,
            umc_tree_store: tree_store,
        };

        // Three parents where first two are identical: [T1, T1, T2]
        let duplicate_parents: Vec<Hash> = vec![t1_hash, t1_hash, t2_hash];
        let result = dk_executor.dagknight(&duplicate_parents);

        // Selected parent should be one of the unique parents
        assert!(
            result.selected_parent == t1_hash || result.selected_parent == t2_hash,
            "selected parent {:?} should be one of {:?} or {:?}",
            result.selected_parent,
            t1_hash,
            t2_hash
        );
    }

    /// Executor over competing linear chain sides above a shared conflict genesis, with unit blue work per block: a side of length p opposite length q ranks max(0, q-p).
    struct RankDag {
        executor: DagknightExecutor<DbConflictZoneColoringStore, MemoryHeaderStore, MemoryRelationsStore, MemoryReachabilityStore>,
        genesis: Hash,
        side1: Vec<Hash>,
        side2: Vec<Hash>,
        _db_lifetime: DbLifetime,
    }

    /// Wires `len` chain blocks above `parent` with chain parents, headers and unit blue work
    fn add_chain_side(
        builder: &mut DagBuilder<'_, MemoryReachabilityStore, MemoryRelationsStore>,
        headers_store: &Arc<MemoryHeaderStore>,
        parent: Hash,
        len: usize,
        next_id: &mut u64,
    ) -> Vec<Hash> {
        let mut chain = Vec::with_capacity(len);
        let mut parent = parent;
        for _ in 0..len {
            let id_value = *next_id;
            let hash: Hash = (id_value).into();
            *next_id += 1;
            builder.add_block_with_selected_parent(DagBlock::new(hash, vec![parent]), parent);
            let mut header = Header::from_precomputed_hash(hash, vec![parent]);
            header.bits = 0x207fffff;
            header.daa_score = id_value;
            // Blue work must respect topology. Important for tests. Requirement is that self.blue_work > parent.blue_work for all parents.
            // Assumes id value is increasing towards descendant records and therefore automatically satisfies the above requirement.
            header.blue_work = BlueWorkType::from_u64(id_value);
            headers_store.insert(Arc::new(header));
            chain.push(hash);
            parent = hash;
        }
        chain
    }

    impl RankDag {
        fn new(side1_len: usize, side2_len: usize) -> Self {
            let genesis: Hash = 1_u64.into();
            let mut reachability = MemoryReachabilityStore::new();
            let mut relations_store = MemoryRelationsStore::new();
            let headers_store = Arc::new(MemoryHeaderStore::new());

            let side1;
            let side2;
            {
                let mut builder = DagBuilder::new(&mut reachability, &mut relations_store);
                builder.init();
                builder.add_block(DagBlock::new(genesis, vec![ORIGIN]));
                let mut genesis_header = Header::from_precomputed_hash(genesis, vec![]);
                genesis_header.bits = 0x207fffff;
                headers_store.insert(Arc::new(genesis_header));

                let mut next_id = 2_u64;
                side1 = add_chain_side(&mut builder, &headers_store, genesis, side1_len, &mut next_id);
                side2 = add_chain_side(&mut builder, &headers_store, genesis, side2_len, &mut next_id);
            }

            let (db_lifetime, tree_store, coloring_store, _db) = test_facade_with_coloring();
            let executor = DagknightExecutor {
                genesis_hash: genesis,
                coloring_store,
                headers_store,
                reachability_service: MTReachabilityService::new(Arc::new(RwLock::new(reachability))),
                relations_store: Arc::new(RwLock::new(relations_store)),
                counters: Arc::new(DagknightCounters::new()),
                no_speculative: false,
                umc_tree_store: tree_store,
            };
            Self { executor, genesis, side1, side2, _db_lifetime: db_lifetime }
        }

        /// Ranks the sides, returning (anchor, rank) per side
        fn rank_sides(&self) -> Vec<(Hash, KType)> {
            let mut grouping: HashMap<Hash, Arc<Vec<Hash>>> = HashMap::new();
            for side in [&self.side1, &self.side2] {
                if !side.is_empty() {
                    grouping.insert(side[0], Arc::new(vec![*side.last().unwrap()]));
                }
            }
            let tips: Vec<Hash> = grouping.values().flat_map(|v| v.iter().copied()).collect();
            let (_, ranked) = self.executor.rank(self.genesis, &grouping, &tips);
            ranked.into_iter().map(|g| (g.nca, g.k)).collect()
        }
    }

    /// A single unopposed side qualifies at rank 0 and forms the whole comparison domain
    #[test]
    fn test_rank_single_group() {
        let dag = RankDag::new(3, 0);
        let ranked = dag.rank_sides();
        assert_eq!(ranked.len(), 1, "the single side is returned");
        assert_eq!(ranked[0], (dag.side1[0], 0), "an unopposed side has no red deficit");
    }

    /// Two symmetric sides share the minimal rank and both enter the comparison domain
    #[test]
    fn test_rank_equal_groups() {
        let dag = RankDag::new(2, 2);
        let ranked = dag.rank_sides();
        assert_eq!(ranked.len(), 2, "both sides are returned");
        assert_eq!(ranked[0].1, ranked[1].1, "symmetric sides share a rank");
        assert!(ranked.iter().any(|&(anchor, _)| anchor == dag.side1[0]));
        assert!(ranked.iter().any(|&(anchor, _)| anchor == dag.side2[0]));
    }

    /// Sides of lengths 2 and 3 rank 1 and 0: the domain spans m=0 and m+1=1, keeping both
    #[test]
    fn test_rank_domain_spans_m_and_m_plus_one() {
        let dag = RankDag::new(2, 3);
        let ranked = dag.rank_sides();
        assert_eq!(ranked.len(), 2, "the rank m+1 side stays in the comparison domain");
        let ranks: HashMap<Hash, KType> = ranked.into_iter().collect();
        assert_eq!(ranks[&dag.side1[0]], 1, "shorter side ranks by its genesis deficit");
        assert_eq!(ranks[&dag.side2[0]], 0);
    }

    /// Sides of lengths 1 and 6 rank 2 and 0: the domain caps at m+1=1 and drops the rank-2 side
    #[test]
    fn test_rank_domain_caps_at_m_plus_one() {
        let dag = RankDag::new(1, 6);
        let ranked = dag.rank_sides();
        assert_eq!(ranked.len(), 1, "a side ranked beyond m+1 is excluded");
        assert_eq!(ranked[0], (dag.side2[0], 0));
    }
}
