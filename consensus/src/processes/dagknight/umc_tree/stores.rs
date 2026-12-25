//! Bounded-memory UMC tree store with transparent DB fallback: the production
//! singleton across all k.
//!
//! A concrete struct (like `SmtStores`) shared as `Arc<UmcTreeStores>`: the db
//! level is safe for concurrent use on its own, and the two bounded caches sit
//! behind one interior lock.
//!
//! The caches are filled by publishes only, never by reads, so a cached record
//! is always a committed one. Keys sort by version first and eviction drops the
//! lowest versions, whatever their k or coordinate; a miss is answered by the
//! database, so eviction only costs a read.
//!
//! The open builder's working buffer never enters the store, so eviction
//! cannot expose a partial state. Anchor entries live in a `VersionMap`
//! shared with the coloring store; a read refills that map's own cache.
//!
//! Speculative vote states publish under the zone's content keys, each an anchored registration the zone prune reclaims with the zone.
//! Each state also carries an existence key under its zone root, so the same prune finds every state the zone ever published by enumerating those keys; a superseded run leaves with the zone exactly like the current one does.

use std::collections::HashSet;
use std::sync::Arc;

use kaspa_consensus_core::KType;
use kaspa_database::prelude::{BatchDbWriter, DB, DbWriter, StoreResult, VersionMap};
use kaspa_hashes::Hash;
use parking_lot::Mutex;
use rocksdb::WriteBatch;

use super::api::{PublishedVersion, UmcTreeStore, UmcTreeStoreReader};
use super::cache::BoundedCache;
use super::db::DbUmcTreeStore;
use super::keys::{NodeKey, VersionKey};
use super::records::{NodeRecord, NodeRef, Score, ScoreWire, ValueWire, VersionMetadata};
use super::speculative::{SpeculativeEntry, SpeculativeKey, SpeculativeStore};
use crate::model::stores::conflict_zone_coloring::{ConflictZoneColoringKey, PrunedRegistration};
use crate::processes::dagknight::{AncestryProbe, OpenTree, TreeBuilder};

/// Entry-count capacities of the facade's caches.
#[derive(Clone, Copy, Debug)]
pub struct Capacities {
    /// Maximum cached node records.
    pub nodes: usize,
    /// Maximum cached version-metadata entries.
    pub metadata: usize,
}

impl Capacities {
    /// The production capacities.
    pub const PRODUCTION: Capacities = Capacities { nodes: 4096, metadata: 1024 };
}

/// Bounded-memory UMC tree store with DB fallback: the production singleton across all k.
pub struct UmcTreeStores<T, S> {
    /// DB level answering every cache miss.
    db: DbUmcTreeStore<T, S>,
    /// Both bounded caches under one lock.
    caches: Mutex<Caches<T, S>>,
    /// The subgroup rows and the existence keys of speculative vote states.
    speculative_store: SpeculativeStore,
}

/// The facade's node-record and version-metadata caches, locked together.
struct Caches<T, S> {
    /// Node-record cache; a miss falls back to a DB point get.
    nodes: BoundedCache<NodeKey, NodeRecord<T, S>>,
    /// Version-metadata cache; a miss falls back to a DB point get.
    versions: BoundedCache<VersionKey, VersionMetadata>,
}

impl<T: Clone + ValueWire, S: Score + ScoreWire> UmcTreeStores<T, S> {
    /// Facade over `db` whose caches hold at most the entries of `capacities`,
    /// reading registrations from `anchors`.
    pub fn new(db: Arc<DB>, anchors: VersionMap<ConflictZoneColoringKey>, capacities: Capacities) -> Self {
        Self {
            db: DbUmcTreeStore::new(db.clone(), anchors),
            caches: Mutex::new(Caches {
                nodes: BoundedCache::new(capacities.nodes),
                versions: BoundedCache::new(capacities.metadata),
            }),
            speculative_store: SpeculativeStore::new(db),
        }
    }

    /// The subgroup's latest speculative vote state, or `None` when it has none.
    pub fn speculative_entry(&self, key: &SpeculativeKey) -> StoreResult<Option<SpeculativeEntry<S>>> {
        self.speculative_store.get(key)
    }

    /// Publish `publish` as the speculative state of the subgroup `key` names, in one batch with everything that makes it findable again: the subgroup's row and the state's existence key.
    /// The id must be the one the content key's registration allocated and name the state `publish` publishes; a registered id is already durable, so the batch carries no id marker.
    /// A failed batch exposes nothing, and a read that misses the caches before the write-through is answered by the database.
    pub fn publish_speculative(
        &self,
        k: KType,
        publish: PublishedVersion<T, S>,
        key: &SpeculativeKey,
        entry: &SpeculativeEntry<S>,
        id: u64,
    ) -> StoreResult<u64> {
        debug_assert_eq!(id, publish.version, "the registered id names the published state");
        let mut batch = WriteBatch::default();
        self.db.write_publish(&mut BatchDbWriter::new(&mut batch), k, &publish)?;
        self.speculative_store.write_into(&mut BatchDbWriter::new(&mut batch), key, entry)?;
        self.db.write(batch)?;
        self.write_through(k, &publish);
        Ok(publish.version)
    }

    /// Record the subgroup's latest run without publishing a state: the subgroup's row
    /// and the existence key of `entry.id`, one batch, one commit.
    pub fn record_speculative(&self, key: &SpeculativeKey, entry: &SpeculativeEntry<S>) -> StoreResult<()> {
        let mut batch = WriteBatch::default();
        self.speculative_store.write_into(&mut BatchDbWriter::new(&mut batch), key, entry)?;
        self.db.write(batch)
    }

    /// Delete the zone's speculative states with their markers, subgroup rows and
    /// existence keys into `writer`, and return the states as `(k, version)`.
    /// Nothing becomes visible until the caller's batch commits; pass the
    /// result to [`Self::forget_versions`] afterwards.
    pub fn prune_speculative_into(&self, writer: &mut impl DbWriter, root: Hash) -> StoreResult<Vec<(KType, u64)>> {
        let states = self.speculative_store.prune_rooted_into(writer, root)?;
        for &(k, version) in &states {
            self.db.prune_version_into(writer, k, version)?;
            self.db.delete_marker_into(writer, version)?;
        }
        Ok(states)
    }

    /// Delete the records and the metadata of the pruned registrations' states
    /// into `writer`. Records are deleted outright, not reference-counted: prune
    /// only states no surviving state extends. Nothing becomes visible until
    /// the caller's batch commits; call [`Self::forget_versions`] afterwards.
    pub fn prune_versions_into(&self, writer: &mut impl DbWriter, pruned: &[PrunedRegistration]) -> StoreResult<()> {
        for registration in pruned {
            self.db.prune_version_into(writer, registration.key.k, registration.version)?;
        }
        Ok(())
    }

    /// Drop the given versions from both caches. Only valid after the batch
    /// that removed them committed: called earlier, a read could refill a
    /// cache with rows the database still serves. The version map's entry
    /// cache is settled through the same prune's forget instead, alongside the
    /// registration cache it shares.
    pub fn forget_versions(&self, versions: impl IntoIterator<Item = u64>) {
        let dead: HashSet<u64> = versions.into_iter().collect();
        if dead.is_empty() {
            return;
        }
        let mut caches = self.caches.lock();
        caches.nodes.remove_versions(|key| dead.contains(&key.version()));
        caches.versions.remove_versions(|key| dead.contains(&key.version()));
    }

    /// Enter a published state into both caches. Eviction is a pure drop
    /// because the database copy is durable.
    fn write_through(&self, k: KType, publish: &PublishedVersion<T, S>) {
        let mut caches = self.caches.lock();
        for (coord, record) in &publish.records {
            caches.nodes.insert(NodeKey::new(self.db.node_prefix, publish.version, k, coord.h, coord.j), record.clone());
        }
        caches.versions.insert(VersionKey::new(self.db.version_prefix, publish.version, k), publish.metadata.clone());
    }
}

