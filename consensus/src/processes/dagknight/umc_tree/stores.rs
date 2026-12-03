//! Bounded-memory UMC tree store with transparent DB fallback: the production
//! singleton across all k.
//!
//! A concrete struct (like `SmtStores`) shared as `Arc<UmcTreeStores>`: the db
//! level is safe for concurrent use on its own, and the two bounded caches sit
//! behind one interior lock.
//!
//! # Newest-suffix invariant
//!
//! For every coordinate, the versions retained in each cache are the newest
//! suffix of that coordinate's published history, so a cache hit of
//! [`UmcTreeStores::latest_node`] or `latest_version` is authoritative without
//! consulting the DB. A late publish of an old registered id stays DB-only,
//! and after a restart every record is DB-only until republished; a miss is
//! always answered by the DB's newest-first range scan.
//!
//! The open builder's working buffer never enters the store, so eviction
//! cannot expose a partial state. Anchor entries live in a `VersionMap`
//! shared with the coloring store; a read refills that map's own cache.

use std::collections::HashSet;
use std::sync::Arc;

use kaspa_consensus_core::KType;
use kaspa_database::prelude::{BatchDbWriter, DB, StoreResult, VersionMap};
use kaspa_hashes::Hash;
use parking_lot::Mutex;
use rocksdb::WriteBatch;

use super::api::{PublishedVersion, UmcTreeStore, UmcTreeStoreReader};
use super::builder::{OpenTree, TreeBuilder};
use super::db::DbUmcTreeStore;
use super::keys::{NodeKey, VersionKey};
use super::mem::BoundedCache;
use super::records::{NodeCoord, NodeRecord, NodeRef, Score, ScoreWire, ValueWire, VersionMetadata, VersionedNode};
use super::speculative::{SpeculativeEntry, SpeculativeKey, SpeculativeStore};
use crate::model::stores::conflict_zone_coloring::{ConflictZoneColoringKey, PrunedRegistration};

/// Entry-count capacities of the facade's caches.
#[derive(Clone, Copy, Debug)]
pub struct Capacities {
    /// Maximum cached node records.
    pub nodes: usize,
    /// Maximum cached version-metadata entries.
    pub metadata: usize,
}

/// Bounded-memory UMC tree store with DB fallback: the production singleton across all k.
///
/// Capacities count entries (at the `T = Hash`, `S = SignedWork` instantiation one node entry
/// costs roughly 250 to 350 bytes across both cache indexes).
// TODO(dk): switch to byte budgets if profiling demands it
pub struct UmcTreeStores<T, S> {
    /// DB level answering every cache miss.
    db: DbUmcTreeStore<T, S>,
    /// Both bounded caches under one lock, so a publish's commit and
    /// write-through are atomic against every probe.
    caches: Mutex<Caches<T, S>>,
    /// One row per conflict-zone side: the side's latest speculative vote state.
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

