//! Versioned UMC segment tree storage: an ordinary binary min-tree with lazy
//! range additions, published as immutable k-partitioned records across three
//! storage levels.
//!
//! Nodes are identified by level `h` and position `j`; a node covers the leaf
//! range `[j << h, (j+1) << h)`. Records are immutable once published and live
//! in byte-keyed stores: keys are fixed-width big-endian zerocopy structs
//! partitioned by k, so bytewise order equals numeric order and a forward scan
//! at one coordinate yields its records newest first (versions are stored
//! reversed, `u64::MAX - version`).
//!
//! The levels:
//!
//! * memory ([`MemoryUmcTreeStore`]): exact and unbounded, for tests and ephemeral use;
//! * database ([`DbUmcTreeStore`]): rocksdb via the kaspa-database Stores API, fixed-layout zerocopy wire values;
//! * facade ([`UmcTreeStores`]): bounded caches with transparent DB fallback,
//!   the production singleton across all k. Its module doc carries the
//!   normative newest-suffix invariant that makes cache hits authoritative.
//!
//! The levels are generic over the leaf value `T` and the score arithmetic
//! `S`; the Dagknight UMC instantiates `T = Hash` and `S = SignedWork`.

mod api;
mod builder;
mod db;
mod keys;
mod mem;
mod records;
mod speculative;
mod stores;

pub use api::{PublishedVersion, UmcTreeStore, UmcTreeStoreReader};
pub use builder::{AncestryProbe, Arrival, DeltaOutcome, OpenTree, TreeBuilder};
pub(crate) use db::ANCHOR_CACHE_ENTRIES;
pub use db::DbUmcTreeStore;
pub use keys::{NodeKey, RevVersion, VersionKey};
pub use mem::MemoryUmcTreeStore;
pub use records::{
    LeafScore, NodeCoord, NodeRecord, NodeRef, Score, ScoreWire, SignedWorkWire, ValueWire, VersionMetadata, VersionedNode,
    collect_scores,
};
pub use speculative::{SpeculativeEntry, SpeculativeKey};
pub use stores::{Capacities, UmcTreeStores};

/// Test helpers for anchored states: the zone and block an anchor key names, the
/// key built from them, and a one-leaf state published under a registered key.
#[cfg(test)]
pub(crate) mod test_support {
    use std::sync::Arc;

    use kaspa_consensus_core::KType;
    use kaspa_database::create_temp_db;
    use kaspa_database::prelude::{CachePolicy, ConnBuilder, StoreResult, VersionMap, VersionNamespaces};
    use kaspa_database::registry::DatabaseStorePrefixes;
    use kaspa_database::utils::DbLifetime;
    use kaspa_hashes::Hash;

    use crate::model::stores::conflict_zone_coloring::DbConflictZoneColoringStore;

    use super::{Capacities, OpenTree, TreeBuilder, UmcTreeStore, UmcTreeStores};
    use crate::model::stores::conflict_zone_coloring::ConflictZoneColoringKey;
    use crate::processes::dagknight::umc_voting::SignedWork;

    /// The zone and the block an anchor key names, as `u64` words.
    pub(crate) struct AnchorInput {
        /// Word the zone's root hash is built from.
        pub(crate) root: u64,
        /// Word the point-of-view block hash is built from.
        pub(crate) pov: u64,
        /// Partition of the zone.
        pub(crate) k: KType,
    }

    /// Committed anchor key of block `pov` in the zone rooted at `root` at `k`.
    pub(crate) fn anchor_key(input: AnchorInput) -> ConflictZoneColoringKey {
        ConflictZoneColoringKey::new(Hash::from_u64_word(input.root), Hash::from_u64_word(input.pov), input.k, false)
    }

    /// Publish, from scratch in partition `k`, the one-leaf state a builder
    /// writes for a tree's first leaf (of value `0`) under `anchor`: register
    /// the key, resolve its id, and publish at it; returns that id.
    pub(crate) fn register<St: UmcTreeStore<u64, i64>>(store: &St, k: KType, anchor: ConflictZoneColoringKey) -> StoreResult<u64> {
        store.register_version(anchor.clone())?;
        let publishes_at = store.resolve_publish_id(k, &anchor)?;
        let mut builder = TreeBuilder::begin(store, k, OpenTree { extends: None, publishes_at });
        builder.append_leaf(0);
        builder.publish()
    }

    /// A per-rig UMC tree facade over its own temporary database and standalone
    /// version map (16 cached anchor entries, 4096 node and 1024 metadata
    /// cache entries). Committed fills in the rig build states into it; the
    /// caller drops the returned lifetime last.
    pub(crate) fn test_facade() -> (DbLifetime, Arc<UmcTreeStores<Hash, SignedWork>>) {
        let (lt, db) = create_temp_db!(ConnBuilder::default().with_files_limit(10));
        let versions = VersionMap::new(
            db.clone(),
            VersionNamespaces {
                entries: DatabaseStorePrefixes::DagKnightConflictZoneVersions.into(),
                counter: DatabaseStorePrefixes::DagKnightConflictZoneCounter.into(),
            },
            16,
        );
        (lt, Arc::new(UmcTreeStores::new(db, versions, Capacities { nodes: 4096, metadata: 1024 })))
    }

    /// The facade of [`test_facade`] plus a committed coloring store over the
    /// same database and version map: the production id-image sharing, for
    /// rigs that both insert colorings and vote. Two separate images over one
    /// tree hand out colliding ids.
    pub(crate) fn test_facade_with_coloring() -> (DbLifetime, Arc<UmcTreeStores<Hash, SignedWork>>, Arc<DbConflictZoneColoringStore>) {
        let (lt, db) = create_temp_db!(ConnBuilder::default().with_files_limit(10));
        let versions = VersionMap::new(
            db.clone(),
            VersionNamespaces {
                entries: DatabaseStorePrefixes::DagKnightConflictZoneVersions.into(),
                counter: DatabaseStorePrefixes::DagKnightConflictZoneCounter.into(),
            },
            16,
        );
        let coloring = Arc::new(DbConflictZoneColoringStore::new(db.clone(), CachePolicy::Count(16), versions.clone()));
        (lt, Arc::new(UmcTreeStores::new(db, versions, Capacities { nodes: 4096, metadata: 1024 })), coloring)
    }
}