impl<T: Clone + Eq + std::hash::Hash + ValueWire, S: Score + ScoreWire> UmcTreeStores<T, S> {
    /// Start a working tree in partition `k` from scratch, or extending the
    /// published state named by `open.extends`, publishing at
    /// `open.publishes_at` and consulting `is_ancestor` for chain navigation;
    /// panics on an unknown anchor version. The builder captures `k` and
    /// routes every query through it.
    pub fn begin<'a>(
        &'a self,
        k: KType,
        open: OpenTree,
        is_ancestor: impl Fn(AncestryProbe<'_, T>) -> bool + 'a,
    ) -> TreeBuilder<'a, T, S, Self> {
        TreeBuilder::begin(self, k, open, is_ancestor)
    }
}

impl<T: Clone + ValueWire, S: Score + ScoreWire> UmcTreeStoreReader<T, S> for UmcTreeStores<T, S> {
    fn resolve_anchor(&self, anchor: &ConflictZoneColoringKey) -> StoreResult<Option<u64>> {
        self.db.resolve_anchor(anchor)
    }

    fn get_node(&self, k: KType, node: NodeRef) -> StoreResult<Option<NodeRecord<T, S>>> {
        let key = NodeKey::new(self.db.node_prefix, node.version, k, node.h, node.j);
        if let Some(record) = self.caches.lock().nodes.get(&key) {
            return Ok(Some(record.clone()));
        }
        self.db.get_node(k, node)
    }

    fn metadata(&self, k: KType, version: u64) -> StoreResult<Option<VersionMetadata>> {
        let key = VersionKey::new(self.db.version_prefix, version, k);
        if let Some(metadata) = self.caches.lock().versions.get(&key) {
            return Ok(Some(metadata.clone()));
        }
        self.db.metadata(k, version)
    }
}

impl<T: Clone + ValueWire, S: Score + ScoreWire> UmcTreeStore<T, S> for UmcTreeStores<T, S> {
    fn register_version(&self, key: ConflictZoneColoringKey) -> StoreResult<u64> {
        self.db.register_version(key)
    }

    #[cfg(test)]
    fn allocate(&self) -> StoreResult<u64> {
        self.db.allocate()
    }

    fn publish(&self, k: KType, publish: PublishedVersion<T, S>) -> StoreResult<u64> {
        self.publish_and_commit(k, publish, WriteBatch::default())
    }

    fn publish_and_commit(&self, k: KType, publish: PublishedVersion<T, S>, mut batch: WriteBatch) -> StoreResult<u64> {
        // One commit for the state and whatever the caller staged with it: a
        // failed batch exposes none of it, and a read that misses the cache
        // before the write-through is answered by the database.
        self.db.write_publish(&mut BatchDbWriter::new(&mut batch), k, &publish)?;
        self.db.write(batch)?;
        self.write_through(k, &publish);
        Ok(publish.version)
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::*;
    use kaspa_database::create_temp_db;
    use kaspa_database::prelude::{CachePolicy, ConnBuilder, DbKey, StoreError, VersionNamespaces};

    use super::super::mem::MemoryUmcTreeStore;
    use super::super::records::LeafScore;
    use super::super::records::NodeCoord;
    use super::super::test_support::{AnchorInput, anchor_key, never, register};
    use crate::processes::dagknight::AppendableSegmentTreeApi;
    use kaspa_database::registry::DatabaseStorePrefixes;

    use kaspa_hashes::Hash;

    use crate::model::stores::conflict_zone_coloring::{ColoringData, ConflictZoneColoringStore, DbConflictZoneColoringStore};

    type Facade = UmcTreeStores<u64, i64>;

    fn leaf_scores(pairs: &[(u64, i64)]) -> Vec<LeafScore<u64, i64>> {
        pairs.iter().map(|&(value, score)| LeafScore { value, score }).collect()
    }

    /// Facade over `db` whose version map (the anchor index) caches `anchors`
    /// entries; each call builds its own id image over its database.
    fn facade(db: Arc<DB>, nodes: usize, metadata: usize, anchors: usize) -> Facade {
        let map = VersionMap::new(db.clone(), VersionNamespaces::CONFLICT_ZONES, anchors);
        Facade::new(db, map, Capacities { nodes, metadata })
    }

    /// Open a builder at a freshly allocated unanchored id, with the empty
    /// ancestry: no leaf is an ancestor of anything, so every appended leaf
    /// starts a fresh chain. These tests exercise storage, not scoring.
    fn begin_fresh<St: UmcTreeStore<u64, i64>>(store: &St, k: KType, extends: Option<u64>) -> TreeBuilder<'_, u64, i64, St> {
        let publishes_at = store.allocate().unwrap();
        TreeBuilder::begin(store, k, OpenTree { extends, publishes_at }, never)
    }

    /// Publish one version anchoring at `anchor` and appending the new leaves
    /// `first..=last` (inherited ones are already in the anchor).
    fn publish_leaves<St: UmcTreeStore<u64, i64>>(store: &St, k: KType, anchor: Option<u64>, first: u64, last: u64) -> u64 {
        let mut b = begin_fresh(store, k, anchor);
        for value in first..=last {
            b.append_leaf(value);
        }
        b.publish().unwrap()
    }

    /// Tiny capacities force eviction of both caches; reads then fall back to
    /// the DB and return values equal to the cache-path ones.
    #[test]
    fn publish_write_through_evict_then_fallback() {
        let (_lt, db) = create_temp_db!(ConnBuilder::default().with_files_limit(10));
        let stores = facade(db, 2, 1, 0);
        let mut anchor = None;
        let mut versions = Vec::new();
        for value in 0..4u64 {
            let version = publish_leaves(&stores, 0, anchor, value, value);
            versions.push(version);
            anchor = Some(version);
        }
        for (i, &version) in versions.iter().enumerate() {
            let expected: Vec<LeafScore<u64, i64>> = (0..=i as u64).map(|value| LeafScore { value, score: 0 }).collect();
            assert_eq!(stores.scores(0, version).unwrap(), expected, "version {version}");
        }
        assert!(stores.metadata(0, *versions.last().unwrap()).unwrap().is_some(), "the newest state's metadata is served");
    }

    /// Every read the facade answers from its caches equals what an exact
    /// memory store holds for the same publish sequence.
    #[test]
    fn cached_reads_match_an_exact_store() {
        let (_lt, db) = create_temp_db!(ConnBuilder::default().with_files_limit(10));
        let facade = facade(db, 100, 100, 0);
        let memory = MemoryUmcTreeStore::<u64, i64>::new();
        let mut anchor_f = None;
        let mut anchor_m = None;
        let mut versions = Vec::new();
        for step in 0..3u64 {
            anchor_f = Some(publish_leaves(&facade, 2, anchor_f, step * 2, step * 2 + 1));
            anchor_m = Some(publish_leaves(&memory, 2, anchor_m, step * 2, step * 2 + 1));
            assert_eq!(anchor_f, anchor_m, "both stores publish at the same id");
            versions.push(anchor_f.unwrap());
        }
        for coord in [
            NodeCoord { h: 0, j: 0 },
            NodeCoord { h: 0, j: 1 },
            NodeCoord { h: 0, j: 2 },
            NodeCoord { h: 0, j: 3 },
            NodeCoord { h: 0, j: 4 },
            NodeCoord { h: 1, j: 0 },
            NodeCoord { h: 1, j: 1 },
            NodeCoord { h: 2, j: 0 },
        ] {
            for &version in &versions {
                let node = NodeRef { version, h: coord.h, j: coord.j };
                assert_eq!(facade.get_node(2, node).unwrap(), memory.get_node(2, node).unwrap(), "version {version} at {coord:?}");
            }
        }
        for &version in &versions {
            assert_eq!(facade.metadata(2, version).unwrap(), memory.metadata(2, version).unwrap());
            assert_eq!(facade.scores(2, version).unwrap(), memory.scores(2, version).unwrap());
        }
    }

