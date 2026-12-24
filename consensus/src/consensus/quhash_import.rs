use crate::pipeline::virtual_processor::errors::PruningImportResult;
use kaspa_consensus_core::{
    errors::pruning::PruningImportError::InvalidQuHash,
    quhash::hash_utxo,
    tx::{TransactionOutpoint, UtxoEntry},
};
use kaspa_database::{prelude::DB, registry::DatabaseStorePrefixes};
use kaspa_quhash::{Bucket, BucketHistogram, Event, EventKind, Hash384};
use rocksdb::WriteBatch;
use std::collections::HashMap;

const INDEX: DatabaseStorePrefixes = DatabaseStorePrefixes::QuHashImportIndex;

// A missing key is unseen. One byte holds an unmatched event's tag. An empty
// value marks a completed pair so a third occurrence is rejected even after restart.
#[derive(Clone, Copy, PartialEq, Eq)]
enum IndexEntry {
    Unmatched(u8),
    Paired,
}

fn index_key(digest: Hash384) -> [u8; Hash384::SIZE + 1] {
    let mut key = [0; Hash384::SIZE + 1];
    key[0] = INDEX.into();
    key[1..].copy_from_slice(digest.as_bytes());
    key
}

fn index_entry(db: &DB, digest: Hash384) -> Option<IndexEntry> {
    db.get_pinned(index_key(digest)).unwrap().map(|value| match value.first() {
        Some(&tag) => IndexEntry::Unmatched(tag),
        None => IndexEntry::Paired,
    })
}

/// Matches each creation in the active queue to either a later spend or a live UTXO.
/// Walking the queue backwards builds a histogram of unmatched creations per bucket.
/// Each matching UTXO then decrements its bucket until the histogram is empty.
pub(crate) struct ImportIndex<'a> {
    db: &'a DB,
    histogram: &'a mut BucketHistogram,
}

impl<'a> ImportIndex<'a> {
    /// Borrows the index database and the caller's current bucket counts.
    pub(crate) fn new(db: &'a DB, histogram: &'a mut BucketHistogram) -> Self {
        Self { db, histogram }
    }

    /// Records active frames from newest to oldest and calls `on_pair` for each creation matched to a spend.
    pub(crate) fn record_events<'f>(
        &mut self,
        frames: impl IntoIterator<Item = &'f [Event]>,
        batch: &mut WriteBatch,
        mut on_pair: impl FnMut(Hash384),
    ) -> Result<(), &'static str> {
        // The batch is invisible to reads. Resolve pairs within it through the
        // overlay as well as across batches through the persisted index.
        let mut pending = HashMap::new();
        for events in frames {
            for event in events.iter().rev() {
                let digest = event.digest();
                let bucket = event.bucket();
                let previous = pending.get(&digest).copied().or_else(|| index_entry(self.db, digest));
                match (previous, event.kind()) {
                    (None, kind) => {
                        pending.insert(digest, IndexEntry::Unmatched(bucket.tag(kind)));
                        if kind == EventKind::Create {
                            self.histogram.increment(bucket);
                        }
                    }
                    (Some(IndexEntry::Unmatched(tag)), EventKind::Create) if tag == bucket.tag(EventKind::Spend) => {
                        pending.insert(digest, IndexEntry::Paired);
                    }
                    (Some(IndexEntry::Paired), _) => return Err("digest repeated after a spend pair"),
                    _ => return Err("invalid event pair or mismatched bucket"),
                }
            }
        }

        for (digest, entry) in pending {
            match entry {
                IndexEntry::Unmatched(tag) => batch.put(index_key(digest), [tag]),
                IndexEntry::Paired => {
                    batch.put(index_key(digest), []);
                    on_pair(digest);
                }
            }
        }
        Ok(())
    }

    /// Matches a live UTXO to an outstanding creation and decrements its bucket count.
    pub(crate) fn consume_utxo(
        &mut self,
        bucket: Bucket,
        outpoint: &TransactionOutpoint,
        entry: &UtxoEntry,
    ) -> PruningImportResult<Hash384> {
        let digest = hash_utxo(outpoint, entry);
        if index_entry(self.db, digest) != Some(IndexEntry::Unmatched(bucket.tag(EventKind::Create))) {
            return Err(InvalidQuHash("unexpected UTXO"));
        }
        if !self.histogram.try_decrement(bucket) {
            return Err(InvalidQuHash("too many UTXOs in bucket"));
        }
        Ok(digest)
    }
}
