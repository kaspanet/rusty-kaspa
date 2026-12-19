use std::collections::HashSet;

use crate::mempool::{
    errors::RuleResult,
    model::{map::OutpointIndex, tx::DoubleSpend},
};
use kaspa_consensus_core::tx::{MutableTransaction, TransactionId, TransactionOutpoint};

pub(crate) struct MempoolOutpointSpenders {
    outpoint_owner_id: OutpointIndex,
}

impl MempoolOutpointSpenders {
    pub(crate) fn new() -> Self {
        Self { outpoint_owner_id: OutpointIndex::default() }
    }

    pub(crate) fn add_transaction(&mut self, transaction: &MutableTransaction) {
        let transaction_id = transaction.id();

        for input in transaction.tx.inputs.iter() {
            self.outpoint_owner_id.insert(input.previous_outpoint, transaction_id);
        }
    }

    pub(crate) fn remove_transaction(&mut self, transaction: &MutableTransaction) {
        let transaction_id = transaction.id();
        for input in transaction.tx.inputs.iter() {
            // Only drop entries this transaction owns, so removing a stale spender cannot unindex the current one
            if self.outpoint_owner_id.get(&input.previous_outpoint) == Some(&transaction_id) {
                self.outpoint_owner_id.remove(&input.previous_outpoint);
            }
        }
    }

    pub(crate) fn get_outpoint_owner_id(&self, outpoint: &TransactionOutpoint) -> Option<&TransactionId> {
        self.outpoint_owner_id.get(outpoint)
    }

    /// Make sure no other transaction in the mempool is already spending an output which one of this transaction inputs spends
    pub(crate) fn check_double_spends(&self, transaction: &MutableTransaction) -> RuleResult<()> {
        match self.get_first_double_spend(transaction) {
            Some(double_spend) => Err(double_spend.into()),
            None => Ok(()),
        }
    }

    pub(crate) fn get_first_double_spend(&self, transaction: &MutableTransaction) -> Option<DoubleSpend> {
        let transaction_id = transaction.id();
        for input in transaction.tx.inputs.iter() {
            if let Some(existing_transaction_id) = self.get_outpoint_owner_id(&input.previous_outpoint)
                && *existing_transaction_id != transaction_id
            {
                return Some(DoubleSpend::new(input.previous_outpoint, *existing_transaction_id));
            }
        }
        None
    }

    /// Returns the first double spend of every transaction in the mempool double spending on `transaction`
    pub(crate) fn get_double_spend_transaction_ids(&self, transaction: &MutableTransaction) -> Vec<DoubleSpend> {
        let transaction_id = transaction.id();
        let mut double_spends = vec![];
        let mut visited = HashSet::new();
        for input in transaction.tx.inputs.iter() {
            if let Some(existing_transaction_id) = self.get_outpoint_owner_id(&input.previous_outpoint)
                && *existing_transaction_id != transaction_id
                && visited.insert(*existing_transaction_id)
            {
                double_spends.push(DoubleSpend::new(input.previous_outpoint, *existing_transaction_id));
            }
        }
        double_spends
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use kaspa_consensus_core::{
        constants::TX_VERSION,
        subnets::SUBNETWORK_ID_NATIVE,
        tx::{Transaction, TransactionInput},
    };
    use kaspa_hashes::Hash;

    fn spending_tx(outpoint: TransactionOutpoint, lock_time: u64) -> MutableTransaction {
        let input = TransactionInput::new(outpoint, vec![], 0, 0);
        MutableTransaction::from_tx(Transaction::new(TX_VERSION, vec![input], vec![], lock_time, SUBNETWORK_ID_NATIVE, 0, vec![]))
    }

    #[test]
    fn test_removing_a_spender_keeps_another_spender_of_the_same_outpoint() {
        let outpoint = TransactionOutpoint::new(Hash::from_bytes([1; 32]), 0);
        let (first, second) = (spending_tx(outpoint, 0), spending_tx(outpoint, 1));
        let mut spenders = MempoolOutpointSpenders::new();
        spenders.add_transaction(&first);
        spenders.add_transaction(&second);

        spenders.remove_transaction(&first);
        assert_eq!(spenders.get_outpoint_owner_id(&outpoint), Some(&second.id()));
    }
}
