//! Memory representation of the UMC tree: a bounded cache used by the facade
//! as its cache level, and an exact unbounded store for tests and ephemeral use.

use std::cell::Cell;
use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap};

use kaspa_consensus_core::KType;
use kaspa_database::prelude::{StoreError, StoreResult};
use kaspa_database::registry::DatabaseStorePrefixes;

use super::api::{PublishedVersion, UmcTreeStore, UmcTreeStoreReader};
use super::builder::{OpenTree, TreeBuilder};
use super::keys::{NodeKey, VersionKey};
use super::records::{NodeCoord, NodeRecord, NodeRef, Score, VersionMetadata, VersionedNode};
use crate::model::stores::conflict_zone_coloring::ConflictZoneColoringKey;

/// Extracts the ordering version from a cache key.
pub(crate) trait HasVersion {
    /// Logical version driving eviction order.
    fn version(&self) -> u64;
}

impl HasVersion for NodeKey {
    fn version(&self) -> u64 {
        NodeKey::version(self)
    }
}

impl HasVersion for VersionKey {
    fn version(&self) -> u64 {
        VersionKey::version(self)
    }
}

/// BTreeMap keyed by the exact storage key (DB-shaped ordering) plus a
/// version-ordered eviction index. Capacity is an entry count: eviction removes
/// the globally lowest version first, and an insert at capacity that does not
/// sort above the current minimum is not admitted.
pub(crate) struct BoundedCache<K: Ord + Copy + HasVersion + AsRef<[u8]>, V> {
    /// Retained entries in storage-key order.
    entries: BTreeMap<K, V>,
    /// Eviction order: `(version, key)` ascending; the first entry evicts first.
    evict_order: BTreeMap<(u64, K), ()>,
    /// Maximum number of retained entries.
    capacity: usize,
}

impl<K: Ord + Copy + HasVersion + AsRef<[u8]>, V> BoundedCache<K, V> {
    /// Cache holding at most `capacity` entries; asserts `capacity > 0`.
    pub(crate) fn new(capacity: usize) -> Self {
        assert!(capacity > 0);
        Self { entries: BTreeMap::new(), evict_order: BTreeMap::new(), capacity }
    }

    /// Number of retained entries.
    pub(crate) fn len(&self) -> usize {
        debug_assert_eq!(self.entries.len(), self.evict_order.len(), "both indexes must agree");
        self.entries.len()
    }

    /// Entry at the exact `key`, or `None` on a miss.
    pub(crate) fn get(&self, key: &K) -> Option<&V> {
        self.entries.get(key)
    }

    /// Insert with the admission guard and capacity eviction: at capacity the
    /// globally coldest entry is evicted to make room, unless the new entry
    /// itself is the coldest, in which case it is not admitted. Re-inserting an
    /// already-present key is a caller bug (asserted in debug builds).
    pub(crate) fn insert(&mut self, key: K, value: V) {
        debug_assert!(!self.entries.contains_key(&key), "duplicate cache key insert");
        let order = (key.version(), key);
        if self.len() >= self.capacity {
            let Some(first) = self.evict_order.first_entry() else {
                return;
            };
            if order <= *first.key() {
                // Do not admit an entry that would be the next eviction candidate.
                return;
            }
            let ((_, evicted), ()) = first.remove_entry();
            self.entries.remove(&evicted);
        }
        self.entries.insert(key, value);
        self.evict_order.insert(order, ());
    }

    /// First entry at or after `seek` whose key matches `prefix_len` bytes of
    /// `seek`; `None` when no such entry exists.
    pub(crate) fn latest_matching(&self, seek: &K, prefix_len: usize) -> Option<(&K, &V)> {
        self.entries.range(seek..).next().filter(|(k, _)| k.as_ref().get(..prefix_len) == seek.as_ref().get(..prefix_len))
    }

    /// Drop all entries whose version satisfies `is_dead`; returns the count
    /// removed. Both indexes stay in agreement.
    pub(crate) fn remove_versions(&mut self, is_dead: impl Fn(u64) -> bool) -> usize {
        let dead: Vec<K> = self.entries.keys().filter(|k| is_dead(k.version())).copied().collect();
        let count = dead.len();
        for key in dead {
            self.evict_order.remove(&(key.version(), key));
            self.entries.remove(&key);
        }
        count
    }
}

