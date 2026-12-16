use crate::{
    hashing::utxo::{CovenantIdEncoding, write_utxo},
    tx::{TransactionOutpoint, UtxoEntry, VerifiableTransaction},
};
use kaspa_muhash::MuHash;

/// Accumulates UTXO changes in transaction order, inputs before outputs.
pub trait UtxoAccumulator: Sized {
    /// The capacity hint counts individual UTXO additions and removals.
    fn with_capacity(capacity: usize) -> Self;

    fn identity() -> Self {
        Self::with_capacity(0)
    }

    fn add_utxo(&mut self, outpoint: &TransactionOutpoint, entry: &UtxoEntry);
    fn remove_utxo(&mut self, outpoint: &TransactionOutpoint, entry: &UtxoEntry);

    /// Merge consecutive transaction ranges, with `self` preceding `other`.
    /// This must be associative with [`Self::identity()`] as the identity.
    fn merge(&mut self, other: Self);

    fn add_transaction(&mut self, tx: &impl VerifiableTransaction, block_daa_score: u64) {
        for (input, entry) in tx.populated_inputs() {
            self.remove_utxo(&input.previous_outpoint, entry);
        }

        let tx_id = tx.id();
        let is_coinbase = tx.is_coinbase();
        for (i, output) in tx.outputs().iter().enumerate() {
            let outpoint = TransactionOutpoint::new(tx_id, i as u32);
            let entry = UtxoEntry::new(
                output.value,
                output.script_public_key.clone(),
                block_daa_score,
                is_coinbase,
                output.covenant.map(|info| info.covenant_id),
            );
            self.add_utxo(&outpoint, &entry);
        }
    }

    fn from_transaction(tx: &impl VerifiableTransaction, block_daa_score: u64) -> Self {
        let mut acc = Self::with_capacity(tx.inputs().len() + tx.outputs().len());
        acc.add_transaction(tx, block_daa_score);
        acc
    }

    fn from_utxo(outpoint: &TransactionOutpoint, entry: &UtxoEntry) -> Self {
        let mut acc = Self::with_capacity(1);
        acc.add_utxo(outpoint, entry);
        acc
    }
}

pub use UtxoAccumulator as MuHashExtensions;

impl UtxoAccumulator for MuHash {
    fn with_capacity(_capacity: usize) -> Self {
        // MuHash folds each update into a fixed-size numerator or denominator.
        Self::new()
    }

    fn add_utxo(&mut self, outpoint: &TransactionOutpoint, entry: &UtxoEntry) {
        let mut writer = self.add_element_builder();
        write_utxo(&mut writer, entry, outpoint, CovenantIdEncoding::Legacy);
        writer.finalize();
    }

    fn remove_utxo(&mut self, outpoint: &TransactionOutpoint, entry: &UtxoEntry) {
        let mut writer = self.remove_element_builder();
        write_utxo(&mut writer, entry, outpoint, CovenantIdEncoding::Legacy);
        writer.finalize();
    }

    fn merge(&mut self, other: Self) {
        self.combine(&other);
    }
}
