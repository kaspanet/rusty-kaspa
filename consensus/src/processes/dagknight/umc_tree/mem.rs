//! An exact, unbounded in-memory UMC tree store for tests, keyed exactly as
//! the database level keys records.

use std::collections::HashMap;
use std::hash::Hash;
use std::sync::atomic::{AtomicU64, Ordering};

use kaspa_consensus_core::KType;
use kaspa_database::prelude::{StoreError, StoreResult};
use kaspa_database::registry::DatabaseStorePrefixes;
use parking_lot::Mutex;

use super::api::{PublishedVersion, UmcTreeStore, UmcTreeStoreReader};
use super::cache::BoundedCache;
use super::keys::{NodeKey, VersionKey};
use super::records::{NodeRecord, NodeRef, Score, VersionMetadata};
use crate::model::stores::conflict_zone_coloring::ConflictZoneColoringKey;
use crate::processes::dagknight::{AncestryProbe, OpenTree, TreeBuilder};

/// Exact unbounded in-memory store, keyed as the database level keys records.
///
/// Reads never fail and nothing is ever evicted. Registration and id allocation
/// draw from the store's own id space, independent of any database.
pub struct MemoryUmcTreeStore<T, S> {
    /// Next id to hand out; ids are never reused.
    next_version_id: AtomicU64,
    /// Published node records keyed exactly as the database level keys them.
    nodes: Mutex<BoundedCache<NodeKey, NodeRecord<T, S>>>,
    /// Published version metadata keyed exactly as the database level keys it.
    versions: Mutex<BoundedCache<VersionKey, VersionMetadata>>,
    /// Registered version id of each anchor key.
    anchors: Mutex<HashMap<ConflictZoneColoringKey, u64>>,
}

impl<T, S> Default for MemoryUmcTreeStore<T, S> {
    fn default() -> Self {
        Self {
            next_version_id: AtomicU64::new(0),
            nodes: Mutex::new(BoundedCache::new(usize::MAX)),
            versions: Mutex::new(BoundedCache::new(usize::MAX)),
            anchors: Mutex::new(HashMap::new()),
        }
    }
}

impl<T: Clone, S: Score> MemoryUmcTreeStore<T, S> {
    /// Empty store with the id counter at zero.
    pub fn new() -> Self {
        Self::default()
    }

    /// The next id off the store's own id space.
    fn next_id(&self) -> u64 {
        self.next_version_id.fetch_add(1, Ordering::Relaxed)
    }
}

impl<T: Clone + Eq + Hash, S: Score> MemoryUmcTreeStore<T, S> {
    /// Start a working tree in partition `k` from scratch, or extending the
    /// published state named by `open.extends`, publishing at
    /// `open.publishes_at` and consulting `is_ancestor` for chain navigation;
    /// panics on an unknown anchor version.
    pub fn begin<'a>(
        &'a self,
        k: KType,
        open: OpenTree,
        is_ancestor: impl Fn(AncestryProbe<'_, T>) -> bool + 'a,
    ) -> TreeBuilder<'a, T, S, Self> {
        TreeBuilder::begin(self, k, open, is_ancestor)
    }
}

impl<T: Clone, S: Score> UmcTreeStoreReader<T, S> for MemoryUmcTreeStore<T, S> {
    fn resolve_anchor(&self, anchor: &ConflictZoneColoringKey) -> StoreResult<Option<u64>> {
        Ok(self.anchors.lock().get(anchor).copied())
    }

    fn get_node(&self, k: KType, node: NodeRef) -> StoreResult<Option<NodeRecord<T, S>>> {
        let key = NodeKey::new(DatabaseStorePrefixes::DagKnightUmcNodes.into(), node.version, k, node.h, node.j);
        Ok(self.nodes.lock().get(&key).cloned())
    }

    fn metadata(&self, k: KType, version: u64) -> StoreResult<Option<VersionMetadata>> {
        let key = VersionKey::new(DatabaseStorePrefixes::DagKnightUmcVersions.into(), version, k);
        Ok(self.versions.lock().get(&key).cloned())
    }
}

impl<T: Clone, S: Score> UmcTreeStore<T, S> for MemoryUmcTreeStore<T, S> {
    fn register_version(&self, key: ConflictZoneColoringKey) -> StoreResult<u64> {
        let mut anchors = self.anchors.lock();
        if let Some(&version) = anchors.get(&key) {
            return Ok(version);
        }
        let version = self.next_id();
        anchors.insert(key, version);
        Ok(version)
    }

    fn allocate(&self) -> StoreResult<u64> {
        Ok(self.next_id())
    }

    fn publish(&self, k: KType, publish: PublishedVersion<T, S>) -> StoreResult<u64> {
        if self.metadata(k, publish.version)?.is_some() {
            return Err(StoreError::KeyAlreadyExists(format!("umc version {} (k {k})", publish.version)));
        }
        let node_prefix: u8 = DatabaseStorePrefixes::DagKnightUmcNodes.into();
        let mut nodes = self.nodes.lock();
        for (coord, record) in publish.records.iter() {
            nodes.insert(NodeKey::new(node_prefix, publish.version, k, coord.h, coord.j), record.clone());
        }
        self.versions
            .lock()
            .insert(VersionKey::new(DatabaseStorePrefixes::DagKnightUmcVersions.into(), publish.version, k), publish.metadata);
        Ok(publish.version)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use kaspa_database::prelude::StoreError;

    use super::super::test_support::{AnchorInput, anchor_key, register};
    use crate::processes::dagknight::AppendableSegmentTreeApi;

    /// The memory store keeps the first registration of a key: registering it
    /// again returns the same id without burning a new one, the state publishes
    /// at that id, and a second state at the same id is refused.
    #[test]
    fn publish_registers_anchor() {
        let store = MemoryUmcTreeStore::<u64, i64>::new();
        let key = anchor_key(AnchorInput { root: 1, pov: 2, k: 0 });
        assert_eq!(store.resolve_anchor(&key).unwrap(), None);

        let registered = register(&store, 0, key.clone()).unwrap();
        assert_eq!(store.resolve_anchor(&key).unwrap(), Some(registered));
        assert_eq!(store.minimum_score(0, registered).unwrap(), Some(0), "the key resolves to the state published at its id");
        assert_eq!(store.register_version(key.clone()).unwrap(), registered, "re-registering burns no id");
        // The edge guard: a second state built at the same id is refused. It
        // extends nothing: an id is single-use, so no real flow extends and
        // publishes at one id.
        let mut b = store.begin(0, OpenTree { extends: None, publishes_at: registered }, |_: AncestryProbe<'_, u64>| false);
        b.append_leaf(7);
        let error = b.publish().unwrap_err();
        assert!(matches!(error, StoreError::KeyAlreadyExists(_)));
        assert_eq!(store.resolve_anchor(&key).unwrap(), Some(registered), "the first registration stands");
        let other = anchor_key(AnchorInput { root: 1, pov: 3, k: 0 });
        assert_eq!(store.register_version(other).unwrap(), registered + 1, "ids keep increasing");
    }
}
