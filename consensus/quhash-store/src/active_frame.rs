use crate::{
    ActiveFrameStore, ActiveFrameStoreReader,
    codec::{FrameSeq, StoredTail},
};
use kaspa_database::{
    prelude::{BatchDbWriter, CachePolicy, CachedDbAccess, DB, StoreError, StoreResult},
    registry::DatabaseStorePrefixes,
};
use kaspa_quhash::Hash384;
use rocksdb::WriteBatch;
use std::{ops::Range, sync::Arc};

pub struct DbActiveFrameStore {
    access: CachedDbAccess<FrameSeq, StoredTail>,
}

impl DbActiveFrameStore {
    pub fn new(db: Arc<DB>, cache_policy: CachePolicy) -> Self {
        Self { access: CachedDbAccess::new(db, cache_policy, DatabaseStorePrefixes::QuHashActiveFrame.into()) }
    }

    pub fn clear_batch(&mut self, batch: &mut WriteBatch) -> StoreResult<()> {
        self.access.delete_all(BatchDbWriter::new(batch))
    }
}

impl ActiveFrameStoreReader for DbActiveFrameStore {
    type Error = StoreError;

    fn active_tail(&self, seq: u64) -> StoreResult<Hash384> {
        Ok(self.access.read(seq.into())?.0)
    }
}

impl ActiveFrameStore for DbActiveFrameStore {
    fn apply_changes(&mut self, batch: &mut WriteBatch, old_suffix: Range<u64>, tails: &[Hash384]) -> StoreResult<()> {
        let mut seq = old_suffix.start;
        for &tail in tails {
            self.access.write(BatchDbWriter::new(batch), seq.into(), StoredTail(tail))?;
            seq = seq.strict_add(1);
        }
        // Only a shorter suffix leaves stale mappings. Point deletes avoid scanning the cache on reorgs.
        for obsolete in seq..old_suffix.end {
            self.access.delete(BatchDbWriter::new(batch), obsolete.into())?;
        }
        Ok(())
    }

    fn prune_below(&mut self, batch: &mut WriteBatch, first_seq: u64) -> StoreResult<()> {
        if first_seq == 0 {
            return Ok(());
        }
        self.access.delete_range(BatchDbWriter::new(batch), FrameSeq::from(0)..FrameSeq::from(first_seq))
    }
}
