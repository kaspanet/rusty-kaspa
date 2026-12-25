use super::*;
use crate::tests::{ActiveQueue, digest};
use kaspa_quhash::{Event::*, Queue};

#[test]
fn candidate_reads_its_own_frames_and_spends_before_publication() {
    let mut active = ActiveQueue::default();
    let initial = (1..=8).map(|i| Create(digest(i))).collect::<Vec<_>>();
    let first = active.publish_block(1.into(), Cursor::initial(), &initial);
    let parent = active.publish_block(2.into(), first, &[Create(digest(9)), Create(digest(10))]);

    // B is validated, but A is the sink. Both siblings append frame 2 and
    // skip the first six creations. A spends 7 while B spends 8.
    let b = Queue::new(parent, &active).apply(&[Create(digest(12)), Spend(digest(8))]).unwrap();
    let mut batch = WriteBatch::default();
    active.insert_block(&mut batch, 3.into(), b.cursor, b.frame).unwrap();
    let a = active.publish_block(4.into(), parent, &[Create(digest(11)), Spend(digest(7))]);

    let mut diff = QueueDiff::new(a.next_seq);
    diff.detach(&active.frames, &active.active_frames, &parent, &a).unwrap();
    assert!(matches!(
        QueueView::new(&active.frames, &active.active_frames, &active.spends, &diff).frame(2),
        Err(MissingKey::ActiveFrame(2))
    ));
    diff.attach_cached(&active.frames, &active.active_frames, &parent, &b.cursor).unwrap();

    // On B we inspect +7, +8, +9, +10, +12, -8. The diff answers 7 and 8,
    // and the new spend answers 9. Only 10 and 12 require a store lookup.
    let events = [Spend(digest(9))];
    let on_a = Queue::new(a, &active).apply(&events).unwrap();
    let view = QueueView::new(&active.frames, &active.active_frames, &active.spends, &diff).prefetch(&b.cursor, &events).unwrap();
    assert_eq!(view.frames.len(), 3);
    assert_eq!(view.spends, HashMap::from([(digest(10), false), (digest(12), false)]));
    let update = Queue::new(b.cursor, &view).apply(&events).unwrap();
    assert_eq!(
        update.frame.as_ref().unwrap().events(),
        &[Spend(digest(9)), Create(digest(7)), Create(digest(10)), Create(digest(12))]
    );
    assert_eq!(update.spends.removed, [digest(8)]);

    // The consumed prefix reaches frame 2. Cached traversal must follow B's
    // mapping in the diff even though A is still published at that ordinal.
    active.insert_block(&mut batch, 5.into(), update.cursor, update.frame).unwrap();
    diff.attach_cached(&active.frames, &active.active_frames, &b.cursor, &update.cursor).unwrap();
    // B added the marker for 8 and its child consumed it.
    assert_eq!(diff.spends, HashMap::from([(digest(7), false)]));
    diff.detach(&active.frames, &active.active_frames, &b.cursor, &update.cursor).unwrap();
    assert_eq!(diff.spends, HashMap::from([(digest(7), false), (digest(8), true)]));

    assert_eq!(active.active_frames.active_tail(2), Ok(a.tail_hash));
    assert!(active.spends.is_spent_batch(&[digest(7), digest(8)]).map(Result::unwrap).eq([true, false]));
    diff.write_batch(&mut active.active_frames, &mut active.spends, &mut batch).unwrap();
    assert_eq!(active.active_frames.active_tail(2), Ok(b.cursor.tail_hash));
    assert!(active.spends.is_spent_batch(&[digest(7), digest(8)]).map(Result::unwrap).eq([false, true]));
    assert_eq!(Queue::new(b.cursor, &active).apply(&events).unwrap().cursor, update.cursor);

    // Switch back from the newly published B and compare with fresh execution on A.
    let mut diff = QueueDiff::new(b.cursor.next_seq);
    diff.detach(&active.frames, &active.active_frames, &parent, &b.cursor).unwrap();
    diff.attach_cached(&active.frames, &active.active_frames, &parent, &a).unwrap();
    diff.write_batch(&mut active.active_frames, &mut active.spends, &mut batch).unwrap();
    assert_eq!(active.active_frames.active_tail(2), Ok(a.tail_hash));
    assert!(active.spends.is_spent_batch(&[digest(7), digest(8)]).map(Result::unwrap).eq([true, false]));
    assert_eq!(Queue::new(a, &active).apply(&events).unwrap().cursor, on_a.cursor);
}