    /// A one-leaf state of value `value`, to publish at `version`.
    fn leaf_state(version: u64, value: u64) -> PublishedVersion<u64, i64> {
        let mut records = HashMap::new();
        records.insert(NodeCoord { h: 0, j: 0 }, NodeRecord::Leaf { minimum: 0, value });
        PublishedVersion {
            version,
            metadata: VersionMetadata { anchor_version: None, root_version: Some(version), root_height: 0, blue_count: 1 },
            records,
        }
    }

    /// A joined publish commits the caller's staged writes with the state, and
    /// a refused one commits nothing of the batch.
    #[test]
    fn publish_and_commit_commits_or_rejects_the_whole_batch() {
        let (_lt, db) = create_temp_db!(ConnBuilder::default().with_files_limit(10));
        let stores = facade(db.clone(), 100, 100, 0);
        let staged = DbKey::new(&[0xFE], [7u8; 3]);

        let mut batch = WriteBatch::default();
        batch.put(&staged, [1u8; 2]);
        let version = stores.allocate().unwrap();
        assert_eq!(stores.publish_and_commit(0, leaf_state(version, 3), batch).unwrap(), version);
        assert_eq!(db.get(&staged).unwrap().unwrap(), [1u8; 2], "the staged write committed with the state");
        assert_eq!(stores.scores(0, version).unwrap(), leaf_scores(&[(3, 0)]));

        // The same id again: refused, and this time the staged write stays undurable.
        let mut batch = WriteBatch::default();
        batch.put(&staged, [9u8; 2]);
        let error = stores.publish_and_commit(0, leaf_state(version, 4), batch).unwrap_err();
        assert!(matches!(error, StoreError::KeyAlreadyExists(_)));
        assert_eq!(db.get(&staged).unwrap().unwrap(), [1u8; 2], "a refused publish commits nothing of the batch");
    }

    /// Two trees, one store, no cross-talk: separate leaf sequences, metadata
    /// and latest versions per k.
    #[test]
    fn two_ks_one_facade() {
        let (_lt, db) = create_temp_db!(ConnBuilder::default().with_files_limit(10));
        let stores = facade(db, 100, 100, 0);
        let v0 = {
            let mut b = begin_fresh(&stores, 0, None);
            b.append_leaf(10);
            b.append_leaf(11);
            b.range_add(0, 2, 5);
            b.publish().unwrap()
        };
        let w0 = publish_leaves(&stores, 1, None, 20, 21);
        assert_eq!(stores.scores(0, v0).unwrap(), leaf_scores(&[(10, 5), (11, 5)]));
        assert_eq!(stores.scores(1, w0).unwrap(), leaf_scores(&[(20, 0), (21, 0)]));
        assert!(stores.metadata(0, v0).unwrap().is_some() && stores.metadata(1, w0).unwrap().is_some());
        // k1 extends its own anchor without seeing k0's leaves.
        let w1 = publish_leaves(&stores, 1, Some(w0), 22, 22);
        assert_eq!(stores.scores(1, w1).unwrap(), leaf_scores(&[(20, 0), (21, 0), (22, 0)]));
        assert_eq!(stores.scores(0, v0).unwrap(), leaf_scores(&[(10, 5), (11, 5)]));
    }

    /// An anchor of a different k is unknown in this k's partition.
    #[test]
    #[should_panic(expected = "unknown anchor version")]
    fn anchor_from_other_k_rejected() {
        let (_lt, db) = create_temp_db!(ConnBuilder::default().with_files_limit(10));
        let stores = facade(db, 100, 100, 0);
        let v0 = publish_leaves(&stores, 0, None, 0, 0);
        let _ = publish_leaves(&stores, 1, Some(v0), 5, 5);
    }

    /// Metadata eviction is transparent: an evicted version's metadata is
    /// served by the DB fallback.
    #[test]
    fn metadata_eviction_fallback() {
        let (_lt, db) = create_temp_db!(ConnBuilder::default().with_files_limit(10));
        let stores = facade(db, 100, 1, 0);
        let v0 = publish_leaves(&stores, 0, None, 0, 0);
        let v1 = publish_leaves(&stores, 0, Some(v0), 1, 1);
        let v2 = publish_leaves(&stores, 0, Some(v1), 2, 2);
        assert_eq!(stores.metadata(0, v0).unwrap().map(|m| m.blue_count), Some(1));
        assert_eq!(stores.metadata(0, v1).unwrap().map(|m| m.blue_count), Some(2));
        assert_eq!(stores.metadata(0, v2).unwrap().map(|m| m.blue_count), Some(3));
    }

    /// Unknown versions read as errors, never as empty state: `minimum_score`,
    /// `scores` and `qualifies` answer `DataInconsistency` for an unpublished version.
    #[test]
    fn unknown_version_reads_error() {
        let (_lt, db) = create_temp_db!(ConnBuilder::default().with_files_limit(10));
        let stores = facade(db, 10, 10, 0);
        let v0 = publish_leaves(&stores, 0, None, 1, 1);
        let error = stores.minimum_score(0, v0 + 1).unwrap_err();
        assert!(matches!(error, StoreError::DataInconsistency(ref message) if message.contains("unknown umc version")));
        let error = stores.scores(0, v0 + 1).unwrap_err();
        assert!(matches!(error, StoreError::DataInconsistency(ref message) if message.contains("unknown umc version")));
        let error = stores.qualifies(0, v0 + 1, 0).unwrap_err();
        assert!(matches!(error, StoreError::DataInconsistency(ref message) if message.contains("unknown umc version")));
        // A published version still reads normally next to the error path.
        assert_eq!(stores.scores(0, v0).unwrap(), leaf_scores(&[(1, 0)]));
    }

    /// The open builder's working buffer never enters the store: a buffer far
    /// larger than the cache capacity survives cache churn and publishes whole.
    #[test]
    fn eviction_never_touches_open_buffer() {
        let (_lt, db) = create_temp_db!(ConnBuilder::default().with_files_limit(10));
        let stores = facade(db, 3, 3, 0);
        // Churn the caches with earlier publishes.
        let mut anchor = None;
        for value in 0..4u64 {
            anchor = Some(publish_leaves(&stores, 0, anchor, value, value));
        }
        let version = {
            let mut b = begin_fresh(&stores, 0, anchor);
            for value in 100..112u64 {
                b.append_leaf(value);
            }
            b.range_add(0, 16, 7);
            b.publish().unwrap()
        };
        let mut expected: Vec<LeafScore<u64, i64>> = (0..4u64).map(|value| LeafScore { value, score: 7 }).collect();
        expected.extend((100..112u64).map(|value| LeafScore { value, score: 7 }));
        assert_eq!(stores.scores(0, version).unwrap(), expected);
    }

