//! RocksDB-backed store of published UMC tree records, partitioned by k via key
//! prefixes.
//!
//! Decode failures carry the key coordinates and a missing key reads as `None`.
//! Publication commits one version as a single atomic batch; neither
//! registration nor id resolution happens here.

use std::marker::PhantomData;
use std::sync::Arc;

use rocksdb::WriteBatch;
use zerocopy::{FromBytes, IntoBytes};

use kaspa_consensus_core::KType;
use kaspa_database::prelude::{BatchDbWriter, DB, DbWriter, StoreError, StoreResult, VersionMap};
use kaspa_database::registry::DatabaseStorePrefixes;

use super::api::{PublishedVersion, UmcTreeStore, UmcTreeStoreReader};
use super::keys::{NodeKey, RecordIndexKey, VersionKey};
use super::records::{
    NodeCoord, NodeRecord, NodeRef, Score, ScoreWire, ValueWire, VersionMetadata, VersionedNode, decode_metadata, decode_node,
    encode_metadata, encode_node,
};
use crate::model::stores::conflict_zone_coloring::ConflictZoneColoringKey;

/// Entry-cache capacity of the shared conflict-zone version map (the anchor
/// index), sized with the neighboring 256-class caches: registrations arrive
/// one per inserted conflict, so recent ones stay cached while older entries
/// fall back to the database.
pub(crate) const ANCHOR_CACHE_ENTRIES: usize = 256;

/// RocksDB-backed store of published UMC tree records, sharing the database
/// handle and anchor map of the owning consensus stores.
pub struct DbUmcTreeStore<T, S> {
    /// Database handle shared with the owning consensus stores.
    db: Arc<DB>,
    /// Key prefix byte of the node-records namespace.
    pub(crate) node_prefix: u8,
    /// Key prefix byte of the version-metadata namespace.
    pub(crate) version_prefix: u8,
    /// Key prefix byte of the published-record index namespace.
    pub(crate) index_prefix: u8,
    /// Anchor map this store reads registrations from and reserves transient
    /// vote ids against. Two live images over these namespaces must never
    /// both reserve.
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
            index_prefix: DatabaseStorePrefixes::DagKnightUmcRecordIndex.into(),
            marker: PhantomData,
        }
    }

    /// Test hook: deletes the metadata record of `(k, version)`; the id then
    /// reads as never published while its registration and node records stand.
    #[cfg(test)]
    pub(crate) fn erase_state_metadata(&self, k: KType, version: u64) -> StoreResult<()> {
        self.db.delete(VersionKey::new(self.version_prefix, k, version)).map_err(StoreError::DbError)
    }
}

impl<T: Clone + ValueWire, S: Score + ScoreWire> DbUmcTreeStore<T, S> {
    /// Commit one publication atomically: node puts, one record-index put per
    /// record, and the metadata put, keyed by the state's `version`, in a
    /// single `WriteBatch`. An id that already names a published state of this
    /// `k` is `KeyAlreadyExists` with nothing written.
    pub(crate) fn commit_publish(&self, k: KType, publish: &PublishedVersion<T, S>) -> StoreResult<u64> {
        if self.metadata(k, publish.version)?.is_some() {
            return Err(StoreError::KeyAlreadyExists(format!("umc version {} (k {k})", publish.version)));
        }
        let mut batch = WriteBatch::default();
        {
            let mut writer = BatchDbWriter::new(&mut batch);
            for (coord, record) in publish.records.iter() {
                let key = NodeKey::new(self.node_prefix, k, coord.h, coord.j, publish.version);
                writer.put(key, encode_node(record).as_bytes()).map_err(StoreError::DbError)?;
                writer
                    .put(RecordIndexKey::new(self.index_prefix, publish.version, k, coord.h, coord.j), [].as_slice())
                    .map_err(StoreError::DbError)?;
            }
            let vkey = VersionKey::new(self.version_prefix, k, publish.version);
            writer.put(vkey, encode_metadata(&publish.metadata).as_bytes()).map_err(StoreError::DbError)?;
        }
        self.db.write(batch).map_err(StoreError::DbError)?;
        Ok(publish.version)
    }
}

impl<T: Clone + ValueWire, S: Score + ScoreWire> UmcTreeStoreReader<T, S> for DbUmcTreeStore<T, S> {
    fn resolve_anchor(&self, anchor: &ConflictZoneColoringKey) -> StoreResult<Option<u64>> {
        self.anchors.get(anchor)
    }