#[test]
fn cached_spends_match_fresh_execution_across_a_partial_head() {
    let mut active = ActiveQueue::default();
    let initial = (1..=10).map(|i| Create(digest(i))).collect::<Vec<_>>();
    let first = active.publish_block(1.into(), Cursor::initial(), &initial);
    let parent = active.publish_block(2.into(), first, &[Spend(digest(10)), Create(digest(11)), Create(digest(12))]);
    assert_eq!(parent.skip, 6);

    // The first spend consumes +7 before -7 occurs. The prefix also contains
    // the old pair for 10. Only +12 survives in the inherited suffix.
    let events = [Spend(digest(12)), Spend(digest(7))];
    let fresh = Queue::new(parent, &active).apply(&events).unwrap();
    let child = fresh.cursor;
    assert_eq!(fresh.spends.removed, [digest(10)]);
    assert_eq!(fresh.spends.added, SpendSet::from([digest(12)]));
    let mut batch = WriteBatch::default();
    active.insert_block(&mut batch, 3.into(), child, fresh.frame).unwrap();

    let mut diff = QueueDiff::new(parent.next_seq);
    diff.attach_cached(&active.frames, &active.active_frames, &parent, &child).unwrap();
    assert_eq!(diff.spends, HashMap::from([(digest(10), false), (digest(12), true)]));
    diff.detach(&active.frames, &active.active_frames, &parent, &child).unwrap();
    assert_eq!(diff, QueueDiff::new(parent.next_seq));
    assert_eq!(
        Queue::new(parent, &QueueView::new(&active.frames, &active.active_frames, &active.spends, &diff))
            .apply(&events)
            .unwrap()
            .cursor,
        child
    );
}

#[test]
fn exhaustion_restores_only_pairs_in_the_active_prefix() {
    let mut active = ActiveQueue::default();
    let initial = (1..=14).map(|i| Create(digest(i))).collect::<Vec<_>>();
    let first = active.publish_block(1.into(), Cursor::initial(), &initial);
    // +1 has already left the queue. Only -14 still has its creation.
    let parent = active.publish_block(2.into(), first, &[Spend(digest(1)), Spend(digest(14))]);
    assert_eq!(parent.skip, 12);

    // Exhaust the inherited queue, once with surviving rotations and once
    // with no append at all. Neither child records the new spends.
    for count in [3, 12] {
        let events = (2..=count + 1).map(|i| Spend(digest(i))).collect::<Vec<_>>();
        let fresh = Queue::new(parent, &active).apply(&events).unwrap();
        let child = fresh.cursor;
        assert_eq!(child.first_seq(), parent.next_seq);
        assert_eq!(fresh.frame.is_none(), count == 12);
        assert_eq!(fresh.spends.removed, [digest(14)]);
        assert!(fresh.spends.added.is_empty());
        let mut batch = WriteBatch::default();
        active.insert_block(&mut batch, (count as u64).into(), child, fresh.frame).unwrap();

        let mut diff = QueueDiff::new(parent.next_seq);
        diff.attach_cached(&active.frames, &active.active_frames, &parent, &child).unwrap();
        assert_eq!(diff.spends, HashMap::from([(digest(14), false)]));
        diff.detach(&active.frames, &active.active_frames, &parent, &child).unwrap();
        assert_eq!(diff, QueueDiff::new(parent.next_seq));
        assert_eq!(
            Queue::new(parent, &QueueView::new(&active.frames, &active.active_frames, &active.spends, &diff))
                .apply(&events)
                .unwrap()
                .cursor,
            child
        );
    }
}

#[test]
fn missing_consumed_frame_leaves_the_candidate_unchanged() {
    let mut active = ActiveQueue::default();
    let parent = active.publish_block(1.into(), Cursor::initial(), &[Create(digest(1)), Create(digest(2))]);
    let child = active.publish_block(2.into(), parent, &[Spend(digest(1))]);
    let mut batch = WriteBatch::default();
    active.frames.prune_below(&mut batch, 1).unwrap();
    active.active_frames.prune_below(&mut batch, 1).unwrap();

    let mut diff = QueueDiff::new(child.next_seq);
    assert_eq!(diff.detach(&active.frames, &active.active_frames, &parent, &child), Err(MissingKey::ActiveFrame(0)));
    assert!(diff.spends.is_empty());
    assert_eq!(
        QueueView::new(&active.frames, &active.active_frames, &active.spends, &diff).frame(1).unwrap().events(),
        &[Create(digest(2))]
    );
}