    /// Start a working tree in partition `k` from scratch, or extending the
    /// published state named by `open.extends`, publishing at
    /// `open.publishes_at`; panics on an unknown anchor version. The builder
    /// captures `k` and routes every query through it.
    pub fn begin(&self, k: KType, open: OpenTree) -> TreeBuilder<'_, T, S, Self> {
        TreeBuilder::begin(self, k, open)
    }

    /// The side's latest speculative vote state, or `None` when it has none.
    pub fn speculative_entry(&self, key: &SpeculativeKey) -> StoreResult<Option<SpeculativeEntry<S>>> {
        self.speculative_store.get(key)
    }

    /// Replace the side's speculative entry.
    pub fn put_speculative_entry(&self, key: &SpeculativeKey, entry: &SpeculativeEntry<S>) -> StoreResult<()> {
        self.speculative_store.put(key, entry)
    }

    /// Reserve the next id off the shared image with a durable marker, for a
    /// speculative state no anchor names: reclaimed through the speculative
    /// entry that holds it, never through a registration.
    pub fn allocate_speculative_id(&self) -> StoreResult<u64> {
        self.db.anchors.allocate()
    }

    /// Delete every speculative entry rooted at `root`, plus the records,
    /// metadata and id markers of the publish chains they head, from `batch`;
    /// returns the pruned ids. Nothing becomes durable until the batch commits;
    /// call `forget_speculative` with the returned ids after it committed.
    pub fn prune_speculative_into(&self, batch: &mut WriteBatch, root: Hash) -> StoreResult<Vec<u64>> {
        let pruned = self.speculative_store.delete_rooted_into::<S>(batch, root)?;
        // Walk the publish chains before taking the cache lock: every metadata
        // read along the walk locks the caches itself.
        let chain: Vec<(KType, u64)> =
            pruned.into_iter().flat_map(|(k, entry)| self.speculative_chain(k, entry.id).into_iter().map(move |id| (k, id))).collect();
        // The caches stay locked across the deletes so no publish interleaves
        // its commit and write-through with the reclaim.
        let _caches = self.caches.lock();
        let mut ids = Vec::new();
        for (k, id) in chain {
            self.db.prune_version_into(batch, k, id)?;
            self.db.anchors.delete_marker_into(&mut BatchDbWriter::new(batch), id)?;
            ids.push(id);
        }
        Ok(ids)
    }

    /// The publish chain below `head`: `head` and every state its
    /// `anchor_version` descends through. Ids descend strictly along the
    /// chain, so the walk terminates; it may reach into the zone's committed
    /// states, which the same zone prune deletes anyway.
    fn speculative_chain(&self, k: KType, head: u64) -> Vec<u64> {
        let mut chain = vec![head];
        let mut current = head;
        while let Some(metadata) = self.metadata(k, current).expect("speculative metadata read failed") {
            let Some(next) = metadata.anchor_version else { break };
            chain.push(next);
            current = next;
        }
        chain
    }

    /// Drop the pruned speculative ids from both facade caches. Only valid
    /// after the pruning batch committed: called earlier, a concurrent read
    /// could refill a cache with rows the database still serves.
    pub fn forget_speculative(&self, ids: &[u64]) {
        let dead: HashSet<u64> = ids.iter().copied().collect();
        let mut caches = self.caches.lock();
        caches.nodes.remove_versions(|v| dead.contains(&v));
        caches.versions.remove_versions(|v| dead.contains(&v));
    }

    /// Delete the pruned registrations' records, metadata and index entries from
    /// `batch`. Records are deleted outright, not reference-counted: a record
    /// shared with a surviving state leaves with the pruned version, so prune
    /// only versions no surviving state extends. Call `forget_versions` after
    /// that batch committed.
    pub fn prune_versions_into(&self, batch: &mut WriteBatch, pruned: &[PrunedRegistration]) -> StoreResult<usize> {
        // The deletes are database-only, but the caches stay locked across them
        // so no publish interleaves its commit and write-through with the
        // reclaim.
        let _caches = self.caches.lock();
        self.db.prune_versions_into(batch, pruned)
    }

    /// Drop the pruned versions from both facade caches and clear the shared
    /// anchor map's entry cache. Only valid after the pruning batch committed:
    /// called earlier, a concurrent read could refill a cache with rows the
    /// database still serves.
    pub fn forget_versions(&self, pruned: &[PrunedRegistration]) {
        let dead: HashSet<u64> = pruned.iter().map(|reg| reg.version).collect();
        let mut caches = self.caches.lock();
        caches.nodes.remove_versions(|v| dead.contains(&v));
        caches.versions.remove_versions(|v| dead.contains(&v));
        // The map cache is cleared wholesale rather than per key: it is bounded,
        // over-invalidation is safe, and per-key removal would need to
        // reconstruct key objects the prune scan already discarded.
        self.db.anchors.clear_entry_cache();
    }

    /// Test hook: erases a published state's metadata, leaving its registration
    /// and node records in place, so the id reads exactly like a registration
    /// whose state never published (the crash-hole shape).
    #[cfg(test)]
    pub fn erase_published_state(&self, k: KType, version: u64) -> StoreResult<()> {
        self.caches.lock().versions.remove_versions(|v| v == version);
        self.db.erase_state_metadata(k, version)
    }
}

impl<T: Clone + ValueWire, S: Score + ScoreWire> UmcTreeStoreReader<T, S> for UmcTreeStores<T, S> {
    fn resolve_anchor(&self, anchor: &ConflictZoneColoringKey) -> StoreResult<Option<u64>> {
        self.db.resolve_anchor(anchor)
    }

    fn get_node(&self, k: KType, node: NodeRef) -> StoreResult<Option<NodeRecord<T, S>>> {
        let key = NodeKey::new(self.db.node_prefix, k, node.h, node.j, node.version);
        if let Some(record) = self.caches.lock().nodes.get(&key) {
            return Ok(Some(record.clone()));
        }
        self.db.get_node(k, node)
    }

    fn latest_node(&self, k: KType, coord: NodeCoord) -> StoreResult<Option<VersionedNode<T, S>>> {
        let seek = NodeKey::seek_latest(self.db.node_prefix, k, coord.h, coord.j);
        // Cache hit is authoritative per the newest-suffix invariant.
        if let Some((key, record)) = self.caches.lock().nodes.latest_matching(&seek, NodeKey::COORDINATE_PREFIX_LEN) {
            return Ok(Some(VersionedNode { version: key.version(), record: record.clone() }));
        }
        self.db.latest_node(k, coord)
    }

