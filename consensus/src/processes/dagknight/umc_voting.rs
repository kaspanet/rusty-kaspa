use std::sync::Arc;

use kaspa_consensus_core::{BlueWorkType, KType};
use kaspa_hashes::Hash;
use kaspa_math::int::SignedInteger;

use crate::model::stores::conflict_zone_coloring::{ColoringData, ConflictZoneColoringKey};

/// Signed blue work: `SignedInteger<BlueWorkType>` with sign, used for UMC score
/// accumulation (Uint192-safe).
pub type SignedWork = SignedInteger<BlueWorkType>;

/// Read-only access to the k-coloring (`ColoringData`) of conflict-zone blocks.
/// Implemented by `ConflictZoneManager`; keeps UMC voters decoupled from the full
/// manager so they can be unit-tested with synthetic coloring chains.
pub trait ColoringReader {
    /// Returns the stored coloring data for a zone block.
    ///
    /// Zone data for every chain block between the virtual GD and the conflict genesis
    /// is guaranteed present by `fill_zone_data` + `k_colouring`; a missing entry is a bug.
    fn get_coloring_data(&self, hash: Hash) -> Arc<ColoringData>;

    /// The committed coloring key of `hash` in the zone: the key an anchored
    /// UMC state of this block publishes and resolves under. The vote walks
    /// the chain through these keys to find its resume state.
    fn anchor_key(&self, hash: Hash) -> ConflictZoneColoringKey;
}

/// Input to a single UMC voting call, shared by all `UmcVoter` implementations.
pub struct UmcVotingContext<'a> {
    /// The latest common chain ancestor of the zone (conflict genesis).
    pub conflict_genesis: Hash,
    /// Tips of the subgroup being evaluated (virtual block conditioned on these).
    pub subgroup: &'a [Hash],
    /// The k-coloring data of the virtual GD: head of the virtual GD chain.
    pub virtual_cd: &'a ColoringData,
    /// The rank `k` under test.
    pub k: KType,
    /// Read access to the virtual GD chain below `virtual_cd` towards `conflict_genesis`.
    pub coloring_reader: &'a dyn ColoringReader,
}

/// Trait for UMC voting, isolating the voting strategy from the DAGKnight
/// executor for testability. Mirrors the `TieBreaker` trait in `tie_breaking.rs`.
pub trait UmcVoter {
    /// Runs UMC voting for the zone described by `ctx`.
    fn vote(&self, ctx: &UmcVotingContext<'_>) -> VoteResult;
}

/// Outcome of one UMC vote: the decision, the working tree's root minimum,
/// and effort statistics for performance monitoring.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VoteResult {
    /// The working tree's root minimum over the voted zone.
    pub root_minimum: SignedWork,
    /// Whether the zone passed the UMC test at the deficit.
    pub accepted: bool,
    /// Arrivals applied by this vote: the hole replay plus the virtual mergeset.
    pub voting_blocks: u64,
    /// Whether the vote resumed from the tip's own published state (no hole below it).
    pub resumed_from_tip: bool,
    /// Leaf count of the state the vote resumed from; zero when it replayed from scratch.
    pub estimated_effort_saved: u64,
    /// The resumed leaf count plus the blue arrivals this vote applied.
    pub estimated_effort_total: u64,
}

#[cfg(test)]
#[allow(clippy::arc_with_non_send_sync)]
pub mod test_fixtures {
    use std::{collections::HashMap, sync::Arc};

    use kaspa_consensus_core::{
        BlockHashMap, HashKTypeMap, HashMapCustomHasher, KType,
        blockhash::{BlockHashes, ORIGIN},
    };
    use kaspa_database::utils::DbLifetime;
    use kaspa_hashes::Hash;
    use num_traits::Zero;
    use parking_lot::RwLock;
    use serde::Deserialize;

    use super::{SignedWork, UmcVotingContext};
    use crate::{
        model::{
            services::reachability::{MTReachabilityService, ReachabilityService},
            stores::{
                conflict_zone_coloring::{ColoringData, ConflictZoneColoringKey},
                headers::{HeaderStoreReader, MemoryHeaderStore},
                reachability::MemoryReachabilityStore,
                relations::MemoryRelationsStore,
            },
        },
        processes::{
            dagknight::{
                umc_tree::{AncestryProbe, Arrival, OpenTree, UmcTreeStore, UmcTreeStores, test_support::test_facade},
                umc_voting::ColoringReader,
            },
            difficulty::calc_work,
            reachability::tests::{DagBlock, DagBuilder},
        },
        test_helpers::insert_header,
    };

    /// In-memory `ColoringReader` backed by a map of synthetic `ColoringData` per chain block.
    #[derive(Default)]
    pub struct MemoryColoringReader {
        by_block: HashMap<Hash, Arc<ColoringData>>,
        /// The zone's conflict genesis that `anchor_key` resolves under, or `None` until the fixture sets it.
        pub zone_root: Option<Hash>,
        /// The zone's k that `anchor_key` keys states with, or `None` until the fixture sets it.
        pub zone_k: Option<KType>,
    }

    impl MemoryColoringReader {
        pub fn add(&mut self, hash: Hash, cd: ColoringData) {
            self.by_block.insert(hash, Arc::new(cd));
        }
    }

    impl ColoringReader for MemoryColoringReader {
        fn get_coloring_data(&self, hash: Hash) -> Arc<ColoringData> {
            self.by_block.get(&hash).cloned().expect("memory coloring reader: block not in zone")
        }

        /// The committed key of `hash` in the zone the fixture set: the manager answers
        /// from its private key construction, this reader from the stored zone fields.
        fn anchor_key(&self, hash: Hash) -> ConflictZoneColoringKey {
            let root = self.zone_root.expect("memory coloring reader: zone root unset");
            let k = self.zone_k.expect("memory coloring reader: zone k unset");
            ConflictZoneColoringKey::new(root, hash, k, false)
        }
    }

    pub fn make_cd(sp: Hash, blues: Vec<Hash>, reds: Vec<Hash>, blue_score: u64) -> ColoringData {
        ColoringData::new(
            blue_score,
            Default::default(),
            sp,
            BlockHashes::new(blues),
            BlockHashes::new(reds),
            HashKTypeMap::new(BlockHashMap::new()),
        )
    }