#[test]
fn prefetch_stops_at_the_inspection_budget() {
    let mut active = ActiveQueue::default();
    let initial = (1..=10).map(|i| Create(digest(i))).collect::<Vec<_>>();
    let first = active.publish_block(1.into(), Cursor::initial(), &initial);
    let second = active.publish_block(2.into(), first, &[Spend(digest(10))]);
    let diff = QueueDiff::new(second.next_seq);
    let view =
        QueueView::new(&active.frames, &active.active_frames, &active.spends, &diff).prefetch(&second, &[Create(digest(11))]).unwrap();
    assert!(view.frames.is_empty() && view.spends.is_empty());

    // The prefix starts at offset 6 and ends one creation into the second frame.
    let events = [Spend(digest(9))];
    let view = QueueView::new(&active.frames, &active.active_frames, &active.spends, &diff).prefetch(&second, &events).unwrap();
    assert_eq!(view.spends, HashMap::from([(digest(7), false), (digest(8), false), (digest(10), true), (digest(1), false)]));
    let expected = Queue::new(second, &active).apply(&events).unwrap();
    assert_eq!(Queue::new(second, &view).apply(&events).unwrap().cursor, expected.cursor);
}

#[test]
fn returning_to_the_sink_cancels_both_suffixes_and_spends() {
    let mut active = ActiveQueue::default();
    let initial = (1..=10).map(|i| Create(digest(i))).collect::<Vec<_>>();
    let base = active.publish_block(1.into(), Cursor::initial(), &initial);
    let parent = active.publish_block(2.into(), base, &[Create(digest(11))]);
    let sibling = Queue::new(parent, &active).apply(&[Spend(digest(9))]).unwrap();
    let sink = active.publish_block(3.into(), parent, &[Spend(digest(10))]);
    let mut diff = QueueDiff::new(sink.next_seq);

    // Rewind two frames, then restore only the common frame before taking the fork.
    diff.detach(&active.frames, &active.active_frames, &parent, &sink).unwrap();
    diff.detach(&active.frames, &active.active_frames, &base, &parent).unwrap();
    diff.attach_cached(&active.frames, &active.active_frames, &base, &parent).unwrap();
    active.insert_block(&mut WriteBatch::default(), 4.into(), sibling.cursor, sibling.frame).unwrap();
    diff.attach(&sibling.cursor, &sibling.spends);
    assert_eq!(diff.split_seq, parent.next_seq);
    assert_eq!(diff.detached_tails, [sink.tail_hash]);
    assert_eq!(diff.attached_tails, [sibling.cursor.tail_hash]);
    assert_eq!(diff.spends, HashMap::from([(digest(9), true), (digest(10), false)]));

    diff.detach(&active.frames, &active.active_frames, &parent, &sibling.cursor).unwrap();
    diff.attach_cached(&active.frames, &active.active_frames, &parent, &sink).unwrap();
    assert_eq!(diff, QueueDiff::new(sink.next_seq));
}

#[test]
fn shortening_a_candidate_keeps_the_old_frames_for_rollback() {
    let mut active = ActiveQueue::default();
    let parent = active.publish_block(1.into(), Cursor::initial(), &[Create(digest(1))]);
    let child = active.publish_block(2.into(), parent, &[Create(digest(2))]);
    let mut diff = QueueDiff::new(child.next_seq);
    diff.detach(&active.frames, &active.active_frames, &parent, &child).unwrap();
    diff.attach_cached(&active.frames, &active.active_frames, &parent, &child).unwrap();
    assert_eq!(diff, QueueDiff::new(child.next_seq));
    diff.detach(&active.frames, &active.active_frames, &parent, &child).unwrap();
    let mut batch = WriteBatch::default();
    diff.write_batch(&mut active.active_frames, &mut active.spends, &mut batch).unwrap();
    assert_eq!(active.active_frames.active_tail(0), Ok(parent.tail_hash));
    assert_eq!(active.active_frames.active_tail(1), Err(MissingKey::ActiveFrame(1)));
    assert!(active.frames.frame(1, child.tail_hash).is_ok());
}
