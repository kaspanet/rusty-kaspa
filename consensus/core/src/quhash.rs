#[cfg(test)]
use crate::tx::VerifiableTransaction;
use crate::{
    hashing::utxo::{CovenantIdEncoding, write_utxo},
    tx::{TransactionOutpoint, UtxoEntry},
    utxo::{UtxoAccumulator, utxo_diff::UtxoDiff},
};
use alloc::vec::Vec;
use kaspa_quhash::{Event, EventKind, Hash384, RecordHasher};

/// The same QuHash record digest identifies both the creation and the spend.
pub fn hash_utxo(outpoint: &TransactionOutpoint, entry: &UtxoEntry) -> Hash384 {
    let mut hasher = RecordHasher::new();
    write_utxo(&mut hasher, entry, outpoint, CovenantIdEncoding::Tagged);
    hasher.finalize()
}

/// Keep the outpoint alongside the event until the mergeset diff is complete.
#[derive(Debug, PartialEq, Eq)]
pub struct HashedEvent {
    outpoint: TransactionOutpoint,
    event: Event,
}

impl UtxoAccumulator for Vec<HashedEvent> {
    fn with_capacity(capacity: usize) -> Self {
        Vec::with_capacity(capacity)
    }

    fn add_utxo(&mut self, outpoint: &TransactionOutpoint, entry: &UtxoEntry) {
        self.push(HashedEvent { outpoint: *outpoint, event: Event::create(outpoint.transaction_id, hash_utxo(outpoint, entry)) });
    }

    fn remove_utxo(&mut self, outpoint: &TransactionOutpoint, entry: &UtxoEntry) {
        self.push(HashedEvent { outpoint: *outpoint, event: Event::spend(outpoint.transaction_id, hash_utxo(outpoint, entry)) });
    }

    fn merge(&mut self, other: Self) {
        self.extend(other);
    }
}

/// Hash spends in input order, then creations in output order at the accepting DAA score.
#[cfg(test)]
pub fn transaction_events(tx: &impl VerifiableTransaction, pov_daa_score: u64) -> Vec<HashedEvent> {
    Vec::from_transaction(tx, pov_daa_score)
}