    fn get_node(&self, k: KType, node: NodeRef) -> StoreResult<Option<NodeRecord<T, S>>> {
        let key = NodeKey::new(self.node_prefix, k, node.h, node.j, node.version);
        let Some(bytes) = self.db.get(key).map_err(StoreError::DbError)? else { return Ok(None) };
        let record = decode_node(&bytes).map_err(|e| {
            StoreError::DataInconsistency(format!(
                "umc node value at (k {k}, h {}, j {}, version {}): {e}",
                node.h, node.j, node.version
            ))
        })?;
        Ok(Some(record))
    }

    fn latest_node(&self, k: KType, coord: NodeCoord) -> StoreResult<Option<VersionedNode<T, S>>> {
        let seek = NodeKey::seek_latest(self.node_prefix, k, coord.h, coord.j);
        let mut iter = self.db.raw_iterator();
        iter.seek(seek);
        if !iter.valid() {
            iter.status().map_err(StoreError::DbError)?;
            return Ok(None);
        }
        let Some(key_bytes) = iter.key() else { return Ok(None) };
        if !key_bytes.starts_with(&seek.as_bytes()[..NodeKey::COORDINATE_PREFIX_LEN]) {
            return Ok(None);
        }
        let key = NodeKey::ref_from_bytes(key_bytes).map_err(|e| StoreError::DataInconsistency(format!("umc node key: {e}")))?;
        let Some(value_bytes) = iter.value() else { return Ok(None) };
        let record = decode_node(value_bytes).map_err(|e| {
            StoreError::DataInconsistency(format!(
                "umc node value at (k {k}, h {}, j {}, version {}): {e}",
                coord.h,
                coord.j,
                key.version()
            ))
        })?;
        Ok(Some(VersionedNode { version: key.version(), record }))
    }

    fn metadata(&self, k: KType, version: u64) -> StoreResult<Option<VersionMetadata>> {
        let key = VersionKey::new(self.version_prefix, k, version);
        let Some(bytes) = self.db.get(key).map_err(StoreError::DbError)? else { return Ok(None) };
        let metadata = decode_metadata(&bytes)
            .map_err(|e| StoreError::DataInconsistency(format!("umc version metadata at (k {k}, version {version}): {e}")))?;
        Ok(Some(metadata))
    }

    fn latest_version(&self, k: KType) -> StoreResult<Option<u64>> {
        let seek = VersionKey::seek_latest(self.version_prefix, k);
        let mut iter = self.db.raw_iterator();
        iter.seek(seek);
        if !iter.valid() {
            iter.status().map_err(StoreError::DbError)?;
            return Ok(None);
        }
        let Some(key_bytes) = iter.key() else { return Ok(None) };
        if !key_bytes.starts_with(&seek.as_bytes()[..VersionKey::K_PREFIX_LEN]) {
            return Ok(None);
        }
        let key = VersionKey::ref_from_bytes(key_bytes).map_err(|e| StoreError::DataInconsistency(format!("umc version key: {e}")))?;
        Ok(Some(key.version()))
    }
}

impl<T: Clone + ValueWire, S: Score + ScoreWire> UmcTreeStore<T, S> for DbUmcTreeStore<T, S> {
    #[cfg(test)]
    fn register_version(&self, key: ConflictZoneColoringKey) -> StoreResult<u64> {
        // Idempotent at the store level: the map's standalone register always
        // reserves, so a key that is already registered must be answered from
        // the map instead.
        match self.anchors.get(&key)? {
            Some(version) => Ok(version),
            None => self.anchors.register(&key),
        }
    }

    #[cfg(test)]
    fn allocate(&self) -> StoreResult<u64> {
        self.anchors.allocate()
    }

    fn reserve_transient_id(&self) -> StoreResult<u64> {
        self.anchors.reserve()
    }

