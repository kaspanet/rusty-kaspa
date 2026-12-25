use super::*;
use crate::memory::{MemoryActiveFrameStore, MemoryBlockQueueStore, MemoryFrameDataStore, MemorySpendSetStore};
use kaspa_database::prelude::{StoreError, StoreResultUnitExt};
use kaspa_quhash::{Event, Queue, QueueReader, QueueUpdate};

mod persistence;

pub(super) fn digest(i: u8) -> Hash384 {
    Hash384::from_bytes([i; Hash384::SIZE])
}

// These transitions start on the published history, with no pending edits.
#[derive(Default)]
pub(super) struct ActiveQueue {
    pub(super) blocks: MemoryBlockQueueStore,
    pub(super) frames: MemoryFrameDataStore,
    pub(super) active_frames: MemoryActiveFrameStore,
    pub(super) spends: MemorySpendSetStore,
}

impl QueueReader for ActiveQueue {
    type Error = MissingKey;

    fn frame(&self, seq: u64) -> Result<Arc<Frame>, MissingKey> {
        self.frames.frame(seq, self.active_frames.active_tail(seq)?)
    }

    fn is_spent(&self, digest: &Hash384) -> Result<bool, MissingKey> {
        self.spends.is_spent(digest)
    }
}

impl ActiveQueue {
    pub(super) fn insert_block(&self, batch: &mut WriteBatch, block: Hash, cursor: Cursor, frame: Option<Frame>) -> StoreResult<()> {
        if let Some(frame) = frame {
            self.frames.insert_batch(batch, cursor.next_seq.strict_sub(1), cursor.tail_hash, frame).idempotent()?;
        }
        self.blocks.insert_batch(batch, block, cursor).map_err(Into::into)
    }

    pub(super) fn publish_block(&mut self, block: Hash, parent: Cursor, events: &[Event]) -> Cursor {
        let QueueUpdate { cursor, frame, spends } = Queue::new(parent, self).apply(events).unwrap();
        let mut batch = WriteBatch::default();
        self.insert_block(&mut batch, block, cursor, frame).unwrap();
        if cursor.next_seq != parent.next_seq {
            self.active_frames.apply_changes(&mut batch, parent.next_seq..parent.next_seq, &[cursor.tail_hash]).unwrap();
        }
        self.spends.apply_spends(&mut batch, spends).unwrap();
        self.blocks.block_cursor(block).unwrap()
    }
}

#[test]
fn switching_forks_changes_only_the_active_suffix() {
    let mut reader = ActiveQueue::default();
    let append = |parent, i| Queue::new(parent, &reader).apply(&[Event::Create(digest(i))]).unwrap();

    // Two siblings at ordinal 0. A's child adds one more frame.
    let a = append(Cursor::initial(), 1);
    let b = append(Cursor::initial(), 2);
    let child = append(a.cursor, 3);
    let mut batch = WriteBatch::default();
    assert_eq!(reader.blocks.block_cursor(1.into()), Err(MissingKey::Block(1.into())));
    assert!(matches!(reader.frames.frame(0, a.cursor.tail_hash), Err(MissingKey::Frame(0, _))));
    reader.insert_block(&mut batch, 1.into(), a.cursor, a.frame).unwrap();
    reader.insert_block(&mut batch, 2.into(), b.cursor, b.frame).unwrap();
    reader.insert_block(&mut batch, 3.into(), child.cursor, child.frame).unwrap();
    reader.active_frames.apply_changes(&mut batch, 0..0, &[a.cursor.tail_hash, child.cursor.tail_hash]).unwrap();
    assert_eq!(reader.blocks.block_cursor(1.into()), Ok(a.cursor));
    assert_eq!(reader.frame(0).unwrap().events(), &[Event::Create(digest(1))]);
    assert_eq!(reader.active_frames.active_tail(1), Ok(child.cursor.tail_hash));

    reader.active_frames.apply_changes(&mut batch, 0..2, &[b.cursor.tail_hash]).unwrap();
    assert_eq!(reader.frame(0).unwrap().events(), &[Event::Create(digest(2))]);
    assert_eq!(reader.active_frames.active_tail(1), Err(MissingKey::ActiveFrame(1)));

    // Walking back from A's child resolves A by its full key even after B becomes active.
    let prev = reader.frames.frame(1, child.cursor.tail_hash).unwrap().prev_tail();
    assert_eq!(prev, a.cursor.tail_hash);
    assert_eq!(reader.frames.frame(0, prev).unwrap().events(), &[Event::Create(digest(1))]);
}

#[test]
fn duplicate_frame_insert_preserves_the_original() {
    let reader = ActiveQueue::default();
    let append = || Queue::new(Cursor::initial(), &reader).apply(&[Event::Create(digest(1))]).unwrap();
    let first = append();
    let tail = first.cursor.tail_hash;
    let mut batch = WriteBatch::default();
    reader.frames.insert_batch(&mut batch, 0, tail, first.frame.unwrap()).unwrap();
    let original = reader.frames.frame(0, tail).unwrap();

    let duplicate = reader.frames.insert_batch(&mut batch, 0, tail, append().frame.unwrap());
    assert!(matches!(duplicate, Err(StoreError::KeyAlreadyExists(_))));
    duplicate.idempotent().unwrap();
    assert!(Arc::ptr_eq(&original, &reader.frames.frame(0, tail).unwrap()));
}

