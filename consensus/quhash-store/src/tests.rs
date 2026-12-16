use super::*;
use crate::memory::{MemoryBatch, MemoryQuHashStore};
use kaspa_quhash::{Event, Queue, QueueReader, QueueUpdate};

pub(super) fn digest(i: u8) -> Hash384 {
    Hash384::from_bytes([i; 48])
}

// These transitions start on the published history, with no pending edits.
pub(super) struct ActiveQueue<'a>(pub(super) &'a MemoryQuHashStore);

impl QueueReader for ActiveQueue<'_> {
    type Error = MissingKey;

    fn frame(&self, seq: u64) -> Result<Arc<Frame>, MissingKey> {
        self.0.frame(seq, self.0.active_tail(seq)?)
    }

    fn is_spent(&self, digest: &Hash384) -> Result<bool, MissingKey> {
        self.0.is_spent(digest)
    }
}

impl ActiveQueue<'_> {
    pub(super) fn publish_block(&self, block: Hash, parent: Cursor, events: &[Event]) -> Cursor {
        let QueueUpdate { cursor, frame, spends } = Queue::new(parent, self).apply(events).unwrap();
        let mut block_batch = MemoryBatch::default();
        self.0.insert_block(&mut block_batch, block, cursor, frame).unwrap();
        self.0.write(block_batch);

        let mut virtual_batch = MemoryBatch::default();
        if cursor.next_seq != parent.next_seq {
            self.0.set_active_tail(&mut virtual_batch, parent.next_seq, cursor.tail_hash).unwrap();
        }
        self.0.apply_spends(&mut virtual_batch, spends).unwrap();
        self.0.write(virtual_batch);
        self.0.block_cursor(block).unwrap()
    }
}

#[test]
fn switching_forks_changes_only_the_active_suffix() {
    let store = MemoryQuHashStore::default();
    let reader = ActiveQueue(&store);
    let append = |parent, i| Queue::new(parent, &reader).apply(&[Event::Create(digest(i))]).unwrap();

    // Two siblings at ordinal 0. Virtual adds one more frame on top of A.
    let a = append(Cursor::initial(), 1);
    let b = append(Cursor::initial(), 2);
    let v = append(a.cursor, 3);
    let mut batch = MemoryBatch::default();
    store.insert_block(&mut batch, 1.into(), a.cursor, a.frame).unwrap();
    store.insert_block(&mut batch, 2.into(), b.cursor, b.frame).unwrap();
    store.insert_frame(&mut batch, 1, v.cursor.tail_hash, v.frame.unwrap()).unwrap();
    store.set_active_tail(&mut batch, 0, a.cursor.tail_hash).unwrap();
    store.set_active_tail(&mut batch, 1, v.cursor.tail_hash).unwrap();
    assert_eq!(store.block_cursor(1.into()), Err(MissingKey::Block(1.into())));
    assert!(matches!(store.frame(0, a.cursor.tail_hash), Err(MissingKey::Frame(0, _))));
    store.write(batch);

    let switch = || {
        let mut batch = MemoryBatch::default();
        store.truncate_active(&mut batch, 0).unwrap();
        store.set_active_tail(&mut batch, 0, b.cursor.tail_hash).unwrap();
        batch
    };
    drop(switch());
    assert_eq!(reader.frame(0).unwrap().events(), &[Event::Create(digest(1))]);
    assert_eq!(store.active_tail(1), Ok(v.cursor.tail_hash));
    store.write(switch());
    assert_eq!(reader.frame(0).unwrap().events(), &[Event::Create(digest(2))]);
    assert_eq!(store.active_tail(1), Err(MissingKey::ActiveFrame(1)));

    // Walking back from virtual resolves A by its full key even after B becomes active.
    let prev = store.frame(1, v.cursor.tail_hash).unwrap().prev_tail();
    assert_eq!(prev, a.cursor.tail_hash);
    assert_eq!(store.frame(0, prev).unwrap().events(), &[Event::Create(digest(1))]);
}

