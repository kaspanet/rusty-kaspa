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
    /// The state the vote answered from, when the vote keeps one: the id a state-building vote published at or resolved. A from-scratch vote names none.
    #[cfg(any(feature = "baseline-debugging", feature = "speculative-debugging"))]
    pub answered_state: Option<u64>,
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
        /// The stores behind the services, for tests that add blocks.
        pub reachability_store: Arc<RwLock<MemoryReachabilityStore>>,
        pub relations_store: Arc<RwLock<MemoryRelationsStore>>,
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

            let reachability_store = Arc::new(RwLock::new(reachability));
            let reachability = MTReachabilityService::new(reachability_store.clone());
            let relations_store = Arc::new(RwLock::new(relations));
            Self {
                reachability,
                reachability_store,
                relations_store,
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

        /// Add `block` with `parents` and `selected_parent`, with a header of
        /// the uniform bits: a genuinely new arrival for a test that grows the
        /// virtual mergeset.
        pub fn add_block(&self, block: Hash, parents: &[Hash], selected_parent: Hash) {
            let mut reachability = self.reachability_store.write();
            let mut relations = self.relations_store.write();
            DagBuilder::new(&mut *reachability, &mut *relations)
                .add_block_with_selected_parent(DagBlock::new(block, parents.to_vec()), selected_parent);
            insert_header(&self.headers, block, parents.to_vec(), calc_work(0x207fffff));
        }

        /// Add `block` as a chain child of `parent`: the one-parent case of
        /// [`Self::add_block`].
        pub fn add_child(&self, block: Hash, parent: Hash) {
            self.add_block(block, &[parent], parent);
        }

        /// The subgroup's next chain ancestor above the conflict genesis: the
        /// subgroup's identity in the speculative key.
        pub fn nca(&self) -> Hash {
            self.reachability.get_next_chain_ancestor(self.subgroup[0], self.conflict_genesis)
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
    use std::collections::{HashMap, HashSet};
    use std::sync::Arc;

    use kaspa_consensus_core::{BlueWorkType, KType, blockhash::ORIGIN, header::Header};
    use kaspa_database::create_temp_db;
    use kaspa_database::prelude::{BatchDbWriter, CachePolicy, ConnBuilder, DB, DbKey, DbWriter, VersionMap, VersionNamespaces};
    use kaspa_database::registry::DatabaseStorePrefixes;
    use kaspa_hashes::Hash;
    use kaspa_math::Uint192;
    use num_traits::Zero;
    use parking_lot::RwLock;
    use rocksdb::WriteBatch;

    use super::test_fixtures::{Fixture, MemoryColoringReader, make_cd};
    use super::{ColoringReader, SignedWork, UmcVoter, UmcVotingContext};
    use crate::model::services::reachability::{MTReachabilityService, ReachabilityService};
    use crate::model::stores::{
        conflict_zone_coloring::{ConflictZoneColoringKey, DbConflictZoneColoringStore},
        headers::MemoryHeaderStore,
        reachability::MemoryReachabilityStore,
        relations::MemoryRelationsStore,
    };
    #[cfg(feature = "speculative-debugging")]
    use crate::processes::dagknight::DagknightCounters;
    use crate::processes::dagknight::stores::DagKnightStores;
    use crate::processes::dagknight::{
        AncestryProbe, AppendableSegmentTreeApi, Arrival, OpenTree,
        umc_tree::{
            Capacities, MemoryUmcTreeStore, SpeculativeKey, UmcTreeStore, UmcTreeStoreReader, UmcTreeStores, test_support::test_facade,
        },
        umc_tree_voter::{TreeUmcVoter, umc_deficit_work},
    };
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

    /// The state's `anchor_version`: the id it extends, or `None` from scratch.
    fn anchor_version(store: &UmcTreeStores<Hash, SignedWork>, k: KType, id: u64) -> Option<u64> {
        store.metadata(k, id).unwrap().expect("the state is published").anchor_version
    }

    /// `prefix` followed by `suffix`.
    fn prefixed(prefix: u8, suffix: &[u8]) -> Vec<u8> {
        let mut key = vec![prefix];
        key.extend_from_slice(suffix);
        key
    }

    /// Number of raw database keys starting with `prefix`.
    fn count_prefixed(db: &Arc<DB>, prefix: &[u8]) -> usize {
        let mut iter = db.raw_iterator();
        iter.seek(prefix);
        let mut count = 0;
        while iter.valid() {
            let Some(key) = iter.key() else { break };
            if !key.starts_with(prefix) {
                break;
            }
            count += 1;
            iter.next();
        }
        count
    }

    /// The vote's speculative publish: exactly one content-keyed state per fresh run, nothing further on a pure repeat, the committed registrations untouched, and the id durable with its registration.
    #[test]
    fn tree_vote_publishes_one_speculative_state_per_run() {
        let fixture = Fixture::new();
        let rig = fixture.tree_rig();
        let key = SpeculativeKey::new(fixture.conflict_genesis, fixture.k, fixture.nca());
        let index = [u8::from(DatabaseStorePrefixes::DagKnightUmcSpeculativeIndex)];
        let reserved =
            VersionMap::<ConflictZoneColoringKey>::new(rig.db.clone(), VersionNamespaces::CONFLICT_ZONES, 0).reserve().unwrap().get();
        assert_eq!(count_prefixed(&rig.db, &index), 0, "the rig published no speculative state");

        let voter = TreeUmcVoter::new(
            fixture.headers.clone(),
            fixture.reachability.clone(),
            rig.tree_store.clone(),
            umc_deficit_work(fixture.k, fixture.conflict_genesis, &fixture.headers),
        );
        let first = voter.vote(&fixture.context());
        assert!(first.accepted, "the vote answered");

        let entry = rig.tree_store.speculative_entry(&key).unwrap().expect("the vote published a speculative entry");
        assert_eq!(entry.sp, fixture.virtual_cd.selected_anchor, "the entry names the run's selected parent");
        assert_eq!(entry.events.len() as u64, first.voting_blocks, "the entry carries the run's whole event list");
        assert_eq!(entry.id, reserved, "the vote published at the id its content key registered off the shared image");
        assert!(rig.tree_store.metadata(fixture.k, entry.id).unwrap().is_some(), "the speculative state is published");
        assert_eq!(count_prefixed(&rig.db, &index), 1, "one existence key per speculative state");
        let marker = prefixed(u8::from(DatabaseStorePrefixes::DagKnightConflictZoneCounter), &entry.id.to_be_bytes());
        assert!(rig.db.get(marker).unwrap().is_some(), "the id became durable with its registration");

        let repeat = voter.vote(&fixture.context());
        assert_eq!(repeat, first, "a pure repeat answers from the published state");
        let entry_after = rig.tree_store.speculative_entry(&key).unwrap().expect("the entry stands");
        assert_eq!(entry_after.id, entry.id, "a pure repeat publishes nothing new");
        assert_eq!(count_prefixed(&rig.db, &index), 1, "a pure repeat leaves no second existence key");

        for &block in rig.chain.iter() {
            let id = rig.state_ids[&block];
            assert!(rig.tree_store.metadata(fixture.k, id).unwrap().is_some(), "state of block {block:?} stands");
        }
    }

    /// Two votes over the same colored arrival multiset in different internal mergeset orders resolve the same content key: the key is the multiset's identity, so one registration answers both orders and a repeat of either, and the answers are identical.
    #[test]
    fn tree_vote_resolves_two_mergeset_orders_of_one_multiset_through_one_registration() {
        let fixture = Fixture::new();
        let rig = fixture.tree_rig();
        let deficit = umc_deficit_work(fixture.k, fixture.conflict_genesis, &fixture.headers);
        let voter = TreeUmcVoter::new(fixture.headers.clone(), fixture.reachability.clone(), rig.tree_store.clone(), deficit);
        let first = voter.vote(&fixture.context());

        // The same colored multiset with the blues beyond the anchor and the reds in different internal orders.
        let reordered = {
            let mut blues: Vec<Hash> = fixture.virtual_cd.blues.iter().copied().collect();
            let mut reds: Vec<Hash> = fixture.virtual_cd.reds.iter().copied().collect();
            blues[1..].reverse();
            reds.reverse();
            Arc::new(make_cd(fixture.virtual_cd.selected_anchor, blues, reds, fixture.virtual_cd.blue_score))
        };
        let reordered_ctx = UmcVotingContext {
            conflict_genesis: fixture.conflict_genesis,
            subgroup: &fixture.subgroup,
            virtual_cd: &reordered,
            k: fixture.k,
            coloring_reader: &fixture.reader,
        };
        let second = voter.vote(&reordered_ctx);
        assert_eq!(second, first, "the same multiset in another order answers identically");
        let third = voter.vote(&fixture.context());
        assert_eq!(third, first, "a repeat of the first order answers identically");

        let content_key = voter.content_key(&fixture.context(), &fixture.virtual_arrivals());
        let id = rig.tree_store.resolve_anchor(&content_key).unwrap().expect("the vote registered the view's content key");
        let subgroup_key = SpeculativeKey::new(fixture.conflict_genesis, fixture.k, fixture.nca());
        let entry = rig.tree_store.speculative_entry(&subgroup_key).unwrap().expect("the vote published the subgroup's entry");
        assert_eq!(id, entry.id, "the content key names the one state the view published");
        assert!(rig.tree_store.metadata(fixture.k, id).unwrap().is_some(), "the content key's state is published");
    }

    /// A registered content key whose publish never committed, the crash window between a registration and its publish, is rebuilt at the same id: the vote re-registers, the idempotent registration answers with the id the key already has, and the answer equals a clean build's.
    #[test]
    fn tree_vote_rebuilds_at_the_id_of_a_registered_but_unpublished_view() {
        let fixture = Fixture::new();
        let rig = fixture.tree_rig();
        let voter = TreeUmcVoter::new(
            fixture.headers.clone(),
            fixture.reachability.clone(),
            rig.tree_store.clone(),
            umc_deficit_work(fixture.k, fixture.conflict_genesis, &fixture.headers),
        );
        let content_key = voter.content_key(&fixture.context(), &fixture.virtual_arrivals());
        let registered = rig.tree_store.register_version(content_key.clone()).unwrap();
        assert!(rig.tree_store.metadata(fixture.k, registered).unwrap().is_none(), "the registration outlived no publish");

        let result = voter.vote(&fixture.context());

        // The clean rig's answer is the rebuild's measure.
        let clean = Fixture::new();
        let clean_rig = clean.tree_rig();
        let clean_voter = TreeUmcVoter::new(
            clean.headers.clone(),
            clean.reachability.clone(),
            clean_rig.tree_store.clone(),
            umc_deficit_work(clean.k, clean.conflict_genesis, &clean.headers),
        );
        let clean_result = clean_voter.vote(&clean.context());

        assert_eq!(result, clean_result, "the rebuild answers like a clean build");
        assert_eq!(rig.tree_store.resolve_anchor(&content_key).unwrap(), Some(registered), "the vote rebuilt at the registered id");
        assert!(rig.tree_store.metadata(fixture.k, registered).unwrap().is_some(), "the rebuild published at the registered id");
        let subgroup_key = SpeculativeKey::new(fixture.conflict_genesis, fixture.k, fixture.nca());
        let entry = rig.tree_store.speculative_entry(&subgroup_key).unwrap().expect("the rebuild published the subgroup's entry");
        assert_eq!(entry.id, registered, "the entry names the registered id");
    }

    /// Two processors of one consensus can vote the identical view concurrently: both resolve the view's content key as a miss, both register it, and the first publish at the registered id wins. The losing vote must answer from the winner's published state, the same view's answer by the content key's own semantics, and leave the subgroup's row naming it.
    #[test]
    fn tree_vote_answers_from_a_concurrently_published_twin_of_its_view() {
        let fixture = Fixture::new();
        let rig = fixture.tree_rig();
        let deficit = umc_deficit_work(fixture.k, fixture.conflict_genesis, &fixture.headers);
        let voter = TreeUmcVoter::new(fixture.headers.clone(), fixture.reachability.clone(), rig.tree_store.clone(), deficit);

        // The id the vote's own content-key registration draws, read off a
        // throwaway id image: the concurrent winner registered the same key
        // and drew the same id.
        let twin_id =
            VersionMap::<ConflictZoneColoringKey>::new(rig.db.clone(), VersionNamespaces::CONFLICT_ZONES, 0).reserve().unwrap().get();

        // The concurrent winner: the view's own state, built the way the vote
        // builds it, the tip's committed state plus the virtual mergeset,
        // published at the id the vote's registration draws. The winner's
        // registration stays uncommitted, so the vote resolves the key as a
        // miss exactly as the losing processor did, past the winner's work.
        let mut winner = rig.tree_store.begin(
            fixture.k,
            OpenTree { extends: Some(rig.state_ids[&fixture.virtual_cd.selected_anchor]), publishes_at: twin_id },
            fixture.ancestry_probe(),
        );
        winner.apply_delta(fixture.virtual_arrivals(), deficit);
        winner.publish().unwrap();
        assert!(rig.tree_store.metadata(fixture.k, twin_id).unwrap().is_some(), "the winner's state is published at the id");

        // The losing vote for the same view.
        let result = voter.vote(&fixture.context());

        // A clean build's answer is the measure.
        let clean = Fixture::new();
        let clean_rig = clean.tree_rig();
        let clean_voter = TreeUmcVoter::new(
            clean.headers.clone(),
            clean.reachability.clone(),
            clean_rig.tree_store.clone(),
            umc_deficit_work(clean.k, clean.conflict_genesis, &clean.headers),
        );
        let clean_result = clean_voter.vote(&clean.context());

        assert_eq!(result, clean_result, "the vote answered from the winner's state, not a publish of its own");
        let content_key = voter.content_key(&fixture.context(), &fixture.virtual_arrivals());
        assert_eq!(
            rig.tree_store.resolve_anchor(&content_key).unwrap(),
            Some(twin_id),
            "the vote's registration bound the view's content key to the winner's id"
        );
        let subgroup_key = SpeculativeKey::new(fixture.conflict_genesis, fixture.k, fixture.nca());
        let entry = rig.tree_store.speculative_entry(&subgroup_key).unwrap().expect("the vote left the subgroup's row");
        assert_eq!(entry.id, twin_id, "the row names the state that answered");
        assert_eq!(entry.sp, fixture.virtual_cd.selected_anchor, "the row names the run's selected parent");
        assert_eq!(entry.events.len() as u64, result.voting_blocks, "the row carries the vote's whole run");
    }

    /// A vote whose run the subgroup's entry already carries while the view's content key resolves to nothing answers from the entry's state and publishes nothing: the subgroup's head stands, the key stays unregistered, and the answer equals the earlier vote's answer.
    #[test]
    fn tree_vote_answers_from_the_subgroup_entry_when_the_content_key_resolves_to_nothing() {
        let fixture = Fixture::new();
        let (_lt, db) = create_temp_db!(ConnBuilder::default().with_files_limit(10));
        let versions = VersionMap::new(db.clone(), VersionNamespaces::CONFLICT_ZONES, 16);
        let tree = Arc::new(UmcTreeStores::new(db.clone(), versions.clone(), Capacities::PRODUCTION));
        let deficit = umc_deficit_work(fixture.k, fixture.conflict_genesis, &fixture.headers);
        let voter = TreeUmcVoter::new(fixture.headers.clone(), fixture.reachability.clone(), tree.clone(), deficit);
        let index = [u8::from(DatabaseStorePrefixes::DagKnightUmcSpeculativeIndex)];

        // The committed chain, published the way the rig publishes it.
        let mut state_ids: HashMap<Hash, u64> = HashMap::new();
        for &block in fixture.chain().iter() {
            let id = tree.register_version(ConflictZoneColoringKey::new(fixture.conflict_genesis, block, fixture.k, false)).unwrap();
            let extends = state_ids.get(&fixture.reader.get_coloring_data(block).selected_anchor).copied();
            let mut builder = tree.begin(fixture.k, OpenTree { extends, publishes_at: id }, fixture.ancestry_probe());
            builder.apply_delta(fixture.block_arrivals(block), deficit);
            builder.publish().unwrap();
            state_ids.insert(block, id);
        }

        let first = voter.vote(&fixture.context());
        let subgroup_key = SpeculativeKey::new(fixture.conflict_genesis, fixture.k, fixture.nca());
        let head = tree.speculative_entry(&subgroup_key).unwrap().expect("the vote published the subgroup's run").id;
        let content_key = voter.content_key(&fixture.context(), &fixture.virtual_arrivals());
        assert_eq!(tree.resolve_anchor(&content_key).unwrap(), Some(head), "the vote registered the view's content key");
        assert_eq!(count_prefixed(&db, &index), 1, "one speculative state stands");

        // The registration leaves while the subgroup's run stands.
        let mut batch = WriteBatch::default();
        BatchDbWriter::new(&mut batch).delete(DbKey::new(&[VersionNamespaces::CONFLICT_ZONES.entries], content_key.as_ref())).unwrap();
        db.write(batch).unwrap();
        versions.settle();
        assert_eq!(tree.resolve_anchor(&content_key).unwrap(), None, "the view's content key resolves to nothing");

        let second = voter.vote(&fixture.context());

        assert_eq!(second, first, "the entry's state answers like the vote that built the run");
        assert_eq!(tree.speculative_entry(&subgroup_key).unwrap().expect("the row stands").id, head, "nothing published");
        assert_eq!(count_prefixed(&db, &index), 1, "no second existence key");
        assert_eq!(tree.resolve_anchor(&content_key).unwrap(), None, "the vote registered no key");
    }

    /// The vote names the state it answered from: a run new to the zone publishes at the id its content key registers, and the answered state is that fresh publish, built over the selected parent's committed state.
    #[cfg(any(feature = "baseline-debugging", feature = "speculative-debugging"))]
    #[test]
    fn answered_state_names_the_fresh_publish() {
        let fixture = Fixture::new();
        let rig = fixture.tree_rig();
        let subgroup_key = SpeculativeKey::new(fixture.conflict_genesis, fixture.k, fixture.nca());
        assert!(rig.tree_store.speculative_entry(&subgroup_key).unwrap().is_none(), "the subgroup published nothing yet");

        let voter = TreeUmcVoter::new(
            fixture.headers.clone(),
            fixture.reachability.clone(),
            rig.tree_store.clone(),
            umc_deficit_work(fixture.k, fixture.conflict_genesis, &fixture.headers),
        );
        let result = voter.vote(&fixture.context());

        let entry = rig.tree_store.speculative_entry(&subgroup_key).unwrap().expect("the vote published the subgroup's run");
        assert_eq!(result.answered_state, Some(entry.id), "the answered state is the id the vote published at");
        let sp = fixture.virtual_cd.selected_anchor;
        assert_eq!(
            anchor_version(&rig.tree_store, fixture.k, entry.id),
            Some(rig.state_ids[&sp]),
            "the fresh publish extends the selected parent's committed state"
        );
    }

    /// The vote names the state it answered from: a repeat of an already built view resolves the view's content key and answers from the published state it names, publishing nothing.
    #[cfg(any(feature = "baseline-debugging", feature = "speculative-debugging"))]
    #[test]
    fn answered_state_names_the_content_key_hit() {
        let fixture = Fixture::new();
        let rig = fixture.tree_rig();
        let voter = TreeUmcVoter::new(
            fixture.headers.clone(),
            fixture.reachability.clone(),
            rig.tree_store.clone(),
            umc_deficit_work(fixture.k, fixture.conflict_genesis, &fixture.headers),
        );
        let first = voter.vote(&fixture.context());

        let repeat = voter.vote(&fixture.context());
        assert_eq!(repeat.answered_state, first.answered_state, "the repeat answers from the state the first vote published");
        let subgroup_key = SpeculativeKey::new(fixture.conflict_genesis, fixture.k, fixture.nca());
        let entry = rig.tree_store.speculative_entry(&subgroup_key).unwrap().expect("the entry stands");
        assert_eq!(repeat.answered_state, Some(entry.id), "the hit names the entry's published state");
        assert_eq!(entry.events.len() as u64, first.voting_blocks, "the hit published nothing: the entry still carries the first run");
    }

    /// The vote names the state it answered from: a view whose colored arrival set equals the subgroup's entry while its multiset differs resolves no content key, yet has nothing to apply, and answers from the state the entry extends.
    #[cfg(any(feature = "baseline-debugging", feature = "speculative-debugging"))]
    #[test]
    fn answered_state_names_the_extended_entry() {
        let fixture = Fixture::new();
        let rig = fixture.tree_rig();
        let voter = TreeUmcVoter::new(
            fixture.headers.clone(),
            fixture.reachability.clone(),
            rig.tree_store.clone(),
            umc_deficit_work(fixture.k, fixture.conflict_genesis, &fixture.headers),
        );
        let first = voter.vote(&fixture.context());
        let subgroup_key = SpeculativeKey::new(fixture.conflict_genesis, fixture.k, fixture.nca());
        let published = rig.tree_store.speculative_entry(&subgroup_key).unwrap().expect("the first vote published").id;

        // The same colored arrivals with one red listed twice: the set the entry applied stands complete, so nothing is left to apply, while the multiset no longer matches the registered content key.
        let duplicated = {
            let mut reds: Vec<Hash> = fixture.virtual_cd.reds.iter().copied().collect();
            reds.insert(0, reds[0]);
            Arc::new(make_cd(fixture.virtual_cd.selected_anchor, vec![fixture.virtual_cd.selected_anchor], reds, 0))
        };
        let duplicated_ctx = UmcVotingContext {
            conflict_genesis: fixture.conflict_genesis,
            subgroup: &fixture.subgroup,
            virtual_cd: &duplicated,
            k: fixture.k,
            coloring_reader: &fixture.reader,
        };
        let second = voter.vote(&duplicated_ctx);

        assert_eq!(second.answered_state, Some(published), "the empty run answers from the state the entry extends");
        assert_eq!(second.answered_state, first.answered_state, "the entry's state is what the first vote published");
        let entry = rig.tree_store.speculative_entry(&subgroup_key).unwrap().expect("the entry stands");
        assert_eq!(entry.id, published, "the answer published nothing: the entry still names the first run's state");
    }

    /// The vote names the state it answered from: an empty run over a subgroup whose entry names another selected parent answers from the new parent's committed state while the stale entry stands, so a check comparing the vote's own answer reads the committed state, never the stale entry's.
    #[cfg(any(feature = "baseline-debugging", feature = "speculative-debugging"))]
    #[test]
    fn answered_state_names_the_committed_state_over_a_stale_entry() {
        let fixture = Fixture::new();
        let rig = fixture.tree_rig();
        let voter = TreeUmcVoter::new(
            fixture.headers.clone(),
            fixture.reachability.clone(),
            rig.tree_store.clone(),
            umc_deficit_work(fixture.k, fixture.conflict_genesis, &fixture.headers),
        );
        let first = voter.vote(&fixture.context());
        let subgroup_key = SpeculativeKey::new(fixture.conflict_genesis, fixture.k, fixture.nca());
        let stale = rig.tree_store.speculative_entry(&subgroup_key).unwrap().expect("the first vote published the subgroup's entry");

        // The same subgroup selects another chain block with no arrivals of its own: the entry names another parent, so the run rebuilds on the new parent's committed state and stays empty.
        let moved = Arc::new(make_cd(9_u64.into(), vec![9_u64.into()], vec![], 8));
        let moved_ctx = UmcVotingContext {
            conflict_genesis: fixture.conflict_genesis,
            subgroup: &fixture.subgroup,
            virtual_cd: &moved,
            k: fixture.k,
            coloring_reader: &fixture.reader,
        };
        let second = voter.vote(&moved_ctx);

        let committed = rig.state_ids[&9_u64.into()];
        assert_eq!(second.answered_state, Some(committed), "the empty run answers from the new parent's committed state");
        assert_ne!(second.answered_state, Some(stale.id), "the answered state is not the stale entry's");
        assert_ne!(stale.sp, moved.selected_anchor, "the stale entry names another selected parent");
        let entry_after = rig.tree_store.speculative_entry(&subgroup_key).unwrap().expect("the stale entry stands");
        assert_eq!(entry_after.id, stale.id, "the answer published nothing over the stale entry");
        assert_eq!(first.answered_state, Some(stale.id), "the first vote had answered from its own publish");
    }

    /// A repeat of an already built view records the content-key hit: the vote answered with zero applies, and the shadow decides still measure what the committed path would have applied.
    #[cfg(feature = "speculative-debugging")]
    #[test]
    fn a_repeat_vote_records_the_content_key_hit() {
        let fixture = Fixture::new();
        let rig = fixture.tree_rig();
        let counters = Arc::new(DagknightCounters::new());
        let voter = TreeUmcVoter::new(
            fixture.headers.clone(),
            fixture.reachability.clone(),
            rig.tree_store.clone(),
            umc_deficit_work(fixture.k, fixture.conflict_genesis, &fixture.headers),
        )
        .with_counters(counters.clone());
        let first = voter.vote(&fixture.context());
        let second = voter.vote(&fixture.context());

        let snapshot = counters.snapshot();
        assert_eq!(snapshot.from_content_key, 1, "the repeat answered from the view's registered key");
        assert_eq!(snapshot.total_applied_blocks, first.voting_blocks, "only the first vote applied arrivals");
        assert_eq!(snapshot.total_from_committed, 1, "the first vote built over the committed state");
        assert_eq!(snapshot.total_from_speculative, 0, "no vote extended a subgroup state");
        assert_eq!(snapshot.shadow_applied, 2 * second.voting_blocks, "every vote's shadow applied the whole run");
        assert_eq!(snapshot.rebuilds_by_reclassification, 0, "no fallback happened");
    }

    /// A vote whose arrival changed color records the reclassification fallback: the extension checks failed on the color, so the run rebuilt on the committed state.
    #[cfg(feature = "speculative-debugging")]
    #[test]
    fn a_changed_color_records_the_reclassification_rebuild() {
        let fixture = Fixture::new();
        let rig = fixture.tree_rig();
        let counters = Arc::new(DagknightCounters::new());
        let voter = TreeUmcVoter::new(
            fixture.headers.clone(),
            fixture.reachability.clone(),
            rig.tree_store.clone(),
            umc_deficit_work(fixture.k, fixture.conflict_genesis, &fixture.headers),
        )
        .with_counters(counters.clone());
        let moved: Hash = 17_u64.into();
        let blue_first = {
            let reds: Vec<Hash> = fixture.virtual_cd.reds.iter().copied().filter(|red| *red != moved).collect();
            Arc::new(make_cd(fixture.virtual_cd.selected_anchor, vec![fixture.virtual_cd.selected_anchor, moved], reds, 0))
        };
        let blue_first_ctx = UmcVotingContext {
            conflict_genesis: fixture.conflict_genesis,
            subgroup: &fixture.subgroup,
            virtual_cd: &blue_first,
            k: fixture.k,
            coloring_reader: &fixture.reader,
        };
        voter.vote(&blue_first_ctx);
        voter.vote(&fixture.context());

        let snapshot = counters.snapshot();
        assert_eq!(snapshot.rebuilds_by_reclassification, 1, "the changed color forced the rebuild");
        assert_eq!(snapshot.total_from_committed, 2, "both votes built over the committed state");
        assert_eq!(snapshot.from_content_key, 0, "neither view was built before");
    }

    /// A vote whose selected parent moved records no reclassification: a parent move is a normal miss, not a check failure, and neither vote touched the content keys.
    #[cfg(feature = "speculative-debugging")]
    #[test]
    fn a_parent_move_records_no_reclassification() {
        let fixture = Fixture::new();
        let rig = fixture.tree_rig();
        let counters = Arc::new(DagknightCounters::new());
        let voter = TreeUmcVoter::new(
            fixture.headers.clone(),
            fixture.reachability.clone(),
            rig.tree_store.clone(),
            umc_deficit_work(fixture.k, fixture.conflict_genesis, &fixture.headers),
        )
        .with_counters(counters.clone());
        voter.vote(&fixture.context());
        let moved = Arc::new(make_cd(9_u64.into(), vec![9_u64.into()], vec![], 8));
        let moved_ctx = UmcVotingContext {
            conflict_genesis: fixture.conflict_genesis,
            subgroup: &fixture.subgroup,
            virtual_cd: &moved,
            k: fixture.k,
            coloring_reader: &fixture.reader,
        };
        voter.vote(&moved_ctx);

        let snapshot = counters.snapshot();
        assert_eq!(snapshot.rebuilds_by_reclassification, 0, "a parent move is a normal miss");
        assert_eq!(snapshot.from_content_key, 0, "neither view was built before");
    }

    /// A blue arrival extends the previous run as a red one does: with the
    /// selected parent standing and one more blue in the virtual mergeset (a
    /// fresh child of the tip), the second vote extends the first run's
    /// published state and lands exactly on the from-scratch rebuild of the
    /// grown run.
    #[test]
    fn tree_vote_extends_the_previous_run_on_a_new_blue() {
        let fixture = Fixture::new();
        let deficit = umc_deficit_work(fixture.k, fixture.conflict_genesis, &fixture.headers);
        let new_blue: Hash = 101_u64.into();
        fixture.add_child(new_blue, fixture.virtual_cd.selected_anchor);
        let grown = {
            let reds: Vec<Hash> = fixture.virtual_cd.reds.iter().copied().collect();
            Arc::new(make_cd(fixture.virtual_cd.selected_anchor, vec![fixture.virtual_cd.selected_anchor, new_blue], reds, 0))
        };
        let grown_ctx = UmcVotingContext {
            conflict_genesis: fixture.conflict_genesis,
            subgroup: &fixture.subgroup,
            virtual_cd: &grown,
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
        let entry = incremental_rig.tree_store.speculative_entry(&key).unwrap().expect("the subgroup published its run");
        assert_eq!(entry.events.len() as u64, second.voting_blocks, "the entry carries the grown run");
        assert_eq!(
            anchor_version(&incremental_rig.tree_store, fixture.k, entry.id),
            Some(first_head),
            "the new blue extends the first run's head, not a rebuild"
        );
    }

    /// A new arrival that is an ancestor of one already applied is not an
    /// extension. A block that was gray for the previous vote (own subgroup, so
    /// never an event) turns blue while a foreign red descending from it stays
    /// in the mergeset: applying that blue after the red would lose the red's
    /// vote on it. The vote rebuilds on the committed state, equals a vote that
    /// never saw the first run, and charges the new blue for the red.
    #[test]
    fn tree_vote_rebuilds_when_a_new_arrival_is_an_ancestor_of_an_applied_one() {
        let fixture = Fixture::new();
        let deficit = umc_deficit_work(fixture.k, fixture.conflict_genesis, &fixture.headers);
        let tip = fixture.virtual_cd.selected_anchor;
        let gray_turned_blue: Hash = 102_u64.into();
        let red_above_it: Hash = 103_u64.into();
        let red17: Hash = 17_u64.into();
        fixture.add_child(gray_turned_blue, tip);
        fixture.add_block(red_above_it, &[gray_turned_blue, red17], red17);
        let mut reds: Vec<Hash> = fixture.virtual_cd.reds.iter().copied().collect();
        reds.extend([gray_turned_blue, red_above_it]);
        // Vote 1: the chain child of the tip is gray for this subgroup; the red above it is foreign.
        let first_cd = Arc::new(make_cd(tip, vec![tip], reds.clone(), 0));
        // Vote 2, same selected parent: the former gray is blue now, the red above it still foreign.
        let reds_now: Vec<Hash> = reds.iter().copied().filter(|red| *red != gray_turned_blue).collect();
        let second_cd = Arc::new(make_cd(tip, vec![tip, gray_turned_blue], reds_now, 0));
        let first_ctx = UmcVotingContext {
            conflict_genesis: fixture.conflict_genesis,
            subgroup: &fixture.subgroup,
            virtual_cd: &first_cd,
            k: fixture.k,
            coloring_reader: &fixture.reader,
        };
        let second_ctx = UmcVotingContext {
            conflict_genesis: fixture.conflict_genesis,
            subgroup: &fixture.subgroup,
            virtual_cd: &second_cd,
            k: fixture.k,
            coloring_reader: &fixture.reader,
        };

        let rig = fixture.tree_rig();
        let voter = TreeUmcVoter::new(fixture.headers.clone(), fixture.reachability.clone(), rig.tree_store.clone(), deficit);
        voter.vote(&first_ctx);
        let second = voter.vote(&second_ctx);

        let subgroup_key = SpeculativeKey::new(fixture.conflict_genesis, fixture.k, fixture.nca());
        let entry = rig.tree_store.speculative_entry(&subgroup_key).unwrap().expect("the subgroup published its run");
        assert_eq!(
            anchor_version(&rig.tree_store, fixture.k, entry.id),
            Some(rig.state_ids[&tip]),
            "the run rebuilt on the committed state instead of extending the first vote"
        );
        // From scratch the red above the new blue votes on it.
        let unit = SignedWork::from(calc_work(0x207fffff));
        let scores = rig.tree_store.scores(fixture.k, entry.id).unwrap();
        assert_eq!(scores.iter().find(|leaf| leaf.value == gray_turned_blue).map(|leaf| leaf.score), Some(SignedWork::zero() - unit));
        assert_eq!(second.root_minimum, SignedWork::zero() - unit, "the new blue is the lowest leaf");
        assert!(!second.accepted, "a blue leaf below zero fails the zero deficit");

        let fresh_rig = fixture.tree_rig();
        let fresh = TreeUmcVoter::new(fixture.headers.clone(), fixture.reachability.clone(), fresh_rig.tree_store.clone(), deficit);
        let from_scratch = fresh.vote(&second_ctx);
        assert_eq!(
            (second.root_minimum, second.accepted, second.voting_blocks),
            (from_scratch.root_minimum, from_scratch.accepted, from_scratch.voting_blocks),
            "the rebuilt vote decides like a vote that never saw the first run"
        );
    }

    /// A block that changed color rebuilds the run: the same selected parent
    /// and the same blocks, one of them red where the previous run had it
    /// blue, is not an extension, and the vote still equals the from-scratch
    /// rebuild.
    #[test]
    fn tree_vote_rebuilds_when_an_arrival_changed_color() {
        let fixture = Fixture::new();
        let deficit = umc_deficit_work(fixture.k, fixture.conflict_genesis, &fixture.headers);
        let moved: Hash = 17_u64.into();
        let blue_first = {
            let reds: Vec<Hash> = fixture.virtual_cd.reds.iter().copied().filter(|red| *red != moved).collect();
            Arc::new(make_cd(fixture.virtual_cd.selected_anchor, vec![fixture.virtual_cd.selected_anchor, moved], reds, 0))
        };
        let original = fixture.context();
        let blue_first_ctx = UmcVotingContext {
            conflict_genesis: fixture.conflict_genesis,
            subgroup: &fixture.subgroup,
            virtual_cd: &blue_first,
            k: fixture.k,
            coloring_reader: &fixture.reader,
        };

        let rig = fixture.tree_rig();
        let voter = TreeUmcVoter::new(fixture.headers.clone(), fixture.reachability.clone(), rig.tree_store.clone(), deficit);
        voter.vote(&blue_first_ctx);
        let second = voter.vote(&original);
        let key = SpeculativeKey::new(fixture.conflict_genesis, fixture.k, fixture.nca());
        let entry = rig.tree_store.speculative_entry(&key).unwrap().expect("the subgroup published its run");
        assert_eq!(
            anchor_version(&rig.tree_store, fixture.k, entry.id),
            Some(rig.state_ids[&fixture.virtual_cd.selected_anchor]),
            "a changed color is not an extension: the run rebuilds on the committed state"
        );

        let fresh_rig = fixture.tree_rig();
        let fresh = TreeUmcVoter::new(fixture.headers.clone(), fixture.reachability.clone(), fresh_rig.tree_store.clone(), deficit);
        let from_scratch = fresh.vote(&original);
        assert_eq!(
            (second.root_minimum, second.accepted, second.voting_blocks),
            (from_scratch.root_minimum, from_scratch.accepted, from_scratch.voting_blocks),
            "the rebuilt vote decides like a vote that never saw the other run"
        );
    }

    /// Every speculative state a zone ever published leaves with the zone, replaced runs included. Two runs for one subgroup (the selected parent moves away, so the first run is replaced) and a repeat of the first view answered from its content key; the zone prune through the DagKnight stores leaves no record, metadata, marker, subgroup row or existence key of any of them, and the views' content keys leave with the committed registrations.
    #[test]
    fn replaced_runs_leave_with_the_zone() {
        let fixture = Fixture::new();
        let (_lt, db) = create_temp_db!(ConnBuilder::default().with_files_limit(10));
        let versions = VersionMap::new(db.clone(), VersionNamespaces::CONFLICT_ZONES, 16);
        let coloring = Arc::new(DbConflictZoneColoringStore::new(db.clone(), CachePolicy::Count(16), versions.clone()));
        let tree = Arc::new(UmcTreeStores::new(db.clone(), versions, Capacities::PRODUCTION));
        let dk = DagKnightStores::new(coloring, tree.clone());
        let k = fixture.k;
        let root = fixture.conflict_genesis;
        // Committed states, published the way the manager publishes them.
        let mut state_ids: HashMap<Hash, u64> = HashMap::new();
        for &block in fixture.chain().iter() {
            let id = tree.register_version(ConflictZoneColoringKey::new(root, block, k, false)).unwrap();
            let extends = state_ids.get(&fixture.reader.get_coloring_data(block).selected_anchor).copied();
            let mut builder = tree.begin(k, OpenTree { extends, publishes_at: id }, fixture.ancestry_probe());
            builder.apply_delta(fixture.block_arrivals(block), SignedWork::zero());
            builder.publish().unwrap();
            state_ids.insert(block, id);
        }
        let voter = TreeUmcVoter::new(
            fixture.headers.clone(),
            fixture.reachability.clone(),
            tree.clone(),
            umc_deficit_work(k, root, &fixture.headers),
        );
        let subgroup_key = SpeculativeKey::new(root, k, fixture.nca());
        let moved: Hash = 10_u64.into();
        let other_virtual = Arc::new(make_cd(moved, vec![moved], fixture.virtual_cd.reds.iter().copied().collect(), 0));
        let other_ctx = UmcVotingContext {
            conflict_genesis: root,
            subgroup: &fixture.subgroup,
            virtual_cd: &other_virtual,
            k,
            coloring_reader: &fixture.reader,
        };

        let run_1 = voter.vote(&fixture.context());
        let head_1 = tree.speculative_entry(&subgroup_key).unwrap().unwrap().id;
        voter.vote(&other_ctx);
        let head_2 = tree.speculative_entry(&subgroup_key).unwrap().unwrap().id;
        assert!(head_1 < head_2, "the moved selected parent takes a fresh id");
        // Back on the first selected parent: the view's content key already resolved, so the vote answers from its published state and publishes nothing new.
        let run_3 = voter.vote(&fixture.context());
        assert_eq!(run_3, run_1, "the third vote lands where the first did");
        assert_eq!(
            tree.speculative_entry(&subgroup_key).unwrap().unwrap().id,
            head_2,
            "the hit leaves the subgroup's latest run standing"
        );

        let namespaces = [
            DatabaseStorePrefixes::DagKnightUmcNodes,
            DatabaseStorePrefixes::DagKnightUmcVersions,
            DatabaseStorePrefixes::DagKnightConflictZoneVersions,
            DatabaseStorePrefixes::DagKnightConflictZoneCounter,
            DatabaseStorePrefixes::DagKnightUmcSpeculative,
            DatabaseStorePrefixes::DagKnightUmcSpeculativeIndex,
        ];
        for namespace in namespaces {
            assert!(count_prefixed(&db, &[u8::from(namespace)]) > 0, "the zone holds keys in {namespace:?} before the prune");
        }

        // The pruning processor's sequence: one batch, one commit, then the
        // caches are forgotten.
        let mut batch = WriteBatch::default();
        let pruned = dk.prune_rooted_into(&mut BatchDbWriter::new(&mut batch), root).unwrap();
        db.write(batch).unwrap();
        dk.forget(&pruned);

        assert_eq!(
            pruned.registrations.len(),
            fixture.chain().len() + 2,
            "every registration of the zone is pruned, the views' content keys included"
        );
        assert_eq!(pruned.speculative.iter().map(|(_, id)| *id).collect::<HashSet<_>>(), HashSet::from([head_1, head_2]));
        for namespace in namespaces {
            assert_eq!(count_prefixed(&db, &[u8::from(namespace)]), 0, "{namespace:?} is empty after the zone prune");
        }
        for id in [head_1, head_2] {
            assert!(tree.metadata(k, id).unwrap().is_none(), "speculative state {id} is gone");
        }
        assert!(tree.speculative_entry(&subgroup_key).unwrap().is_none(), "the subgroup row left with the zone");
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
        let new_red: Hash = 100_u64.into();
        fixture.add_child(new_red, 17_u64.into());
        let grown_virtual = {
            let mut reds: Vec<Hash> = fixture.virtual_cd.reds.iter().copied().collect();
            reds.push(new_red);
            Arc::new(make_cd(fixture.virtual_cd.selected_anchor, fixture.virtual_cd.blues.iter().copied().collect(), reds, 0))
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

        let entry = incremental_rig.tree_store.speculative_entry(&key).unwrap().expect("the subgroup published its run");
        assert_eq!(entry.events.len() as u64, second.voting_blocks, "the entry carries the grown run");
        assert_eq!(
            anchor_version(&incremental_rig.tree_store, fixture.k, entry.id),
            Some(first_head),
            "the suffix state extends the first run's head, not a rebuild"
        );
        let fresh_entry = fresh_rig.tree_store.speculative_entry(&key).unwrap().expect("the subgroup published its run");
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

        let new_red: Hash = 100_u64.into();
        fixture.add_child(new_red, 17_u64.into());
        let grown_virtual = {
            let mut reds: Vec<Hash> = fixture.virtual_cd.reds.iter().copied().collect();
            reds.push(new_red);
            Arc::new(make_cd(fixture.virtual_cd.selected_anchor, vec![fixture.virtual_cd.selected_anchor], reds, 0))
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
        let other_sp_virtual = Arc::new(make_cd(sp, vec![sp], fixture.virtual_cd.reds.iter().copied().collect(), 0));
        let other_ctx = UmcVotingContext {
            conflict_genesis: fixture.conflict_genesis,
            subgroup: &fixture.subgroup,
            virtual_cd: &other_sp_virtual,
            k: fixture.k,
            coloring_reader: &fixture.reader,
        };
        voter.vote(&other_ctx);

        let key = SpeculativeKey::new(fixture.conflict_genesis, fixture.k, fixture.nca());
        let entry = rig.tree_store.speculative_entry(&key).unwrap().expect("the subgroup published its run");
        assert_eq!(entry.sp, sp, "the entry names the new run's selected parent");
        assert_eq!(entry.events.len(), fixture.virtual_cd.reds.len(), "the other-parent run replaced the entry, it did not extend it");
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
        let tip = fixture.virtual_cd.selected_anchor;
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
        // Five arrivals on the standing parent, each a fresh foreign red: a
        // chain hanging off the red 17.
        for i in 0..5u64 {
            fixture.add_child(Hash::from_u64_word(100 + i), Hash::from_u64_word(if i == 0 { 17 } else { 99 + i }));
        }
        let mut last = first;
        for step in 0..5u64 {
            let mut reds: Vec<Hash> = fixture.virtual_cd.reds.iter().copied().collect();
            reds.extend((0..=step).map(|i| Hash::from_u64_word(100 + i)));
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
        let mut final_reds: Vec<Hash> = fixture.virtual_cd.reds.iter().copied().collect();
        final_reds.extend((0..5u64).map(|i| Hash::from_u64_word(100 + i)));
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

        // The parent finally moves: a heavier same-subgroup block becomes the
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
        let entry = rig.tree_store.speculative_entry(&key).unwrap().expect("the subgroup published its run");
        assert_eq!(entry.sp, sp, "the entry names the new selected parent");
        assert_eq!(
            anchor_version(&rig.tree_store, fixture.k, entry.id),
            Some(rig.state_ids[&sp]),
            "the moved run rebuilds on the new parent's committed state, not on the streak's head"
        );
        assert_eq!(entry.events.len(), 12, "the tip's blue plus the eleven reds");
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