    /// Root and near-root records evicted by later publishes never corrupt
    /// reads: a record answers by its exact version at every level, a full
    /// cache clear serves identical answers from the DB alone, and a builder
    /// anchored at an evicted branch continues correctly.
    #[test]
    fn root_record_eviction_db_fallback() {
        let (_lt, db) = create_temp_db!(ConnBuilder::default().with_files_limit(10));
        let stores = facade(db, 3, 2, 0);
        // v0: six leaves under a height-3 root (eleven records, over capacity).
        let v0 = publish_leaves(&stores, 0, None, 0, 5);
        // v1: two more leaves plus a root-wide addition; its inserts evict every v0 record.
        let v1 = {
            let mut b = begin_fresh(&stores, 0, Some(v0));
            b.append_leaf(6);
            b.append_leaf(7);
            b.range_add(0, 8, 5);
            b.publish().unwrap()
        };
        // v2: root growth to height 4, two more leaves, another root-wide addition.
        let v2 = {
            let mut b = begin_fresh(&stores, 0, Some(v1));
            b.append_leaf(8);
            b.append_leaf(9);
            b.range_add(0, 10, 3);
            b.publish().unwrap()
        };
        let v0_scores = leaf_scores(&[(0, 0), (1, 0), (2, 0), (3, 0), (4, 0), (5, 0)]);
        let v1_scores = leaf_scores(&[(0, 5), (1, 5), (2, 5), (3, 5), (4, 5), (5, 5), (6, 5), (7, 5)]);
        let v2_scores = leaf_scores(&[(0, 8), (1, 8), (2, 8), (3, 8), (4, 8), (5, 8), (6, 8), (7, 8), (8, 3), (9, 3)]);
        assert_eq!(stores.scores(0, v0).unwrap(), v0_scores);
        assert_eq!(stores.scores(0, v1).unwrap(), v1_scores);
        assert_eq!(stores.scores(0, v2).unwrap(), v2_scores);
        assert_eq!(stores.minimum_score(0, v2).unwrap(), Some(3));
        // Records at three heights, each written by its own version: the v2 growth
        // root, the subtree last rewritten by v1's inserts, and a v0 pair. Each
        // answers by its exact version and reads as absent under another.
        assert!(stores.get_node(0, NodeRef { version: v2, h: 4, j: 0 }).unwrap().is_some());
        assert!(stores.get_node(0, NodeRef { version: v1, h: 2, j: 1 }).unwrap().is_some());
        assert!(stores.get_node(0, NodeRef { version: v0, h: 1, j: 1 }).unwrap().is_some());
        assert!(stores.get_node(0, NodeRef { version: v0, h: 4, j: 0 }).unwrap().is_none());
        // Clear both caches entirely: every answer must come from the DB alone.
        {
            let mut caches = stores.caches.lock();
            caches.nodes.remove_versions(|_| true);
            caches.versions.remove_versions(|_| true);
            assert_eq!((caches.nodes.len(), caches.versions.len()), (0, 0));
        }
        assert_eq!(stores.scores(0, v0).unwrap(), v0_scores);
        assert_eq!(stores.scores(0, v1).unwrap(), v1_scores);
        assert_eq!(stores.scores(0, v2).unwrap(), v2_scores);
        assert_eq!(stores.minimum_score(0, v2).unwrap(), Some(3));
        assert!(stores.get_node(0, NodeRef { version: v1, h: 2, j: 1 }).unwrap().is_some(), "an exact read after the clear");
        // A builder anchored at the evicted v1 branch (not the newest v2) continues correctly.
        let v3 = {
            let mut b = begin_fresh(&stores, 0, Some(v1));
            b.append_leaf(10);
            b.range_add(0, 9, 1);
            b.publish().unwrap()
        };
        let mut v3_scores = leaf_scores(&[(0, 6), (1, 6), (2, 6), (3, 6), (4, 6), (5, 6), (6, 6), (7, 6)]);
        v3_scores.extend(leaf_scores(&[(10, 1)]));
        assert_eq!(stores.scores(0, v3).unwrap(), v3_scores);
        // The sibling branch v2 is untouched by the v3 publication.
        assert_eq!(stores.scores(0, v2).unwrap(), v2_scores);
    }

    /// A builder whose anchor records are fully evicted (both caches cleared
    /// between publishes, the strongest possible mid-open eviction) descends
    /// through anchor records via DB fallback and matches an exact memory
    /// oracle fed the same ops.
    #[test]
    fn cleared_caches_anchor_builder_descends_via_db() {
        /// Eight leaves plus a root-wide lazy addition, published from scratch.
        fn build_v0<St: UmcTreeStore<u64, i64>>(store: &St, k: KType) -> u64 {
            let mut b = begin_fresh(store, k, None);
            for value in 0..8u64 {
                b.append_leaf(value);
            }
            b.range_add(0, 8, 3);
            b.publish().unwrap()
        }
        /// An append through the evicted anchor, a range addition and hole repair.
        fn build_v1<St: UmcTreeStore<u64, i64>>(store: &St, k: KType, anchor: Option<u64>) -> u64 {
            let mut b = begin_fresh(store, k, anchor);
            b.append_leaf(8);
            b.range_add(0, 9, 2);
            b.correct_holes(&[0, 3], 1);
            b.publish().unwrap()
        }
        let (_lt, db) = create_temp_db!(ConnBuilder::default().with_files_limit(10));
        let stores = facade(db, 4, 2, 0);
        let oracle = MemoryUmcTreeStore::<u64, i64>::new();
        let v0 = build_v0(&stores, 0);
        let o0 = build_v0(&oracle, 0);
        assert_eq!(v0, o0);
        // Evict everything the builder is about to lazily load, metadata included.
        {
            let mut caches = stores.caches.lock();
            caches.nodes.remove_versions(|_| true);
            caches.versions.remove_versions(|_| true);
            assert_eq!((caches.nodes.len(), caches.versions.len()), (0, 0));
        }
        let v1 = build_v1(&stores, 0, Some(v0));
        let o1 = build_v1(&oracle, 0, Some(o0));
        assert_eq!(v1, o1);
        assert_eq!(stores.scores(0, v1).unwrap(), oracle.scores(0, o1).unwrap());
        assert_eq!(stores.minimum_score(0, v1).unwrap(), oracle.minimum_score(0, o1).unwrap());
        assert_eq!(stores.scores(0, v0).unwrap(), oracle.scores(0, o0).unwrap());
        let metadata = stores.metadata(0, v1).unwrap().unwrap();
        let oracle_metadata = oracle.metadata(0, o1).unwrap().unwrap();
        assert_eq!((metadata.blue_count, metadata.root_height), (oracle_metadata.blue_count, oracle_metadata.root_height));
        assert!(stores.metadata(0, v1).unwrap().is_some());
    }

    /// Hot publishing on one k evicts a cold k's records and metadata
    /// globally; the cold k's reads fall back to the DB and its later
    /// continuation sees only its own history.
    #[test]
    fn cross_k_eviction_keeps_cold_k_correct() {
        let (_lt, db) = create_temp_db!(ConnBuilder::default().with_files_limit(10));
        let stores = facade(db, 2, 1, 0);
        // k1 publishes first and then goes cold.
        let w0 = {
            let mut b = begin_fresh(&stores, 1, None);
            b.append_leaf(20);
            b.append_leaf(21);
            b.range_add(0, 2, 4);
            b.publish().unwrap()
        };
        // k0 churns: six publishes, each writing enough records to evict k1's.
        let mut anchor = None;
        let mut hot_last = None;
        for step in 0..6u64 {
            let version = {
                let mut b = begin_fresh(&stores, 0, anchor);
                b.append_leaf(100 + step);
                b.range_add(0, 1 + step, 1);
                b.publish().unwrap()
            };
            anchor = Some(version);
            hot_last = Some(version);
        }
        // k1's records and metadata are long evicted; reads still work.
        assert_eq!(stores.scores(1, w0).unwrap(), leaf_scores(&[(20, 4), (21, 4)]));
        assert_eq!(stores.minimum_score(1, w0).unwrap(), Some(4));
        assert!(stores.get_node(1, NodeRef { version: w0, h: 0, j: 0 }).unwrap().is_some(), "k1's leaf reads back");
        // k1 continues from its own anchor; k0 is unaffected.
        let w1 = publish_leaves(&stores, 1, Some(w0), 22, 22);
        assert_eq!(stores.scores(1, w1).unwrap(), leaf_scores(&[(20, 4), (21, 4), (22, 0)]));
        assert_eq!(stores.scores(1, w0).unwrap(), leaf_scores(&[(20, 4), (21, 4)]));
        assert!(stores.metadata(1, w1).unwrap().is_some(), "k1's extended state reads back");
        assert!(hot_last.is_some_and(|v| stores.metadata(0, v).unwrap().is_some()), "k0's newest state reads back");
        assert_eq!(
            stores.scores(0, hot_last.unwrap()).unwrap(),
            leaf_scores(&[(100, 6), (101, 5), (102, 4), (103, 3), (104, 2), (105, 1)])
        );
    }

