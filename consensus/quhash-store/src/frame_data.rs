use crate::{
    FrameDataStore,
    codec::{FrameKey, FrameSeq, StoredFrame},
};
use kaspa_database::{
    prelude::{BatchDbWriter, CachePolicy, CachedDbAccess, DB, DbEncode, StoreError, StoreResult},
    registry::DatabaseStorePrefixes,
};
use kaspa_quhash::{Frame, Hash384, link_frame};
use rocksdb::WriteBatch;
use std::sync::Arc;

pub struct DbFrameDataStore {
    // TODO(QuHash): Evaluate a const generic for the inline key capacity in CachedDbAccess.
    // A prefixed frame key needs 57 bytes and exceeds DbKey's 36-byte inline buffer.
    access: CachedDbAccess<FrameKey, StoredFrame>,
}

impl DbFrameDataStore {
    pub fn new(db: Arc<DB>, cache_policy: CachePolicy) -> Self {
        Self { access: CachedDbAccess::new(db, cache_policy, DatabaseStorePrefixes::QuHashFrameData.into()) }
    }

    pub fn clear_batch(&self, batch: &mut WriteBatch) -> StoreResult<()> {
        self.access.delete_all(BatchDbWriter::new(batch))
    }
}

impl FrameDataStore for DbFrameDataStore {
    type Error = StoreError;

    fn frame(&self, seq: u64, tail_hash: Hash384) -> StoreResult<Arc<Frame>> {
        Ok(self.access.read(FrameKey::new(seq, tail_hash))?.0)
    }

    fn insert_batch(&self, batch: &mut WriteBatch, seq: u64, tail_hash: Hash384, frame: Frame) -> StoreResult<()> {
        debug_assert_eq!(tail_hash, link_frame(&frame.prev_tail(), frame.events().len(), &frame.frame_root()));
        let key = FrameKey::new(seq, tail_hash);
        let stored = StoredFrame(Arc::new(frame));
        if self.access.has(key)? {
            debug_assert_eq!(self.access.read(key)?.encode()?, stored.encode()?);
            return Err(StoreError::KeyAlreadyExists(key.to_string()));
        }
        self.access.write(BatchDbWriter::new(batch), key, stored)
    }

    fn prune_below(&self, batch: &mut WriteBatch, first_seq: u64) -> StoreResult<()> {
        if first_seq == 0 {
            return Ok(());
        }
        // The ordinal leads every frame key, so this covers all forks and retains the entire head frame.
        self.access.delete_range(BatchDbWriter::new(batch), FrameSeq::from(0)..FrameSeq::from(first_seq))
    }
}
