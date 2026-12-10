//! The DagKnight stores a consensus node keeps over one database, and the
//! rooted prune that reclaims a conflict zone from all of them.

use std::sync::Arc;

use kaspa_consensus_core::KType;
use kaspa_database::prelude::{DbWriter, PruneStaged, StoreResult};
use kaspa_hashes::Hash;

use super::{umc_tree::UmcTreeStores, umc_voting::SignedWork};
use crate::model::stores::conflict_zone_coloring::{ConflictZoneColoringStore, DbConflictZoneColoringStore, PrunedRegistration};

/// The DagKnight stores over the consensus database: the conflict-zone
/// coloring store and the UMC tree facade, built over one version map.
pub struct DagKnightStores {
    /// The conflict-zone coloring store.
    coloring_store: Arc<DbConflictZoneColoringStore>,
    /// The UMC tree facade.
    umc_tree_store: Arc<UmcTreeStores<Hash, SignedWork>>,
}

/// What a rooted prune removed from the stores.
#[derive(Debug, Default)]
pub struct DkPruned {
    /// Colorings removed together with the version id each was registered at.
    pub registrations: Vec<PrunedRegistration>,
    /// Speculative UMC states removed, each with the k it published into.
    pub speculative: Vec<(KType, u64)>,
    /// Receipt of the staged registration prune, settled by [`DagKnightStores::forget`].
    pub staged: PruneStaged,
}

impl DkPruned {
    /// Whether the prune removed nothing.
    pub fn is_empty(&self) -> bool {
        self.registrations.is_empty() && self.speculative.is_empty()
    }
}

impl DagKnightStores {
    /// Pairs the two stores, which must share one version map: the tree publishes
    /// states under the ids the coloring store registers.
    pub fn new(coloring_store: Arc<DbConflictZoneColoringStore>, umc_tree_store: Arc<UmcTreeStores<Hash, SignedWork>>) -> Self {
        Self { coloring_store, umc_tree_store }
    }

    /// The conflict-zone coloring store.
    pub fn coloring_store(&self) -> &Arc<DbConflictZoneColoringStore> {
        &self.coloring_store
    }

    /// The UMC tree facade.
    pub fn umc_tree_store(&self) -> &Arc<UmcTreeStores<Hash, SignedWork>> {
        &self.umc_tree_store
    }

    /// Remove everything the conflict zone rooted at `root` stored, into
    /// `writer`: its colorings with their registrations, the UMC states
    /// published under those registrations, and the zone's speculative vote
    /// states. Nothing becomes durable until the batch commits; call
    /// [`Self::forget`] with the result afterwards.
    pub fn prune_rooted_into(&self, writer: &mut impl DbWriter, root: Hash) -> StoreResult<DkPruned> {
        let (registrations, staged) = self.coloring_store.delete_rooted_range(writer, root)?;
        let speculative = self.umc_tree_store.prune_speculative_into(writer, root)?;
        self.umc_tree_store.prune_versions_into(writer, &registrations)?;
        Ok(DkPruned { registrations, speculative, staged })
    }

    /// Drop what [`Self::prune_rooted_into`] removed from every read cache and
    /// settle the staged prune. Only valid after that batch committed.
    pub fn forget(&self, pruned: &DkPruned) {
        self.coloring_store.forget_rooted(&pruned.registrations, &pruned.staged);
        self.umc_tree_store.forget_versions(
            pruned
                .registrations
                .iter()
                .map(|registration| registration.version)
                .chain(pruned.speculative.iter().map(|(_, version)| *version)),
        );
    }
}