    /// Deterministic randomized op sequences (append, range addition, hole
    /// repair, anchor-chained publishes, each cycle pre-registering its anchor
    /// key and publishing under it) through a tiny-cache facade must match an
    /// unbounded memory oracle exactly after every publish, and every key
    /// must keep resolving through anchor-cache evictions and database
    /// fallbacks alike.
    #[test]
    fn randomized_ops_match_unbounded_oracle() {
        /// Xorshift64 state; a fixed seed keeps failures reproducible.
        struct Rng(u64);
        impl Rng {
            /// Next raw u64.
            fn next(&mut self) -> u64 {
                let mut x = self.0;
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                self.0 = x;
                x
            }
            /// Uniform value in 0..n (n must be positive).
            fn below(&mut self, n: u64) -> u64 {
                self.next() % n
            }
        }
        let (_lt, db) = create_temp_db!(ConnBuilder::default().with_files_limit(10));
        let stores = facade(db, 5, 2, 4);
        let oracle = MemoryUmcTreeStore::<u64, i64>::new();
        let mut rng = Rng(0x5EED_CAFE_F00D_1234);
        let mut anchor = None;
        let mut next_value = 0u64;
        let mut registered = Vec::new();
        for cycle in 0..60 {
            let key = anchor_key(AnchorInput { root: 1, pov: cycle, k: 2 });
            let publishes_at = stores.register_version(key.clone()).unwrap();
            let oracle_publishes_at = oracle.register_version(key.clone()).unwrap();
            assert_eq!(publishes_at, oracle_publishes_at, "both stores registered the same id");
            let (version, oracle_version) = {
                let mut b = stores.begin(2, OpenTree { extends: anchor, publishes_at }, never);
                let mut oracle_builder = oracle.begin(2, OpenTree { extends: anchor, publishes_at: oracle_publishes_at }, never);
                for _op in 0..(1 + rng.below(6)) {
                    let leaves = b.blue_count();
                    match rng.below(4) {
                        0 | 3 => {
                            b.append_leaf(next_value);
                            oracle_builder.append_leaf(next_value);
                            next_value += 1;
                        }
                        1 if leaves > 0 => {
                            let a = rng.below(leaves + 1);
                            let span = rng.below(leaves + 1 - a);
                            let delta = (rng.below(11) as i64) - 5;
                            b.range_add(a, a + span, delta);
                            oracle_builder.range_add(a, a + span, delta);
                        }
                        2 if leaves > 0 => {
                            let count = rng.below(4);
                            let mut holes: Vec<u64> = (0..count).map(|_| rng.below(leaves)).collect();
                            holes.sort_unstable();
                            holes.dedup();
                            let delta = (rng.below(7) as i64) - 3;
                            b.correct_holes(&holes, delta);
                            oracle_builder.correct_holes(&holes, delta);
                        }
                        _ => {}
                    }
                }
                (b.publish().unwrap(), oracle_builder.publish().unwrap())
            };
            assert_eq!(version, oracle_version);
            anchor = Some(version);
            assert_eq!(stores.resolve_anchor(&key).unwrap(), Some(version), "facade registered version {version}");
            assert_eq!(oracle.resolve_anchor(&key).unwrap(), Some(version), "oracle registered version {version}");
            registered.push((key, version));
            assert_eq!(
                stores.scores(2, version).unwrap(),
                oracle.scores(2, oracle_version).unwrap(),
                "scores after version {version}"
            );
            assert_eq!(
                stores.minimum_score(2, version).unwrap(),
                oracle.minimum_score(2, oracle_version).unwrap(),
                "minimum after version {version}"
            );
            let metadata = stores.metadata(2, version).unwrap().unwrap();
            let oracle_metadata = oracle.metadata(2, oracle_version).unwrap().unwrap();
            assert_eq!(
                (metadata.blue_count, metadata.root_height, metadata.root_version),
                (oracle_metadata.blue_count, oracle_metadata.root_height, oracle_metadata.root_version),
                "metadata after version {version}"
            );
        }
        for (cycle, (key, version)) in registered.iter().enumerate() {
            assert_eq!(stores.resolve_anchor(key).unwrap(), Some(*version), "facade anchor of cycle {cycle}");
            assert_eq!(oracle.resolve_anchor(key).unwrap(), Some(*version), "oracle anchor of cycle {cycle}");
        }
    }

    /// A tiny anchor capacity makes the facade cache evict an entry. Every key
    /// still resolves, the evicted one from the DB and back into the cache, a
    /// builder opened on a registered state continues it, and registering a key
    /// that is not cached is rejected by the stored entry, with nothing written.
    #[test]
    fn anchor_cache_write_through_then_db_fallback() {
        let (_lt, db) = create_temp_db!(ConnBuilder::default().with_files_limit(10));
        let stores = facade(db, 100, 100, 2);
        let keys = [
            anchor_key(AnchorInput { root: 1, pov: 1, k: 0 }),
            anchor_key(AnchorInput { root: 1, pov: 2, k: 0 }),
            anchor_key(AnchorInput { root: 1, pov: 3, k: 0 }),
        ];
        let mut versions = Vec::new();
        for key in &keys {
            versions.push(register(&stores, 0, key.clone()).unwrap());
        }
        assert_eq!(
            keys.iter().filter(|key| stores.db.anchors.is_cached(key)).count(),
            2,
            "published anchors enter the cache, which never exceeds its capacity"
        );
        for (key, &version) in keys.iter().zip(&versions) {
            assert_eq!(stores.resolve_anchor(key).unwrap(), Some(version));
        }
        let (evicted, &evicted_version) = keys.iter().zip(&versions).find(|(key, _)| !stores.db.anchors.is_cached(key)).unwrap();
        assert_eq!(stores.resolve_anchor(evicted).unwrap(), Some(evicted_version), "served by the DB");
        assert!(stores.db.anchors.is_cached(evicted), "a read refills the cache");

        let resumed = stores.resolve_anchor(&keys[0]).unwrap().unwrap();
        let continued = publish_leaves(&stores, 0, Some(resumed), 10, 10);
        assert_eq!(stores.scores(0, continued).unwrap(), leaf_scores(&[(0, 0), (10, 0)]));

        let (uncached, &uncached_version) = keys.iter().zip(&versions).find(|(key, _)| !stores.db.anchors.is_cached(key)).unwrap();
        let error = register(&stores, 0, uncached.clone()).unwrap_err();
        assert!(matches!(error, StoreError::KeyAlreadyExists(_)));
        assert_eq!(stores.resolve_anchor(uncached).unwrap(), Some(uncached_version));
        assert!(stores.metadata(0, continued).unwrap().is_some(), "a rejected publish exposes no version");
    }

