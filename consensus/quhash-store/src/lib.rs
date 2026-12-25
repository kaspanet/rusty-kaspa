//! A validated block owns a cursor and may append an immutable frame.
//! Active frame mappings and the spend set follow the selected chain up to the sink.
//! Persistent stores add their writes to the caller's batch.

use kaspa_database::prelude::{StoreErrorPredicates, StoreResult};
use kaspa_hashes::Hash;
use kaspa_quhash::{Cursor, Frame, Hash384, SpendDiff};
use rocksdb::WriteBatch;
use std::{ops::Range, sync::Arc};

mod active_frame;
mod block_queue;
mod codec;
mod frame_data;
mod spend_set;
mod view;
pub use active_frame::DbActiveFrameStore;
pub use block_queue::DbBlockQueueStore;
pub use frame_data::DbFrameDataStore;
pub use spend_set::DbSpendSetStore;
pub use view::{QueueDiff, QueueView};

#[cfg(any(test, feature = "test-utils"))]
pub mod memory;

#[cfg(test)]
mod tests;

#[derive(Debug, PartialEq, Eq)]
pub enum MissingKey {
    Block(Hash),
    Frame(u64, Hash384),
    ActiveFrame(u64),
}

impl StoreErrorPredicates for MissingKey {
    fn is_key_not_found(&self) -> bool {
        true
    }

    fn is_already_exists(&self) -> bool {
        false
    }
}

/// A validated block has a cursor even if its mergeset appended no frame.
pub trait BlockQueueStore {
    type Error: From<MissingKey>;

    fn block_cursor(&self, block: Hash) -> Result<Cursor, Self::Error>;
    fn insert_batch(&self, batch: &mut WriteBatch, block: Hash, cursor: Cursor) -> Result<(), Self::Error>;
    fn delete_batch(&self, batch: &mut WriteBatch, block: Hash) -> Result<(), Self::Error>;
}

/// Immutable frame bodies, shared by blocks with the same ordinal and tail.
pub trait FrameDataStore {
    type Error: From<MissingKey>;

    fn frame(&self, seq: u64, tail_hash: Hash384) -> Result<Arc<Frame>, Self::Error>;

    /// Returns `KeyAlreadyExists` if the frame is already stored. Siblings may share
    /// a frame, so callers can accept a duplicate with `.idempotent()`.
    fn insert_batch(&self, batch: &mut WriteBatch, seq: u64, tail_hash: Hash384, frame: Frame) -> StoreResult<()>;

    /// Reclaim all fork variants strictly below the safe ordinal.
    fn prune_below(&self, batch: &mut WriteBatch, first_seq: u64) -> Result<(), Self::Error>;
}

/// The sink's frame history, including retained mappings behind the queue head.
pub trait ActiveFrameStoreReader {
    type Error: From<MissingKey>;

    fn active_tail(&self, seq: u64) -> Result<Hash384, Self::Error>;
}

/// Like the selected chain index, edits require a write guard through batch publication.
pub trait ActiveFrameStore: ActiveFrameStoreReader {
    /// Replace the old suffix with the new tails in order. An empty range appends.
    /// This changes only the index. The frames remain available for rollback.
    fn apply_changes(&mut self, batch: &mut WriteBatch, old_suffix: Range<u64>, tails: &[Hash384]) -> Result<(), Self::Error>;

    fn prune_below(&mut self, batch: &mut WriteBatch, first_seq: u64) -> Result<(), Self::Error>;
}

/// Spend markers for the sink's queue, protected by the virtual lock.
pub trait SpendSetStore {
    type Error: From<MissingKey>;

    /// True exactly while both the creation and spend are in the active queue.
    fn is_spent(&self, digest: &Hash384) -> Result<bool, Self::Error>;

    /// One answer per digest in input order, including repeats.
    fn is_spent_batch(&self, digests: &[Hash384]) -> impl ExactSizeIterator<Item = Result<bool, Self::Error>>;
    fn apply_spends(&mut self, batch: &mut WriteBatch, spends: SpendDiff) -> Result<(), Self::Error>;
}