    /// JSON shape of the UMC fixture zone in umc_fixture.json
    #[derive(Deserialize)]
    struct UmcFixture {
        genesis: u64,
        k: KType,
        subgroup: Vec<u64>,
        blocks: Vec<UmcFixtureBlock>,
        #[serde(rename = "virtual")]
        virtual_cd: VirtualCd,
    }

    #[derive(Deserialize)]
    struct UmcFixtureBlock {
        id: u64,
        parents: Vec<u64>,
        sp: u64,
        blue_work: u64,
        #[serde(default)]
        cd: Option<ZoneCd>,
    }

    /// A zone block's coloring mergeset; its selected parent is the block's own `sp`.
    #[derive(Deserialize)]
    struct ZoneCd {
        blues: Vec<u64>,
        reds: Vec<u64>,
        blue_score: u64,
    }

    #[derive(Deserialize)]
    struct VirtualCd {
        sp: u64,
        blues: Vec<u64>,
        reds: Vec<u64>,
        blue_score: u64,
    }

    /// UMC voting fixture with a known and hand-calculated result. The zone data (topology,
    /// selected parents, header blue works, and the zone coloring) is loaded from
    /// `dag_knight_umc_fixture.json`; it is the whitepaper DAG's final conflict (tips
    /// `[11, 17]`, conflict genesis `1`, subgroup `[11]`, `k = 0`), where `8` is the one gray.
    /// See `expected_score()` for the protocol-independent oracle of the expected score.
    pub struct Fixture {
        pub reachability: MTReachabilityService<MemoryReachabilityStore>,
        pub headers: Arc<MemoryHeaderStore>,
        pub reader: MemoryColoringReader,
        pub virtual_cd: Arc<ColoringData>,
        pub subgroup: Vec<Hash>,
        pub conflict_genesis: Hash,
        pub k: KType,
    }

    impl Default for Fixture {
        fn default() -> Self {
            Self::new()
        }
    }

    impl Fixture {
        pub fn new() -> Self {
            let path = format!("{}/umc_fixture.json", env!("CARGO_MANIFEST_DIR"));
            let file = std::fs::File::open(&path).expect("Unable to open UMC fixture JSON");
            let data: UmcFixture = serde_json::from_reader(file).expect("Unable to parse UMC fixture JSON");

            let block_work = calc_work(0x207fffff);
            let mut reachability = MemoryReachabilityStore::new();
            let mut relations = MemoryRelationsStore::new();
            let mut builder = DagBuilder::new(&mut reachability, &mut relations);
            builder.init();

            let headers = Arc::new(MemoryHeaderStore::new());
            let mut reader = MemoryColoringReader::default();

            for block in &data.blocks {
                let hash: Hash = block.id.into();
                let parents: Vec<Hash> = block.parents.iter().map(|&p| p.into()).collect();
                let sp: Hash = block.sp.into();

                if block.id == data.genesis {
                    builder.add_block(DagBlock::new(hash, vec![ORIGIN]));
                } else {
                    builder.add_block_with_selected_parent(DagBlock::new(hash, parents.clone()), sp);
                }

                // Header with uniform bits; cumulative blue work = blue_work * per-block work.
                insert_header(&headers, hash, parents, block_work * block.blue_work);

                // Zone coloring entry (only blocks the voter reads carry one).
                if let Some(cd) = &block.cd {
                    let blues: Vec<Hash> = cd.blues.iter().map(|&b| b.into()).collect();
                    let reds: Vec<Hash> = cd.reds.iter().map(|&r| r.into()).collect();
                    reader.add(hash, make_cd(sp, blues, reds, cd.blue_score));
                }
            }

            reader.zone_root = Some(data.genesis.into());
            reader.zone_k = Some(data.k);

            let virtual_cd = Arc::new(make_cd(
                data.virtual_cd.sp.into(),
                data.virtual_cd.blues.iter().map(|&b| b.into()).collect(),
                data.virtual_cd.reds.iter().map(|&r| r.into()).collect(),
                data.virtual_cd.blue_score,
            ));

            Self {
                reachability: MTReachabilityService::new(Arc::new(RwLock::new(reachability))),
                headers,
                reader,
                virtual_cd,
                subgroup: data.subgroup.iter().map(|&s| s.into()).collect(),
                conflict_genesis: data.genesis.into(),
                k: data.k,
            }
        }

        pub fn context(&self) -> UmcVotingContext<'_> {
            UmcVotingContext {
                conflict_genesis: self.conflict_genesis,
                subgroup: &self.subgroup,
                virtual_cd: &self.virtual_cd,
                k: self.k,
                coloring_reader: &self.reader,
            }
        }

        /// The subgroup's NCA under the conflict genesis: the side's identity in
        /// the speculative key.
        pub fn nca(&self) -> Hash {
            self.reachability.get_next_chain_ancestor(self.subgroup[0], self.conflict_genesis)
        }

        /// Expected `root_minimum`, hand-calculated from the zone (loaded from
        /// `umc_fixture.json`) as a protocol-independent oracle (the voters must agree
        /// with this without being able to read it):
        ///
        ///   root_minimum = Σ_blue vote(B) + deficit − Σ_red work(R)
        ///
        /// Voting blues: 11, 10, 9, 7, 6, 5, 4, 3, 2 + CG(1);
        /// Voting reds: 12..17
        /// Gray = 8 (does not vote)
        ///
        ///   vote(11) = +w  future blues {},                        0 − 0 = 0 ≥ 0
        ///   vote(10) = +w  future blues {11} = +1w,                1w ≥ 0
        ///   vote(9)  = +w  future blues {10, 11} = +2w,            2w ≥ 0
        ///   vote(7)  = +w  future blues {9, 10, 11} = +3w,         3w ≥ 0
        ///   vote(6)  = +w  future blues {7, 9, 10, 11} = +4w, reds {17} = 1w,  4w − 1w ≥ 0
        ///   vote(5)  = +w  future blues +5w, reds {17} = 1w,       5w − 1w ≥ 0
        ///   vote(4)  = +w  future blues +6w, reds {17} = 1w,       6w − 1w ≥ 0
        ///   vote(3)  = +w  future blues +7w, reds {17} = 1w,       7w − 1w ≥ 0
        ///   vote(2)  = +w  future blues +8w, reds {17} = 1w,       8w − 1w ≥ 0
        ///   vote(1)  = +w  future blues +9w, reds {12..17} = 6w,   9w − 6w ≥ 0
        ///
        /// (Gray red 8 never votes although it is a red in the futures of 2 (the NCA); the NCA
        /// filter removes it. Reds come from blocks extending NCA=12
        ///
        /// root_minimum = (10 × +w) + 0 − 6w = 4w
        pub fn expected_score(&self) -> SignedWork {
            let w = calc_work(0x207fffff);
            SignedWork::from(w * 4u64)
        }

