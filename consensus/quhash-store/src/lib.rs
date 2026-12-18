//! A validated block owns a cursor and may append an immutable frame.
//! Active frame mappings and the spend set follow the selected chain up to the sink.

use kaspa_hashes::Hash;
use kaspa_quhash::{Cursor, Frame, Hash384, SpendDiff};
use rocksdb::WriteBatch;
use std::sync::Arc;

mod view;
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

/// Persistent writes share the block or virtual state's RocksDB batch.
/// Callers synchronize access to in-memory state, which may change immediately.
pub trait QuHashStore {
    type Error: From<MissingKey>;

    /// A missing cursor, frame or active mapping is an error.
    fn block_cursor(&self, block: Hash) -> Result<Cursor, Self::Error>;
    fn frame(&self, seq: u64, tail_hash: Hash384) -> Result<Arc<Frame>, Self::Error>;

    /// Tail hash after frame `seq` on the active history, including retained rollback history.
    fn active_tail(&self, seq: u64) -> Result<Hash384, Self::Error>;

    /// True exactly while both the creation and spend are in the active queue.
    fn is_spent(&self, digest: &Hash384) -> Result<bool, Self::Error>;

    /// One answer per digest in input order, including repeats.
    fn is_spent_batch(&self, digests: &[Hash384]) -> Result<Vec<bool>, Self::Error>;

    /// Store the block's cursor even when its mergeset appended no frame.
    fn insert_block(&self, batch: &mut WriteBatch, block: Hash, cursor: Cursor, frame: Option<Frame>) -> Result<(), Self::Error>;
    fn delete_block(&self, batch: &mut WriteBatch, block: Hash) -> Result<(), Self::Error>;

    fn set_active_tail(&self, batch: &mut WriteBatch, seq: u64, tail_hash: Hash384) -> Result<(), Self::Error>;
    fn apply_spends(&self, batch: &mut WriteBatch, spends: SpendDiff) -> Result<(), Self::Error>;

    /// Drop mappings at and above `next_seq` on a reorg. Retain the frames.
    fn truncate_active(&self, batch: &mut WriteBatch, next_seq: u64) -> Result<(), Self::Error>;

    /// Reclaim all frame variants and mappings strictly below the safe ordinal.
    fn prune_below(&self, batch: &mut WriteBatch, first_seq: u64) -> Result<(), Self::Error>;
}
