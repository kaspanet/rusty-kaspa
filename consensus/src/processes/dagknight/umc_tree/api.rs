//! The general UMC tree storage interface: working buffer, published versions
//! and the reader/store traits satisfied by the memory, database and facade
//! levels. Every query names its k partition directly.
//!
//! Static dispatch only (no `dyn` anywhere): [`crate::processes::dagknight::umc_tree::builder::TreeBuilder`]
//! is generic over `St: UmcTreeStore<T, S>`, so a trait bound falls out naturally
//! while algorithm tests keep instantiating the pure-memory store.

use std::collections::HashMap;

use kaspa_consensus_core::KType;
use kaspa_database::prelude::{DbKey, StoreError, StoreResult};
use kaspa_database::registry::DatabaseStorePrefixes;

use super::records::{LeafScore, NodeCoord, NodeRecord, NodeRef, Score, VersionMetadata, VersionedNode, collect_scores};
use crate::model::stores::conflict_zone_coloring::ConflictZoneColoringKey;

/// One immutable published version: metadata plus the frozen buffer contents,
/// keyed by the version id the caller chose.
///
/// The records map lives in the open builder until publication and never
/// enters a store before then, so storage-level eviction cannot observe or
/// drop a partial state. The version id comes from the caller — the coloring
/// registration the anchor resolves to, or a fresh allocation — and every
/// record and child reference inside already carries it.
#[derive(Clone, Debug)]
pub struct PublishedVersion<T, S> {
    /// Version id under which every contained record is keyed.
    pub version: u64,
    /// Published-state metadata of this version.
    pub metadata: VersionMetadata,
    /// Frozen working-buffer records keyed by tree coordinate, at most one per coordinate.
    pub records: HashMap<NodeCoord, NodeRecord<T, S>>,
}

/// Read-only storage contract for published UMC tree records; satisfied by the
/// memory, database and combined (facade) levels.
pub trait UmcTreeStoreReader<T: Clone, S: Score> {
    /// Version registered for `anchor`; `None` when no conflict inserted it. A
    /// registered version may have no published state yet.
    fn resolve_anchor(&self, anchor: &ConflictZoneColoringKey) -> StoreResult<Option<u64>>;

    /// Id an anchored publish into partition `k` publishes at: the id
    /// registered for `anchor`. A missing registration is `KeyNotFound` (the
    /// conflict was never inserted), an id that already names a published state
    /// of this `k` is `KeyAlreadyExists`, and an anchor of another k panics.
    /// Reads only, and fails fast — before any building — so pass the returned
    /// id to the builder's `begin` as the id it publishes at.
    fn resolve_publish_id(&self, k: KType, anchor: &ConflictZoneColoringKey) -> StoreResult<u64> {
        assert!(anchor.k == k, "anchor {anchor} names k {}, but the state publishes into k {k}", anchor.k);
        let version = self.resolve_anchor(anchor)?.ok_or_else(|| {
            StoreError::KeyNotFound(DbKey::new(DatabaseStorePrefixes::DagKnightConflictZoneVersions.as_ref(), anchor.as_ref()))
        })?;
        if self.metadata(k, version)?.is_some() {
            return Err(StoreError::KeyAlreadyExists(anchor.to_string()));
        }
        Ok(version)
    }

    /// Exact record at `(k, node.h, node.j, node.version)`; `None` if absent.
    fn get_node(&self, k: KType, node: NodeRef) -> StoreResult<Option<NodeRecord<T, S>>>;

    /// Newest record at coordinate `(k, coord)`, newest-first scan; `None` if never written.
    fn latest_node(&self, k: KType, coord: NodeCoord) -> StoreResult<Option<VersionedNode<T, S>>>;

    /// Metadata of a published version; `None` for unknown versions.
    fn metadata(&self, k: KType, version: u64) -> StoreResult<Option<VersionMetadata>>;

    /// Most recently published version in partition `k`, or `None` if it is empty.
    fn latest_version(&self, k: KType) -> StoreResult<Option<u64>>;

    /// Root minimum of a published state; `None` only for a published state with
    /// no leaves. An unknown version is a `DataInconsistency` error, never a
    /// vacuous "no minimum" answer.
    fn minimum_score(&self, k: KType, version: u64) -> StoreResult<Option<S>> {
        let Some(metadata) = self.metadata(k, version)? else {
            return Err(StoreError::DataInconsistency(format!("unknown umc version {version} (k {k})")));
        };
        let Some(root) = metadata.root_version.map(|v| NodeRef { version: v, h: metadata.root_height, j: 0 }) else {
            return Ok(None);
        };
        match self.get_node(k, root)? {
            Some(NodeRecord::Leaf { minimum, .. }) => Ok(Some(minimum)),
            Some(NodeRecord::Internal { minimum, .. }) => Ok(minimum),
            None => Err(StoreError::DataInconsistency(format!("missing root record of version {version}"))),
        }
    }

    /// Whether the published state passes the UMC test at `deficit`: the root
    /// minimum is at least `-deficit`; a state with no leaves qualifies vacuously.
    /// An unknown version is a `DataInconsistency` error, never a vacuous pass.
    fn qualifies(&self, k: KType, version: u64, deficit: S) -> StoreResult<bool> {
        Ok(self.minimum_score(k, version)?.is_none_or(|m| m >= -deficit))
    }

    /// All leaf scores of a published state in leaf order; costs O(n). An unknown
    /// version is a `DataInconsistency` error, never an empty vector.
    fn scores(&self, k: KType, version: u64) -> StoreResult<Vec<LeafScore<T, S>>> {
        let Some(metadata) = self.metadata(k, version)? else {
            return Err(StoreError::DataInconsistency(format!("unknown umc version {version} (k {k})")));
        };
        let root = metadata.root_version.map(|v| NodeRef { version: v, h: metadata.root_height, j: 0 });
        collect_scores(root, |r| {
            self.get_node(k, r)?
                .ok_or_else(|| StoreError::DataInconsistency(format!("missing published record at ({}, {}, {})", r.h, r.j, r.version)))
        })
    }
}

/// Write-side contract: test-only registration/allocation and atomic publication.
pub trait UmcTreeStore<T: Clone, S: Score>: UmcTreeStoreReader<T, S> {
    /// Register `key` and return the version id reserved for it: durable once
    /// this returns, and the id a later publish under `key` publishes at. A key
    /// that is already registered returns its id without reserving another.
    /// Test scaffolding: production registers when the coloring store inserts
    /// the conflict, never through the tree store.
    #[cfg(test)]
    fn register_version(&self, key: ConflictZoneColoringKey) -> StoreResult<u64>;

    /// Reserve the next id off the store's id space. Test scaffolding for
    /// unanchored states: production publishes at ids the coloring
    /// registration resolved.
    #[cfg(test)]
    fn allocate(&self) -> StoreResult<u64>;

    /// Reserve the next id off the store's id space without a registration and
    /// without a durable marker: a transient id for a caller that publishes
    /// nothing durable under it. Reservations draw from the same image every
    /// registration and allocation draws from, so no id is handed out twice.
    fn reserve_transient_id(&self) -> StoreResult<u64>;

    /// Freeze one immutable version into partition `k` and return the version
    /// id it published at: node records and metadata, keyed by the state's
    /// `version`, committed as one batch. The id comes from the caller — the
    /// anchor's registration or an allocation — and an id that already names a
    /// published state of this `k` is `KeyAlreadyExists`, nothing written; that
    /// edge guard is the one-publish-per-id enforcement.
    fn publish(&mut self, k: KType, publish: PublishedVersion<T, S>) -> StoreResult<u64>;
}
