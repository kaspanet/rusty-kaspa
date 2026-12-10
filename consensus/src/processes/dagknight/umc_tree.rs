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
//! * database ([`DbUmcTreeStore`]): rocksdb via the kaspa-database Stores API, fixed-layout zerocopy wire values.
//!
//! The levels are generic over the leaf value `T` and the score arithmetic
//! `S`; the Dagknight UMC instantiates `T = Hash` and `S = SignedWork`.

mod api;
mod db;
mod keys;
mod records;

pub use api::{PublishedVersion, UmcTreeStore, UmcTreeStoreReader};
pub use db::DbUmcTreeStore;
pub use keys::{NodeKey, VersionKey};
#[cfg(test)]
pub use records::collect_scores;
pub use records::{LeafScore, NodeCoord, NodeRecord, NodeRef, Score, ScoreWire, SignedWorkWire, ValueWire, VersionMetadata};

/// Test helpers for anchored states: the zone and block an anchor key names and
/// the key built from them.
#[cfg(test)]
pub(crate) mod test_support {
    use kaspa_consensus_core::KType;
    use kaspa_hashes::Hash;

    use crate::model::stores::conflict_zone_coloring::ConflictZoneColoringKey;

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
}