        /// DAG ancestry through the fixture's reachability: the closure the state builds
        /// and the from-scratch replays hand to the builder.
        pub fn ancestry_probe(&self) -> impl Fn(AncestryProbe<'_, Hash>) -> bool + '_ {
            |probe: AncestryProbe<'_, Hash>| self.reachability.is_dag_ancestor_of(*probe.leaf, *probe.block)
        }

        /// One chain block's coloring arrivals, exactly the events a state build applies:
        /// the block's merged blues beyond its selected parent, the block itself, and the
        /// reds of the sides the block does not belong to.
        pub fn block_arrivals(&self, block: Hash) -> Vec<Arrival<Hash, SignedWork>> {
            let cd = self.reader.get_coloring_data(block);
            let work = |hash: Hash| SignedWork::from(calc_work(self.headers.get_bits(hash).unwrap()));
            let mut events = Vec::new();
            for &blue in cd.mergeset_blues.iter().skip(1) {
                events.push(Arrival { block: blue, blue: true, work: work(blue) });
            }
            events.push(Arrival { block, blue: true, work: work(block) });
            if !cd.mergeset_reds.is_empty() {
                let own_side_root = self.reachability.get_next_chain_ancestor(block, self.conflict_genesis);
                let is_own_side = |hash: Hash| self.reachability.is_chain_ancestor_of(own_side_root, hash);
                for &red in cd.mergeset_reds.iter() {
                    // Reds of the block's own chain side are its grays and never vote.
                    if !is_own_side(red) {
                        events.push(Arrival { block: red, blue: false, work: work(red) });
                    }
                }
            }
            events
        }

        /// The virtual mergeset's arrivals: the merged blues beyond the selected parent
        /// and the reds of the sides the subgroup does not belong to.
        pub fn virtual_arrivals(&self) -> Vec<Arrival<Hash, SignedWork>> {
            let work = |hash: Hash| SignedWork::from(calc_work(self.headers.get_bits(hash).unwrap()));
            let mut events = Vec::new();
            for &blue in self.virtual_cd.mergeset_blues.iter().skip(1) {
                events.push(Arrival { block: blue, blue: true, work: work(blue) });
            }
            let own_side_root = self.reachability.get_next_chain_ancestor(self.subgroup[0], self.conflict_genesis);
            let is_own_side = |hash: Hash| self.reachability.is_chain_ancestor_of(own_side_root, hash);
            for &red in self.virtual_cd.mergeset_reds.iter() {
                // Reds of the subgroup's own chain side are its grays and never vote.
                if !is_own_side(red) {
                    events.push(Arrival { block: red, blue: false, work: work(red) });
                }
            }
            events
        }

        /// The selected-parent chain from the conflict genesis to the virtual selected
        /// parent, genesis included, bottom-up: the order the states build in.
        pub fn chain(&self) -> Vec<Hash> {
            let mut chain = Vec::new();
            let mut current = self.virtual_cd.selected_parent;
            while current != self.conflict_genesis {
                chain.push(current);
                current = self.reader.get_coloring_data(current).selected_parent;
            }
            chain.push(self.conflict_genesis);
            chain.reverse();
            chain
        }

        /// Every arrival the zone applies, in arrival order: the chain blocks' events
        /// bottom-up, then the virtual mergeset's. A from-scratch builder fed these
        /// lands on the tree a vote resumes to.
        pub fn zone_events(&self) -> Vec<Arrival<Hash, SignedWork>> {
            let mut events = Vec::new();
            for block in self.chain() {
                events.extend(self.block_arrivals(block));
            }
            events.extend(self.virtual_arrivals());
            events
        }

        /// A DB-backed UMC tree facade carrying the fixture zone's states: each chain
        /// block's state is published at the id its anchor key registers, extending its
        /// selected parent's state with its coloring arrivals, exactly the state image
        /// a vote resumes from.
        pub fn tree_rig(&self) -> TreeRig {
            let (lifetime, tree_store) = test_facade();
            let chain = self.chain();
            let mut state_ids: HashMap<Hash, u64> = HashMap::new();
            for &block in &chain {
                let id =
                    tree_store.register_version(ConflictZoneColoringKey::new(self.conflict_genesis, block, self.k, false)).unwrap();
                let extends = state_ids.get(&self.reader.get_coloring_data(block).selected_parent).copied();
                let mut builder = tree_store.begin(self.k, OpenTree { extends, publishes_at: id });
                for arrival in self.block_arrivals(block) {
                    builder.process_block(arrival, SignedWork::zero(), &self.ancestry_probe());
                }
                builder.publish().unwrap();
                state_ids.insert(block, id);
            }
            TreeRig { tree_store, state_ids, chain, _lifetime: lifetime }
        }
    }

    /// The DB-backed state image the tree votes run over: the facade, the published
    /// state id of every chain block, and the chain the states were built along.
    pub struct TreeRig {
        /// The facade the votes run over.
        pub tree_store: Arc<UmcTreeStores<Hash, SignedWork>>,
        /// Published state id of every chain block, conflict genesis included.
        pub state_ids: HashMap<Hash, u64>,
        /// The selected-parent chain from the conflict genesis to the virtual selected
        /// parent, bottom-up.
        pub chain: Vec<Hash>,
        /// Keeps the facade's database alive; declared last so it drops after the store.
        _lifetime: DbLifetime,
    }
}

/// Tree-vote tests over the fixture zone: `TreeUmcVoter` and `umc_deficit_work`.
#[cfg(test)]
#[allow(clippy::arc_with_non_send_sync)]
mod tree_voter_tests {
    use std::sync::Arc;

    use kaspa_consensus_core::{BlueWorkType, KType, blockhash::ORIGIN, header::Header};
    use kaspa_hashes::Hash;
    use kaspa_math::Uint192;
    use num_traits::Zero;
    use parking_lot::RwLock;

