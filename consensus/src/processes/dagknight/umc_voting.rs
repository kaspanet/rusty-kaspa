use std::sync::Arc;

use kaspa_consensus_core::{BlueWorkType, KType};
use kaspa_hashes::Hash;
use kaspa_math::int::SignedInteger;

use crate::{
    model::{
        services::reachability::{MTReachabilityService, ReachabilityService},
        stores::{conflict_zone_coloring::ColoringData, reachability::ReachabilityStoreReader},
    },
    processes::dagknight::Arrival,
};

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
    /// is guaranteed present by `fill_zone_data`; a missing entry is a bug.
    fn get_coloring_data(&self, hash: Hash) -> Arc<ColoringData>;
}

/// The blues a coloring merges beyond its selected parent, as positive arrivals.
pub(crate) fn merged_blues<'a>(
    cd: &'a ColoringData,
    work: &'a impl Fn(Hash) -> SignedWork,
) -> impl Iterator<Item = Arrival<Hash, SignedWork>> + 'a {
    cd.blues.iter().skip(1).map(move |&blue| Arrival { block: blue, blue: true, work: work(blue) })
}

/// A subgroup of the zone: a block of the subgroup, and the conflict genesis its next chain ancestor is taken below.
pub(crate) struct ForeignRedsSubgroup {
    /// A block of the subgroup.
    pub(crate) subgroup_block: Hash,
    /// The conflict genesis the subgroup sits below.
    pub(crate) conflict_genesis: Hash,
}

/// The reds of `cd` that vote against the subgroup `subgroup` names, as negative arrivals.
///
/// The nca of a subgroup is the next chain ancestor of its blocks above the
/// conflict genesis. A mergeset red of the own subgroup is gray for that subgroup and
/// never votes, so only the other subgroups' reds arrive.
pub(crate) fn foreign_reds<R: ReachabilityStoreReader + Clone>(
    cd: &ColoringData,
    subgroup: ForeignRedsSubgroup,
    reachability: &MTReachabilityService<R>,
    work: &impl Fn(Hash) -> SignedWork,
) -> Vec<Arrival<Hash, SignedWork>> {
    if cd.reds.is_empty() {
        return Vec::new();
    }
    let subgroup_nca = reachability.get_next_chain_ancestor(subgroup.subgroup_block, subgroup.conflict_genesis);
    cd.reds
        .iter()
        .filter(|&red| !reachability.is_chain_ancestor_of(subgroup_nca, *red))
        .map(|&red| Arrival { block: red, blue: false, work: work(red) })
        .collect()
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

/// Outcome of one UMC vote: the decision, the root minimum it rests on, and
/// how many arrivals the vote applied.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VoteResult {
    /// The working tree's root minimum over the voted zone.
    pub root_minimum: SignedWork,
    /// Whether the zone passed the UMC test at the deficit.
    pub accepted: bool,
    /// Arrivals the vote applied: the virtual mergeset.
    pub voting_blocks: u64,
}

#[cfg(test)]
#[allow(clippy::arc_with_non_send_sync)]
pub mod test_fixtures {
    use std::{collections::HashMap, sync::Arc};

    use kaspa_consensus_core::{
        KType,
        blockhash::{BlockHashes, ORIGIN},
    };
    use kaspa_database::create_temp_db;
    use kaspa_database::prelude::{ConnBuilder, DB, VersionMap, VersionNamespaces};
    use kaspa_database::utils::DbLifetime;
    use kaspa_hashes::Hash;
    use parking_lot::RwLock;
    use serde::Deserialize;

