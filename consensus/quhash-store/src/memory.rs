//! In-memory backend for consensus tests. Writes take effect immediately and leave the RocksDB batch untouched.

use super::{MissingKey, QuHashStore};
use kaspa_hashes::Hash;
use kaspa_quhash::{Cursor, Frame, Hash384, SpendDiff, SpendSet, link_frame};
use parking_lot::RwLock;
use rocksdb::WriteBatch;
use std::{
    collections::{BTreeMap, HashMap},
    sync::Arc,
};

#[derive(Default)]
pub struct MemoryQuHashStore {
    rows: RwLock<Rows>,
}

impl MemoryQuHashStore {
    /// Count all stored frame bodies, including inactive forks.
    pub fn frame_count(&self) -> usize {
        self.rows.read().frames.len()
    }
}

#[derive(Default)]
struct Rows {
    blocks: HashMap<Hash, Cursor>,
    frames: BTreeMap<(u64, [u8; 48]), Arc<Frame>>,
    active: BTreeMap<u64, Hash384>,
    spends: SpendSet,
}

impl Rows {
    fn insert_frame(&mut self, seq: u64, tail_hash: Hash384, frame: Frame) {
        debug_assert_eq!(tail_hash, link_frame(&frame.prev_tail(), frame.events().len(), &frame.frame_root()));
        // Different blocks can append the same frame.
        self.frames.entry((seq, *tail_hash.as_bytes())).or_insert_with(|| Arc::new(frame));
    }
}

impl QuHashStore for MemoryQuHashStore {
    type Error = MissingKey;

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

    fn insert_block(&self, _batch: &mut WriteBatch, block: Hash, cursor: Cursor, frame: Option<Frame>) -> Result<(), MissingKey> {
        let mut rows = self.rows.write();
        if let Some(frame) = frame {
            rows.insert_frame(cursor.next_seq.strict_sub(1), cursor.tail_hash, frame);
        }
        rows.blocks.insert(block, cursor);
        Ok(())
    }

    fn delete_block(&self, _batch: &mut WriteBatch, block: Hash) -> Result<(), MissingKey> {
        self.rows.write().blocks.remove(&block);
        Ok(())
    }

    fn set_active_tail(&self, _batch: &mut WriteBatch, seq: u64, tail_hash: Hash384) -> Result<(), MissingKey> {
        self.rows.write().active.insert(seq, tail_hash);
        Ok(())
    }

    fn apply_spends(&self, _batch: &mut WriteBatch, spends: SpendDiff) -> Result<(), MissingKey> {
        let mut rows = self.rows.write();
        for digest in spends.removed {
            rows.spends.remove(&digest);
        }
        rows.spends.extend(spends.added);
        Ok(())
    }

    fn truncate_active(&self, _batch: &mut WriteBatch, next_seq: u64) -> Result<(), MissingKey> {
        self.rows.write().active.split_off(&next_seq);
        Ok(())
    }

    fn prune_below(&self, _batch: &mut WriteBatch, first_seq: u64) -> Result<(), MissingKey> {
        let mut rows = self.rows.write();
        rows.frames = rows.frames.split_off(&(first_seq, [0; 48]));
        rows.active = rows.active.split_off(&first_seq);
        Ok(())
    }
}