#[test]
fn sibling_blocks_can_share_a_frame_without_publishing_their_spends() {
    let mut reader = ActiveQueue::default();
    let initial = (1..=7).map(|i| Event::Create(digest(i))).collect::<Vec<_>>();
    let parent = reader.publish_block(1.into(), Cursor::initial(), &initial);
    let spend = || Queue::new(parent, &reader).apply(&[Event::Spend(digest(7))]).unwrap();
    let a = spend();
    let b = spend();
    let mut batch = WriteBatch::default();
    reader.insert_block(&mut batch, 2.into(), a.cursor, a.frame).unwrap();
    reader.insert_block(&mut batch, 3.into(), b.cursor, b.frame).unwrap();

    assert_eq!(reader.blocks.block_cursor(2.into()), Ok(a.cursor));
    assert_eq!(reader.blocks.block_cursor(3.into()), Ok(a.cursor));
    assert!(reader.frames.frame(parent.next_seq, a.cursor.tail_hash).is_ok());
    assert_eq!(reader.active_frames.active_tail(parent.next_seq), Err(MissingKey::ActiveFrame(parent.next_seq)));
    assert!(!reader.spends.is_spent(&digest(7)).unwrap());

    reader.active_frames.apply_changes(&mut batch, parent.next_seq..parent.next_seq, &[a.cursor.tail_hash]).unwrap();
    reader.spends.apply_spends(&mut batch, a.spends).unwrap();
    assert!(reader.spends.is_spent(&digest(7)).unwrap());
    assert!(batch.is_empty());
}

#[test]
fn pruning_reclaims_all_variants_below_the_safe_boundary() {
    let mut reader = ActiveQueue::default();
    let a = reader.publish_block(1.into(), Cursor::initial(), &[Event::Create(digest(1))]);
    let b = Queue::new(Cursor::initial(), &reader).apply(&[Event::Create(digest(2))]).unwrap();
    let mut batch = WriteBatch::default();
    reader.insert_block(&mut batch, 2.into(), b.cursor, b.frame).unwrap();

    // The new pruning point has consumed all of frame 0.
    let c = reader.publish_block(3.into(), a, &[Event::Spend(digest(1)), Event::Create(digest(3))]);
    assert_eq!(c.first_seq(), 1);
    reader.blocks.delete_batch(&mut batch, 1.into()).unwrap();
    reader.blocks.delete_batch(&mut batch, 2.into()).unwrap();
    assert_eq!(reader.blocks.block_cursor(1.into()), Err(MissingKey::Block(1.into())));
    assert_eq!(reader.blocks.block_cursor(3.into()), Ok(c));
    assert_eq!(reader.frame(0).unwrap().events(), &[Event::Create(digest(1))]);

    reader.frames.prune_below(&mut batch, c.first_seq()).unwrap();
    reader.active_frames.prune_below(&mut batch, c.first_seq()).unwrap();
    for tail in [a.tail_hash, b.cursor.tail_hash] {
        assert!(matches!(reader.frames.frame(0, tail), Err(MissingKey::Frame(0, _))));
    }
    assert_eq!(reader.active_frames.active_tail(0), Err(MissingKey::ActiveFrame(0)));
    assert_eq!(reader.frame(1).unwrap().events(), &[Event::Create(digest(3))]);
}

#[test]
fn draining_the_queue_updates_spends_without_appending_a_frame() {
    let mut reader = ActiveQueue::default();

    // Six inspections leave +7 at the head with a matching -7 in the second frame.
    let initial = (1..=7).map(|i| Event::Create(digest(i))).collect::<Vec<_>>();
    let first = reader.publish_block(1.into(), Cursor::initial(), &initial);
    let second = reader.publish_block(2.into(), first, &[Event::Spend(digest(7))]);
    assert_eq!(second.skip, 6);
    assert!(reader.spends.is_spent_batch(&[digest(7), digest(1), digest(7)]).map(Result::unwrap).eq([true, false, true]));
    assert!(reader.spends.is_spent(&digest(7)).unwrap());

    let rest = (1..=6).map(|i| Event::Spend(digest(i))).collect::<Vec<_>>();
    let empty = reader.publish_block(3.into(), second, &rest);
    assert_eq!(empty.length, 0);
    assert_eq!(empty.next_seq, second.next_seq);
    assert!(!reader.spends.is_spent(&digest(7)).unwrap());
    // The frames behind the head are still needed for rollback.
    assert_eq!(reader.active_frames.active_tail(0), Ok(first.tail_hash));
    assert_eq!(reader.active_frames.active_tail(1), Ok(second.tail_hash));
}