    use super::test_fixtures::{Fixture, MemoryColoringReader, make_cd};
    use super::{SignedWork, UmcVoter, UmcVotingContext};
    use crate::model::services::reachability::{MTReachabilityService, ReachabilityService};
    use crate::model::stores::{
        conflict_zone_coloring::ConflictZoneColoringKey, headers::MemoryHeaderStore, reachability::MemoryReachabilityStore,
        relations::MemoryRelationsStore,
    };
    use crate::processes::dagknight::umc_tree::{
        AncestryProbe, Arrival, MemoryUmcTreeStore, OpenTree, SpeculativeKey, UmcTreeStore, UmcTreeStoreReader,
        test_support::test_facade,
    };
    use crate::processes::dagknight::umc_tree_voter::{TreeUmcVoter, umc_deficit_work};
    use crate::processes::difficulty::calc_work;
    use crate::processes::reachability::tests::{DagBlock, DagBuilder};

    /// The state's `anchor_version`: the id it extends, or `None` from scratch.
    fn anchor_version(
        store: &crate::processes::dagknight::umc_tree::UmcTreeStores<Hash, SignedWork>,
        k: KType,
        id: u64,
    ) -> Option<u64> {
        store.metadata(k, id).unwrap().expect("the state is published").anchor_version
    }

    /// The fixture zone (k = 0, deficit zero) is accepted with the tip's state resumed:
    /// only the virtual mergeset's reds are applied, and the effort counters read the
    /// tip state's leaf count. Kills the index-0 skip: a duplicate tip arrival shows up
    /// in voting_blocks and in the applied-blue part of the effort total.
    #[test]
    fn tree_vote_accepts_the_fixture_zone_resuming_from_the_tip_state() {
        let fixture = Fixture::new();
        let rig = fixture.tree_rig();
        let voter = TreeUmcVoter::new(
            fixture.headers.clone(),
            fixture.reachability.clone(),
            rig.tree_store.clone(),
            umc_deficit_work(fixture.k, fixture.conflict_genesis, &fixture.headers),
        );
        let ctx = fixture.context();
        let result = voter.vote(&ctx);

        assert!(result.accepted, "the fixture zone qualifies at the k=0 deficit of zero");
        assert_eq!(result.voting_blocks, 6, "the virtual mergeset only: reds 12..17 vote, the tip is already a leaf");
        assert!(result.resumed_from_tip, "the tip's state exists: the vote resumed without a hole");
        assert_eq!(result.estimated_effort_saved, 10, "state(11) carries the ten chain leaves 1, 2..7, 9, 10, 11");
        assert_eq!(result.estimated_effort_total, 10, "the saved leaves plus the zero applied blues");
    }

    /// The vote equals a from-scratch replay of the same events over an exact memory
    /// store: the resumed tip state plus the virtual mergeset lands on the tree the
    /// full replay lands on, in root minimum and qualification alike.
    #[test]
    fn tree_vote_matches_a_from_scratch_replay_of_the_zone_events() {
        let fixture = Fixture::new();
        let rig = fixture.tree_rig();
        let deficit = umc_deficit_work(fixture.k, fixture.conflict_genesis, &fixture.headers);
        let voter = TreeUmcVoter::new(fixture.headers.clone(), fixture.reachability.clone(), rig.tree_store.clone(), deficit);
        let ctx = fixture.context();
        let result = voter.vote(&ctx);

        let store = MemoryUmcTreeStore::<Hash, SignedWork>::new();
        let probe = fixture.ancestry_probe();
        let publishes_at = store.allocate().unwrap();
        let mut builder = store.begin(fixture.k, OpenTree { extends: None, publishes_at });
        assert!(builder.apply_delta(fixture.zone_events(), deficit, &probe).accepted, "the replayed zone qualifies at the deficit");
        let minimum = builder.minimum_score().expect("the replayed zone has leaves");
        assert_eq!(minimum, SignedWork::zero(), "hand-derived: the tip leaf sits at zero and no leaf below it");

        assert_eq!(result.root_minimum, minimum, "the vote's root minimum equals the replay's");
        assert_eq!(result.accepted, builder.qualifies(deficit), "the vote decides like the replay at the same deficit");
    }

    /// With every chain state below the tip erased, only state(g) survives and the walk
    /// reaches it: the vote replays the whole zone, still correct, reported as a hole
    /// resume. Kills the walk-down termination: effort_saved pins the stop at the
    /// genesis state (one leaf), voting_blocks pins the full replay, and an overshooting
    /// or non-terminating walk never produces them.
    #[test]
    fn tree_vote_with_states_missing_below_the_tip_replays_from_the_genesis_state() {
        let fixture = Fixture::new();
        let rig = fixture.tree_rig();
        {
            let tree = &rig.tree_store;
            for &block in rig.chain.iter().skip(1) {
                let id = rig.state_ids[&block];
                tree.erase_published_state(fixture.k, id).unwrap();
                assert!(tree.metadata(fixture.k, id).unwrap().is_none(), "the erased state reads as never published");
            }
        }

        let voter = TreeUmcVoter::new(
            fixture.headers.clone(),
            fixture.reachability.clone(),
            rig.tree_store.clone(),
            umc_deficit_work(fixture.k, fixture.conflict_genesis, &fixture.headers),
        );
        let ctx = fixture.context();
        let result = voter.vote(&ctx);

        assert!(result.accepted, "the hole walk heals the vote: the replayed zone still qualifies");
        assert!(!result.resumed_from_tip, "the vote resumed through a hole, not from the tip state");
        assert_eq!(result.estimated_effort_saved, 1, "the walk stopped at state(g): one genesis leaf");
        assert_eq!(result.voting_blocks, 15, "the nine chain blues 2..7, 9, 10, 11 replay plus the six virtual reds");
        assert_eq!(result.estimated_effort_total, 10, "the genesis leaf plus the nine replayed blues");
        assert_eq!(result.root_minimum, SignedWork::zero(), "the replay lands on the same tree the intact vote lands on");
    }

