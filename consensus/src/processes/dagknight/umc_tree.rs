//! Versioned UMC segment tree storage: an ordinary binary min-tree with lazy
//! range additions, published as immutable k-partitioned records across storage
//! levels.
//!
//! Nodes are identified by level `h` and position `j`; a node covers the leaf
//! range `[j << h, (j+1) << h)`. Records are immutable once published and live
//! in byte-keyed stores: keys are fixed-width big-endian zerocopy structs
//! partitioned by k, so bytewise order equals numeric order, and version-major,
//! so the records of one version are one key range.
//!
//! The levels:
//!
//! * memory: an exact, unbounded store for tests, keyed as the database level;
//! * database ([`DbUmcTreeStore`]): rocksdb via the kaspa-database Stores API, fixed-layout zerocopy wire values;
//! * facade ([`UmcTreeStores`]): bounded caches with transparent DB fallback,
//!   the production singleton across all k, which also keeps the speculative
//!   vote states ([`SpeculativeEntry`]).
//!
//! The levels are generic over the leaf value `T` and the score arithmetic
//! `S`; the Dagknight UMC instantiates `T = Hash` and `S = SignedWork`.

mod api;
mod cache;
mod db;
mod keys;
#[cfg(test)]
mod mem;
mod records;
mod speculative;
mod stores;

pub use api::{PublishedVersion, UmcTreeStore, UmcTreeStoreReader};
pub use db::DbUmcTreeStore;
pub use keys::{NodeKey, VersionKey};
#[cfg(test)]
pub use mem::MemoryUmcTreeStore;
#[cfg(test)]
pub use records::collect_scores;
pub use records::{LeafScore, NodeCoord, NodeRecord, NodeRef, Score, ScoreWire, SignedWorkWire, ValueWire, VersionMetadata};
pub(crate) use records::{bounds, child_of, min_opt};
pub use speculative::{SpeculativeEntry, SpeculativeKey};
pub use stores::{Capacities, UmcTreeStores};

/// Test helpers for anchored states: the zone and block an anchor key names, the
/// key built from them, a one-leaf state published under a registered key, and
/// database rigs for code that publishes states, with or without a coloring
/// store beside the tree.
#[cfg(test)]
pub(crate) mod test_support {
    use std::sync::Arc;

    use kaspa_consensus_core::KType;
    use kaspa_database::create_temp_db;
    use kaspa_database::prelude::{CachePolicy, ConnBuilder, DB, StoreResult, VersionMap, VersionNamespaces};
    use kaspa_database::utils::DbLifetime;
    use kaspa_hashes::Hash;

    use super::{Capacities, UmcTreeStore, UmcTreeStores};
    use crate::model::stores::conflict_zone_coloring::{ConflictZoneColoringKey, DbConflictZoneColoringStore};
    use crate::processes::dagknight::umc_voting::SignedWork;
    use crate::processes::dagknight::{AncestryProbe, AppendableSegmentTreeApi, OpenTree, TreeBuilder};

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

    /// The empty ancestry: no leaf is an ancestor of anything, so every appended leaf starts a fresh chain.
    pub(crate) fn never(_: AncestryProbe<'_, u64>) -> bool {
        false
    }

    /// Publish, from scratch in partition `k`, the one-leaf state a builder
    /// writes for a tree's first leaf (of value `0`) under `anchor`: register
    /// the key and publish at its id; returns that id. The first leaf into an
    /// empty tree consults no ancestry, so the oracle's answers never matter.
    pub(crate) fn register<St: UmcTreeStore<u64, i64>>(store: &St, k: KType, anchor: ConflictZoneColoringKey) -> StoreResult<u64> {
        let publishes_at = store.register_version(anchor)?;
        let mut builder = TreeBuilder::begin(store, k, OpenTree { extends: None, publishes_at }, never);
        builder.append_leaf(0);
        builder.publish()
    }

    /// A UMC tree facade over its own temporary database and version map, with
    /// the production cache capacities. The caller drops the returned lifetime
    /// after everything built on the facade.
    pub(crate) fn test_facade() -> (DbLifetime, Arc<UmcTreeStores<Hash, SignedWork>>) {
        let (lt, db) = create_temp_db!(ConnBuilder::default().with_files_limit(10));
        let versions = VersionMap::new(db.clone(), VersionNamespaces::CONFLICT_ZONES, 16);
        (lt, Arc::new(UmcTreeStores::new(db, versions, Capacities::PRODUCTION)))
    }

    /// A UMC tree facade and a committed coloring store over one temporary
    /// database and one version map: the production sharing of one id image,
    /// for rigs that both insert colorings and publish states.
    /// The database handle is returned for checks that read around the stores' caches.
    /// The caller drops the returned lifetime after everything built on the stores.
    #[allow(clippy::type_complexity)]
    pub(crate) fn test_facade_with_coloring()
    -> (DbLifetime, Arc<UmcTreeStores<Hash, SignedWork>>, Arc<DbConflictZoneColoringStore>, Arc<DB>) {
        let (lt, db) = create_temp_db!(ConnBuilder::default().with_files_limit(10));
        let versions = VersionMap::new(db.clone(), VersionNamespaces::CONFLICT_ZONES, 16);
        let coloring = Arc::new(DbConflictZoneColoringStore::new(db.clone(), CachePolicy::Count(16), versions.clone()));
        (lt, Arc::new(UmcTreeStores::new(db.clone(), versions, Capacities::PRODUCTION)), coloring, db)
    }
}