    /// Anchors published through a facade survive its restart: a fresh facade
    /// over the same database resolves the key and continues the registered
    /// state exactly like an in-memory oracle.
    #[test]
    fn anchors_survive_restart() {
        /// Publish, in partition 2, state `version` extended by one leaf of value `3`
        /// and a range addition of `1` over both leaves; returns the new version.
        fn extend(store: &impl UmcTreeStore<u64, i64>, version: u64) -> u64 {
            let mut b = begin_fresh(store, 2, Some(version));
            b.append_leaf(3);
            b.range_add(0, 1, 1);
            b.publish().unwrap()
        }
        let (lt, db) = create_temp_db!(ConnBuilder::default().with_files_limit(10));
        let key = anchor_key(AnchorInput { root: 7, pov: 9, k: 2 });
        let oracle = MemoryUmcTreeStore::<u64, i64>::new();
        let first = facade(db.clone(), 1, 1, 1);
        let published = register(&first, 2, key.clone()).unwrap();
        let oracle_published = register(&oracle, 2, key.clone()).unwrap();
        assert_eq!(published, oracle_published);
        drop(first);

        let restarted = facade(db, 1, 1, 1);
        assert_eq!(restarted.resolve_anchor(&key).unwrap(), Some(published));
        let extended = extend(&restarted, published);
        let oracle_extended = extend(&oracle, oracle_published);
        assert_eq!(restarted.scores(2, extended).unwrap(), oracle.scores(2, oracle_extended).unwrap());
        drop(restarted);
        drop(lt);
    }

    /// A registered-but-never-published id is durable on its own: a fresh
    /// facade over the same database resolves it, and later reservations
    /// continue past it.
    #[test]
    fn registration_survives_restart_without_publish() {
        let (lt, db) = create_temp_db!(ConnBuilder::default().with_files_limit(10));
        let registered = anchor_key(AnchorInput { root: 7, pov: 8, k: 2 });
        let unpublished = anchor_key(AnchorInput { root: 7, pov: 9, k: 2 });
        let id = facade(db.clone(), 1, 1, 1).register_version(registered.clone()).unwrap();
        let next = facade(db.clone(), 1, 1, 1).register_version(unpublished.clone()).unwrap();
        assert_eq!(next, id + 1, "reservations continue past the unpublished one");

        let fresh = facade(db, 1, 1, 0);
        assert_eq!(fresh.resolve_anchor(&registered).unwrap(), Some(id));
        assert_eq!(fresh.resolve_anchor(&unpublished).unwrap(), Some(next));
        let error = fresh.minimum_score(2, id).unwrap_err();
        assert!(
            matches!(error, StoreError::DataInconsistency(ref message) if message.contains("unknown umc version")),
            "the registered id has no published state: {error:?}"
        );
        drop(fresh);
        drop(lt);
    }

    /// A late publish of an older registered id is not retained by caches full
    /// of higher versions, and the facade still serves every read of it from
    /// the database.
    #[test]
    fn late_publish_of_an_older_id_reads_from_the_database() {
        let (_lt, db) = create_temp_db!(ConnBuilder::default().with_files_limit(10));
        let stores = facade(db, 2, 1, 4);
        // Burn ids 0 through 4 so the registered ids sit clearly above the cache floor.
        for pov in 3..8u64 {
            stores.register_version(anchor_key(AnchorInput { root: 1, pov, k: 0 })).unwrap();
        }
        let older = anchor_key(AnchorInput { root: 1, pov: 1, k: 0 });
        let middle = anchor_key(AnchorInput { root: 1, pov: 2, k: 0 });
        let newer = anchor_key(AnchorInput { root: 1, pov: 9, k: 0 });
        let old_id = stores.register_version(older.clone()).unwrap();
        let mid_id = stores.register_version(middle).unwrap();
        let new_id = stores.register_version(newer).unwrap();
        assert!(old_id < mid_id && mid_id < new_id);

        let publish_leaf = |publishes_at: u64, leaf: u64| {
            let mut b = stores.begin(0, OpenTree { extends: None, publishes_at }, never);
            b.append_leaf(leaf);
            b.publish().unwrap()
        };
        // Newest first, so both caches fill with higher versions.
        assert_eq!(publish_leaf(new_id, 30), new_id);
        assert_eq!(publish_leaf(mid_id, 20), mid_id);
        assert_eq!(publish_leaf(old_id, 10), old_id);

        // The older publish dropped out at once: the caches keep the highest versions.
        assert!(
            stores.caches.lock().nodes.get(&NodeKey::new(stores.db.node_prefix, old_id, 0, 0, 0)).is_none(),
            "not in the node cache"
        );
        assert!(
            stores.caches.lock().versions.get(&VersionKey::new(stores.db.version_prefix, old_id, 0)).is_none(),
            "not in the metadata cache"
        );
        assert!(
            stores.caches.lock().nodes.get(&NodeKey::new(stores.db.node_prefix, mid_id, 0, 0, 0)).is_some(),
            "the newer publish is cached"
        );

        // Every read of the older state is still served, through the DB fallback.
        assert_eq!(stores.resolve_anchor(&older).unwrap(), Some(old_id));
        assert_eq!(stores.scores(0, old_id).unwrap(), leaf_scores(&[(10, 0)]));
        assert_eq!(stores.minimum_score(0, old_id).unwrap(), Some(0));
        assert_eq!(stores.scores(0, new_id).unwrap(), leaf_scores(&[(30, 0)]));
    }

    /// Forgetting nothing clears nothing: the caches keep what they hold, and
    /// the version map's cache is not emptied.
    #[test]
    fn forget_versions_with_nothing_keeps_the_caches() {
        let (_lt, db) = create_temp_db!(ConnBuilder::default().with_files_limit(10));
        let stores = facade(db, 100, 100, 4);
        let v0 = publish_leaves(&stores, 0, None, 0, 0);
        let key = anchor_key(AnchorInput { root: 1, pov: 1, k: 0 });
        stores.register_version(key.clone()).unwrap();

        stores.forget_versions([]);

        assert!(stores.caches.lock().nodes.get(&NodeKey::new(stores.db.node_prefix, v0, 0, 0, 0)).is_some(), "the node cache stands");
        assert!(
            stores.caches.lock().versions.get(&VersionKey::new(stores.db.version_prefix, v0, 0)).is_some(),
            "the metadata cache stands"
        );
        assert!(stores.db.anchors.is_cached(&key), "the version map's cache stands");
    }