/// Exact unbounded in-memory store: the node and version maps are [`BoundedCache`]
/// instances with unlimited capacity, keyed exactly as the DB level keys them; the
/// anchor map is keyed by the anchor key itself.
///
/// Reads never fail and nothing is ever evicted; the store suits tests and
/// ephemeral use. `begin` panics on an unknown anchor version (the builder
/// expects anchor metadata to exist), while the trait methods return
/// `Option`/`StoreResult`. Registration and the id counter share one id
/// space per store instance, independent of the DB level's namespaces.
pub struct MemoryUmcTreeStore<T, S> {
    /// Version-id allocator image; ids are handed out monotonically and never
    /// reused: registrations, allocations and transient reservations all draw
    /// from it. Only the test-only reservation path reads it directly.
    #[cfg_attr(not(test), allow(dead_code))]
    next_version_id: Cell<u64>,
    /// Published node records keyed exactly as the DB level keys them.
    nodes: RefCell<BoundedCache<NodeKey, NodeRecord<T, S>>>,
    /// Published version metadata keyed exactly as the DB level keys it.
    versions: RefCell<BoundedCache<VersionKey, VersionMetadata>>,
    /// Anchor entries: anchor key to its registered version id.
    anchors: RefCell<HashMap<ConflictZoneColoringKey, u64>>,
}

impl<T, S> Default for MemoryUmcTreeStore<T, S> {
    fn default() -> Self {
        Self {
            next_version_id: Cell::new(0),
            nodes: RefCell::new(BoundedCache::new(usize::MAX)),
            versions: RefCell::new(BoundedCache::new(usize::MAX)),
            anchors: RefCell::new(HashMap::new()),
        }
    }
}

impl<T: Clone, S: Score> MemoryUmcTreeStore<T, S> {
    /// Empty store with the version counter at zero.
    pub fn new() -> Self {
        Self::default()
    }

    /// Start a working tree in partition `k` from scratch, or extending the
    /// published state named by `open.extends`, publishing at
    /// `open.publishes_at`; panics on an unknown anchor version.
    pub fn begin(&self, k: KType, open: OpenTree) -> TreeBuilder<'_, T, S, Self> {
        TreeBuilder::begin(self, k, open)
    }
}

impl<T: Clone, S: Score> UmcTreeStoreReader<T, S> for MemoryUmcTreeStore<T, S> {
    fn resolve_anchor(&self, anchor: &ConflictZoneColoringKey) -> StoreResult<Option<u64>> {
        Ok(self.anchors.borrow().get(anchor).copied())
    }

    fn get_node(&self, k: KType, node: NodeRef) -> StoreResult<Option<NodeRecord<T, S>>> {
        let key = NodeKey::new(DatabaseStorePrefixes::DagKnightUmcNodes.into(), k, node.h, node.j, node.version);
        Ok(self.nodes.borrow().get(&key).cloned())
    }

    fn latest_node(&self, k: KType, coord: NodeCoord) -> StoreResult<Option<VersionedNode<T, S>>> {
        let prefix: u8 = DatabaseStorePrefixes::DagKnightUmcNodes.into();
        let seek = NodeKey::seek_latest(prefix, k, coord.h, coord.j);
        Ok(self
            .nodes
            .borrow()
            .latest_matching(&seek, NodeKey::COORDINATE_PREFIX_LEN)
            .map(|(key, record)| VersionedNode { version: key.version(), record: record.clone() }))
    }

    fn metadata(&self, k: KType, version: u64) -> StoreResult<Option<VersionMetadata>> {
        let key = VersionKey::new(DatabaseStorePrefixes::DagKnightUmcVersions.into(), k, version);
        Ok(self.versions.borrow().get(&key).cloned())
    }

    fn latest_version(&self, k: KType) -> StoreResult<Option<u64>> {
        let seek = VersionKey::seek_latest(DatabaseStorePrefixes::DagKnightUmcVersions.into(), k);
        Ok(self.versions.borrow().latest_matching(&seek, VersionKey::K_PREFIX_LEN).map(|(key, _)| key.version()))
    }
}