#[test]
fn sibling_blocks_can_share_a_frame_without_publishing_their_spends() {
    let store = MemoryQuHashStore::default();
    let reader = ActiveQueue(&store);
    let initial = (1..=7).map(|i| Event::Create(digest(i))).collect::<Vec<_>>();
    let parent = reader.publish_block(1.into(), Cursor::initial(), &initial);
    let spend = || Queue::new(parent, &reader).apply(&[Event::Spend(digest(7))]).unwrap();
    let a = spend();
    let b = spend();
    let mut batch = MemoryBatch::default();
    store.insert_block(&mut batch, 2.into(), a.cursor, a.frame).unwrap();
    store.insert_block(&mut batch, 3.into(), b.cursor, b.frame).unwrap();
    store.write(batch);

    assert_eq!(store.block_cursor(2.into()), Ok(a.cursor));
    assert_eq!(store.block_cursor(3.into()), Ok(a.cursor));
    assert!(store.frame(parent.next_seq, a.cursor.tail_hash).is_ok());
    assert_eq!(store.active_tail(parent.next_seq), Err(MissingKey::ActiveFrame(parent.next_seq)));
    let mut batch = MemoryBatch::default();
    store.set_active_tail(&mut batch, parent.next_seq, a.cursor.tail_hash).unwrap();
    store.apply_spends(&mut batch, a.spends).unwrap();
    assert!(!store.is_spent(&digest(7)).unwrap());
    store.write(batch);
    assert!(store.is_spent(&digest(7)).unwrap());
}

#[test]
fn pruning_reclaims_all_variants_below_the_safe_boundary() {
    let store = MemoryQuHashStore::default();
    let reader = ActiveQueue(&store);
    let a = reader.publish_block(1.into(), Cursor::initial(), &[Event::Create(digest(1))]);
    let b = Queue::new(Cursor::initial(), &reader).apply(&[Event::Create(digest(2))]).unwrap();
    let mut batch = MemoryBatch::default();
    store.insert_block(&mut batch, 2.into(), b.cursor, b.frame).unwrap();
    store.write(batch);

    // The new pruning point has consumed all of frame 0.
    let c = reader.publish_block(3.into(), a, &[Event::Spend(digest(1)), Event::Create(digest(3))]);
    assert_eq!(c.first_seq(), 1);
    let mut batch = MemoryBatch::default();
    store.delete_block(&mut batch, 1.into()).unwrap();
    store.delete_block(&mut batch, 2.into()).unwrap();
    store.write(batch);
    assert_eq!(store.block_cursor(1.into()), Err(MissingKey::Block(1.into())));
    assert_eq!(store.block_cursor(3.into()), Ok(c));
    assert_eq!(reader.frame(0).unwrap().events(), &[Event::Create(digest(1))]);

    let mut batch = MemoryBatch::default();
    store.prune_below(&mut batch, c.first_seq()).unwrap();
    store.write(batch);
    for tail in [a.tail_hash, b.cursor.tail_hash] {
        assert!(matches!(store.frame(0, tail), Err(MissingKey::Frame(0, _))));
    }
    assert_eq!(store.active_tail(0), Err(MissingKey::ActiveFrame(0)));
    assert_eq!(reader.frame(1).unwrap().events(), &[Event::Create(digest(3))]);
}

#[test]
fn draining_the_queue_updates_spends_without_appending_a_frame() {
    let store = MemoryQuHashStore::default();
    let reader = ActiveQueue(&store);

    // Six inspections leave +7 at the head with a matching -7 in the second frame.
    let initial = (1..=7).map(|i| Event::Create(digest(i))).collect::<Vec<_>>();
    let first = reader.publish_block(1.into(), Cursor::initial(), &initial);
    let second = reader.publish_block(2.into(), first, &[Event::Spend(digest(7))]);
    assert_eq!(second.skip, 6);
    assert_eq!(store.is_spent_batch(&[digest(7), digest(1), digest(7)]).unwrap(), [true, false, true]);
    assert!(store.is_spent(&digest(7)).unwrap());

    let rest = (1..=6).map(|i| Event::Spend(digest(i))).collect::<Vec<_>>();
    let empty = reader.publish_block(3.into(), second, &rest);
    assert_eq!(empty.length, 0);
    assert_eq!(empty.next_seq, second.next_seq);
    assert!(!store.is_spent(&digest(7)).unwrap());
    // The frames behind the head are still needed for rollback.
    assert_eq!(store.active_tail(0), Ok(first.tail_hash));
    assert_eq!(store.active_tail(1), Ok(second.tail_hash));
}