    fn metadata(&self, k: KType, version: u64) -> StoreResult<Option<VersionMetadata>> {
        let key = VersionKey::new(self.db.version_prefix, k, version);
        if let Some(metadata) = self.caches.lock().versions.get(&key) {
            return Ok(Some(metadata.clone()));
        }
        self.db.metadata(k, version)
    }

    fn latest_version(&self, k: KType) -> StoreResult<Option<u64>> {
        let seek = VersionKey::seek_latest(self.db.version_prefix, k);
        // Cache hit is authoritative per the per-k analogue of the invariant.
        if let Some((key, _)) = self.caches.lock().versions.latest_matching(&seek, VersionKey::K_PREFIX_LEN) {
            return Ok(Some(key.version()));
        }
        self.db.latest_version(k)
    }
}

impl<T: Clone + ValueWire, S: Score + ScoreWire> UmcTreeStore<T, S> for UmcTreeStores<T, S> {
    #[cfg(test)]
    fn register_version(&self, key: ConflictZoneColoringKey) -> StoreResult<u64> {
        self.db.register_version(key)
    }

    #[cfg(test)]
    fn allocate(&self) -> StoreResult<u64> {
        self.db.allocate()
    }

    #[cfg(test)]
    fn reserve_transient_id(&self) -> StoreResult<u64> {
        self.db.anchors.reserve()
    }

    fn publish(&self, k: KType, publish: PublishedVersion<T, S>) -> StoreResult<u64> {
        // One lock across the batch and the write-through: no probe lands
        // between the commit and the matching cache inserts.
        let mut caches = self.caches.lock();
        // DB batch first; a failed batch exposes no new state.
        let version = self.db.commit_publish(k, &publish)?;
        // Write-through inserts; eviction is a pure drop because the DB copy is durable.
        for (coord, record) in publish.records {
            caches.nodes.insert(NodeKey::new(self.db.node_prefix, k, coord.h, coord.j, version), record);
        }
        caches.versions.insert(VersionKey::new(self.db.version_prefix, k, version), publish.metadata);
        Ok(version)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use kaspa_database::create_temp_db;
    use kaspa_database::prelude::{CachePolicy, ConnBuilder, StoreError, VersionNamespaces};
    use kaspa_database::registry::DatabaseStorePrefixes;
    use kaspa_hashes::Hash;

    use super::super::ANCHOR_CACHE_ENTRIES;
    use super::super::builder::Arrival;
    use super::super::mem::MemoryUmcTreeStore;
    use super::super::records::LeafScore;
    use super::super::test_support::{AnchorInput, anchor_key, register};
    use crate::model::stores::conflict_zone_coloring::{ColoringData, ConflictZoneColoringStore, DbConflictZoneColoringStore};

    type Facade = UmcTreeStores<u64, i64>;

    fn leaf_scores(pairs: &[(u64, i64)]) -> Vec<LeafScore<u64, i64>> {
        pairs.iter().map(|&(value, score)| LeafScore { value, score }).collect()
    }

    /// The zone's rooted prune reclaims the speculative publish chain whole:
    /// the sidecar row, the head state and every state its `anchor_version`
    /// descends through leave in one batch, and the entry's wire form
    /// round-trips through the store. Kills the unanchored leak: a speculative
    /// id no registration names must still die with the zone.
    #[test]
    fn speculative_states_leave_with_the_zone() {
        let (_lt, db) = create_temp_db!(ConnBuilder::default().with_files_limit(10));
        let stores = facade(db.clone(), 100, 100, 0);
        let root = Hash::from_u64_word(11);
        let key = SpeculativeKey::new(root, 0, Hash::from_u64_word(22));

        // A two-state chain: the head extends an earlier speculative state.
        let first = stores.allocate_speculative_id().unwrap();
        let mut builder = stores.begin(0, OpenTree { extends: None, publishes_at: first });
        builder.append_leaf(0);
        builder.publish().unwrap();
        let head = stores.allocate_speculative_id().unwrap();
        let mut builder = stores.begin(0, OpenTree { extends: Some(first), publishes_at: head });
        builder.append_leaf(1);
        builder.publish().unwrap();

        let entry = SpeculativeEntry {
            id: head,
            sp: Hash::from_u64_word(33),
            events: vec![
                Arrival { block: Hash::from_u64_word(44), blue: true, work: 7 },
                Arrival { block: Hash::from_u64_word(45), blue: false, work: -2 },
            ],
        };
        stores.put_speculative_entry(&key, &entry).unwrap();
        let round_tripped = stores.speculative_entry(&key).unwrap().expect("the entry is stored");
        assert_eq!(round_tripped.id, entry.id, "the head id round-trips");
        assert_eq!(round_tripped.sp, entry.sp, "the selected parent round-trips");
        assert_eq!(round_tripped.events, entry.events, "the event run round-trips through the wire form");

        let mut batch = WriteBatch::default();
        let mut pruned = stores.prune_speculative_into(&mut batch, root).unwrap();
        pruned.sort_unstable();
        assert_eq!(pruned, vec![first, head], "the walk from the head reclaimed the whole chain");
        db.write(batch).unwrap();
        stores.forget_speculative(&pruned);

        assert!(stores.speculative_entry(&key).unwrap().is_none(), "the sidecar row left with the zone");
        assert!(stores.metadata(0, head).unwrap().is_none(), "the head state left with the zone");
        assert!(stores.metadata(0, first).unwrap().is_none(), "the chain's earlier state left with the zone");
    }

    /// Facade over `db` with the conflict-zone namespaces' version map (the
    /// anchor index) cached at `anchors` entries; each call builds its own id
    /// image over its database.
    fn facade(db: Arc<DB>, nodes: usize, metadata: usize, anchors: usize) -> Facade {
        let map = VersionMap::new(
            db.clone(),
            VersionNamespaces {
                entries: DatabaseStorePrefixes::DagKnightConflictZoneVersions.into(),
                counter: DatabaseStorePrefixes::DagKnightConflictZoneCounter.into(),
            },
            anchors,
        );
        Facade::new(db, map, Capacities { nodes, metadata })
    }

    /// Open a builder at a freshly allocated unanchored id.
    fn begin_fresh<St: UmcTreeStore<u64, i64>>(store: &St, k: KType, extends: Option<u64>) -> TreeBuilder<'_, u64, i64, St> {
        let publishes_at = store.allocate().unwrap();
        TreeBuilder::begin(store, k, OpenTree { extends, publishes_at })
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
        assert_eq!(stores.latest_version(0).unwrap(), Some(*versions.last().unwrap()));
    }

