//! Consume a pruning-point snapshot in two passes. Authenticate frames from
//! the tail to recover the live digests, then match records in UTXO key order.
//! Only whole frames and verified UTXO batches advance the durable checkpoint.

#[cfg(test)]
mod tests;

use super::{Consensus, storage::ConsensusStorage};
use crate::{
    model::stores::{
        headers::HeaderStoreReader,
        pruning::PruningStoreReader,
        utxo_set::{UtxoKey, UtxoSetStoreReader},
    },
    pipeline::virtual_processor::{VirtualStateProcessor, errors::PruningImportResult},
};
use kaspa_consensus_core::{
    api::QuHashImport,
    constants::BLOCK_VERSION_PQ,
    errors::pruning::PruningImportError::{InvalidQuHash, UnexpectedPruningPoint},
    quhash::hash_utxo,
    tx::{TransactionOutpoint, UtxoEntry},
};
use kaspa_database::{
    prelude::{DB, StoreResultExt, StoreResultUnitExt},
    registry::DatabaseStorePrefixes,
};
use kaspa_hashes::Hash;
use kaspa_quhash::{
    BUCKET_COUNT, Bucket, BucketHistogram, Event, EventKind, Hash384, SpendDiff,
    wire::{FrameDecoder, Position, VerifiedFrame, open_cursor},
};
use kaspa_quhash_store::{ActiveFrameStore, BlockQueueStore, FrameDataStore, SpendSetStore};
use rocksdb::WriteBatch;
use serde::{Deserialize, Serialize};
use std::{collections::HashMap, ops::Range, sync::Arc};
use tokio::sync::OwnedMutexGuard;

const INDEX: DatabaseStorePrefixes = DatabaseStorePrefixes::QuHashImportIndex;
const CHECKPOINT: DatabaseStorePrefixes = DatabaseStorePrefixes::QuHashImportCheckpoint;

#[derive(Clone, Serialize, Deserialize)]
struct Checkpoint {
    point: Hash,
    position: Position,
    histogram: BucketHistogram,
}

impl Checkpoint {
    fn first_incomplete_bucket(&self) -> Option<usize> {
        if !self.position.complete() {
            return None;
        }
        self.histogram.first_nonempty_bucket()
    }

    fn write(&self, batch: &mut WriteBatch) {
        batch.put(CHECKPOINT.as_ref(), bincode::serialize(self).unwrap());
    }
}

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