impl<T: Clone, S: Score> UmcTreeStore<T, S> for MemoryUmcTreeStore<T, S> {
    #[cfg(test)]
    fn register_version(&self, key: ConflictZoneColoringKey) -> StoreResult<u64> {
        if let Some(&version) = self.anchors.borrow().get(&key) {
            return Ok(version);
        }
        let version = self.next_version_id.get();
        self.next_version_id.set(version + 1);
        self.anchors.borrow_mut().insert(key, version);
        Ok(version)
    }

    #[cfg(test)]
    fn allocate(&self) -> StoreResult<u64> {
        let version = self.next_version_id.get();
        self.next_version_id.set(version + 1);
        Ok(version)
    }

    #[cfg(test)]
    fn reserve_transient_id(&self) -> StoreResult<u64> {
        let version = self.next_version_id.get();
        self.next_version_id.set(version + 1);
        Ok(version)
    }

    fn publish(&self, k: KType, publish: PublishedVersion<T, S>) -> StoreResult<u64> {
        if self.metadata(k, publish.version)?.is_some() {
            return Err(StoreError::KeyAlreadyExists(format!("umc version {} (k {k})", publish.version)));
        }
        let node_prefix: u8 = DatabaseStorePrefixes::DagKnightUmcNodes.into();
        let mut nodes = self.nodes.borrow_mut();
        for (coord, record) in publish.records.iter() {
            nodes.insert(NodeKey::new(node_prefix, k, coord.h, coord.j, publish.version), record.clone());
        }
        self.versions
            .borrow_mut()
            .insert(VersionKey::new(DatabaseStorePrefixes::DagKnightUmcVersions.into(), k, publish.version), publish.metadata);
        Ok(publish.version)
    }
}

#[cfg(test)]
mod tests {
    use std::panic::{AssertUnwindSafe, catch_unwind};

    use super::*;
    use kaspa_database::prelude::StoreError;

    use super::super::test_support::{AnchorInput, anchor_key, register};

    /// Versions of one coordinate, newest first, by repeated newest-first probes.
    fn coordinate_versions(cache: &BoundedCache<NodeKey, u64>, prefix: u8, k: u16, h: u16, j: u64) -> Vec<u64> {
        let mut seek = NodeKey::seek_latest(prefix, k, h, j);
        let mut out = Vec::new();
        while let Some((key, _)) = cache.latest_matching(&seek, NodeKey::COORDINATE_PREFIX_LEN) {
            let version = key.version();
            out.push(version);
            if version == 0 {
                break;
            }
            seek = NodeKey::new(prefix, k, h, j, version - 1);
        }
        out
    }

    /// Capacity eviction removes the globally lowest version first, keeps the
    /// coordinate's newest suffix, and never crosses the k partition.
    #[test]
    fn capacity_evicts_oldest_version_first() {
        let prefix: u8 = DatabaseStorePrefixes::DagKnightUmcNodes.into();
        let mut cache = BoundedCache::<NodeKey, u64>::new(3);
        for version in 0..3u64 {
            cache.insert(NodeKey::new(prefix, 0, 0, 0, version), version);
        }
        assert_eq!(cache.len(), 3);
        // Version 3 evicts version 0 (globally coldest).
        cache.insert(NodeKey::new(prefix, 0, 0, 0, 3), 3);
        assert_eq!(cache.len(), 3);
        assert_eq!(cache.get(&NodeKey::new(prefix, 0, 0, 0, 0)), None);
        // A k=1 coordinate evicts version 1 (next coldest), not the k=0 newest.
        cache.insert(NodeKey::new(prefix, 1, 0, 0, 4), 4);
        assert_eq!(cache.len(), 3);
        assert_eq!(cache.get(&NodeKey::new(prefix, 0, 0, 0, 1)), None);
        assert_eq!(coordinate_versions(&cache, prefix, 0, 0, 0), vec![3, 2]);
        assert_eq!(coordinate_versions(&cache, prefix, 1, 0, 0), vec![4]);
    }

