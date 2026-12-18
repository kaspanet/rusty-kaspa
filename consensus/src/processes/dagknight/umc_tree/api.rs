//! The UMC tree storage interface: the reader and store traits satisfied by
//! the memory, database and facade levels.

use std::collections::HashMap;

use kaspa_consensus_core::KType;
#[cfg(test)]
use kaspa_database::prelude::StoreError;
use kaspa_database::prelude::StoreResult;
use rocksdb::WriteBatch;

#[cfg(test)]
use super::records::{LeafScore, collect_scores};
use super::records::{NodeCoord, NodeRecord, NodeRef, Score, VersionMetadata};
use crate::model::stores::conflict_zone_coloring::ConflictZoneColoringKey;

/// One immutable published version: metadata plus the frozen buffer contents,
/// keyed by the version id the caller chose.
#[derive(Clone, Debug)]
pub struct PublishedVersion<T, S> {
    /// Version id under which every contained record is keyed.
    pub version: u64,
    /// Published-state metadata of this version.
    pub metadata: VersionMetadata,
    /// Frozen working-buffer records keyed by tree coordinate, at most one per coordinate.
    pub records: HashMap<NodeCoord, NodeRecord<T, S>>,
}

/// Read-only storage contract for published UMC tree records.
pub trait UmcTreeStoreReader<T: Clone, S: Score> {
    /// Version registered for `anchor`; `None` when no conflict inserted it. A
    /// registered version may have no published state.
    fn resolve_anchor(&self, anchor: &ConflictZoneColoringKey) -> StoreResult<Option<u64>>;

    /// Exact record at `(k, node.h, node.j, node.version)`; `None` if absent.
    fn get_node(&self, k: KType, node: NodeRef) -> StoreResult<Option<NodeRecord<T, S>>>;

    /// Metadata of a published version; `None` for unknown versions.
    fn metadata(&self, k: KType, version: u64) -> StoreResult<Option<VersionMetadata>>;

    /// All leaf scores of a published state in leaf order; costs O(n). An unknown
    /// version is a `DataInconsistency` error, never an empty vector.
    #[cfg(test)]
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

    /// Root minimum of a published state; `None` only for a published state with
    /// no leaves. An unknown version is a `DataInconsistency` error, never a
    /// vacuous "no minimum" answer.
    #[cfg(test)]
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
    #[cfg(test)]
    fn qualifies(&self, k: KType, version: u64, deficit: S) -> StoreResult<bool> {
        Ok(self.minimum_score(k, version)?.is_none_or(|m| m >= -deficit))
    }
}

/// Write-side contract: atomic publication, alone or joined with a caller's
/// batch, and the registration and id allocation test rigs use.
pub trait UmcTreeStore<T: Clone, S: Score>: UmcTreeStoreReader<T, S> {
    /// Register `key` and return the version id reserved for it: durable once
    /// this returns, and the id a later publish under `key` publishes at. A key
    /// that is already registered returns its id without reserving another.
    #[cfg(test)]
    fn register_version(&self, key: ConflictZoneColoringKey) -> StoreResult<u64>;

    /// Reserve the next id off the store's id space and mark it, for an unanchored state.
    #[cfg(test)]
    fn allocate(&self) -> StoreResult<u64>;

    /// Publish `publish` together with the writes staged in `batch`, committing
    /// the whole batch as one unit, and return the version id it published at.
    /// The batch is consumed: a store over a database commits everything
    /// staged in it, while a store without one drops it, so writes staged for
    /// such a store must be made durable before it is called.
    fn publish_and_commit(&self, k: KType, publish: PublishedVersion<T, S>, batch: WriteBatch) -> StoreResult<u64> {
        drop(batch);
        self.publish(k, publish)
    }

    /// Freeze one immutable version into partition `k` and return the version
    /// id it published at. An id that already names a published state of this
    /// `k` is `KeyAlreadyExists` with nothing written: one publish per id.
    /// Interior mutability only: a store shared by reference stays publishable.
    fn publish(&self, k: KType, publish: PublishedVersion<T, S>) -> StoreResult<u64>;
}