    /// With every published state erased, state(g) included, the walk reaches the
    /// genesis registration with no state behind it and the whole zone replays from
    /// scratch: the genesis's own arrival leads the replay, the virtual mergeset
    /// follows, and the result equals a from-scratch replay of the same events.
    /// Kills the walk-down genesis break: without it the walk steps past the genesis
    /// to the uncolored ORIGIN and panics before any result exists.
    #[test]
    fn tree_vote_with_all_states_missing_replays_the_whole_zone_from_scratch() {
        let fixture = Fixture::new();
        let rig = fixture.tree_rig();
        {
            let tree = &rig.tree_store;
            for &block in rig.chain.iter() {
                let id = rig.state_ids[&block];
                tree.erase_published_state(fixture.k, id).unwrap();
                assert!(tree.metadata(fixture.k, id).unwrap().is_none(), "the erased state reads as never published");
            }
        }

        let voter = TreeUmcVoter::new(
            fixture.headers.clone(),
            fixture.reachability.clone(),
            rig.tree_store.clone(),
            umc_deficit_work(fixture.k, fixture.conflict_genesis, &fixture.headers),
        );
        let ctx = fixture.context();
        let result = voter.vote(&ctx);

        assert!(result.accepted, "the from-scratch replay still qualifies");
        assert!(!result.resumed_from_tip, "no state survives: the vote is a full replay");
        assert_eq!(result.estimated_effort_saved, 0, "no state was resumed: nothing was skipped");
        assert_eq!(result.voting_blocks, 16, "the ten chain blues, genesis leaf included, plus the six virtual reds");
        assert_eq!(result.estimated_effort_total, 10, "the ten applied blues, no saved leaves");

        let store = MemoryUmcTreeStore::<Hash, SignedWork>::new();
        let probe = fixture.ancestry_probe();
        let publishes_at = store.allocate().unwrap();
        let mut builder = store.begin(fixture.k, OpenTree { extends: None, publishes_at });
        assert!(
            builder.apply_delta(fixture.zone_events(), SignedWork::zero(), &probe).accepted,
            "the replayed zone qualifies at the deficit"
        );
        let minimum = builder.minimum_score().expect("the replayed zone has leaves");
        assert_eq!(result.root_minimum, minimum, "the vote's root minimum equals the from-scratch replay's");
        assert_eq!(result.accepted, builder.qualifies(SignedWork::zero()), "the vote decides like the replay at the same deficit");
    }

    /// The vote's speculative publish: exactly one unanchored state per fresh
    /// run, nothing further on a pure repeat, the committed registrations
    /// untouched, and a durable registration after the vote lands strictly
    /// beyond the speculative ids. Kills the transient-id rows: a vote that
    /// skipped the publish leaves no sidecar entry, one that re-published on a
    /// repeat grows the id chain.
    #[test]
    fn tree_vote_publishes_one_speculative_state_per_run() {
        let fixture = Fixture::new();
        let rig = fixture.tree_rig();
        let before = rig.tree_store.latest_version(fixture.k).unwrap().expect("the rig published states");

        let voter = TreeUmcVoter::new(
            fixture.headers.clone(),
            fixture.reachability.clone(),
            rig.tree_store.clone(),
            umc_deficit_work(fixture.k, fixture.conflict_genesis, &fixture.headers),
        );
        let ctx = fixture.context();
        let first = voter.vote(&ctx);
        assert!(first.accepted, "the vote answered");

        let key = SpeculativeKey::new(fixture.conflict_genesis, fixture.k, fixture.nca());
        let entry = rig.tree_store.speculative_entry(&key).unwrap().expect("the vote published a speculative entry");
        assert_eq!(entry.sp, fixture.virtual_cd.selected_parent, "the entry names the run's selected parent");
        assert_eq!(entry.events.len() as u64, first.voting_blocks, "the entry carries the run's whole event list");
        assert!(rig.tree_store.metadata(fixture.k, entry.id).unwrap().is_some(), "the speculative state is published");

        let repeat = voter.vote(&ctx);
        assert_eq!(repeat, first, "a pure repeat answers from the published state");
        let entry_after = rig.tree_store.speculative_entry(&key).unwrap().expect("the entry stands");
        assert_eq!(entry_after.id, entry.id, "a pure repeat publishes nothing new");

        let published = {
            let tree = &rig.tree_store;
            let id = tree
                .register_version(ConflictZoneColoringKey::new(fixture.conflict_genesis, 99_u64.into(), fixture.k, false))
                .unwrap();
            let mut builder = tree.begin(fixture.k, OpenTree { extends: None, publishes_at: id });
            builder.append_leaf(fixture.conflict_genesis);
            builder.publish().unwrap()
        };
        assert!(published > entry.id, "a durable registration after the vote lands strictly beyond the speculative id");
        assert_eq!(rig.tree_store.latest_version(fixture.k).unwrap(), Some(published), "the post-vote publish is the newest state");
        assert!(before < entry.id, "the speculative id sits beyond the committed image the rig left");
    }

    /// The gray appended to the virtual mergeset grows the event run while the
    /// selected parent stands: the second vote must extend the first's published
    /// state by the suffix alone and land exactly on the from-scratch rebuild of
    /// the grown run. Kills the prefix validation: an extension without the
    /// entry's exact event prefix double-applies, and a rebuild that ignores a
    /// valid prefix wastes the run.
    #[test]
    fn tree_vote_extends_the_previous_run_on_a_growing_event_run() {
        let fixture = Fixture::new();
        let deficit = umc_deficit_work(fixture.k, fixture.conflict_genesis, &fixture.headers);
        let grown_virtual = {
            let mut reds: Vec<Hash> = fixture.virtual_cd.mergeset_reds.iter().copied().collect();
            reds.push(12_u64.into());
            Arc::new(make_cd(fixture.virtual_cd.selected_parent, fixture.virtual_cd.mergeset_blues.iter().copied().collect(), reds, 0))
        };
        let grown_ctx = UmcVotingContext {
            conflict_genesis: fixture.conflict_genesis,
            subgroup: &fixture.subgroup,
            virtual_cd: &grown_virtual,
            k: fixture.k,
            coloring_reader: &fixture.reader,
        };

        let incremental_rig = fixture.tree_rig();
        let incremental =
            TreeUmcVoter::new(fixture.headers.clone(), fixture.reachability.clone(), incremental_rig.tree_store.clone(), deficit);
        let first = incremental.vote(&fixture.context());
        let key = SpeculativeKey::new(fixture.conflict_genesis, fixture.k, fixture.nca());
        let first_head = incremental_rig.tree_store.speculative_entry(&key).unwrap().expect("the first run published").id;
        let second = incremental.vote(&grown_ctx);

        let fresh_rig = fixture.tree_rig();
        let fresh = TreeUmcVoter::new(fixture.headers.clone(), fixture.reachability.clone(), fresh_rig.tree_store.clone(), deficit);
        let rebuilt = fresh.vote(&grown_ctx);

        assert_eq!(second.root_minimum, rebuilt.root_minimum, "the extension equals the from-scratch rebuild");
        assert_eq!(second.accepted, rebuilt.accepted, "the extension decides like the rebuild");
        assert_eq!(second.voting_blocks, first.voting_blocks + 1, "the grown run votes one more arrival");

        let entry = incremental_rig.tree_store.speculative_entry(&key).unwrap().expect("the side published its run");
        assert_eq!(entry.events.len() as u64, second.voting_blocks, "the entry carries the grown run");
        assert_eq!(
            anchor_version(&incremental_rig.tree_store, fixture.k, entry.id),
            Some(first_head),
            "the suffix state extends the first run's head, not a rebuild"
        );
        let fresh_entry = fresh_rig.tree_store.speculative_entry(&key).unwrap().expect("the side published its run");
        assert_eq!(fresh_entry.events, entry.events, "both rigs describe the same run");
        assert_ne!(fresh_entry.id, entry.id, "the rigs published distinct states");
    }