    /// Newest-suffix (up-set) invariant under cross-k capacity pressure: for every
    /// coordinate, the retained versions are the newest suffix of that coordinate's
    /// publish history.
    #[test]
    fn newest_suffix_upset_under_cross_k_pressure() {
        let prefix: u8 = DatabaseStorePrefixes::DagKnightUmcNodes.into();
        let capacity = 6;
        let mut cache = BoundedCache::<NodeKey, u64>::new(capacity);
        // Interleaved publishes across ks and coordinates with globally ascending versions.
        let writes: &[(u16, u16, u64, u64)] = &[
            (0, 0, 0, 0),
            (1, 0, 0, 1),
            (0, 0, 1, 2),
            (2, 1, 5, 3),
            (1, 0, 1, 4),
            (0, 2, 0, 5),
            (2, 1, 5, 6),
            (0, 0, 0, 7),
            (1, 3, 2, 8),
            (2, 1, 6, 9),
        ];
        let mut histories: std::collections::BTreeMap<(u16, u16, u64), Vec<u64>> = std::collections::BTreeMap::new();
        for &(k, h, j, version) in writes {
            cache.insert(NodeKey::new(prefix, k, h, j, version), version);
            histories.entry((k, h, j)).or_default().push(version);
        }
        assert_eq!(cache.len(), capacity, "cache must be at capacity after more writes than capacity");
        for (&(k, h, j), history) in &histories {
            let retained = coordinate_versions(&cache, prefix, k, h, j);
            let expected: Vec<u64> = history.iter().rev().take(retained.len()).copied().collect();
            assert_eq!(
                retained, expected,
                "coordinate (k {k}, h {h}, j {j}): retained {retained:?} is not the newest suffix of history {history:?}"
            );
        }
    }

    /// An insert at capacity whose version is below the current global minimum
    /// is not admitted: it would be the next eviction candidate.
    #[test]
    fn insert_below_global_min_not_admitted() {
        let prefix: u8 = DatabaseStorePrefixes::DagKnightUmcNodes.into();
        let mut cache = BoundedCache::<NodeKey, u64>::new(2);
        cache.insert(NodeKey::new(prefix, 0, 0, 0, 5), 5);
        cache.insert(NodeKey::new(prefix, 0, 0, 0, 7), 7);
        cache.insert(NodeKey::new(prefix, 0, 0, 0, 3), 3);
        assert_eq!(cache.len(), 2);
        assert_eq!(cache.get(&NodeKey::new(prefix, 0, 0, 0, 3)), None, "below-minimum insert must be rejected");
        assert_eq!(coordinate_versions(&cache, prefix, 0, 0, 0), vec![7, 5]);
    }

    /// `remove_versions` drops exactly the entries whose version satisfies the
    /// predicate and reports their count; a fully dead cache answers no probes.
    #[test]
    fn remove_versions_removes_exactly_the_dead() {
        let prefix: u8 = DatabaseStorePrefixes::DagKnightUmcNodes.into();
        let mut cache = BoundedCache::<NodeKey, u64>::new(100);
        for version in 1..=5u64 {
            cache.insert(NodeKey::new(prefix, version as u16, 0, version, version), version);
        }
        assert_eq!(cache.remove_versions(|v| v < 3), 2);
        assert_eq!(cache.len(), 3);
        for version in 1..=2u64 {
            assert_eq!(
                cache.get(&NodeKey::new(prefix, version as u16, 0, version, version)),
                None,
                "dead version {version} must be gone"
            );
        }
        for version in 3..=5u64 {
            assert!(
                cache.get(&NodeKey::new(prefix, version as u16, 0, version, version)).is_some(),
                "live version {version} must remain"
            );
        }
        assert_eq!(cache.remove_versions(|_| true), 3);
        assert_eq!(cache.len(), 0);
        let seek = NodeKey::seek_latest(prefix, 3, 0, 3);
        assert!(cache.latest_matching(&seek, NodeKey::COORDINATE_PREFIX_LEN).is_none(), "an empty cache answers no latest probes");
    }

    /// A capacity-1 cache repeatedly fed newer versions of one coordinate
    /// always answers `latest_matching` with the newest: each admission evicts
    /// the older version of the same coordinate, never the reverse.
    #[test]
    fn capacity_one_same_coordinate_always_newest() {
        let prefix: u8 = DatabaseStorePrefixes::DagKnightUmcNodes.into();
        let mut cache = BoundedCache::<NodeKey, u64>::new(1);
        for version in 0..6u64 {
            cache.insert(NodeKey::new(prefix, 0, 2, 1, version), version);
            let seek = NodeKey::seek_latest(prefix, 0, 2, 1);
            let (key, value) = cache.latest_matching(&seek, NodeKey::COORDINATE_PREFIX_LEN).unwrap();
            assert_eq!(key.version(), version);
            assert_eq!(*value, version);
            assert_eq!(cache.len(), 1);
        }
    }