    fn publish(&self, k: KType, publish: PublishedVersion<T, S>) -> StoreResult<u64> {
        self.commit_publish(k, &publish)
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::panic::{AssertUnwindSafe, catch_unwind};

    use super::*;
    use kaspa_database::create_temp_db;
    use kaspa_database::prelude::{ConnBuilder, DbKey, VersionNamespaces};

    use super::super::records::LeafScore;
    use super::super::test_support::{AnchorInput, anchor_key};

    type Store = DbUmcTreeStore<u64, i64>;

    /// Version map over `db` with the conflict-zone namespaces, caching at
    /// most `anchors` entries.
    fn version_map(db: Arc<DB>, anchors: usize) -> VersionMap<ConflictZoneColoringKey> {
        VersionMap::new(
            db,
            VersionNamespaces {
                entries: DatabaseStorePrefixes::DagKnightConflictZoneVersions.into(),
                counter: DatabaseStorePrefixes::DagKnightConflictZoneCounter.into(),
            },
            anchors,
        )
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
    /// layout: point reads, newest-first reads, metadata and the default
    /// traversal methods.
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
        assert_eq!(store.latest_version(0).unwrap(), Some(version));
        assert_eq!(store.latest_node(0, NodeCoord { h: 0, j: 0 }).unwrap().map(|vn| vn.version), Some(version));
        assert_eq!(store.minimum_score(0, version).unwrap(), Some(4));
        assert_eq!(store.scores(0, version).unwrap(), leaf_scores(&[(42, 2)]));
    }

    /// latest_node returns the newest record of a coordinate; older versions stay readable.
    #[test]
    fn latest_node_newest_first() {
        let (_lt, store) = make_store();
        let first = store.allocate().unwrap();
        store.publish(0, sample_version(first, 10)).unwrap();
        let second = store.allocate().unwrap();
        store.publish(0, sample_version(second, 11)).unwrap();
        assert_eq!(second, first + 1, "allocations take consecutive ids off the shared space");

        let latest = store.latest_node(0, NodeCoord { h: 0, j: 0 }).unwrap().unwrap();
        assert_eq!(latest.version, second);
        assert!(matches!(latest.record, NodeRecord::Leaf { value: 11, .. }));
        assert!(matches!(
            store.get_node(0, NodeRef { version: first, h: 0, j: 0 }).unwrap(),
            Some(NodeRecord::Leaf { value: 10, .. })
        ));
        assert!(store.latest_node(0, NodeCoord { h: 5, j: 3 }).unwrap().is_none());
    }

    /// Identical `(h, j)` records under different ks stay distinct: each k
    /// keeps its own metadata and latest version.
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
        assert_eq!(store.latest_version(0).unwrap(), Some(v0));
        assert_eq!(store.latest_version(1).unwrap(), Some(v1));
        assert_eq!(store.latest_version(2).unwrap(), None);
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
        let key = NodeKey::new(prefix, 0, 0, 0, version);
        store.db.put(key, [9u8; 8].as_slice()).unwrap();
        let error = store.get_node(0, NodeRef { version, h: 0, j: 0 }).unwrap_err();
        let StoreError::DataInconsistency(message) = &error else { panic!("expected DataInconsistency, got {error:?}") };
        assert!(
            message.contains("k 0") && message.contains("h 0") && message.contains("j 0") && message.contains("version 0"),
            "{message}"
        );
    }

    /// A state published under a registered key publishes at its resolved id:
    /// the metadata lives at `(k, id)`, `resolve_anchor` agrees, neither the
    /// publish nor its rejection advances an id, and both the early resolve
    /// and the store's edge guard refuse a second publication.
    #[test]
    fn publish_at_the_registered_id() {
        let (_lt, db) = create_temp_db!(ConnBuilder::default().with_files_limit(10));
        let key = anchor_key(AnchorInput { root: 1, pov: 2, k: 0 });
        let store = Store::new(db.clone(), version_map(db, 0));
        let id = store.register_version(key.clone()).unwrap();
        assert_eq!(id, 0);
        assert_eq!(store.resolve_publish_id(0, &key).unwrap(), id, "the unpublished id resolves");
        assert_eq!(store.publish(0, sample_version(id, 42)).unwrap(), id);
        assert_eq!(store.resolve_anchor(&key).unwrap(), Some(id));
        assert_eq!(store.metadata(0, id).unwrap().map(|m| m.blue_count), Some(1));
        assert_eq!(store.scores(0, id).unwrap(), leaf_scores(&[(42, 2)]), "the key resolves to the state published at its id");
        assert_eq!(
            store.register_version(anchor_key(AnchorInput { root: 1, pov: 4, k: 0 })).unwrap(),
            id + 1,
            "the publish advanced no id"
        );

        // The early rejection at resolve time.
        let error = store.resolve_publish_id(0, &key).unwrap_err();
        assert!(matches!(error, StoreError::KeyAlreadyExists(_)));
        // The edge guard at the store.
        let error = store.publish(0, sample_version(id, 43)).unwrap_err();
        assert!(matches!(error, StoreError::KeyAlreadyExists(_)));
        assert_eq!(store.scores(0, id).unwrap(), leaf_scores(&[(42, 2)]), "a rejected publish overwrites nothing");
        assert_eq!(
            store.register_version(anchor_key(AnchorInput { root: 1, pov: 5, k: 0 })).unwrap(),
            id + 2,
            "a rejected publish advances no id"
        );
    }

