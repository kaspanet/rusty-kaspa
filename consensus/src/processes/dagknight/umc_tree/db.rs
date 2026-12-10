//! RocksDB-backed store of published UMC tree records.
//!
//! Decode failures carry the key coordinates and a missing key reads as `None`.
//! Publication commits one version as a single atomic batch; neither
//! registration nor id resolution happens here.

use std::marker::PhantomData;
use std::sync::Arc;

use rocksdb::WriteBatch;
use zerocopy::IntoBytes;

use kaspa_consensus_core::KType;
use kaspa_database::prelude::{BatchDbWriter, DB, DbWriter, StoreError, StoreResult, VersionMap};
use kaspa_database::registry::DatabaseStorePrefixes;

use super::api::{PublishedVersion, UmcTreeStore, UmcTreeStoreReader};
use super::keys::{NodeKey, VersionKey};
use super::records::{
    NodeRecord, NodeRef, Score, ScoreWire, ValueWire, VersionMetadata, decode_metadata, decode_node, encode_metadata, encode_node,
};
use crate::model::stores::conflict_zone_coloring::ConflictZoneColoringKey;

/// RocksDB-backed store of published UMC tree records, sharing the database
/// handle and anchor map of the owning consensus stores.
pub struct DbUmcTreeStore<T, S> {
    /// Database handle shared with the owning consensus stores.
    db: Arc<DB>,
    /// Key prefix byte of the node-records namespace.
    pub(crate) node_prefix: u8,
    /// Key prefix byte of the version-metadata namespace.
    pub(crate) version_prefix: u8,
    /// Map this store reads registrations from. Two live images over these
    /// namespaces must never both reserve.
    pub(crate) anchors: VersionMap<ConflictZoneColoringKey>,
    /// Placeholder tying the generic parameters to the store type. Uses a
    /// function pointer so the store owns no `T`/`S`: no drop glue and no
    /// drop-check interaction regardless of the type parameters.
    marker: PhantomData<fn() -> (T, S)>,
}

impl<T, S> DbUmcTreeStore<T, S> {
    /// Store over `db` with the UMC tree's node and version prefixes, reading
    /// registrations from the shared conflict-zone version map `anchors`.
    pub fn new(db: Arc<DB>, anchors: VersionMap<ConflictZoneColoringKey>) -> Self {
        Self {
            db,
            anchors,
            node_prefix: DatabaseStorePrefixes::DagKnightUmcNodes.into(),
            version_prefix: DatabaseStorePrefixes::DagKnightUmcVersions.into(),
            marker: PhantomData,
        }
    }

    /// Reserve the next id off the shared image, in memory only: nothing is durable
    /// until a batch carrying the id commits.
    pub(crate) fn reserve_id(&self) -> StoreResult<u64> {
        self.anchors.reserve()
    }

    /// Put the marker of `version` into `batch`: the batch that carries it
    /// makes the id durable.
    pub(crate) fn mark_id_into(&self, batch: &mut WriteBatch, version: u64) -> StoreResult<()> {
        self.anchors.mark_into(&mut BatchDbWriter::new(batch), version)
    }

    /// Delete the marker of `version` into `batch`; an already-absent marker is a no-op.
    pub(crate) fn delete_marker_into(&self, batch: &mut WriteBatch, version: u64) -> StoreResult<()> {
        self.anchors.delete_marker_into(&mut BatchDbWriter::new(batch), version)
    }

    /// Commit `batch`, whoever built it.
    pub(crate) fn write(&self, batch: WriteBatch) -> StoreResult<()> {
        self.db.write(batch).map_err(StoreError::DbError)
    }
}

