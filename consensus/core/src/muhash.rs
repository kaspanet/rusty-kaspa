use crate::{
    hashing::utxo::{CovenantIdEncoding, write_utxo},
    tx::{TransactionOutpoint, UtxoEntry},
    utxo::UtxoAccumulator,
};
use kaspa_muhash::MuHash;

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