    /// Resolving a key that was never registered is `KeyNotFound` and nothing
    /// was ever written: no metadata, no marker, no cached entry.
    #[test]
    fn resolve_without_registration_is_rejected() {
        let (_lt, db) = create_temp_db!(ConnBuilder::default().with_files_limit(10));
        let key = anchor_key(AnchorInput { root: 1, pov: 3, k: 0 });
        let store = Store::new(db.clone(), version_map(db.clone(), 0));
        let error = store.resolve_publish_id(0, &key).unwrap_err();
        assert!(matches!(error, StoreError::KeyNotFound(_)));

        let counter: u8 = DatabaseStorePrefixes::DagKnightConflictZoneCounter.into();
        let mut any_marker = vec![counter];
        any_marker.extend_from_slice(&0u64.to_be_bytes());
        assert_eq!(db.get(any_marker).unwrap(), None, "no id was marked");
        assert_eq!(store.metadata(0, 0).unwrap(), None, "the state was not published");
        assert_eq!(store.resolve_anchor(&key).unwrap(), None, "the key was not registered");
        assert!(!store.anchors.is_cached(&key), "the cache holds no registration");
    }

    /// An anchor of another k panics at resolve time, before anything is built
    /// or written: it marks no new id and leaves no metadata behind, while the
    /// registration itself stands.
    #[test]
    fn anchor_of_other_k_is_rejected() {
        let (_lt, db) = create_temp_db!(ConnBuilder::default().with_files_limit(10));
        let key = anchor_key(AnchorInput { root: 1, pov: 1, k: 1 });
        let store = Store::new(db.clone(), version_map(db.clone(), 2));
        let id = store.register_version(key.clone()).unwrap();
        let counter: u8 = DatabaseStorePrefixes::DagKnightConflictZoneCounter.into();
        let mut registered_marker = vec![counter];
        registered_marker.extend_from_slice(&id.to_be_bytes());
        assert!(db.get(registered_marker).unwrap().is_some(), "the registration marked its id");

        let resolved = catch_unwind(AssertUnwindSafe(|| store.resolve_publish_id(0, &key)));
        let payload = resolved.expect_err("an anchor of another k panics");
        assert!(payload.downcast_ref::<String>().is_some_and(|message| message.contains("names k 1")), "{payload:?}");

        let mut next_marker = vec![counter];
        next_marker.extend_from_slice(&(id + 1).to_be_bytes());
        assert_eq!(db.get(next_marker).unwrap(), None, "no new id was marked");
        assert_eq!(store.metadata(0, id).unwrap(), None, "the state was not published");
        assert_eq!(store.resolve_anchor(&key).unwrap(), Some(id), "the registration stands");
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

    /// Publication writes one empty-valued record-index key per record, keyed
    /// by the published version: `84 | be(version) | k | h | j`.
    #[test]
    fn publish_writes_the_record_index() {
        let (_lt, store) = make_store();
        let version = store.allocate().unwrap();
        store.publish(0, sample_version(version, 42)).unwrap();
        let sample = sample_version(version, 42);

        let prefix: u8 = DatabaseStorePrefixes::DagKnightUmcRecordIndex.into();
        for coord in sample.records.keys() {
            let mut key = vec![prefix];
            key.extend_from_slice(&version.to_be_bytes());
            key.extend_from_slice(&0u16.to_be_bytes());
            key.extend_from_slice(&coord.h.to_be_bytes());
            key.extend_from_slice(&coord.j.to_be_bytes());
            assert_eq!(store.db.get(&key).unwrap(), Some(vec![]), "index key of (h {}, j {})", coord.h, coord.j);
        }

        // The index prefix holds exactly one key per published record.
        let mut expected: Vec<Vec<u8>> =
            sample.records.keys().map(|coord| RecordIndexKey::new(prefix, version, 0, coord.h, coord.j).as_bytes().to_vec()).collect();
        expected.sort();
        let mut actual = Vec::new();
        let mut iter = store.db.raw_iterator();
        iter.seek(vec![prefix]);
        while iter.valid() {
            let Some(key) = iter.key() else { break };
            if !key.starts_with(&[prefix]) {
                break;
            }
            actual.push(key.to_vec());
            iter.next();
        }
        assert_eq!(actual, expected);
    }
}
