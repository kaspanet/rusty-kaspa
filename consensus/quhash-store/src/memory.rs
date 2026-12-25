//! In-memory backend for consensus tests. Writes take effect immediately and leave the RocksDB batch untouched.
//! Only the two append-only stores need internal synchronization for their in-memory maps.
//! The caller guards the active frame index and the spend set.

use super::{ActiveFrameStore, ActiveFrameStoreReader, BlockQueueStore, FrameDataStore, MissingKey, SpendSetStore};
use kaspa_database::prelude::{StoreError, StoreResult};
use kaspa_hashes::Hash;
use kaspa_quhash::{Cursor, Frame, Hash384, SpendDiff, SpendSet, link_frame};
use parking_lot::RwLock;
use rocksdb::WriteBatch;
use std::{
    collections::{BTreeMap, HashMap, btree_map::Entry},
    ops::Range,
    sync::Arc,
};

#[derive(Default)]
pub struct MemoryBlockQueueStore {
    blocks: RwLock<HashMap<Hash, Cursor>>,
}

impl BlockQueueStore for MemoryBlockQueueStore {
    type Error = MissingKey;

    fn block_cursor(&self, block: Hash) -> Result<Cursor, MissingKey> {
        self.blocks.read().get(&block).copied().ok_or(MissingKey::Block(block))
    }

    fn insert_batch(&self, _batch: &mut WriteBatch, block: Hash, cursor: Cursor) -> Result<(), MissingKey> {
        let mut blocks = self.blocks.write();
        let stored = blocks.entry(block).or_insert(cursor);
        debug_assert_eq!(*stored, cursor);
        Ok(())
    }

    fn delete_batch(&self, _batch: &mut WriteBatch, block: Hash) -> Result<(), MissingKey> {
        self.blocks.write().remove(&block);
        Ok(())
    }
}

type FrameKey = (u64, [u8; Hash384::SIZE]);

#[derive(Default)]
pub struct MemoryFrameDataStore {
    frames: RwLock<BTreeMap<FrameKey, Arc<Frame>>>,
}

impl MemoryFrameDataStore {
    /// Count all stored frame bodies, including inactive forks.
    pub fn frame_count(&self) -> usize {
        self.frames.read().len()
    }
}

impl FrameDataStore for MemoryFrameDataStore {
    type Error = MissingKey;

    fn frame(&self, seq: u64, tail_hash: Hash384) -> Result<Arc<Frame>, MissingKey> {
        self.frames.read().get(&(seq, *tail_hash.as_bytes())).cloned().ok_or(MissingKey::Frame(seq, tail_hash))
    }

    fn insert_batch(&self, _batch: &mut WriteBatch, seq: u64, tail_hash: Hash384, frame: Frame) -> StoreResult<()> {
        debug_assert_eq!(tail_hash, link_frame(&frame.prev_tail(), frame.events().len(), &frame.frame_root()));
        let mut frames = self.frames.write();
        let Entry::Vacant(entry) = frames.entry((seq, *tail_hash.as_bytes())) else {
            return Err(StoreError::KeyAlreadyExists(crate::codec::FrameKey::new(seq, tail_hash).to_string()));
        };
        entry.insert(Arc::new(frame));
        Ok(())
    }

    fn prune_below(&self, _batch: &mut WriteBatch, first_seq: u64) -> Result<(), MissingKey> {
        let mut frames = self.frames.write();
        *frames = frames.split_off(&(first_seq, [0; Hash384::SIZE]));
        Ok(())
    }
}

#[derive(Default)]
pub struct MemoryActiveFrameStore {
    active: BTreeMap<u64, Hash384>,
}

impl ActiveFrameStoreReader for MemoryActiveFrameStore {
    type Error = MissingKey;

    fn active_tail(&self, seq: u64) -> Result<Hash384, MissingKey> {
        self.active.get(&seq).copied().ok_or(MissingKey::ActiveFrame(seq))
    }
}

impl ActiveFrameStore for MemoryActiveFrameStore {
    fn apply_changes(&mut self, _batch: &mut WriteBatch, old_suffix: Range<u64>, tails: &[Hash384]) -> Result<(), MissingKey> {
        let mut seq = old_suffix.start;
        for &tail in tails {
            self.active.insert(seq, tail);
            seq = seq.strict_add(1);
        }
        if seq < old_suffix.end {
            self.active.split_off(&seq);
        }
        Ok(())
    }

    fn prune_below(&mut self, _batch: &mut WriteBatch, first_seq: u64) -> Result<(), MissingKey> {
        self.active = self.active.split_off(&first_seq);
        Ok(())
    }
}

#[derive(Default)]
pub struct MemorySpendSetStore {
    spends: SpendSet,
}

impl SpendSetStore for MemorySpendSetStore {
    type Error = MissingKey;

    fn is_spent(&self, digest: &Hash384) -> Result<bool, MissingKey> {
        Ok(self.spends.contains(digest))
    }

    fn is_spent_batch(&self, digests: &[Hash384]) -> impl ExactSizeIterator<Item = Result<bool, MissingKey>> {
        digests.iter().map(|digest| Ok(self.spends.contains(digest)))
    }

    fn apply_spends(&mut self, _batch: &mut WriteBatch, spends: SpendDiff) -> Result<(), MissingKey> {
        for digest in spends.removed {
            self.spends.remove(&digest);
        }
        self.spends.extend(spends.added);
        Ok(())
    }
}
