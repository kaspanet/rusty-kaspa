//! A validated block owns a cursor and may append an immutable frame. Only
//! virtual selects the active frame at each ordinal and updates the spend set.

use kaspa_hashes::Hash;
use kaspa_quhash::{Cursor, Frame, Hash384, SpendDiff};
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

/// Reads see committed rows. The caller stages writes in its own batch and
/// publishes them together with the corresponding block or virtual state.
pub trait QuHashStore {
    type Error: From<MissingKey>;
    type Batch;

    /// A missing cursor, frame or active mapping is an error.
    fn block_cursor(&self, block: Hash) -> Result<Cursor, Self::Error>;
    fn frame(&self, seq: u64, tail_hash: Hash384) -> Result<Arc<Frame>, Self::Error>;

    /// Tail hash after frame `seq` on the active history, including retained rollback history.
    fn active_tail(&self, seq: u64) -> Result<Hash384, Self::Error>;

    /// True exactly while both the creation and spend are in the active queue.
    fn is_spent(&self, digest: &Hash384) -> Result<bool, Self::Error>;

    /// One answer per digest in input order, including repeats.
    fn is_spent_batch(&self, digests: &[Hash384]) -> Result<Vec<bool>, Self::Error>;

    /// Store the block's cursor even when its merge set appended no frame.
    fn insert_block(&self, batch: &mut Self::Batch, block: Hash, cursor: Cursor, frame: Option<Frame>) -> Result<(), Self::Error>;
    fn delete_block(&self, batch: &mut Self::Batch, block: Hash) -> Result<(), Self::Error>;

    /// Virtual can append its own frame without a corresponding block.
    fn insert_frame(&self, batch: &mut Self::Batch, seq: u64, tail_hash: Hash384, frame: Frame) -> Result<(), Self::Error>;
    fn set_active_tail(&self, batch: &mut Self::Batch, seq: u64, tail_hash: Hash384) -> Result<(), Self::Error>;
    fn apply_spends(&self, batch: &mut Self::Batch, spends: SpendDiff) -> Result<(), Self::Error>;

    /// Drop mappings at and above `next_seq` on a reorg. Retain the frames.
    fn truncate_active(&self, batch: &mut Self::Batch, next_seq: u64) -> Result<(), Self::Error>;

    /// Reclaim all frame variants and mappings strictly below the safe ordinal.
    fn prune_below(&self, batch: &mut Self::Batch, first_seq: u64) -> Result<(), Self::Error>;
}