    /// Resolving an anchor that was never registered fails with `KeyNotFound`
    /// and leaves nothing written: no registration, no metadata, no records.
    #[test]
    fn resolve_without_registration_writes_nothing() {
        let store = MemoryUmcTreeStore::<u64, i64>::new();
        let key = anchor_key(AnchorInput { root: 1, pov: 9, k: 0 });
        let error = store.resolve_publish_id(0, &key).unwrap_err();
        assert!(matches!(error, StoreError::KeyNotFound(_)));
        assert_eq!(store.resolve_anchor(&key).unwrap(), None, "no registration appeared");
        assert_eq!(store.latest_version(0).unwrap(), None, "no state was published");
    }

    /// The memory store keeps the first registration of a key: registering it
    /// again returns the same id without burning a new one, and the state
    /// publishes at that id.
    #[test]
    fn publish_registers_anchor() {
        let store = MemoryUmcTreeStore::<u64, i64>::new();
        let key = anchor_key(AnchorInput { root: 1, pov: 2, k: 0 });
        assert_eq!(store.resolve_anchor(&key).unwrap(), None);

        let registered = register(&store, 0, key.clone()).unwrap();
        assert_eq!(store.resolve_anchor(&key).unwrap(), Some(registered));
        assert_eq!(store.minimum_score(0, registered).unwrap(), Some(0), "the key resolves to the state published at its id");
        assert_eq!(store.register_version(key.clone()).unwrap(), registered, "re-registering burns no id");
        // The early rejection: the id already names a published state.
        let error = store.resolve_publish_id(0, &key).unwrap_err();
        assert!(matches!(error, StoreError::KeyAlreadyExists(_)));
        // The edge guard: a second state built at the same id is refused. It
        // extends nothing: an id is single-use, so no real flow extends and
        // publishes at one id.
        let mut b = store.begin(0, OpenTree { extends: None, publishes_at: registered });
        b.append_leaf(7);
        let error = b.publish().unwrap_err();
        assert!(matches!(error, StoreError::KeyAlreadyExists(_)));
        assert_eq!(store.resolve_anchor(&key).unwrap(), Some(registered), "the first registration stands");
        let other = anchor_key(AnchorInput { root: 1, pov: 3, k: 0 });
        assert_eq!(store.register_version(other).unwrap(), registered + 1, "ids keep increasing");
    }

    /// An anchor names the partition its state publishes into. A mismatch
    /// panics at resolve time, before anything is built or written, so it
    /// cannot poison the registration.
    #[test]
    fn anchor_of_other_k_is_rejected() {
        let store = MemoryUmcTreeStore::<u64, i64>::new();
        let key = anchor_key(AnchorInput { root: 1, pov: 1, k: 1 });
        let id = store.register_version(key.clone()).unwrap();
        let resolved = catch_unwind(AssertUnwindSafe(|| store.resolve_publish_id(0, &key)));
        let payload = resolved.expect_err("an anchor of another k panics");
        assert!(payload.downcast_ref::<String>().is_some_and(|message| message.contains("names k 1")), "{payload:?}");
        assert_eq!(store.resolve_anchor(&key).unwrap(), Some(id), "the registration stands");
        assert_eq!(store.latest_version(0).unwrap(), None, "the state was not published");
    }

    /// A transient reservation consumes an id off the memory store's counter:
    /// two reservations are distinct, and a following allocation is distinct
    /// from both and strictly greater. Kills a reserve that hands the same id
    /// out every time or leaves the counter unmoved.
    #[test]
    fn transient_reserve_consumes_ids_from_the_counter() {
        let store = MemoryUmcTreeStore::<u64, i64>::new();
        let first = store.reserve_transient_id().unwrap();
        let second = store.reserve_transient_id().unwrap();
        assert_ne!(first, second, "two transient reservations take distinct ids");

        let next = store.allocate().unwrap();
        assert_ne!(next, first, "a transient id is never re-issued as an allocation");
        assert_ne!(next, second, "the second transient id is never re-issued either");
        assert!(next > second, "allocations continue strictly past the transient reservations");
    }
}