    /// A failing deficit still stores the state, and the next vote extends it:
    /// reuse never depends on the UMC outcome.
    #[test]
    fn tree_vote_stores_failing_states_and_extends_them() {
        let fixture = Fixture::new();
        let rig = fixture.tree_rig();
        // Zero root minimum against a negative allowance: every leaf fails.
        let deficit = -SignedWork::from(calc_work(0x207fffff));
        let voter = TreeUmcVoter::new(fixture.headers.clone(), fixture.reachability.clone(), rig.tree_store.clone(), deficit);
        let first = voter.vote(&fixture.context());
        assert!(!first.accepted, "the fixture zone fails at the negative allowance");

        let key = SpeculativeKey::new(fixture.conflict_genesis, fixture.k, fixture.nca());
        let first_id = rig.tree_store.speculative_entry(&key).unwrap().expect("the failing state is stored").id;

        let grown_virtual = {
            let mut reds: Vec<Hash> = fixture.virtual_cd.mergeset_reds.iter().copied().collect();
            reds.push(12_u64.into());
            Arc::new(make_cd(fixture.virtual_cd.selected_parent, vec![fixture.virtual_cd.selected_parent], reds, 0))
        };
        let grown_ctx = UmcVotingContext {
            conflict_genesis: fixture.conflict_genesis,
            subgroup: &fixture.subgroup,
            virtual_cd: &grown_virtual,
            k: fixture.k,
            coloring_reader: &fixture.reader,
        };
        voter.vote(&grown_ctx);
        let extended = rig.tree_store.speculative_entry(&key).unwrap().expect("the entry stands");
        assert_ne!(extended.id, first_id, "the run after a failing state extends it");
        assert_eq!(
            anchor_version(&rig.tree_store, fixture.k, extended.id),
            Some(first_id),
            "the extension chains to the failing state"
        );
        assert_eq!(extended.events.len() as u64, 7, "the entry carries the grown run: six reds plus the appended one");
    }

    /// The sidecar is durable: a restarted voter validates the stored entry and
    /// answers a pure repeat from the published state without publishing again.
    /// Kills the in-memory fingerprint: a voter that lost its memory and rebuilds
    /// anyway burns a state per restart.
    #[test]
    fn tree_vote_speculative_resume_survives_a_restart() {
        let fixture = Fixture::new();
        let rig = fixture.tree_rig();
        let deficit = umc_deficit_work(fixture.k, fixture.conflict_genesis, &fixture.headers);
        let key = SpeculativeKey::new(fixture.conflict_genesis, fixture.k, fixture.nca());
        let first_voter = TreeUmcVoter::new(fixture.headers.clone(), fixture.reachability.clone(), rig.tree_store.clone(), deficit);
        let first = first_voter.vote(&fixture.context());
        let head = rig.tree_store.speculative_entry(&key).unwrap().expect("the first run published").id;
        drop(first_voter);

        let second_voter = TreeUmcVoter::new(fixture.headers.clone(), fixture.reachability.clone(), rig.tree_store.clone(), deficit);
        let second = second_voter.vote(&fixture.context());
        assert_eq!(second, first, "the restarted voter answers identically");

        let entry = rig.tree_store.speculative_entry(&key).unwrap().expect("the entry stands");
        assert_eq!(entry.id, head, "the restart published nothing new: a rebuild would have taken a fresh id");
    }

    /// A different selected parent is a different run: the entry is replaced,
    /// never extended across runs.
    #[test]
    fn tree_vote_rebuilds_when_the_run_builds_on_another_selected_parent() {
        let fixture = Fixture::new();
        let rig = fixture.tree_rig();
        let deficit = umc_deficit_work(fixture.k, fixture.conflict_genesis, &fixture.headers);
        let voter = TreeUmcVoter::new(fixture.headers.clone(), fixture.reachability.clone(), rig.tree_store.clone(), deficit);
        voter.vote(&fixture.context());

        let sp: Hash = 10_u64.into();
        let other_sp_virtual = Arc::new(make_cd(sp, vec![sp], fixture.virtual_cd.mergeset_reds.iter().copied().collect(), 0));
        let other_ctx = UmcVotingContext {
            conflict_genesis: fixture.conflict_genesis,
            subgroup: &fixture.subgroup,
            virtual_cd: &other_sp_virtual,
            k: fixture.k,
            coloring_reader: &fixture.reader,
        };
        voter.vote(&other_ctx);

        let key = SpeculativeKey::new(fixture.conflict_genesis, fixture.k, fixture.nca());
        let entry = rig.tree_store.speculative_entry(&key).unwrap().expect("the side published its run");
        assert_eq!(entry.sp, sp, "the entry names the new run's selected parent");
        assert_eq!(
            entry.events.len(),
            fixture.virtual_cd.mergeset_reds.len(),
            "the other-parent run replaced the entry, it did not extend it"
        );
    }

