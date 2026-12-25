use super::Consensus;
use kaspa_consensus_core::tx::{TransactionOutpoint, UtxoEntry};
use kaspa_quhash::QueueUpdate;
use std::sync::Arc;

#[cfg(feature = "devnet-prealloc")]
mod utxo_set_override_inner {
    use super::{Arc, Consensus, QueueUpdate};
    use itertools::Itertools;
    use kaspa_consensus_core::{
        api::ConsensusApi,
        config::Config,
        constants::BLOCK_VERSION_PQ,
        header::Header,
        quhash::hash_utxo,
        utxo::{UtxoAccumulator, utxo_collection::UtxoCollection},
    };
    use kaspa_hashes::Hash;
    use kaspa_muhash::MuHash;

    fn genesis_queue(utxos: &UtxoCollection) -> QueueUpdate {
        // The queue commits to order. The funding map has no stable iteration order.
        let ordered = utxos.iter().sorted_unstable_by_key(|(outpoint, _)| (outpoint.transaction_id, outpoint.index));
        QueueUpdate::seeded(ordered.map(|(outpoint, entry)| (outpoint.transaction_id, hash_utxo(outpoint, entry))))
    }

    pub fn set_genesis_utxo_commitment_from_config(config: &mut Config) {
        config.params.genesis.utxo_commitment = if config.block_version() >= BLOCK_VERSION_PQ {
            genesis_queue(&config.initial_utxo_set).cursor.commitment()
        } else {
            let mut genesis_multiset = MuHash::new();
            for (outpoint, entry) in config.initial_utxo_set.iter() {
                genesis_multiset.add_utxo(outpoint, entry);
            }
            genesis_multiset.finalize()
        };
        let genesis_header: Header = (&config.params.genesis).into();
        config.params.genesis.hash = genesis_header.hash;
    }

    pub fn set_initial_utxo_set(initial_utxo_set: &UtxoCollection, consensus: Arc<Consensus>, genesis_hash: Hash) {
        if initial_utxo_set.is_empty() {
            return;
        }
        let utxo_slice = &initial_utxo_set.iter().map(|(op, entry)| (*op, entry.clone())).collect_vec()[..];
        if consensus.config.block_version() >= BLOCK_VERSION_PQ {
            super::seed_quhash_genesis(&consensus, utxo_slice, genesis_queue(initial_utxo_set));
        } else {
            let mut genesis_multiset = MuHash::new();
            consensus.append_imported_pruning_point_utxos(utxo_slice, &mut genesis_multiset);
            consensus.import_pruning_point_utxo_set(genesis_hash, genesis_multiset).unwrap();
        }
    }
}

#[cfg(feature = "devnet-prealloc")]
pub use utxo_set_override_inner::*;

/// Install funding after normal genesis processing, before the factory publishes the new consensus.
pub(crate) fn seed_quhash_genesis(consensus: &Consensus, funding: &[(TransactionOutpoint, UtxoEntry)], seed: QueueUpdate) {
    use crate::model::stores::{
        utxo_set::UtxoSetStore,
        virtual_state::{UtxoCommitment, VirtualStateStore, VirtualStateStoreReader},
    };
    let genesis = &consensus.config.genesis;
    let commitment = seed.cursor.commitment();
    assert_eq!(commitment, genesis.utxo_commitment);
    consensus.pruning_meta_stores.write().utxo_set.write_many(funding).unwrap();
    let mut stores = consensus.virtual_stores.write();
    stores.utxo_set.write_many(funding).unwrap();
    consensus.init_quhash_genesis(genesis.hash, seed.cursor, seed.frame);
    let mut state = stores.state.get().unwrap();
    Arc::make_mut(&mut state).utxo_commitment = UtxoCommitment::QuHash(commitment);
    stores.state.set(state).unwrap();
}