    use super::{ForeignRedsSubgroup, SignedWork, UmcVotingContext, foreign_reds, merged_blues};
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
                AncestryProbe, AppendableSegmentTreeApi, Arrival, OpenTree,
                umc_tree::{Capacities, UmcTreeStore, UmcTreeStores},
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
    }

    pub fn make_cd(sp: Hash, blues: Vec<Hash>, reds: Vec<Hash>, blue_score: u64) -> ColoringData {
        ColoringData::new(blue_score, Default::default(), sp, BlockHashes::new(blues), BlockHashes::new(reds), Default::default())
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

        /// One chain block's coloring arrivals, exactly the events a state build
        /// applies: the block's merged blues beyond its selected parent, the
        /// block itself, and the reds of the subgroups the block does not belong to.
        pub fn block_arrivals(&self, block: Hash) -> Vec<Arrival<Hash, SignedWork>> {
            let cd = self.reader.get_coloring_data(block);
            let work = |hash: Hash| SignedWork::from(calc_work(self.headers.get_bits(hash).unwrap()));
            let mut events: Vec<Arrival<Hash, SignedWork>> = merged_blues(&cd, &work).collect();
            events.push(Arrival { block, blue: true, work: work(block) });
            events.extend(foreign_reds(
                &cd,
                ForeignRedsSubgroup { subgroup_block: block, conflict_genesis: self.conflict_genesis },
                &self.reachability,
                &work,
            ));
            events
        }

        /// The virtual mergeset's arrivals: the merged blues beyond the selected
        /// parent and the reds of the other subgroups.
        pub fn virtual_arrivals(&self) -> Vec<Arrival<Hash, SignedWork>> {
            let work = |hash: Hash| SignedWork::from(calc_work(self.headers.get_bits(hash).unwrap()));
            let mut events: Vec<Arrival<Hash, SignedWork>> = merged_blues(self.virtual_cd.as_ref(), &work).collect();
            events.extend(foreign_reds(
                self.virtual_cd.as_ref(),
                ForeignRedsSubgroup { subgroup_block: self.subgroup[0], conflict_genesis: self.conflict_genesis },
                &self.reachability,
                &work,
            ));
            events
        }

        /// The selected-parent chain from the conflict genesis to the virtual selected
        /// parent, genesis included, bottom-up: the order the states build in.
        pub fn chain(&self) -> Vec<Hash> {
            let mut chain = Vec::new();
            let mut current = self.virtual_cd.selected_anchor;
            while current != self.conflict_genesis {
                chain.push(current);
                current = self.reader.get_coloring_data(current).selected_anchor;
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
            let (lifetime, db) = create_temp_db!(ConnBuilder::default().with_files_limit(10));
            let versions = VersionMap::new(db.clone(), VersionNamespaces::CONFLICT_ZONES, 16);
            let tree_store = Arc::new(UmcTreeStores::new(db.clone(), versions, Capacities::PRODUCTION));
            let chain = self.chain();
            let mut state_ids: HashMap<Hash, u64> = HashMap::new();
            for &block in &chain {
                let id =
                    tree_store.register_version(ConflictZoneColoringKey::new(self.conflict_genesis, block, self.k, false)).unwrap();
                let extends = state_ids.get(&self.reader.get_coloring_data(block).selected_anchor).copied();
                let mut builder = tree_store.begin(self.k, OpenTree { extends, publishes_at: id }, self.ancestry_probe());
                for arrival in self.block_arrivals(block) {
                    builder.apply(arrival);
                }
                builder.publish().unwrap();
                state_ids.insert(block, id);
            }
            TreeRig { tree_store, state_ids, chain, db, _lifetime: lifetime }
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
        /// The rig's database, for checks that read around the facade.
        pub db: Arc<DB>,
        /// Keeps the database alive; declared last so it drops after the stores.
        _lifetime: DbLifetime,
    }
}

/// Tree-vote tests over the fixture zone: `TreeUmcVoter` and `umc_deficit_work`.
#[cfg(test)]
#[allow(clippy::arc_with_non_send_sync)]
mod tree_voter_tests {
    use std::sync::Arc;

    use kaspa_consensus_core::{BlueWorkType, KType, blockhash::ORIGIN, header::Header};
    use kaspa_database::prelude::{VersionMap, VersionNamespaces};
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
    use crate::processes::dagknight::umc_tree::{MemoryUmcTreeStore, UmcTreeStore, UmcTreeStoreReader, test_support::test_facade};
    use crate::processes::dagknight::umc_tree_voter::{TreeUmcVoter, umc_deficit_work};
    use crate::processes::dagknight::{AncestryProbe, AppendableSegmentTreeApi, Arrival, OpenTree};
    use crate::processes::difficulty::calc_work;
    use crate::processes::reachability::tests::{DagBlock, DagBuilder};

    /// The fixture zone (k = 0, deficit zero) is accepted from the tip's
    /// published state: only the virtual mergeset's reds are applied, the tip
    /// itself being a leaf of that state already.
    #[test]
    fn tree_vote_accepts_the_fixture_zone_from_the_tip_state() {
        let fixture = Fixture::new();
        let rig = fixture.tree_rig();
        let voter = TreeUmcVoter::new(
            fixture.headers.clone(),
            fixture.reachability.clone(),
            rig.tree_store.clone(),
            umc_deficit_work(fixture.k, fixture.conflict_genesis, &fixture.headers),
        );
        let result = voter.vote(&fixture.context());

        assert!(result.accepted, "the fixture zone qualifies at the k=0 deficit of zero");
        assert_eq!(result.voting_blocks, 6, "the virtual mergeset only: reds 12..17 vote");
        assert_eq!(result.root_minimum, SignedWork::zero(), "the tip leaf sits at zero and no leaf is below it");
    }

    /// The vote equals a from-scratch replay of the same events over an exact
    /// memory store: the resumed tip state plus the virtual mergeset lands on
    /// the tree the full replay lands on, in root minimum and qualification.
    #[test]
    fn tree_vote_matches_a_from_scratch_replay_of_the_zone_events() {
        let fixture = Fixture::new();
        let rig = fixture.tree_rig();
        let deficit = umc_deficit_work(fixture.k, fixture.conflict_genesis, &fixture.headers);
        let voter = TreeUmcVoter::new(fixture.headers.clone(), fixture.reachability.clone(), rig.tree_store.clone(), deficit);
        let result = voter.vote(&fixture.context());

        let store = MemoryUmcTreeStore::<Hash, SignedWork>::new();
        let probe = fixture.ancestry_probe();
        let publishes_at = store.allocate().unwrap();
        let mut builder = store.begin(fixture.k, OpenTree { extends: None, publishes_at }, probe);
        assert!(builder.apply_delta(fixture.zone_events(), deficit).accepted, "the replayed zone qualifies at the deficit");
        let minimum = builder.minimum_score().expect("the replayed zone has leaves");
        assert_eq!(minimum, SignedWork::zero(), "hand-derived: the tip leaf sits at zero and no leaf below it");

        assert_eq!(result.root_minimum, minimum, "the vote's root minimum equals the replay's");
        assert_eq!(result.accepted, builder.qualifies(deficit), "the vote decides like the replay at the same deficit");
    }

    /// A vote publishes nothing durable: no state stands under the id it
    /// reserved, and a map opened later over the database hands that id out
    /// again because no marker made it durable.
    #[test]
    fn tree_vote_publishes_nothing_durable() {
        let fixture = Fixture::new();
        let rig = fixture.tree_rig();
        let fresh_map = || VersionMap::<ConflictZoneColoringKey>::new(rig.db.clone(), VersionNamespaces::CONFLICT_ZONES, 0);
        let reserved = fresh_map().reserve().unwrap().get();
        let voter = TreeUmcVoter::new(
            fixture.headers.clone(),
            fixture.reachability.clone(),
            rig.tree_store.clone(),
            umc_deficit_work(fixture.k, fixture.conflict_genesis, &fixture.headers),
        );

        let result = voter.vote(&fixture.context());
        assert!(result.accepted, "the vote answered");

        assert!(rig.tree_store.metadata(fixture.k, reserved).unwrap().is_none(), "no state is published under the reserved id");
        assert_eq!(fresh_map().reserve().unwrap().get(), reserved, "nothing made the reserved id durable");
        for &block in rig.chain.iter() {
            let id = rig.state_ids[&block];
            assert!(rig.tree_store.metadata(fixture.k, id).unwrap().is_some(), "state of block {block:?} stands");
        }
    }

    /// The deficit boundary at k = 4: umc_deficit_work is isqrt(4) units of the
    /// genesis work, the zone's root minimum sits exactly at minus that, and
    /// one SignedWork unit of allowance either side flips the acceptance. The
    /// zone: a genesis leaf, the tip as its child, and three reds off the
    /// genesis, so the genesis leaf lands at minus two units of work exactly.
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
        reader.add(g, make_cd(ORIGIN, vec![], vec![], 0));
        reader.add(c, make_cd(g, vec![g], vec![], 1));

        let reachability_service = MTReachabilityService::new(Arc::new(RwLock::new(reachability)));
        let is_ancestor = |probe: AncestryProbe<'_, Hash>| reachability_service.is_dag_ancestor_of(*probe.leaf, *probe.block);

        let unit = SignedWork::from(calc_work(0x207fffff));
        let (_lifetime, tree_store) = test_facade();
        let publish = |extends: Option<u64>, block: Hash| {
            let id = tree_store.register_version(ConflictZoneColoringKey::new(g, block, k, false)).unwrap();
            let mut builder = tree_store.begin(k, OpenTree { extends, publishes_at: id }, is_ancestor);
            builder.apply(Arrival { block, blue: true, work: unit });
            builder.publish().unwrap()
        };
        let id_g = publish(None, g);
        publish(Some(id_g), c);

        let virtual_cd = Arc::new(make_cd(c, vec![c], vec![r1, r2, r3], 2));
        let subgroup = vec![c];
        let ctx = UmcVotingContext { conflict_genesis: g, subgroup: &subgroup, virtual_cd: &virtual_cd, k, coloring_reader: &reader };
        let vote = |deficit: SignedWork| {
            TreeUmcVoter::new(headers.clone(), reachability_service.clone(), tree_store.clone(), deficit).vote(&ctx)
        };

        let deficit = umc_deficit_work(k, g, &headers);
        assert_eq!(deficit, SignedWork::from(calc_work(0x207fffff) * 2u64), "isqrt(4) is two units of the genesis work");

        let one_unit = SignedWork::from(Uint192::from_u64(1));
        let probe_result = vote(SignedWork::zero());
        assert!(!probe_result.accepted, "at zero allowance the zone is rejected");
        assert_eq!(
            probe_result.root_minimum,
            SignedWork::zero() - unit - unit,
            "the root minimum is minus two units of work: the genesis leaf carried the tip's work and paid three red votes"
        );

        let at_boundary = vote(deficit);
        assert!(!vote(deficit - one_unit).accepted, "one unit less allowance rejects the minimum at minus the deficit");
        assert!(at_boundary.accepted, "the root minimum sits exactly at minus the deficit");
        assert!(vote(deficit + one_unit).accepted, "one unit more allowance accepts it");
        assert_eq!(at_boundary.voting_blocks, 3, "the three reds vote; the virtual mergeset holds the tip alone");
    }
}