/// Return the net events for [`kaspa_quhash::Queue::apply`], preserving consensus order.
/// `events` and `diff` must cover the same accepted transactions in a single mergeset.
/// Within that mergeset each outpoint is created at most once and spent at most once.
pub fn net_events(events: Vec<HashedEvent>, diff: &UtxoDiff) -> Vec<Event> {
    let len = diff.add.len() + diff.remove.len();
    // Only outputs created and spent in this mergeset can reduce the event count.
    if events.len() == len {
        return events.into_iter().map(|e| e.event).collect();
    }

    let mut net = Vec::with_capacity(len);
    net.extend(
        events
            .into_iter()
            .filter(|e| match e.event.kind() {
                EventKind::Create => diff.add.contains_key(&e.outpoint),
                EventKind::Spend => diff.remove.contains_key(&e.outpoint),
            })
            .map(|e| e.event),
    );
    debug_assert_eq!(net.len(), len);
    net
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        subnets::{SUBNETWORK_ID_COINBASE, SUBNETWORK_ID_NATIVE},
        tx::{
            CovenantBinding, PopulatedTransaction, ScriptPublicKey, Transaction, TransactionInput, TransactionOutput,
            ValidatedTransaction,
        },
    };
    use alloc::{sync::Arc, vec};
    use kaspa_hashes::Hash;
    use kaspa_quhash::{Cursor, Frame, Queue, QueueReader};

    fn input(outpoint: TransactionOutpoint) -> TransactionInput {
        TransactionInput::new_with_compute_budget(outpoint, vec![], 0, 0)
    }

    fn output(amount: u64) -> TransactionOutput {
        TransactionOutput::new(amount, ScriptPublicKey::default())
    }

    #[test]
    fn spends_precede_creations_in_transaction_order() {
        let a = TransactionOutpoint::new(Hash::from_bytes([0xab; 32]), 3);
        let b = TransactionOutpoint::new(a.transaction_id, 0);
        let covenant = CovenantBinding::new(0, Hash::from_bytes([2; 32]));
        let mut outputs = vec![output(7), output(8)];
        outputs[1].covenant = Some(covenant);
        let tx = Transaction::new(1, vec![input(a), input(b)], outputs, 0, SUBNETWORK_ID_NATIVE, 0, vec![]);
        let entries = vec![
            UtxoEntry::new(10, ScriptPublicKey::default(), 12, false, Some(covenant.covenant_id)),
            UtxoEntry::new(6, ScriptPublicKey::default(), 17, false, None),
        ];
        let tx = PopulatedTransaction::new(&tx, entries);
        let mut diff = UtxoDiff::default();
        diff.add_transaction(&tx, 42).unwrap();
        let x = TransactionOutpoint::new(tx.id(), 0);
        let y = TransactionOutpoint::new(tx.id(), 1);
        assert_eq!(
            net_events(transaction_events(&tx, 42), &diff),
            [
                Event::spend(a.transaction_id, hash_utxo(&a, &diff.remove[&a])),
                Event::spend(b.transaction_id, hash_utxo(&b, &diff.remove[&b])),
                Event::create(x.transaction_id, hash_utxo(&x, &diff.add[&x])),
                Event::create(y.transaction_id, hash_utxo(&y, &diff.add[&y])),
            ]
        );
    }

    #[test]
    fn coinbase_uses_accepting_daa_score() {
        let tx = Transaction::new(1, vec![], vec![output(50)], 0, SUBNETWORK_ID_COINBASE, 0, vec![]);
        let events = transaction_events(&ValidatedTransaction::new_coinbase(&tx), 42);
        let outpoint = TransactionOutpoint::new(tx.id(), 0);
        let entry = UtxoEntry::new(50, ScriptPublicKey::default(), 42, true, None);
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].outpoint, outpoint);
        assert_eq!(events[0].event, Event::create(outpoint.transaction_id, hash_utxo(&outpoint, &entry)));
    }

    #[test]
    fn cancel_a_spent_output_across_transactions() {
        let a = TransactionOutpoint::new(Hash::from_bytes([1; 32]), 0);
        let entry = UtxoEntry::new(10, ScriptPublicKey::default(), 12, false, None);
        let first = Transaction::new(1, vec![input(a)], vec![output(5), output(4)], 0, SUBNETWORK_ID_NATIVE, 0, vec![]);
        let first = PopulatedTransaction::new(&first, vec![entry]);
        let mut diff = UtxoDiff::default();
        diff.add_transaction(&first, 42).unwrap();
        let mut events = transaction_events(&first, 42);

        // A later block spends output 0. Output 1 must retain its position.
        let transient = TransactionOutpoint::new(first.id(), 0);
        let second = Transaction::new(1, vec![input(transient)], vec![output(3)], 0, SUBNETWORK_ID_NATIVE, 0, vec![]);
        let second = PopulatedTransaction::new(&second, vec![diff.add[&transient].clone()]);
        diff.add_transaction(&second, 42).unwrap();
        events.extend(transaction_events(&second, 42));

        let x = TransactionOutpoint::new(first.id(), 1);
        let y = TransactionOutpoint::new(second.id(), 0);
        let parent_digest = hash_utxo(&a, &diff.remove[&a]);
        let expected = [
            Event::spend(a.transaction_id, parent_digest),
            Event::create(x.transaction_id, hash_utxo(&x, &diff.add[&x])),
            Event::create(y.transaction_id, hash_utxo(&y, &diff.add[&y])),
        ];
        let net = net_events(events, &diff);
        assert_eq!(net, expected);

        let seed = Queue::new(Cursor::initial(), &Reader(None)).apply(&[Event::create(a.transaction_id, parent_digest)]).unwrap();
        let reader = Reader(seed.frame.map(Arc::new));
        let actual = Queue::new(seed.cursor, &reader).apply(&net).unwrap();
        let reference = Queue::new(seed.cursor, &reader).apply(&expected).unwrap();
        assert_eq!(actual.cursor, reference.cursor);
        assert_eq!(actual.frame.unwrap().events(), &expected[1..]);
        assert!(actual.spends.added.is_empty() && actual.spends.removed.is_empty());
    }

    struct Reader(Option<Arc<Frame>>);

    impl QueueReader for Reader {
        type Error = ();

        fn frame(&self, seq: u64) -> Result<Arc<Frame>, Self::Error> {
            assert_eq!(seq, 0);
            self.0.clone().ok_or(())
        }

        fn is_spent(&self, _: &Hash384) -> Result<bool, Self::Error> {
            Ok(false)
        }
    }
}