    /// `forget_versions` drops the pruned versions from both facade caches:
    /// until it runs the dead version's record still answers from the cache,
    /// afterwards it reads as absent instead of stale, and the survivor keeps
    /// answering.
    #[test]
    fn forget_versions_clears_the_caches() {
        let (_lt, db) = create_temp_db!(ConnBuilder::default().with_files_limit(10));
        let stores = facade(db.clone(), 100, 100, 0);
        let v0 = publish_leaves(&stores, 0, None, 0, 0);
        let v1 = publish_leaves(&stores, 0, Some(v0), 1, 1);
        // Warm the caches: point reads of both versions' own records.
        assert!(stores.get_node(0, NodeRef { version: v0, h: 0, j: 0 }).unwrap().is_some());
        assert!(stores.get_node(0, NodeRef { version: v1, h: 0, j: 1 }).unwrap().is_some());
        {
            let caches = stores.caches.lock();
            assert!(caches.nodes.get(&NodeKey::new(stores.db.node_prefix, v0, 0, 0, 0)).is_some(), "v0's record is cached");
            assert!(caches.versions.get(&VersionKey::new(stores.db.version_prefix, v0, 0)).is_some(), "v0's metadata is cached");
        }

        let pruned = [PrunedRegistration { key: anchor_key(AnchorInput { root: 1, pov: 1, k: 0 }), version: v0 }];
        let mut batch = WriteBatch::default();
        stores.prune_versions_into(&mut BatchDbWriter::new(&mut batch), &pruned).unwrap();
        db.write(batch).unwrap();
        assert!(
            stores.get_node(0, NodeRef { version: v0, h: 0, j: 0 }).unwrap().is_some(),
            "the dead record still answers from the cache until forget_versions"
        );

        stores.forget_versions([v0]);
        assert_eq!(
            stores.get_node(0, NodeRef { version: v0, h: 0, j: 0 }).unwrap(),
            None,
            "the dead version reads as absent, not stale"
        );
        assert!(stores.get_node(0, NodeRef { version: v1, h: 0, j: 1 }).unwrap().is_some(), "the survivor answers");
        assert!(stores.metadata(0, v1).unwrap().is_some(), "the survivor's metadata answers");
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

    /// One published state's full read answer: leaf scores, root minimum and
    /// qualification at a fixed deficit.
    type StateSnapshot = (Vec<LeafScore<u64, i64>>, Option<i64>, bool);

    fn read_state(tree: &Facade, k: KType, id: u64) -> StateSnapshot {
        (tree.scores(k, id).unwrap(), tree.minimum_score(k, id).unwrap(), tree.qualifies(k, id, 0).unwrap())
    }

    /// The whole-root prune reclaims every namespace a conflict touched: one
    /// batch carries the rooted delete and the tree reclaim, one commit makes
    /// them durable, then the caches are forgotten. Afterwards the coloring and registration
    /// namespaces hold the survivor root's entries only, the pruned ids keep
    /// no markers and no tree keys, the survivor's states answer exactly as
    /// before the prune, no cache serves a pruned record again, and a
    /// re-registered key takes a fresh id whose state reads back clean.
    #[test]
    fn pruned_conflict_reclaims_every_namespace() {
        let (_lt, db) = create_temp_db!(ConnBuilder::default().with_files_limit(10));
        let anchors = VersionMap::new(db.clone(), VersionNamespaces::CONFLICT_ZONES, 4);
        let coloring = Arc::new(DbConflictZoneColoringStore::new(db.clone(), CachePolicy::Count(16), anchors.clone()));
        let tree = Arc::new(Facade::new(db.clone(), anchors, Capacities { nodes: 100, metadata: 100 }));
        let k = 2;
        // Register `key`'s coloring and publish a chained state under the id
        // the registration allocated, exactly as a committed insert does.
        let register_state = |key: ConflictZoneColoringKey, extends: Option<u64>, first: u64, last: u64| -> u64 {
            let version = coloring.allocate_version().unwrap();
            let data = Arc::new(ColoringData::new_with_selected_anchor(key.pov_hash, k));
            coloring.insert(key.clone(), data, version).unwrap();
            let mut b = tree.begin(k, OpenTree { extends, publishes_at: version.get() }, never);
            for value in first..=last {
                b.append_leaf(value);
            }
            b.publish().unwrap()
        };

        // Root a carries three chained states, root b (same k) two. Every
        // publish takes the next id, so all their records sit in the caches.
        let keys_a = [
            anchor_key(AnchorInput { root: 0xAAAA, pov: 1, k }),
            anchor_key(AnchorInput { root: 0xAAAA, pov: 2, k }),
            anchor_key(AnchorInput { root: 0xAAAA, pov: 3, k }),
        ];
        let keys_b = [anchor_key(AnchorInput { root: 0xBBBB, pov: 4, k }), anchor_key(AnchorInput { root: 0xBBBB, pov: 5, k })];
        let s1 = register_state(keys_a[0].clone(), None, 1, 2);
        let s2 = register_state(keys_a[1].clone(), Some(s1), 3, 4);
        let s3 = register_state(keys_a[2].clone(), Some(s2), 5, 6);
        let x1 = register_state(keys_b[0].clone(), None, 10, 11);
        let x2 = register_state(keys_b[1].clone(), Some(x1), 12, 13);

        // Warm every cache: registrations, node records and metadata.
        for id in [s1, s2, s3, x1, x2] {
            assert!(!tree.scores(k, id).unwrap().is_empty());
            assert!(tree.metadata(k, id).unwrap().is_some());
        }
        for key in keys_a.iter().chain(&keys_b) {
            assert!(tree.resolve_anchor(key).unwrap().is_some());
        }
        assert!(
            tree.get_node(k, NodeRef { version: s3, h: 0, j: 4 }).unwrap().is_some(),
            "a leaf record only root a's latest state has"
        );
        let survivor_before: Vec<StateSnapshot> = [x1, x2].iter().map(|&id| read_state(&tree, k, id)).collect();

        // One batch, one commit, then the caches are forgotten.
        let mut batch = WriteBatch::default();
        let (registrations, _) =
            coloring.delete_rooted_range(&mut BatchDbWriter::new(&mut batch), Hash::from_u64_word(0xAAAA)).unwrap();
        tree.prune_versions_into(&mut BatchDbWriter::new(&mut batch), &registrations).unwrap();
        db.write(batch).unwrap();
        coloring.forget_rooted(&registrations);
        tree.forget_versions(registrations.iter().map(|registration| registration.version));

        let dead: HashSet<u64> = [s1, s2, s3].into();
        assert_eq!(
            registrations.iter().map(|registration| registration.version).collect::<HashSet<_>>(),
            dead,
            "every root a registration is pruned at its id"
        );

        // The coloring and registration namespaces hold root b's entries only.
        assert_eq!(count_prefixed(&db, &[u8::from(DatabaseStorePrefixes::DagKnight)]), keys_b.len(), "namespace 80");
        assert_eq!(
            count_prefixed(&db, &[u8::from(DatabaseStorePrefixes::DagKnightConflictZoneVersions)]),
            keys_b.len(),
            "namespace 85"
        );

        // The pruned ids keep no markers; root b's keep theirs.
        let marker_of = |id: u64| {
            let mut marker = vec![u8::from(DatabaseStorePrefixes::DagKnightConflictZoneCounter)];
            marker.extend_from_slice(&id.to_be_bytes());
            marker
        };
        for id in [s1, s2, s3] {
            assert_eq!(db.get(marker_of(id)).unwrap(), None, "marker of pruned id {id}");
        }
        for id in [x1, x2] {
            assert!(db.get(marker_of(id)).unwrap().is_some_and(|value| value.is_empty()), "marker of surviving id {id}");
        }

        // No tree key of a pruned id remains: node and metadata keys both carry
        // the version right after the prefix byte, so each namespace decodes
        // to exactly root b's published ids.
        let alive: HashSet<u64> = [x1, x2].into();
        for prefix in [DatabaseStorePrefixes::DagKnightUmcNodes, DatabaseStorePrefixes::DagKnightUmcVersions] {
            let prefix = u8::from(prefix);
            let mut seen = HashSet::new();
            let mut iter = db.raw_iterator();
            iter.seek([prefix]);
            while iter.valid() {
                let Some(key) = iter.key() else { break };
                if !key.starts_with(&[prefix]) {
                    break;
                }
                seen.insert(u64::from_be_bytes(key[1..9].try_into().unwrap()));
                iter.next();
            }
            iter.status().unwrap();
            assert_eq!(seen, alive, "namespace {prefix} holds exactly root b's published ids");
        }

        // Root b's states answer exactly as before the prune.
        for (i, &id) in [x1, x2].iter().enumerate() {
            assert_eq!(&read_state(&tree, k, id), &survivor_before[i], "state of surviving id {id}");
        }

        // The caches are honest: no pruned key or record is served again.
        for key in &keys_a {
            assert_eq!(tree.resolve_anchor(key).unwrap(), None, "a pruned key resolves to nothing");
        }
        for (key, id) in keys_b.iter().zip([x1, x2]) {
            assert_eq!(tree.resolve_anchor(key).unwrap(), Some(id), "a surviving key still resolves");
        }
        assert_eq!(tree.get_node(k, NodeRef { version: s3, h: 0, j: 4 }).unwrap(), None, "root a's own coordinate serves nothing");
        assert!(tree.get_node(k, NodeRef { version: x1, h: 0, j: 0 }).unwrap().is_some(), "the survivor's leaf answers");

        // A re-registration takes a fresh id, and a state published there
        // reads back clean.
        let fresh = tree.register_version(keys_a[0].clone()).unwrap();
        assert!(fresh > x2, "the re-registration takes a new id");
        let mut b = tree.begin(k, OpenTree { extends: None, publishes_at: fresh }, never);
        b.append_leaf(21);
        b.append_leaf(22);
        assert_eq!(b.publish().unwrap(), fresh);
        assert_eq!(tree.scores(k, fresh).unwrap(), leaf_scores(&[(21, 0), (22, 0)]));
        assert_eq!(tree.minimum_score(k, fresh).unwrap(), Some(0));
    }

    /// A registered id is durable with its registration, before any publish: the speculative publish then adds the state, the subgroup row and the existence key in one batch, so a crash between the two leaves a key that resolves with no state behind it.
    #[test]
    fn a_registered_id_is_durable_with_its_registration() {
        let (_lt, db) = create_temp_db!(ConnBuilder::default().with_files_limit(10));
        let stores = facade(db.clone(), 100, 100, 0);
        let root = Hash::from_u64_word(11);
        let key = SpeculativeKey::new(root, 0, Hash::from_u64_word(22));
        let fresh_map = || VersionMap::<ConflictZoneColoringKey>::new(db.clone(), VersionNamespaces::CONFLICT_ZONES, 0);
        let index = prefixed(u8::from(DatabaseStorePrefixes::DagKnightUmcSpeculativeIndex), root.as_slice());
        let marker = |id: u64| prefixed(u8::from(DatabaseStorePrefixes::DagKnightConflictZoneCounter), &id.to_be_bytes());

        // The registration without its publish: the crash window.
        let id = stores.register_version(anchor_key(AnchorInput { root: 11, pov: 33, k: 0 })).unwrap();
        assert!(db.get(marker(id)).unwrap().is_some(), "the id is durable with its registration");
        assert_eq!(fresh_map().reserve().unwrap().get(), id + 1, "a fresh map moves past the id");
        assert_eq!(count_prefixed(&db, &index), 0, "no existence key before the publish");
        assert!(stores.speculative_entry(&key).unwrap().is_none(), "no subgroup row before the publish");
        assert!(stores.metadata(0, id).unwrap().is_none(), "the registration published no state");

        stores
            .publish_speculative(0, leaf_state(id, 3), &key, &SpeculativeEntry { id, sp: Hash::from_u64_word(44), events: vec![] }, id)
            .unwrap();

        assert_eq!(count_prefixed(&db, &index), 1, "the existence key committed with the publish");
        assert!(stores.speculative_entry(&key).unwrap().is_some(), "the subgroup row committed with the publish");
        assert_eq!(stores.scores(0, id).unwrap(), leaf_scores(&[(3, 0)]), "the state committed with the publish");
    }

    /// A registration that began before the winner's committed and lands after it keeps the id already standing: the key's entry never moves to the latecomer's still-unpublished id, so the losing vote's fallback resolves the winner's published state and its qualification answers.
    #[test]
    fn a_late_twin_registration_keeps_the_losing_vote_on_the_winner() {
        let (_lt, db) = create_temp_db!(ConnBuilder::default().with_files_limit(10));
        let stores = facade(db, 100, 100, 0);
        let key = anchor_key(AnchorInput { root: 11, pov: 33, k: 0 });
        let subgroup_key = SpeculativeKey::new(Hash::from_u64_word(11), 0, Hash::from_u64_word(22));

        // The winner's registration and publish, at the id the losing vote shares.
        let shared = stores.register_version(key.clone()).unwrap();
        stores
            .publish_speculative(
                0,
                leaf_state(shared, 3),
                &subgroup_key,
                &SpeculativeEntry { id: shared, sp: Hash::from_u64_word(44), events: vec![] },
                shared,
            )
            .unwrap();

        // The late twin: a registration for the same key that read it as a miss before the winner's commit and lands after it.
        stores.register_version(key.clone()).unwrap();

        // The losing vote's fallback reads: the entry's id and its qualification.
        let id = stores.resolve_anchor(&key).unwrap().unwrap();
        assert!(stores.qualifies(0, id, 0).unwrap(), "the winner's state answers the losing vote");
        assert_eq!(id, shared, "the entry keeps the id the publish proved");
    }

    /// The zone prune returns every speculative state under the root, head and superseded states alike, and deletes their records, metadata and markers with the subgroup rows; a state of another zone stays out of the prune.
    #[test]
    fn speculative_states_leave_with_the_zone() {
        let (_lt, db) = create_temp_db!(ConnBuilder::default().with_files_limit(10));
        let stores = facade(db.clone(), 100, 100, 0);
        let root = Hash::from_u64_word(11);
        let key = SpeculativeKey::new(root, 0, Hash::from_u64_word(22));
        let row = prefixed(u8::from(DatabaseStorePrefixes::DagKnightUmcSpeculative), key.as_ref());
        let index = prefixed(u8::from(DatabaseStorePrefixes::DagKnightUmcSpeculativeIndex), root.as_slice());
        let marker = |id: u64| prefixed(u8::from(DatabaseStorePrefixes::DagKnightConflictZoneCounter), &id.to_be_bytes());

        // Two runs for the subgroup: the second replaces the first.
        let mut heads = Vec::new();
        for (pov, value, sp) in [(60u64, 3u64, 33u64), (61, 4, 44)] {
            let id = stores.register_version(anchor_key(AnchorInput { root: 11, pov, k: 0 })).unwrap();
            stores
                .publish_speculative(
                    0,
                    leaf_state(id, value),
                    &key,
                    &SpeculativeEntry { id, sp: Hash::from_u64_word(sp), events: vec![] },
                    id,
                )
                .unwrap();
            heads.push(id);
        }
        assert_eq!(stores.speculative_entry(&key).unwrap().unwrap().id, heads[1], "the second run replaced the subgroup's row");
        // A speculative state of another zone stays out of the prune.
        let other = SpeculativeKey::new(Hash::from_u64_word(99), 0, Hash::from_u64_word(22));
        let other_id = stores.register_version(anchor_key(AnchorInput { root: 99, pov: 70, k: 0 })).unwrap();
        stores
            .publish_speculative(
                0,
                leaf_state(other_id, 9),
                &other,
                &SpeculativeEntry { id: other_id, sp: root, events: vec![] },
                other_id,
            )
            .unwrap();
        assert_eq!(count_prefixed(&db, &index), 2, "one existence key per speculative state of the zone");

        let mut batch = WriteBatch::default();
        let mut pruned = stores.prune_speculative_into(&mut BatchDbWriter::new(&mut batch), root).unwrap();
        assert_eq!(count_prefixed(&db, &index), 2, "nothing is deleted before the batch commits");
        db.write(batch).unwrap();
        stores.forget_versions(pruned.iter().map(|(_, id)| *id));

        pruned.sort_unstable();
        assert_eq!(pruned, vec![(0, heads[0]), (0, heads[1])], "the prune returns the superseded state and the head alike");
        assert_eq!(count_prefixed(&db, &index), 0, "the zone's existence keys are gone");
        assert_eq!(db.get(row).unwrap(), None, "the subgroup row is gone");
        for id in heads {
            assert!(db.get(marker(id)).unwrap().is_none(), "marker of state {id} is gone");
            assert!(stores.metadata(0, id).unwrap().is_none(), "state {id} is gone");
            assert!(
                matches!(stores.scores(0, id).unwrap_err(), StoreError::DataInconsistency(ref message) if message.contains("unknown umc version")),
                "state {id} reads as never published"
            );
        }
        assert!(stores.speculative_entry(&key).unwrap().is_none(), "the subgroup has no speculative state");
        // The other zone's state stands.
        assert!(stores.metadata(0, other_id).unwrap().is_some(), "another zone's speculative state stands");
        assert!(stores.speculative_entry(&other).unwrap().is_some());
    }
}