fn clear_index(batch: &mut WriteBatch) {
    let prefix = u8::from(INDEX);
    batch.delete_range([prefix], [prefix.strict_add(1)]);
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

struct Import {
    // An aborted download can leave a blocking task in flight. Keep the
    // exclusive lease until that task has stopped writing to this database.
    _lease: OwnedMutexGuard<()>,
    db: Arc<DB>,
    stores: Arc<ConsensusStorage>,
    processor: Arc<VirtualStateProcessor>,
    point: Hash,
    commitment: Hash,
    max_events: u64,
    checkpoint: Option<Checkpoint>,
    decoder: FrameDecoder,
    bytes_left: u64,
    range: Option<Range<usize>>,
    last_key: Option<UtxoKey>,
    resume_bucket: Option<usize>,
}

pub(super) fn open(consensus: &Consensus, point: Hash) -> PruningImportResult<Box<dyn QuHashImport>> {
    if consensus.config.block_version() != BLOCK_VERSION_PQ {
        return Err(InvalidQuHash("QuHash import on a MuHash network"));
    }
    let lease = consensus.quhash_import_lock.clone().try_lock_owned().map_err(|_| InvalidQuHash("another import is active"))?;
    let current = consensus.pruning_point_store.read().pruning_point().unwrap();
    if current != point {
        return Err(UnexpectedPruningPoint { expected: current, actual: point });
    }
    let meta = consensus.pruning_meta_stores.read();
    if meta.pruning_utxoset_stable_flag() || !meta.pruning_smt_stable_flag() {
        return Err(InvalidQuHash("expected unstable UTXOs and a stable SMT"));
    }
    let commitment = consensus.headers_store.get_header(point).unwrap().utxo_commitment;
    let checkpoint = consensus
        .db
        .get_pinned(CHECKPOINT.as_ref())
        .unwrap()
        .map(|bytes| bincode::deserialize::<Checkpoint>(&bytes).unwrap())
        .filter(|cp| cp.point == point);
    // Actual mergeset frames are much smaller than 1 GiB. Use this as a loose
    // upper bound on the event payload buffered for a single frame during import.
    let max_events = (1 << 30) / size_of::<Event>() as u64;
    // Test networks can seed genesis with a single frame larger than a mergeset.
    #[cfg(feature = "devnet-prealloc")]
    let max_events = max_events.max(consensus.config.initial_utxo_set.len() as u64);
    Ok(Box::new(Import {
        _lease: lease,
        db: consensus.db.clone(),
        stores: consensus.storage.clone(),
        processor: consensus.virtual_processor.clone(),
        point,
        commitment,
        max_events,
        resume_bucket: checkpoint.as_ref().and_then(Checkpoint::first_incomplete_bucket),
        checkpoint,
        decoder: FrameDecoder::default(),
        bytes_left: 0,
        range: None,
        last_key: None,
    }))
}

impl Import {
    fn start(&mut self, cursor: kaspa_quhash::Cursor) -> PruningImportResult<()> {
        let cp = Checkpoint { point: self.point, position: Position::new(cursor), histogram: BucketHistogram::default() };
        cp.position.remaining_bytes().ok_or(InvalidQuHash("queue length overflow"))?;

        // A fresh import starts at ordinal zero. Clear old cursors along with the frames
        // so pruning cannot apply an old pruning point's ordinal to the new queue.
        let mut batch = WriteBatch::default();
        let mut virtual_write = self.stores.virtual_stores.write();
        let mut meta = self.stores.pruning_meta_stores.write();
        let mut active = self.stores.active_frame_store.write();
        self.stores.block_queue_store.clear_batch(&mut batch).unwrap();
        self.stores.frame_data_store.clear_batch(&mut batch).unwrap();
        active.clear_batch(&mut batch).unwrap();
        meta.utxo_set.clear_batch(&mut batch).unwrap();
        virtual_write.spend_set.clear_batch(&mut batch);
        clear_index(&mut batch);
        cp.write(&mut batch);
        self.db.write(batch).unwrap();
        self.checkpoint = Some(cp);
        Ok(())
    }

    fn commit_frames(&self, frames: Vec<VerifiedFrame>, cp: &mut Checkpoint) -> PruningImportResult<()> {
        let inconsistent_queue = |reason| {
            kaspa_core::warn!(
                "Pruning point {} commits to inconsistent QuHash events ({}). Retrying with another peer cannot resolve this. A DB reset may be required.",
                self.point,
                reason
            );
            InvalidQuHash(reason)
        };

        // Do not update write-through caches until every event has passed.
        let mut batch = WriteBatch::default();
        let mut spends = SpendDiff::default();
        let active_events = frames.iter().map(|f| &f.frame.events()[f.skip..]);
        let mut index = ImportIndex::new(&self.db, &mut cp.histogram);
        index
            .record_events(active_events, &mut batch, |digest| {
                spends.added.insert(digest);
            })
            .map_err(inconsistent_queue)?;
        let mut virtual_write = self.stores.virtual_stores.write();
        virtual_write.spend_set.apply_spends(&mut batch, spends).unwrap();
        let mut active = self.stores.active_frame_store.write();
        for f in frames {
            self.stores.frame_data_store.insert_batch(&mut batch, f.seq, f.tail, f.frame).idempotent().unwrap();
            active.apply_changes(&mut batch, f.seq..f.seq, &[f.tail]).unwrap();
        }
        cp.write(&mut batch);
        self.db.write(batch).unwrap();
        Ok(())
    }
}

impl QuHashImport for Import {
    fn queue_start(&self) -> Option<u64> {
        match &self.checkpoint {
            None => Some(0),
            Some(cp) => (!cp.position.complete()).then_some(cp.position.verified_frames),
        }
    }

    fn begin_queue(&mut self, metadata: &[u8]) -> PruningImportResult<u64> {
        let cursor =
            open_cursor(metadata, self.commitment).ok_or(InvalidQuHash("cursor does not open the pruning-point commitment"))?;
        if self.checkpoint.is_none() {
            self.start(cursor)?;
        }
        let cp = self.checkpoint.as_ref().unwrap();
        self.decoder = FrameDecoder::default();
        self.bytes_left = cp.position.remaining_bytes().ok_or(InvalidQuHash("queue length overflow"))?;
        Ok(self.bytes_left)
    }

    fn append_queue(&mut self, mut chunk: &[u8]) -> PruningImportResult<()> {
        let remaining = self.bytes_left.checked_sub(chunk.len() as u64).ok_or(InvalidQuHash("queue exceeds expected length"))?;
        let mut cp = self.checkpoint.clone().ok_or(InvalidQuHash("missing cursor"))?;
        let mut frames = Vec::new();
        while !chunk.is_empty() {
            if let Some(frame) = self.decoder.read(&mut chunk, &mut cp.position, self.max_events).map_err(InvalidQuHash)? {
                frames.push(frame);
            }
        }
        if cp.position.complete() != (remaining == 0) {
            return Err(InvalidQuHash("queue ended at the wrong byte offset"));
        }
        if !frames.is_empty() {
            self.commit_frames(frames, &mut cp)?;
            self.checkpoint = Some(cp);
        }
        self.bytes_left = remaining;
        Ok(())
    }

    fn begin_utxo_range(&mut self) -> Option<Range<u32>> {
        self.checkpoint.as_ref()?.first_incomplete_bucket()?;
        // We never advance past an incomplete bucket, so any later zero counts
        // are empty buckets. One forward scan covers the entire remainder.
        let range = self.resume_bucket.unwrap_or(0)..BUCKET_COUNT;
        self.last_key = None;
        self.range = Some(range.clone());
        Some(range.start as u32..range.end as u32)
    }

    fn append_utxos(&mut self, records: &[(TransactionOutpoint, UtxoEntry)]) -> PruningImportResult<()> {
        let range = self.range.as_ref().ok_or(InvalidQuHash("no active UTXO range"))?;
        let mut cp = self.checkpoint.clone().unwrap();
        let mut last = self.last_key;
        let mut current = last.map_or(range.start, |key| Bucket::from_byte(key.as_ref()[0]).index());
        let mut batch = WriteBatch::default();
        let mut accepted = Vec::with_capacity(records.len());
        let mut index = ImportIndex::new(&self.db, &mut cp.histogram);
        let mut meta = self.stores.pruning_meta_stores.write();
        for record @ (outpoint, entry) in records {
            let key = UtxoKey::from(*outpoint);
            let bucket = Bucket::from_byte(key.as_ref()[0]);
            let b = bucket.index();
            if !range.contains(&b) || last.is_some_and(|prev| prev.as_ref() >= key.as_ref()) {
                return Err(InvalidQuHash("UTXO out of range or out of order"));
            }
            if !index.histogram.is_range_empty(current..b) {
                return Err(InvalidQuHash("omitted UTXO in an earlier bucket"));
            }
            current = b;
            last = Some(key);
            // Keys increase strictly within a run, and we never advance past an incomplete bucket.
            // Only the first incomplete bucket at reopen can contain replays. Keep it fixed even
            // as the checkpoint advances so later buckets need no extra UTXO lookups.
            if self.resume_bucket == Some(b)
                && let Some(stored) = meta.utxo_set.get(outpoint).optional().unwrap()
            {
                if stored.as_ref() != entry {
                    return Err(InvalidQuHash("conflicting UTXO on retry"));
                }
                continue;
            }
            let digest = index.consume_utxo(bucket, outpoint, entry)?;
            batch.delete(index_key(digest));
            accepted.push(record);
        }
        meta.utxo_set.write_many_batch(&mut batch, accepted.into_iter()).unwrap();
        cp.write(&mut batch);
        self.db.write(batch).unwrap();
        self.last_key = last;
        self.checkpoint = Some(cp);
        Ok(())
    }

    fn end_utxo_range(&mut self) -> PruningImportResult<()> {
        let range = self.range.as_ref().ok_or(InvalidQuHash("no active UTXO range"))?;
        if !self.checkpoint.as_ref().unwrap().histogram.is_range_empty(range.clone()) {
            return Err(InvalidQuHash("incomplete UTXO range"));
        }
        self.range = None;
        Ok(())
    }

    fn finish(self: Box<Self>, reset_indexes: &dyn Fn()) -> PruningImportResult<()> {
        let cp = self.checkpoint.as_ref().ok_or(InvalidQuHash("missing cursor"))?;
        if !cp.position.complete() || self.range.is_some() || !cp.histogram.is_empty() {
            return Err(InvalidQuHash("incomplete snapshot"));
        }
        let mut batch = WriteBatch::default();
        self.stores.block_queue_store.insert_batch(&mut batch, self.point, cp.position.cursor).idempotent().unwrap();
        self.db.write(batch).unwrap();
        self.processor.import_quhash_pruning_point(self.point)?;

        // The placeholder and the installed state both have parents [P]. A crash
        // before resetting the UTXO index must leave the import retryable, since
        // comparing index tips on startup cannot distinguish those two states.
        reset_indexes();

        // A crash before this batch can repeat installation from a complete
        // checkpoint. Only unmatched spends and completed pairs remain in the index.
        let mut meta = self.stores.pruning_meta_stores.write();
        let mut batch = WriteBatch::default();
        clear_index(&mut batch);
        batch.delete(CHECKPOINT.as_ref());
        meta.set_pruning_utxoset_stable_flag(&mut batch, true).unwrap();
        self.db.write(batch).unwrap();
        Ok(())
    }
}