    /// The facade's authoritative cache hits agree with an exact memory store
    /// fed the same publish sequence.
    #[test]
    fn latest_node_cache_hit_authoritative() {
        let (_lt, db) = create_temp_db!(ConnBuilder::default().with_files_limit(10));
        let facade = facade(db, 100, 100, 0);
        let memory = MemoryUmcTreeStore::<u64, i64>::new();
        let mut anchor_f = None;
        let mut anchor_m = None;
        for step in 0..3u64 {
            anchor_f = Some(publish_leaves(&facade, 2, anchor_f, step * 2, step * 2 + 1));
            anchor_m = Some(publish_leaves(&memory, 2, anchor_m, step * 2, step * 2 + 1));
        }
        for coord in [NodeCoord { h: 0, j: 0 }, NodeCoord { h: 0, j: 1 }, NodeCoord { h: 1, j: 0 }] {
            let f = facade.latest_node(2, coord).unwrap().map(|vn| vn.version);
            let m = memory.latest_node(2, coord).unwrap().map(|vn| vn.version);
            assert_eq!(f, m, "latest_node at {coord:?}");
        }
        let f = facade.latest_version(2).unwrap().unwrap();
        let m = memory.latest_version(2).unwrap().unwrap();
        assert_eq!(f, m);
        assert_eq!(facade.scores(2, f).unwrap(), memory.scores(2, m).unwrap());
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
        assert_eq!(stores.latest_version(0).unwrap(), Some(v0));
        assert_eq!(stores.latest_version(1).unwrap(), Some(w0));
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
    /// reads: every level's `latest_node` stays authoritative, a full cache
    /// clear serves identical answers from the DB alone, and a builder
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
        assert_eq!(stores.latest_version(0).unwrap(), Some(v2));
        // Latest records at three heights written by three different versions: the
        // v2 growth root, the subtree last rewritten by v1's inserts, and a v0 pair.
        assert_eq!(stores.latest_node(0, NodeCoord { h: 4, j: 0 }).unwrap().unwrap().version, v2);
        assert_eq!(stores.latest_node(0, NodeCoord { h: 2, j: 1 }).unwrap().unwrap().version, v1);
        assert_eq!(stores.latest_node(0, NodeCoord { h: 1, j: 1 }).unwrap().unwrap().version, v0);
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
        assert_eq!(stores.latest_version(0).unwrap(), Some(v2));
        assert_eq!(stores.latest_node(0, NodeCoord { h: 2, j: 1 }).unwrap().unwrap().version, v1);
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

    /// A capacity-1 cache under repeated publishes rewriting the same
    /// coordinate: `latest_node` must always answer with the newest record,
    /// never a stale hit, while untouched coordinates keep their original
    /// versions and older versions stay readable through the DB.
    #[test]
    fn same_coordinate_publishes_never_stale_at_capacity_one() {
        let (_lt, db) = create_temp_db!(ConnBuilder::default().with_files_limit(10));
        let stores = facade(db, 1, 1, 0);
        let v0 = publish_leaves(&stores, 0, None, 0, 1);
        let mut anchor = Some(v0);
        for step in 1..=12u64 {
            // Each publish adds one to leaf 0 only, rewriting coordinate (0, 0).
            let version = {
                let mut b = begin_fresh(&stores, 0, anchor);
                b.range_add(0, 1, 1);
                b.publish().unwrap()
            };
            anchor = Some(version);
            let latest = stores.latest_node(0, NodeCoord { h: 0, j: 0 }).unwrap().unwrap();
            assert_eq!(latest.version, version, "step {step}: stale latest_node");
            assert!(
                matches!(latest.record, NodeRecord::Leaf { minimum, value: 0 } if minimum == step as i64),
                "step {step}: wrong latest record {latest:?}"
            );
            // The untouched sibling keeps v0's record (path sharing).
            assert_eq!(stores.latest_node(0, NodeCoord { h: 0, j: 1 }).unwrap().unwrap().version, v0);
            assert_eq!(stores.latest_version(0).unwrap(), Some(version));
            assert_eq!(stores.scores(0, version).unwrap(), leaf_scores(&[(0, step as i64), (1, 0)]));
            // The previous version still decodes with its historical score.
            if step > 1 {
                assert_eq!(stores.scores(0, version - 1).unwrap(), leaf_scores(&[(0, step as i64 - 1), (1, 0)]));
            }
        }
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
        assert_eq!(stores.latest_version(0).unwrap(), Some(v1));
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
        assert_eq!(stores.latest_version(1).unwrap(), Some(w0));
        assert_eq!(stores.latest_node(1, NodeCoord { h: 0, j: 0 }).unwrap().unwrap().version, w0);
        // k1 continues from its own anchor; k0 is unaffected.
        let w1 = publish_leaves(&stores, 1, Some(w0), 22, 22);
        assert_eq!(stores.scores(1, w1).unwrap(), leaf_scores(&[(20, 4), (21, 4), (22, 0)]));
        assert_eq!(stores.scores(1, w0).unwrap(), leaf_scores(&[(20, 4), (21, 4)]));
        assert_eq!(stores.latest_version(1).unwrap(), Some(w1));
        assert_eq!(stores.latest_version(0).unwrap(), hot_last);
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
            stores.register_version(key.clone()).unwrap();
            oracle.register_version(key.clone()).unwrap();
            let publishes_at = stores.resolve_publish_id(2, &key).unwrap();
            let oracle_publishes_at = oracle.resolve_publish_id(2, &key).unwrap();
            assert_eq!(publishes_at, oracle_publishes_at);
            let (version, oracle_version) = {
                let mut b = stores.begin(2, OpenTree { extends: anchor, publishes_at });
                let mut oracle_builder = oracle.begin(2, OpenTree { extends: anchor, publishes_at: oracle_publishes_at });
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
            assert_eq!(stores.latest_version(2).unwrap(), Some(version));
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
        let latest = stores.latest_version(0).unwrap();
        let error = register(&stores, 0, uncached.clone()).unwrap_err();
        assert!(matches!(error, StoreError::KeyAlreadyExists(_)));
        assert_eq!(stores.resolve_anchor(uncached).unwrap(), Some(uncached_version));
        assert_eq!(stores.latest_version(0).unwrap(), latest, "a rejected publish exposes no version");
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

    /// A late publish of an older registered id is refused admission to the
    /// bounded caches (the admission guard): it stays DB-only, the facade still
    /// serves every read of it, and `latest_version` answers with the newer id.
    #[test]
    fn late_publish_of_older_id_stays_db_only() {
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
        let mid_id = stores.register_version(middle.clone()).unwrap();
        let new_id = stores.register_version(newer.clone()).unwrap();
        assert!(old_id < mid_id && mid_id < new_id);

        let publish_leaf = |stores: &Facade, key: ConflictZoneColoringKey, leaf: u64| {
            let publishes_at = stores.resolve_publish_id(0, &key).unwrap();
            let mut b = stores.begin(0, OpenTree { extends: None, publishes_at });
            b.append_leaf(leaf);
            b.publish().unwrap()
        };
        assert_eq!(publish_leaf(&stores, newer.clone(), 30), new_id);
        assert_eq!(publish_leaf(&stores, middle, 20), mid_id);
        assert_eq!(publish_leaf(&stores, older.clone(), 10), old_id);

        // The older publish was refused admission: its records and metadata are DB-only.
        assert!(
            stores.caches.lock().nodes.get(&NodeKey::new(stores.db.node_prefix, 0, 0, 0, old_id)).is_none(),
            "not in the node cache"
        );
        assert!(
            stores.caches.lock().versions.get(&VersionKey::new(stores.db.version_prefix, 0, old_id)).is_none(),
            "not in the metadata cache"
        );
        // The newer publishes were admitted, so the refusal is about the old id.
        assert!(
            stores.caches.lock().nodes.get(&NodeKey::new(stores.db.node_prefix, 0, 0, 0, mid_id)).is_some(),
            "the newer publish is cached"
        );

        // Every read of the older state is still served, through the DB fallback.
        assert_eq!(stores.resolve_anchor(&older).unwrap(), Some(old_id));
        assert_eq!(stores.scores(0, old_id).unwrap(), leaf_scores(&[(10, 0)]));
        assert_eq!(stores.minimum_score(0, old_id).unwrap(), Some(0));
        // The newest answers latest queries, from the authoritative cache hit.
        assert_eq!(stores.latest_version(0).unwrap(), Some(new_id));
        assert_eq!(stores.latest_node(0, NodeCoord { h: 0, j: 0 }).unwrap().unwrap().version, new_id);
        assert_eq!(stores.scores(0, new_id).unwrap(), leaf_scores(&[(30, 0)]));
    }

    /// `forget_versions` drops the pruned versions from both facade caches:
    /// until it runs the dead version's record still answers from the cache,
    /// afterwards it reads as absent instead of stale, and the survivor keeps
    /// answering the latest queries. The survivor owns the coordinates probed
    /// (its own new leaf and root); the shared leaf record belonged to the
    /// pruned version and left with it.
    #[test]
    fn forget_versions_clears_the_caches() {
        let (_lt, db) = create_temp_db!(ConnBuilder::default().with_files_limit(10));
        let stores = facade(db.clone(), 100, 100, 0);
        let v0 = publish_leaves(&stores, 0, None, 0, 0);
        let v1 = publish_leaves(&stores, 0, Some(v0), 1, 1);
        // Warm the caches: point reads of both versions' own records, plus the
        // latest probes.
        assert!(stores.get_node(0, NodeRef { version: v0, h: 0, j: 0 }).unwrap().is_some());
        assert!(stores.get_node(0, NodeRef { version: v1, h: 0, j: 1 }).unwrap().is_some());
        assert_eq!(stores.latest_node(0, NodeCoord { h: 1, j: 0 }).unwrap().unwrap().version, v1);
        assert_eq!(stores.latest_version(0).unwrap(), Some(v1));
        {
            let caches = stores.caches.lock();
            assert!(caches.nodes.get(&NodeKey::new(stores.db.node_prefix, 0, 0, 0, v0)).is_some(), "v0's record is cached");
            assert!(caches.versions.get(&VersionKey::new(stores.db.version_prefix, 0, v0)).is_some(), "v0's metadata is cached");
        }

        let pruned = [PrunedRegistration { key: anchor_key(AnchorInput { root: 1, pov: 1, k: 0 }), version: v0 }];
        let mut batch = WriteBatch::default();
        let deleted = stores.prune_versions_into(&mut batch, &pruned).unwrap();
        db.write(batch).unwrap();
        assert_eq!(deleted, 1, "the single-leaf state owns one record");
        assert!(
            stores.get_node(0, NodeRef { version: v0, h: 0, j: 0 }).unwrap().is_some(),
            "the dead record still answers from the cache until forget_versions"
        );

        stores.forget_versions(&pruned);
        assert_eq!(
            stores.get_node(0, NodeRef { version: v0, h: 0, j: 0 }).unwrap(),
            None,
            "the dead version reads as absent, not stale"
        );
        assert_eq!(stores.latest_node(0, NodeCoord { h: 0, j: 1 }).unwrap().unwrap().version, v1, "the survivor answers latest_node");
        assert_eq!(
            stores.latest_node(0, NodeCoord { h: 1, j: 0 }).unwrap().unwrap().version,
            v1,
            "the survivor's root answers latest_node"
        );
        assert_eq!(stores.latest_version(0).unwrap(), Some(v1), "the survivor answers latest_version");
    }

    /// One published state's full read answer: leaf scores, root minimum and
    /// qualification at a fixed deficit.
    type StateSnapshot = (Vec<LeafScore<u64, i64>>, Option<i64>, bool);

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

    /// The processor's whole-root prune reclaims every namespace a conflict
    /// touched: one batch carries the rooted delete and the tree reclaim, one
    /// commit makes them durable, then the cache forgets run. Afterwards the
    /// coloring and registration namespaces hold the survivor root's entries
    /// only, the pruned ids keep no markers and no tree keys, the survivor's
    /// states answer exactly as before the prune, no cache serves a pruned
    /// record again, and a re-registered key takes a fresh id whose state
    /// reads back clean.
    #[test]
    fn pruned_conflict_reclaims_every_namespace() {
        let (_lt, db) = create_temp_db!(ConnBuilder::default().with_files_limit(10));
        let anchors = VersionMap::new(
            db.clone(),
            VersionNamespaces {
                entries: DatabaseStorePrefixes::DagKnightConflictZoneVersions.into(),
                counter: DatabaseStorePrefixes::DagKnightConflictZoneCounter.into(),
            },
            ANCHOR_CACHE_ENTRIES,
        );
        let coloring = DbConflictZoneColoringStore::new(db.clone(), CachePolicy::Count(16), anchors.clone());
        let tree = Facade::new(db.clone(), anchors, Capacities { nodes: 100, metadata: 100 });
        let k = 2;
        // Register `key`'s coloring and publish a chained state under the id
        // the registration allocated, exactly as a committed insert does.
        let register_state = |key: ConflictZoneColoringKey, extends: Option<u64>, first: u64, last: u64| -> u64 {
            let version = coloring.allocate_version().unwrap();
            let data = Arc::new(ColoringData::new_with_selected_parent(key.pov_hash, k));
            coloring.insert(key.clone(), data, version).unwrap();
            let publishes_at = tree.resolve_publish_id(k, &key).unwrap();
            let mut b = tree.begin(k, OpenTree { extends, publishes_at });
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

        // Warm every cache: anchors, node records, latest probes and metadata.
        for (id, values) in [(s1, 1..=2u64), (s2, 1..=4), (s3, 1..=6), (x1, 10..=11), (x2, 10..=13)] {
            let want: Vec<_> = values.clone().map(|value| LeafScore { value, score: 0 }).collect();
            assert_eq!(tree.scores(k, id).unwrap(), want, "state {id} before the prune");
            // Each state owns the records of the leaves it appended.
            let newest = values.end() - values.start();
            assert!(tree.get_node(k, NodeRef { version: id, h: 0, j: newest }).unwrap().is_some(), "a leaf record of {id}");
        }
        for (key, id) in keys_a.iter().chain(&keys_b).zip([s1, s2, s3, x1, x2]) {
            assert_eq!(tree.resolve_anchor(key).unwrap(), Some(id));
            assert!(tree.metadata(k, id).unwrap().is_some());
        }
        // The shared coordinate (0, 0) was last written by root b's first
        // state; coordinate (0, 4) exists in root a's latest state only.
        assert_eq!(tree.latest_node(k, NodeCoord { h: 0, j: 0 }).unwrap().unwrap().version, x1);
        assert_eq!(tree.latest_node(k, NodeCoord { h: 0, j: 4 }).unwrap().unwrap().version, s3);
        let survivor_before: Vec<StateSnapshot> = [x1, x2]
            .iter()
            .map(|&id| (tree.scores(k, id).unwrap(), tree.minimum_score(k, id).unwrap(), tree.qualifies(k, id, 0).unwrap()))
            .collect();

        // The processor's rooted prune: both reclaims ride one batch, one
        // commit, then the caches are forgotten.
        let mut batch = WriteBatch::default();
        let dk_pruned = coloring.delete_rooted_range(&mut batch, Hash::from_u64_word(0xAAAA)).unwrap();
        let umc_deleted = tree.prune_versions_into(&mut batch, &dk_pruned).unwrap();
        db.write(batch).unwrap();
        coloring.forget_rooted(&dk_pruned);
        tree.forget_versions(&dk_pruned);

        let dead: HashSet<u64> = [s1, s2, s3].into();
        assert_eq!(
            dk_pruned.iter().map(|reg| reg.version).collect::<HashSet<_>>(),
            dead,
            "every root-a registration is pruned at its id"
        );
        assert!(umc_deleted > 0, "root a's states owned records");

        // The coloring and registration namespaces hold root b's entries only.
        assert_eq!(count_prefixed(&db, &[u8::from(DatabaseStorePrefixes::DagKnight)]), keys_b.len(), "namespace 80");
        assert_eq!(
            count_prefixed(&db, &[u8::from(DatabaseStorePrefixes::DagKnightConflictZoneVersions)]),
            keys_b.len(),
            "namespace 85"
        );

        // The pruned ids keep no markers; root b's keep theirs.
        let counter = u8::from(DatabaseStorePrefixes::DagKnightConflictZoneCounter);
        let marker_of = |id: u64| {
            let mut marker = vec![counter];
            marker.extend_from_slice(&id.to_be_bytes());
            marker
        };
        for id in [s1, s2, s3] {
            assert_eq!(db.get(marker_of(id)).unwrap(), None, "marker of pruned id {id}");
        }
        for id in [x1, x2] {
            assert!(db.get(marker_of(id)).unwrap().is_some_and(|value| value.is_empty()), "marker of surviving id {id}");
        }

        // No tree key of a pruned id remains: node and metadata keys store the
        // version reversed in their last eight bytes, record-index keys store
        // it ascending right after the prefix. Each namespace decodes to
        // exactly root b's published ids, pinning the decoders themselves.
        let alive: HashSet<u64> = [x1, x2].into();
        let index_prefix = u8::from(DatabaseStorePrefixes::DagKnightUmcRecordIndex);
        for prefix in [
            DatabaseStorePrefixes::DagKnightUmcNodes,
            DatabaseStorePrefixes::DagKnightUmcVersions,
            DatabaseStorePrefixes::DagKnightUmcRecordIndex,
        ] {
            let prefix = u8::from(prefix);
            let mut seen: HashSet<u64> = HashSet::new();
            let mut iter = db.raw_iterator();
            iter.seek(vec![prefix]);
            while iter.valid() {
                let Some(key) = iter.key() else { break };
                if !key.starts_with(&[prefix]) {
                    break;
                }
                let id = if prefix == index_prefix {
                    u64::from_be_bytes(key[1..9].try_into().unwrap())
                } else {
                    u64::MAX - u64::from_be_bytes(key[key.len() - 8..].try_into().unwrap())
                };
                seen.insert(id);
                iter.next();
            }
            iter.status().unwrap();
            assert_eq!(seen, alive, "namespace {prefix} holds exactly root b's published ids");
        }

        // Root b's states answer exactly as before the prune.
        for (i, &id) in [x1, x2].iter().enumerate() {
            let (scores, minimum, qualifies) = &survivor_before[i];
            assert_eq!(&tree.scores(k, id).unwrap(), scores, "scores of surviving state {id}");
            assert_eq!(&tree.minimum_score(k, id).unwrap(), minimum, "minimum of surviving state {id}");
            assert_eq!(&tree.qualifies(k, id, 0).unwrap(), qualifies, "qualifies of surviving state {id}");
        }

        // The caches are honest: no pruned key or record is served again.
        for key in &keys_a {
            assert_eq!(tree.resolve_anchor(key).unwrap(), None, "a pruned key resolves to nothing");
        }
        for (key, id) in keys_b.iter().zip([x1, x2]) {
            assert_eq!(tree.resolve_anchor(key).unwrap(), Some(id), "a surviving key still resolves");
        }
        assert!(tree.latest_node(k, NodeCoord { h: 0, j: 4 }).unwrap().is_none(), "root a's own coordinate serves nothing");
        assert_eq!(
            tree.latest_node(k, NodeCoord { h: 0, j: 0 }).unwrap().unwrap().version,
            x1,
            "the shared coordinate serves the survivor's record"
        );

        // A re-registration takes a fresh id, and a state published there
        // reads back clean.
        let fresh = tree.register_version(keys_a[0].clone()).unwrap();
        assert!(fresh > x2, "the re-registration takes a new id");
        let publishes_at = tree.resolve_publish_id(k, &keys_a[0]).unwrap();
        assert_eq!(publishes_at, fresh);
        let republished = {
            let mut b = tree.begin(k, OpenTree { extends: None, publishes_at });
            b.append_leaf(21);
            b.append_leaf(22);
            b.publish().unwrap()
        };
        assert_eq!(republished, fresh);
        assert_eq!(tree.scores(k, fresh).unwrap(), leaf_scores(&[(21, 0), (22, 0)]));
        assert_eq!(tree.minimum_score(k, fresh).unwrap(), Some(0));
    }
}