impl<T: Clone + ValueWire, S: Score + ScoreWire> DbUmcTreeStore<T, S> {
    /// Put the node records and the metadata of `publish` into `batch`; the
    /// caller commits it. An id that already names a published state of this
    /// `k` is `KeyAlreadyExists` with nothing written.
    pub(crate) fn write_publish(&self, batch: &mut WriteBatch, k: KType, publish: &PublishedVersion<T, S>) -> StoreResult<()> {
        if self.metadata(k, publish.version)?.is_some() {
            return Err(StoreError::KeyAlreadyExists(format!("umc version {} (k {k})", publish.version)));
        }
        let mut writer = BatchDbWriter::new(batch);
        for (coord, record) in publish.records.iter() {
            let key = NodeKey::new(self.node_prefix, publish.version, k, coord.h, coord.j);
            writer.put(key, encode_node(record).as_bytes()).map_err(StoreError::DbError)?;
        }
        let vkey = VersionKey::new(self.version_prefix, publish.version, k);
        writer.put(vkey, encode_metadata(&publish.metadata).as_bytes()).map_err(StoreError::DbError)?;
        Ok(())
    }

    /// Delete the records and the metadata of `version` from `batch`. The
    /// version's records are one key range, so they leave as one range delete.
    pub(crate) fn prune_version_into(&self, batch: &mut WriteBatch, k: KType, version: u64) -> StoreResult<()> {
        debug_assert!(version < u64::MAX, "the exclusive range end must not wrap");
        let first = NodeKey::new(self.node_prefix, version, 0, 0, 0);
        let end = NodeKey::new(self.node_prefix, version + 1, 0, 0, 0);
        batch.delete_range(first.as_bytes(), end.as_bytes());
        BatchDbWriter::new(batch).delete(VersionKey::new(self.version_prefix, version, k)).map_err(StoreError::DbError)
    }
}

impl<T: Clone + ValueWire, S: Score + ScoreWire> UmcTreeStoreReader<T, S> for DbUmcTreeStore<T, S> {
    fn resolve_anchor(&self, anchor: &ConflictZoneColoringKey) -> StoreResult<Option<u64>> {
        self.anchors.get(anchor)
    }

    fn get_node(&self, k: KType, node: NodeRef) -> StoreResult<Option<NodeRecord<T, S>>> {
        let key = NodeKey::new(self.node_prefix, node.version, k, node.h, node.j);
        let Some(bytes) = self.db.get(key).map_err(StoreError::DbError)? else { return Ok(None) };
        let record = decode_node(&bytes).map_err(|e| {
            StoreError::DataInconsistency(format!(
                "umc node value at (k {k}, h {}, j {}, version {}): {e}",
                node.h, node.j, node.version
            ))
        })?;
        Ok(Some(record))
    }

    fn metadata(&self, k: KType, version: u64) -> StoreResult<Option<VersionMetadata>> {
        let key = VersionKey::new(self.version_prefix, version, k);
        let Some(bytes) = self.db.get(key).map_err(StoreError::DbError)? else { return Ok(None) };
        let metadata = decode_metadata(&bytes)
            .map_err(|e| StoreError::DataInconsistency(format!("umc version metadata at (k {k}, version {version}): {e}")))?;
        Ok(Some(metadata))
    }
}

impl<T: Clone + ValueWire, S: Score + ScoreWire> UmcTreeStore<T, S> for DbUmcTreeStore<T, S> {
    #[cfg(test)]
    fn register_version(&self, key: ConflictZoneColoringKey) -> StoreResult<u64> {
        // Idempotent at the store level: a key that is already registered
        // answers from the map instead of reserving again.
        if let Some(version) = self.anchors.get(&key)? {
            return Ok(version);
        }
        let version = self.anchors.reserve()?;
        let mut batch = WriteBatch::default();
        self.anchors.register_into(&mut BatchDbWriter::new(&mut batch), &key, version)?;
        self.db.write(batch)?;
        self.anchors.write_through(&key, version);
        Ok(version)
    }

    #[cfg(test)]
    fn allocate(&self) -> StoreResult<u64> {
        let version = self.anchors.reserve()?;
        let mut batch = WriteBatch::default();
        self.anchors.mark_into(&mut BatchDbWriter::new(&mut batch), version)?;
        self.db.write(batch)?;
        Ok(version)
    }

