use crate::SpendSetStore;
use kaspa_database::prelude::{DB, StoreError, StoreResult};
use kaspa_quhash::{Hash384, SpendDiff};
use rocksdb::{BlockBasedOptions, BoundColumnFamily, Options, WriteBatch};
use std::sync::Arc;

pub struct DbSpendSetStore {
    db: Arc<DB>,
}

impl DbSpendSetStore {
    pub const CF_NAME: &'static str = "quhash_spend_set";

    /// Register this family on creation and every writable consensus open.
    ///
    /// Each net spend inspects up to six inherited events. We probe only for creations
    /// unresolved by the current mergeset and pending queue edits. Most are expected
    /// to be live, so most probes miss. A whole-key Bloom filter lets RocksDB skip
    /// SST files that cannot contain the digest. Possible matches still need an exact lookup.
    ///
    /// The default preset needs the filter only here. LowIO and HDD already filter
    /// whole keys, but their large write buffers serve many stores. A separate family
    /// lets these key-only markers use smaller buffers and compact independently of
    /// UTXOs and frames while sharing the block cache and the virtual write batch.
    pub fn configure_cf(opts: &mut Options, table: &mut BlockBasedOptions) {
        opts.set_write_buffer_size(16 * 1024 * 1024);
        opts.set_max_write_buffer_number(4);
        table.set_bloom_filter(10.0, false);
        table.set_whole_key_filtering(true);
    }

    pub fn new(db: Arc<DB>) -> Self {
        Self { db }
    }

    /// Reset the old sink's markers when starting a new pruning-point import.
    pub fn clear_batch(&mut self, batch: &mut WriteBatch) {
        // The upper bound is exclusive and sorts after every fixed-width digest.
        batch.delete_range_cf(&self.cf(), &[][..], &[u8::MAX; Hash384::SIZE + 1][..]);
    }

    fn cf(&self) -> Arc<BoundColumnFamily<'_>> {
        self.db.cf_handle(Self::CF_NAME).expect("SpendSet column family must be registered when opening the consensus database")
    }
}

impl SpendSetStore for DbSpendSetStore {
    type Error = StoreError;

    fn is_spent(&self, digest: &Hash384) -> StoreResult<bool> {
        Ok(self.db.get_pinned_cf(&self.cf(), digest.as_bytes())?.is_some())
    }

    fn is_spent_batch(&self, digests: &[Hash384]) -> impl ExactSizeIterator<Item = StoreResult<bool>> {
        let keys = digests.iter().map(Hash384::as_bytes);
        self.db.batched_multi_get_cf(&self.cf(), keys, false).into_iter().map(|result| Ok(result?.is_some()))
    }

    fn apply_spends(&mut self, batch: &mut WriteBatch, spends: SpendDiff) -> StoreResult<()> {
        let cf = self.cf();
        for digest in spends.removed {
            batch.delete_cf(&cf, digest.as_bytes());
        }
        for digest in spends.added {
            batch.put_cf(&cf, digest.as_bytes(), []);
        }
        Ok(())
    }
}