    /// The contested-zone streak, end to end: the selected parent stands while
    /// arrival after arrival lands in the virtual mergeset, so every re-vote
    /// extends the previous run's published state by its suffix alone. The root
    /// minimum slips one work unit per arriving red until the zone fails the
    /// deficit mid-streak (the failing run still chains), and a selected-parent
    /// advance finally ends the streak with a rebuild from that parent's
    /// committed state. The streak's last answer equals a from-scratch voter
    /// that only ever saw the final mergeset.
    /// Kills the streak reuse: a voter that rebuilds per arrival re-applies the
    /// whole run at every evaluation and never chains heads, so a contested
    /// zone pays quadratically and loses its failing runs' work.
    #[test]
    fn tree_vote_streak_of_arrivals_chains_suffixes_until_the_parent_moves() {
        let fixture = Fixture::new();
        let deficit = umc_deficit_work(fixture.k, fixture.conflict_genesis, &fixture.headers);
        let unit = SignedWork::from(calc_work(0x207fffff));
        let tip = fixture.virtual_cd.selected_parent;
        let rig = fixture.tree_rig();
        let voter = TreeUmcVoter::new(fixture.headers.clone(), fixture.reachability.clone(), rig.tree_store.clone(), deficit);
        let key = SpeculativeKey::new(fixture.conflict_genesis, fixture.k, fixture.nca());

        // The opening vote: the tip's committed state plus the six foreign
        // reds. Its published head is the streak's first link. The root
        // minimum sits at the newest leaf (zero); the red load lands on the
        // genesis leaf, the observable the streak steps below.
        let first = voter.vote(&fixture.context());
        assert!(first.accepted, "the fixture zone qualifies at the zero deficit");
        assert_eq!(first.root_minimum, SignedWork::zero(), "the newest leaf pins the root minimum");
        assert_eq!(first.voting_blocks, 6, "the virtual mergeset only: the six foreign reds");
        let genesis_leaf = |id: u64| {
            rig.tree_store
                .scores(fixture.k, id)
                .unwrap()
                .into_iter()
                .find(|leaf| leaf.value == fixture.conflict_genesis)
                .expect("the genesis leaf stands in every state")
                .score
        };
        let mut head = rig.tree_store.speculative_entry(&key).unwrap().expect("the opening vote published").id;
        assert_eq!(
            anchor_version(&rig.tree_store, fixture.k, head),
            Some(rig.state_ids[&tip]),
            "the opening run extends the tip's committed state"
        );
        assert_eq!(
            genesis_leaf(head),
            fixture.expected_score() - unit,
            "the oracle score less the leaf's own vote: nine chain blues minus the six reds"
        );

        // Five arrivals on the standing parent: each adds one foreign red to
        // the mergeset beyond the tip, and the next vote applies only it.
        let mut expected_genesis = fixture.expected_score() - unit;
        // What a committed-only voter re-applies: the whole run, per evaluation.
        let mut re_applied = first.voting_blocks;
        let mut last = first;
        for step in 0..5u64 {
            let mut reds: Vec<Hash> = fixture.virtual_cd.mergeset_reds.iter().copied().collect();
            reds.extend((0..=step).map(|i| Hash::from(12 + i)));
            let grown_virtual = Arc::new(make_cd(tip, vec![tip], reds, 0));
            let grown_ctx = UmcVotingContext {
                conflict_genesis: fixture.conflict_genesis,
                subgroup: &fixture.subgroup,
                virtual_cd: &grown_virtual,
                k: fixture.k,
                coloring_reader: &fixture.reader,
            };
            last = voter.vote(&grown_ctx);
            expected_genesis = expected_genesis - unit;

            let entry = rig.tree_store.speculative_entry(&key).unwrap().expect("the arrival's run published");
            assert!(entry.id > head, "each arrival takes a fresh head");
            assert_eq!(
                anchor_version(&rig.tree_store, fixture.k, entry.id),
                Some(head),
                "the arrival's state extends the previous head, not a rebuild"
            );
            assert_eq!(entry.events.len() as u64, 7 + step, "the entry carries the grown run");
            assert_eq!(last.voting_blocks, 7 + step, "the vote still reports the whole run");
            assert_eq!(genesis_leaf(entry.id), expected_genesis, "each red lands exactly once: the suffixes compose");
            // The root minimum sits at the newest leaf until the loaded
            // genesis leaf sinks below zero and takes over as the minimum.
            assert_eq!(
                last.root_minimum,
                std::cmp::min(SignedWork::zero(), expected_genesis),
                "the root minimum follows the loaded genesis leaf down"
            );
            assert_eq!(
                last.accepted,
                expected_genesis >= SignedWork::zero(),
                "the zone slips over the deficit once the genesis leaf goes negative, and the failing runs still chain"
            );
            head = entry.id;
            re_applied += last.voting_blocks;
        }
        // The streak applied each arrival once (eleven events total); a
        // committed-only voter re-applies the run per evaluation.
        assert_eq!(re_applied, 6 + 7 + 8 + 9 + 10 + 11, "the re-applied total grows quadratically with the streak");

        // A from-scratch voter that only ever saw the final mergeset answers
        // identically: the chained extensions composed into the same state.
        let fresh_rig = fixture.tree_rig();
        let fresh_voter =
            TreeUmcVoter::new(fixture.headers.clone(), fixture.reachability.clone(), fresh_rig.tree_store.clone(), deficit);
        let mut final_reds: Vec<Hash> = fixture.virtual_cd.mergeset_reds.iter().copied().collect();
        final_reds.extend((0..5u64).map(|i| Hash::from(12 + i)));
        let final_virtual = Arc::new(make_cd(tip, vec![tip], final_reds.clone(), 0));
        let fresh_ctx = UmcVotingContext {
            conflict_genesis: fixture.conflict_genesis,
            subgroup: &fixture.subgroup,
            virtual_cd: &final_virtual,
            k: fixture.k,
            coloring_reader: &fixture.reader,
        };
        let fresh = fresh_voter.vote(&fresh_ctx);
        assert_eq!(last.root_minimum, fresh.root_minimum, "the streak's final state equals the from-scratch rebuild");
        assert_eq!(last.accepted, fresh.accepted, "the streak's final decision equals the from-scratch rebuild");
        let fresh_entry = fresh_rig.tree_store.speculative_entry(&key).unwrap().expect("the fresh voter published");
        assert_eq!(fresh_entry.events, rig.tree_store.speculative_entry(&key).unwrap().expect("the streak entry stands").events);
        assert!(rig.tree_store.metadata(fixture.k, head).unwrap().is_some(), "the streak's states stay published");

        // The parent finally moves: a heavier same-side block becomes the
        // selected parent, the entry misses, and the vote rebuilds from that
        // parent's committed state rather than the streak's head.
        let sp: Hash = 10_u64.into();
        let moved_virtual = Arc::new(make_cd(sp, vec![sp, tip], final_reds, 0));
        let moved_ctx = UmcVotingContext {
            conflict_genesis: fixture.conflict_genesis,
            subgroup: &fixture.subgroup,
            virtual_cd: &moved_virtual,
            k: fixture.k,
            coloring_reader: &fixture.reader,
        };
        voter.vote(&moved_ctx);
        let entry = rig.tree_store.speculative_entry(&key).unwrap().expect("the side published its run");
        assert_eq!(entry.sp, sp, "the entry names the new selected parent");
        assert_eq!(
            anchor_version(&rig.tree_store, fixture.k, entry.id),
            Some(rig.state_ids[&sp]),
            "the moved run rebuilds on the new parent's committed state, not on the streak's head"
        );
        assert_eq!(entry.events.len(), 12, "the tip's blue plus the eleven reds");
    }