    fn publish(&self, k: KType, publish: PublishedVersion<T, S>) -> StoreResult<u64> {
        let mut batch = WriteBatch::default();
        self.write_publish(&mut batch, k, &publish)?;
        self.db.write(batch)?;
        Ok(publish.version)
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::*;
    use kaspa_database::create_temp_db;
    use kaspa_database::prelude::{ConnBuilder, DbKey, VersionNamespaces};
    use kaspa_database::registry::DatabaseStorePrefixes;

    use super::super::builder::{OpenTree, TreeBuilder};
    use super::super::records::{LeafScore, NodeCoord};
    use super::super::test_support::{AnchorInput, anchor_key};

    type Store = DbUmcTreeStore<u64, i64>;

    /// Version map over `db` with the production namespaces, caching at most
    /// `anchors` entries.
    fn version_map(db: Arc<DB>, anchors: usize) -> VersionMap<ConflictZoneColoringKey> {
        VersionMap::new(db, VersionNamespaces::CONFLICT_ZONES, anchors)
    }

    fn make_store() -> (kaspa_database::utils::DbLifetime, Store) {
        let (lifetime, db) = create_temp_db!(ConnBuilder::default().with_files_limit(10));
        (lifetime, Store::new(db.clone(), version_map(db, 0)))
    }

    /// One published leaf plus an internal root carrying a pending addition,
    /// self-referencing records at `version`.
    fn sample_version(version: u64, value: u64) -> PublishedVersion<u64, i64> {
        let mut records = HashMap::new();
        records.insert(NodeCoord { h: 0, j: 0 }, NodeRecord::Leaf { minimum: 4, value });
        records.insert(
            NodeCoord { h: 1, j: 0 },
            NodeRecord::Internal {
                minimum: Some(4),
                pending_addition: -2,
                boundary: Some(value),
                left_version: Some(version),
                right_version: None,
            },
        );
        PublishedVersion {
            version,
            metadata: VersionMetadata { anchor_version: None, root_version: Some(version), root_height: 1, blue_count: 1 },
            records,
        }
    }

    fn leaf_scores(pairs: &[(u64, i64)]) -> Vec<LeafScore<u64, i64>> {
        pairs.iter().map(|&(value, score)| LeafScore { value, score }).collect()
    }

    /// Published records round-trip through the wire encoding and the key
    /// layout: point reads, metadata and the default traversal methods.
    #[test]
    fn put_get_roundtrip() {
        let (_lt, store) = make_store();
        let version = store.allocate().unwrap();
        assert_eq!(version, 0, "the first allocation takes the first id");
        assert_eq!(store.publish(0, sample_version(version, 42)).unwrap(), version);

        let node = NodeRef { version, h: 0, j: 0 };
        assert!(matches!(store.get_node(0, node).unwrap(), Some(NodeRecord::Leaf { minimum: 4, value: 42 })));
        assert!(store.get_node(0, NodeRef { version: version + 9, h: 0, j: 0 }).unwrap().is_none());
        assert_eq!(store.metadata(0, version).unwrap().map(|m| m.blue_count), Some(1));
        assert!(store.metadata(0, version + 7).unwrap().is_none());
        assert_eq!(store.minimum_score(0, version).unwrap(), Some(4));
        assert_eq!(store.scores(0, version).unwrap(), leaf_scores(&[(42, 2)]));
    }

    /// Records of two versions at one coordinate stay distinct: each version
    /// answers by its exact id, and the older stays readable after the newer
    /// publishes.
    #[test]
    fn older_versions_stay_readable() {
        let (_lt, store) = make_store();
        let first = store.allocate().unwrap();
        store.publish(0, sample_version(first, 10)).unwrap();
        let second = store.allocate().unwrap();
        store.publish(0, sample_version(second, 11)).unwrap();
        assert_eq!(second, first + 1, "allocations take consecutive ids off the shared space");

        assert!(matches!(
            store.get_node(0, NodeRef { version: second, h: 0, j: 0 }).unwrap(),
            Some(NodeRecord::Leaf { value: 11, .. })
        ));
        assert!(matches!(
            store.get_node(0, NodeRef { version: first, h: 0, j: 0 }).unwrap(),
            Some(NodeRecord::Leaf { value: 10, .. })
        ));
        assert!(store.get_node(0, NodeRef { version: second, h: 5, j: 3 }).unwrap().is_none());
    }

    /// A version belongs to one partition: its records and metadata answer in
    /// that k and read as absent in another.
    #[test]
    fn per_k_isolation() {
        let (_lt, store) = make_store();
        let v0 = store.allocate().unwrap();
        store.publish(0, sample_version(v0, 100)).unwrap();
        let v1 = store.allocate().unwrap();
        store.publish(1, sample_version(v1, 200)).unwrap();

        let r0 = store.get_node(0, NodeRef { version: v0, h: 0, j: 0 }).unwrap().unwrap();
        let r1 = store.get_node(1, NodeRef { version: v1, h: 0, j: 0 }).unwrap().unwrap();
        assert!(matches!(r0, NodeRecord::Leaf { value: 100, .. }));
        assert!(matches!(r1, NodeRecord::Leaf { value: 200, .. }));
        assert!(store.get_node(1, NodeRef { version: v0, h: 0, j: 0 }).unwrap().is_none(), "v0 published into k 0 only");
        assert!(store.get_node(0, NodeRef { version: v1, h: 0, j: 0 }).unwrap().is_none(), "v1 published into k 1 only");
        assert_eq!(store.metadata(1, v0).unwrap(), None);
        assert_eq!(store.metadata(0, v1).unwrap(), None);
    }

    /// A state published at an allocated id marks it in its own batch; a fresh
    /// store instance resumes past every marked id.
    #[test]
    fn allocated_id_publish_resumes_from_markers() {
        let (lt, db) = create_temp_db!(ConnBuilder::default().with_files_limit(10));
        let store = Store::new(db.clone(), version_map(db.clone(), 0));
        // Five registrations burn ids 0 through 4.
        for pov in 0..5u64 {
            store.register_version(anchor_key(AnchorInput { root: 1, pov, k: 0 })).unwrap();
        }
        let version = store.allocate().unwrap();
        assert_eq!(version, 5);
        assert_eq!(store.publish(0, sample_version(version, 1)).unwrap(), version);

        let counter: u8 = DatabaseStorePrefixes::DagKnightConflictZoneCounter.into();
        for id in 0..=5u64 {
            let mut marker = vec![counter];
            marker.extend_from_slice(&id.to_be_bytes());
            assert!(db.get(marker).unwrap().is_some(), "marker of id {id}");
        }
        // The in-memory image advanced past the published id.
        assert_eq!(store.register_version(anchor_key(AnchorInput { root: 1, pov: 5, k: 0 })).unwrap(), 6);
        drop(store);
        // A fresh instance resumes past every marked id.
        assert_eq!(
            Store::new(db.clone(), version_map(db, 0)).register_version(anchor_key(AnchorInput { root: 1, pov: 6, k: 0 })).unwrap(),
            7
        );
        drop(lt);
    }

    /// A value that fails wire decode surfaces as `DataInconsistency` naming
    /// the record's key coordinates (k, h, j, version).
    #[test]
    fn decode_error_carries_key_context() {
        let (_lt, store) = make_store();
        let version = store.allocate().unwrap();
        store.publish(0, sample_version(version, 42)).unwrap();
        // Corrupt the leaf record value of (k 0, h 0, j 0, version 0) with an
        // invalid kind byte.
        let prefix: u8 = DatabaseStorePrefixes::DagKnightUmcNodes.into();
        let key = NodeKey::new(prefix, version, 0, 0, 0);
        store.db.put(key, [9u8; 8].as_slice()).unwrap();
        let error = store.get_node(0, NodeRef { version, h: 0, j: 0 }).unwrap_err();
        let StoreError::DataInconsistency(message) = &error else { panic!("expected DataInconsistency, got {error:?}") };
        assert!(
            message.contains("k 0") && message.contains("h 0") && message.contains("j 0") && message.contains("version 0"),
            "{message}"
        );
    }

    /// A state publishes under the id its registration reserved: the metadata
    /// lives at `(k, id)`, `resolve_anchor` agrees, and a second publication at
    /// the id is refused with nothing written. Neither a publish nor its
    /// rejection advances an id.
    #[test]
    fn publish_at_the_registered_id() {
        let (_lt, db) = create_temp_db!(ConnBuilder::default().with_files_limit(10));
        let key = anchor_key(AnchorInput { root: 1, pov: 2, k: 0 });
        let store = Store::new(db.clone(), version_map(db, 0));
        let id = store.register_version(key.clone()).unwrap();
        assert_eq!(id, 0);
        assert_eq!(store.publish(0, sample_version(id, 42)).unwrap(), id);
        assert_eq!(store.resolve_anchor(&key).unwrap(), Some(id));
        assert_eq!(store.metadata(0, id).unwrap().map(|m| m.blue_count), Some(1));
        assert_eq!(store.scores(0, id).unwrap(), leaf_scores(&[(42, 2)]), "the key resolves to the state published at its id");
        assert_eq!(
            store.register_version(anchor_key(AnchorInput { root: 1, pov: 4, k: 0 })).unwrap(),
            id + 1,
            "the publish advanced no id"
        );

        // The store's edge guard: a second state at the same id is refused.
        let error = store.publish(0, sample_version(id, 43)).unwrap_err();
        assert!(matches!(error, StoreError::KeyAlreadyExists(_)));
        assert_eq!(store.scores(0, id).unwrap(), leaf_scores(&[(42, 2)]), "a rejected publish overwrites nothing");
        assert_eq!(
            store.register_version(anchor_key(AnchorInput { root: 1, pov: 5, k: 0 })).unwrap(),
            id + 2,
            "a rejected publish advances no id"
        );
    }

    /// An anchor entry whose value is not eight bytes is a data inconsistency,
    /// never a missing key.
    #[test]
    fn malformed_anchor_value_reads_error() {
        let (_lt, db) = create_temp_db!(ConnBuilder::default().with_files_limit(10));
        let key = anchor_key(AnchorInput { root: 1, pov: 2, k: 0 });
        Store::new(db.clone(), version_map(db.clone(), 0)).register_version(key.clone()).unwrap();

        let prefix: u8 = DatabaseStorePrefixes::DagKnightConflictZoneVersions.into();
        db.put(DbKey::new(&[prefix], key.as_ref()), [0u8; 7].as_slice()).unwrap();
        // A fresh store bypasses the registering instance's cache.
        let error = Store::new(db.clone(), version_map(db, 0)).resolve_anchor(&key).unwrap_err();
        assert!(matches!(error, StoreError::DataInconsistency(ref message) if message.contains("8 big-endian bytes")));
    }

    /// `prefix` followed by big-endian `suffix`.
    fn key_prefix(prefix: u8, suffix: &[u8]) -> Vec<u8> {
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

    /// Key counts of the tree's two namespaces: node records and version
    /// metadata.
    fn tree_counts(db: &Arc<DB>) -> (usize, usize) {
        (
            count_prefixed(db, &[u8::from(DatabaseStorePrefixes::DagKnightUmcNodes)]),
            count_prefixed(db, &[u8::from(DatabaseStorePrefixes::DagKnightUmcVersions)]),
        )
    }

    /// Publish four leaves at `version`, extending `extends`.
    fn publish_four_leaves(store: &Store, extends: Option<u64>, version: u64) {
        let mut b = TreeBuilder::begin(store, 0, OpenTree { extends, publishes_at: version });
        for value in 10..14u64 {
            b.append_leaf(value);
        }
        b.publish().unwrap();
    }

    /// Pruning one version deletes exactly its records and its metadata: a
    /// later state at the same coordinates stays readable, and the pruned
    /// version's registration stands. Nothing is deleted before the batch
    /// commits.
    #[test]
    fn prune_version_deletes_records_and_metadata() {
        let (_lt, db) = create_temp_db!(ConnBuilder::default().with_files_limit(10));
        let key_older = anchor_key(AnchorInput { root: 1, pov: 1, k: 0 });
        let key_newer = anchor_key(AnchorInput { root: 1, pov: 2, k: 0 });
        let store = Store::new(db.clone(), version_map(db.clone(), 0));
        let id_older = store.register_version(key_older.clone()).unwrap();
        let id_newer = store.register_version(key_newer).unwrap();
        publish_four_leaves(&store, None, id_older);
        // The newer state rewrites every inherited record (its hole correction
        // touches all four leaves), so it owns its whole tree.
        let mut b = TreeBuilder::begin(&store, 0, OpenTree { extends: Some(id_older), publishes_at: id_newer });
        b.append_leaf(14);
        b.correct_holes(&[0, 1, 2, 3, 4], 1);
        b.publish().unwrap();
        let nodes: u8 = DatabaseStorePrefixes::DagKnightUmcNodes.into();
        let own = key_prefix(nodes, &id_older.to_be_bytes());
        let own_records = count_prefixed(&db, &own);
        assert_eq!(own_records, 7, "four leaves, two internals and a root belong to the older state alone");
        let before = tree_counts(&db);

        let mut batch = WriteBatch::default();
        store.prune_version_into(&mut batch, 0, id_older).unwrap();
        assert_eq!(tree_counts(&db), before, "nothing is deleted before the batch commits");
        db.write(batch).unwrap();

        assert_eq!(count_prefixed(&db, &own), 0, "the older version's records are gone");
        assert_eq!(tree_counts(&db), (before.0 - own_records, before.1 - 1), "nodes and metadata shrank by exactly the older state");

        // The newer state answers through a fresh store over the same database.
        let fresh = Store::new(db.clone(), version_map(db.clone(), 0));
        assert_eq!(fresh.scores(0, id_newer).unwrap(), leaf_scores(&[(10, 1), (11, 1), (12, 1), (13, 1), (14, 1)]));
        assert_eq!(fresh.minimum_score(0, id_newer).unwrap(), Some(1));
        assert!(fresh.metadata(0, id_older).unwrap().is_none(), "the older state's metadata is gone");
        assert_eq!(fresh.resolve_anchor(&key_older).unwrap(), Some(id_older), "the prune touches no registration");
    }

    /// A version belongs to one partition: pruning it in its own k deletes its
    /// records and metadata and leaves another k's version untouched.
    #[test]
    fn prune_version_spares_another_k() {
        let (_lt, db) = create_temp_db!(ConnBuilder::default().with_files_limit(10));
        let store = Store::new(db.clone(), version_map(db.clone(), 0));
        let v0 = store.allocate().unwrap();
        store.publish(0, sample_version(v0, 100)).unwrap();
        let v1 = store.allocate().unwrap();
        store.publish(1, sample_version(v1, 200)).unwrap();
        let before = tree_counts(&db);

        let mut batch = WriteBatch::default();
        store.prune_version_into(&mut batch, 0, v0).unwrap();
        db.write(batch).unwrap();

        assert_eq!(tree_counts(&db), (before.0 - 2, before.1 - 1), "k 0's two records and its metadata left");
        assert!(store.get_node(0, NodeRef { version: v0, h: 0, j: 0 }).unwrap().is_none());
        assert!(store.metadata(0, v0).unwrap().is_none());
        assert!(matches!(store.get_node(1, NodeRef { version: v1, h: 0, j: 0 }).unwrap(), Some(NodeRecord::Leaf { value: 200, .. })));
        assert_eq!(store.metadata(1, v1).unwrap().map(|m| m.blue_count), Some(1), "k 1's version is untouched");
    }

    /// A registration whose state never published has nothing to reclaim: the
    /// prune changes nothing in the tree namespaces and the registration stands.
    #[test]
    fn prune_version_of_an_unpublished_id_changes_nothing() {
        let (_lt, db) = create_temp_db!(ConnBuilder::default().with_files_limit(10));
        let key = anchor_key(AnchorInput { root: 1, pov: 1, k: 0 });
        let store = Store::new(db.clone(), version_map(db.clone(), 0));
        let id = store.register_version(key.clone()).unwrap();
        assert_eq!(tree_counts(&db), (0, 0));

        let mut batch = WriteBatch::default();
        store.prune_version_into(&mut batch, 0, id).unwrap();
        db.write(batch).unwrap();

        assert_eq!(tree_counts(&db), (0, 0), "nothing in the tree namespaces changed");
        assert_eq!(store.resolve_anchor(&key).unwrap(), Some(id), "the registration itself stands");
    }
}
