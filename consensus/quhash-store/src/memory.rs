//! In-memory backend for consensus tests.

use super::QuHashStore;
use kaspa_hashes::Hash;
use kaspa_quhash::{Cursor, Frame, Hash384, SpendDiff, SpendSet, link_frame};
use parking_lot::RwLock;
use std::{
    collections::{BTreeMap, HashMap},
    sync::Arc,
};

#[derive(Default)]
pub struct MemoryQuHashStore {
    rows: RwLock<Rows>,
}

#[derive(Default)]
struct Rows {
    blocks: HashMap<Hash, Cursor>,
    frames: BTreeMap<(u64, [u8; 48]), Arc<Frame>>,
    active: BTreeMap<u64, Hash384>,
    spends: SpendSet,
}

#[derive(Debug, PartialEq, Eq)]
pub enum MissingKey {
    Block(Hash),
    Frame(u64, Hash384),
    ActiveFrame(u64),
}

#[derive(Default)]
pub struct MemoryBatch(Vec<Edit>);

enum Edit {
    InsertBlock(Hash, Cursor),
    DeleteBlock(Hash),
    InsertFrame(u64, Hash384, Arc<Frame>),
    SetActiveTail(u64, Hash384),
    ApplySpends(SpendDiff),
    TruncateActive(u64),
    PruneBelow(u64),
}

impl MemoryQuHashStore {
    /// Apply edits in order under one lock. Dropping a batch discards all its edits.
    pub fn write(&self, batch: MemoryBatch) {
        let mut rows = self.rows.write();
        for edit in batch.0 {
            match edit {
                Edit::InsertBlock(block, cursor) => {
                    rows.blocks.insert(block, cursor);
                }
                Edit::DeleteBlock(block) => {
                    rows.blocks.remove(&block);
                }
                Edit::InsertFrame(seq, tail_hash, frame) => {
                    // Different blocks can append the same frame.
                    rows.frames.entry((seq, *tail_hash.as_bytes())).or_insert(frame);
                }
                Edit::SetActiveTail(seq, tail_hash) => {
                    rows.active.insert(seq, tail_hash);
                }
                Edit::ApplySpends(spends) => {
                    for digest in spends.removed {
                        rows.spends.remove(&digest);
                    }
                    rows.spends.extend(spends.added);
                }
                Edit::TruncateActive(next_seq) => {
                    rows.active.split_off(&next_seq);
                }
                Edit::PruneBelow(first_seq) => {
                    rows.frames = rows.frames.split_off(&(first_seq, [0; 48]));
                    rows.active = rows.active.split_off(&first_seq);
                }
            }
        }
    }
}

impl QuHashStore for MemoryQuHashStore {
    type Error = MissingKey;
    type Batch = MemoryBatch;

    fn block_cursor(&self, block: Hash) -> Result<Cursor, MissingKey> {
        self.rows.read().blocks.get(&block).copied().ok_or(MissingKey::Block(block))
    }

    fn frame(&self, seq: u64, tail_hash: Hash384) -> Result<Arc<Frame>, MissingKey> {
        self.rows.read().frames.get(&(seq, *tail_hash.as_bytes())).cloned().ok_or(MissingKey::Frame(seq, tail_hash))
    }

    fn active_tail(&self, seq: u64) -> Result<Hash384, MissingKey> {
        self.rows.read().active.get(&seq).copied().ok_or(MissingKey::ActiveFrame(seq))
    }

    fn is_spent(&self, digest: &Hash384) -> Result<bool, MissingKey> {
        Ok(self.rows.read().spends.contains(digest))
    }

    fn is_spent_batch(&self, digests: &[Hash384]) -> Result<Vec<bool>, MissingKey> {
        let rows = self.rows.read();
        Ok(digests.iter().map(|digest| rows.spends.contains(digest)).collect())
    }

    fn insert_block(&self, batch: &mut MemoryBatch, block: Hash, cursor: Cursor, frame: Option<Frame>) -> Result<(), MissingKey> {
        if let Some(frame) = frame {
            self.insert_frame(batch, cursor.next_seq.strict_sub(1), cursor.tail_hash, frame)?;
        }
        batch.0.push(Edit::InsertBlock(block, cursor));
        Ok(())
    }

    fn delete_block(&self, batch: &mut MemoryBatch, block: Hash) -> Result<(), MissingKey> {
        batch.0.push(Edit::DeleteBlock(block));
        Ok(())
    }

    fn insert_frame(&self, batch: &mut MemoryBatch, seq: u64, tail_hash: Hash384, frame: Frame) -> Result<(), MissingKey> {
        debug_assert_eq!(tail_hash, link_frame(&frame.prev_tail(), frame.events().len(), &frame.frame_root()));
        batch.0.push(Edit::InsertFrame(seq, tail_hash, Arc::new(frame)));
        Ok(())
    }

    fn set_active_tail(&self, batch: &mut MemoryBatch, seq: u64, tail_hash: Hash384) -> Result<(), MissingKey> {
        batch.0.push(Edit::SetActiveTail(seq, tail_hash));
        Ok(())
    }

    fn apply_spends(&self, batch: &mut MemoryBatch, spends: SpendDiff) -> Result<(), MissingKey> {
        batch.0.push(Edit::ApplySpends(spends));
        Ok(())
    }

    fn truncate_active(&self, batch: &mut MemoryBatch, next_seq: u64) -> Result<(), MissingKey> {
        batch.0.push(Edit::TruncateActive(next_seq));
        Ok(())
    }

    fn prune_below(&self, batch: &mut MemoryBatch, first_seq: u64) -> Result<(), MissingKey> {
        batch.0.push(Edit::PruneBelow(first_seq));
        Ok(())
    }
}