    /// The deficit boundary at k = 4: umc_deficit_work is isqrt(4) units of the genesis
    /// work, the zone's root minimum sits exactly at minus that, and one SignedWork unit
    /// of allowance either side flips the acceptance. The zone: a genesis leaf, the tip
    /// as its child, and three reds off the genesis, so the genesis leaf lands at
    /// minus two units of work exactly.
    #[test]
    fn deficit_boundary_of_umc_deficit_work_flips_acceptance_at_k_four() {
        let g: Hash = 1_u64.into();
        let c: Hash = 2_u64.into();
        let r1: Hash = 3_u64.into();
        let r2: Hash = 4_u64.into();
        let r3: Hash = 5_u64.into();
        let k: KType = 4;

        let mut reachability = MemoryReachabilityStore::new();
        let mut relations = MemoryRelationsStore::new();
        {
            let mut builder = DagBuilder::new(&mut reachability, &mut relations);
            builder.init();
            builder.add_block(DagBlock::new(g, vec![ORIGIN]));
            builder.add_block_with_selected_parent(DagBlock::new(c, vec![g]), g);
            builder.add_block_with_selected_parent(DagBlock::new(r1, vec![g]), g);
            builder.add_block_with_selected_parent(DagBlock::new(r2, vec![g]), g);
            builder.add_block_with_selected_parent(DagBlock::new(r3, vec![g]), g);
        }
        let headers = Arc::new(MemoryHeaderStore::new());
        for (hash, parents, blue_work) in [(g, vec![], 0u64), (c, vec![g], 1), (r1, vec![g], 1), (r2, vec![g], 1), (r3, vec![g], 1)] {
            let mut header = Header::from_precomputed_hash(hash, parents);
            header.bits = 0x207fffff;
            header.blue_work = BlueWorkType::from_u64(blue_work);
            headers.insert(Arc::new(header));
        }
        let mut reader = MemoryColoringReader::default();
        reader.zone_root = Some(g);
        reader.zone_k = Some(k);
        reader.add(g, make_cd(ORIGIN, vec![], vec![], 0));
        reader.add(c, make_cd(g, vec![g], vec![], 1));

        let reachability_service = MTReachabilityService::new(Arc::new(RwLock::new(reachability)));
        let is_ancestor = |probe: AncestryProbe<'_, Hash>| reachability_service.is_dag_ancestor_of(*probe.leaf, *probe.block);

        let unit = SignedWork::from(calc_work(0x207fffff));
        let (_lifetime, tree_store) = test_facade();
        let id_g = {
            let id_g = tree_store.register_version(ConflictZoneColoringKey::new(g, g, k, false)).unwrap();
            let mut builder = tree_store.begin(k, OpenTree { extends: None, publishes_at: id_g });
            builder.process_block(Arrival { block: g, blue: true, work: unit }, SignedWork::zero(), &is_ancestor);
            builder.publish().unwrap();
            id_g
        };
        {
            let id_c = tree_store.register_version(ConflictZoneColoringKey::new(g, c, k, false)).unwrap();
            let mut builder = tree_store.begin(k, OpenTree { extends: Some(id_g), publishes_at: id_c });
            builder.process_block(Arrival { block: c, blue: true, work: unit }, SignedWork::zero(), &is_ancestor);
            builder.publish().unwrap();
        }

        let virtual_cd = Arc::new(make_cd(c, vec![c], vec![r1, r2, r3], 2));
        let subgroup = vec![c];
        let ctx = UmcVotingContext { conflict_genesis: g, subgroup: &subgroup, virtual_cd: &virtual_cd, k, coloring_reader: &reader };

        let deficit = umc_deficit_work(k, g, &headers);
        assert_eq!(deficit, SignedWork::from(calc_work(0x207fffff) * 2u64), "isqrt(4) is two units of the genesis work");

        let one_unit = SignedWork::from(Uint192::from_u64(1));
        let probe_result =
            TreeUmcVoter::new(headers.clone(), reachability_service.clone(), tree_store.clone(), SignedWork::zero()).vote(&ctx);
        assert!(!probe_result.accepted, "at zero allowance the zone is rejected");
        assert_eq!(
            probe_result.root_minimum,
            SignedWork::zero() - unit - unit,
            "the root minimum is minus two units of work: the genesis leaf carried the tip's work and paid three red votes"
        );

        let at_boundary = TreeUmcVoter::new(headers.clone(), reachability_service.clone(), tree_store.clone(), deficit).vote(&ctx);
        let below =
            TreeUmcVoter::new(headers.clone(), reachability_service.clone(), tree_store.clone(), deficit - one_unit).vote(&ctx);
        let above =
            TreeUmcVoter::new(headers.clone(), reachability_service.clone(), tree_store.clone(), deficit + one_unit).vote(&ctx);

        assert_eq!(at_boundary.voting_blocks, 3, "the three reds vote; the virtual mergeset holds the tip alone");
        assert!(at_boundary.resumed_from_tip, "the tip's state exists");
        assert_eq!(at_boundary.estimated_effort_saved, 2, "state(c) carries the genesis leaf and the tip");
        assert!(at_boundary.accepted, "the root minimum sits exactly at minus the deficit");
        assert!(!below.accepted, "one unit less allowance rejects the minimum at minus the deficit");
        assert!(above.accepted, "one unit more allowance accepts it");
    }
}
