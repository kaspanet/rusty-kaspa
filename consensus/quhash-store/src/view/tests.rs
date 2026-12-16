use super::*;
use crate::{
    memory::{MemoryBatch, MemoryQuHashStore},
    tests::{ActiveQueue, digest},
};
use kaspa_quhash::{Event::*, Queue};

#[test]
fn candidate_reads_its_own_frames_and_spends_before_publication() {
    let store = MemoryQuHashStore::default();
    let active = ActiveQueue(&store);
    let initial = (1..=8).map(|i| Create(digest(i))).collect::<Vec<_>>();
    let first = active.publish_block(1.into(), Cursor::initial(), &initial);
    let parent = active.publish_block(2.into(), first, &[Create(digest(9)), Create(digest(10))]);

    // B is validated, but virtual follows A. Both siblings append frame 2 and
    // skip the first six creations. A spends 7 while B spends 8.
    let b = Queue::new(parent, &active).apply(&[Create(digest(12)), Spend(digest(8))]).unwrap();
    let mut batch = MemoryBatch::default();
    store.insert_block(&mut batch, 3.into(), b.cursor, b.frame).unwrap();
    store.write(batch);
    let a = active.publish_block(4.into(), parent, &[Create(digest(11)), Spend(digest(7))]);

    let mut diff = QueueDiff::new(a.next_seq);
    diff.truncate_active(parent.next_seq);
    diff.apply_spends(SpendDiff { removed: vec![digest(7)], ..Default::default() });
    assert!(matches!(QueueView::new(&store, &diff).frame(2), Err(MissingKey::ActiveFrame(2))));
    diff.append_frame(b.cursor.tail_hash);
    diff.apply_spends(b.spends);

    // On B we inspect +7, +8, +9, +10, +12, -8. The diff answers 7 and 8,
    // and the new spend answers 9. Only 10 and 12 require a store lookup.
    let events = [Spend(digest(9))];
    let view = QueueView::new(&store, &diff).prefetch(&b.cursor, &events).unwrap();
    assert_eq!(view.frames.len(), 3);
    assert_eq!(view.spends, HashMap::from([(digest(10), false), (digest(12), false)]));
    let update = Queue::new(b.cursor, &view).apply(&events).unwrap();
    assert_eq!(update.frame.unwrap().events(), &[Spend(digest(9)), Create(digest(7)), Create(digest(10)), Create(digest(12))]);
    assert_eq!(update.spends.removed, [digest(8)]);

    let mut batch = MemoryBatch::default();
    diff.write_batch(&store, &mut batch).unwrap();
    assert_eq!(store.active_tail(2), Ok(a.tail_hash));
    assert_eq!(store.is_spent_batch(&[digest(7), digest(8)]).unwrap(), [true, false]);
    store.write(batch);
    assert_eq!(store.active_tail(2), Ok(b.cursor.tail_hash));
    assert_eq!(store.is_spent_batch(&[digest(7), digest(8)]).unwrap(), [false, true]);
    assert_eq!(Queue::new(b.cursor, &active).apply(&events).unwrap().cursor, update.cursor);
}

#[test]
fn prefetch_stops_at_the_inspection_budget() {
    let store = MemoryQuHashStore::default();
    let active = ActiveQueue(&store);
    let initial = (1..=10).map(|i| Create(digest(i))).collect::<Vec<_>>();
    let first = active.publish_block(1.into(), Cursor::initial(), &initial);
    let second = active.publish_block(2.into(), first, &[Spend(digest(10))]);
    let diff = QueueDiff::new(second.next_seq);
    let view = QueueView::new(&store, &diff).prefetch(&second, &[Create(digest(11))]).unwrap();
    assert!(view.frames.is_empty() && view.spends.is_empty());

    // The prefix starts at offset 6 and ends one creation into the second frame.
    let events = [Spend(digest(9))];
    let view = QueueView::new(&store, &diff).prefetch(&second, &events).unwrap();
    assert_eq!(view.spends, HashMap::from([(digest(7), false), (digest(8), false), (digest(10), true), (digest(1), false)]));
    let expected = Queue::new(second, &active).apply(&events).unwrap();
    assert_eq!(Queue::new(second, &view).apply(&events).unwrap().cursor, expected.cursor);
}

#[test]
fn shortening_a_candidate_keeps_the_old_frames_for_rollback() {
    let store = MemoryQuHashStore::default();
    let active = ActiveQueue(&store);
    let parent = active.publish_block(1.into(), Cursor::initial(), &[Create(digest(1))]);
    let child = active.publish_block(2.into(), parent, &[Create(digest(2))]);
    let mut diff = QueueDiff::new(child.next_seq);
    diff.truncate_active(parent.next_seq);
    diff.append_frame(child.tail_hash);
    diff.truncate_active(parent.next_seq);
    let mut batch = MemoryBatch::default();
    diff.write_batch(&store, &mut batch).unwrap();
    store.write(batch);
    assert_eq!(store.active_tail(0), Ok(parent.tail_hash));
    assert_eq!(store.active_tail(1), Err(MissingKey::ActiveFrame(1)));
    assert!(store.frame(1, child.tail_hash).is_ok());
}
