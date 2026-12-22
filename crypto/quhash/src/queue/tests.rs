use super::*;
use alloc::collections::VecDeque;
use core::cell::Cell;

#[derive(Default)]
struct TestReader {
    frames: Vec<Arc<Frame>>,
    spends: SpendSet,
    frame_reads: Cell<usize>,
    marker_reads: Cell<usize>,
}

impl QueueReader for TestReader {
    type Error = u64;

    fn frame(&self, seq: u64) -> Result<Arc<Frame>, Self::Error> {
        self.frame_reads.update(|n| n.strict_add(1));
        self.frames.get(seq as usize).cloned().ok_or(seq)
    }

    fn is_spent(&self, digest: &Hash384) -> Result<bool, Self::Error> {
        self.marker_reads.update(|n| n.strict_add(1));
        Ok(self.spends.contains(digest))
    }
}

impl TestReader {
    fn commit(&mut self, update: QueueUpdate) -> Cursor {
        for digest in update.spends.removed {
            assert!(!update.spends.added.contains(&digest));
            assert!(self.spends.remove(&digest));
        }
        for digest in update.spends.added {
            assert!(self.spends.insert(digest));
        }
        if let Some(frame) = update.frame {
            self.frames.push(Arc::new(frame));
        }
        assert_eq!(self.frames.len() as u64, update.cursor.next_seq);
        update.cursor
    }

    fn events(&self, cursor: Cursor) -> Vec<Event> {
        self.frames[cursor.first_seq() as usize..cursor.next_seq as usize]
            .iter()
            .flat_map(|frame| frame.events().iter().copied())
            .skip(cursor.skip as usize)
            .collect()
    }
}

fn digest(value: u8) -> Hash384 {
    Hash384::from_bytes([value; Hash384::SIZE])
}

#[test]
fn queue_matches_fifo_model_across_batches() {
    let create = |i| Event::Create(digest(i));
    let spend = |i| Event::Spend(digest(i));
    let initial: Vec<_> = (0..20).map(create).collect();
    // Spend near the back first so spend markers carry across batches.
    let churn = [spend(19), create(20), spend(17), spend(0), spend(9)];
    let rest: Vec<_> = (0..=20).rev().filter(|i| ![0, 9, 17, 19].contains(i)).map(spend).collect();
    let batches = initial.chunks(7).chain(churn.chunks(3)).chain(rest.chunks(2)).chain([&[][..]]);

    let mut reader = TestReader::default();
    let mut cursor = Cursor::initial();
    let mut live = HashSet::new();
    let mut expected = VecDeque::new();
    for batch in batches {
        for &event in batch {
            match event {
                Event::Create(digest) => assert!(live.insert(digest)),
                Event::Spend(digest) => assert!(live.remove(&digest)),
            }
        }

        let mut tail = Vec::new();
        for &event in batch {
            tail.push(event);
            let Event::Spend(_) = event else { continue };
            for head in expected.drain(..expected.len().min(6)) {
                if let Event::Create(digest) = head
                    && live.contains(&digest)
                {
                    tail.push(head);
                }
            }
        }
        if expected.is_empty() {
            tail.retain(|event| matches!(event, Event::Create(_)));
        }
        expected.extend(tail);
        let update = Queue::new(cursor, &reader).apply(batch).unwrap();
        cursor = reader.commit(update);
        assert_eq!(reader.events(cursor).as_slice(), expected.make_contiguous());
        let spent = expected.iter().filter_map(|event| match event {
            Event::Create(digest) if !live.contains(digest) => Some(*digest),
            _ => None,
        });
        assert_eq!(reader.spends, spent.collect::<SpendSet>());
        assert_eq!(cursor.length, expected.len() as u64);
        assert!(cursor.length <= 2u64.strict_mul(live.len() as u64));
    }
    assert_eq!(cursor.length, 0);
}

#[test]
fn earlier_inspection_consumes_a_later_spend_marker() {
    use Event::{Create, Spend};
    let mut reader = TestReader::default();
    let [a, b, c, d, e, f, g, h] = [0, 1, 2, 3, 4, 5, 6, 7].map(digest);
    let seed = Queue::new(Cursor::initial(), &reader).apply(&[a, b, c, d, e, f, g, h].map(Create)).unwrap();
    let parent = reader.commit(seed);

    // Spending a drops both +a and +b. Spending b finishes the parent at +h.
    let update = Queue::new(parent, &reader).apply(&[Spend(a), Spend(b)]).unwrap();
    assert_eq!(update.frame.unwrap().events(), [c, d, e, f, g, h].map(Create));
    assert!(update.spends.added.is_empty() && update.spends.removed.is_empty());
    assert_eq!(reader.frame_reads.get(), 1);
    assert_eq!(reader.marker_reads.get(), 6);
}

#[test]
fn exhausted_parent_drops_spends_and_preserves_creation_order() {
    use Event::{Create, Spend};
    let mut reader = TestReader::default();
    let [a, b, c, d, e, f] = [0, 1, 2, 3, 4, 5].map(digest);
    let seed = Queue::new(Cursor::initial(), &reader).apply(&[a, b, c].map(Create)).unwrap();
    let parent = reader.commit(seed);

    // The first spend exhausts the parent and rotates +b between +d and +e.
    let update = Queue::new(parent, &reader).apply(&[Create(d), Spend(a), Create(e), Spend(c), Create(f)]).unwrap();
    assert_eq!(update.frame.unwrap().events(), [d, b, e, f].map(Create));
    assert_eq!((reader.frame_reads.get(), reader.marker_reads.get()), (1, 1));

    let empty = Queue::new(parent, &reader).apply(&[a, b, c].map(Spend)).unwrap();
    assert!(empty.frame.is_none());
    assert!(empty.spends.added.is_empty() && empty.spends.removed.is_empty());
    assert_eq!(empty.cursor, Cursor { head_hash: parent.tail_hash, length: 0, frame_count: 0, ..parent });
}

#[test]
fn empty_net_diff_preserves_the_parent_without_reads() {
    let mut reader = TestReader::default();
    let seed = Queue::new(Cursor::initial(), &reader).apply(&[Event::Create(digest(0))]).unwrap();
    let parent = reader.commit(seed);
    let update = Queue::new(parent, &reader).apply(&[]).unwrap();
    assert_eq!(update.cursor, parent);
    assert!(update.frame.is_none());
    assert!(update.spends.added.is_empty() && update.spends.removed.is_empty());
    assert_eq!((reader.frame_reads.get(), reader.marker_reads.get()), (0, 0));
}

#[test]
fn missing_second_frame_aborts_the_update() {
    let mut reader = TestReader::default();
    let mut cursor = Cursor::initial();
    for i in 0..2 {
        let update = Queue::new(cursor, &reader).apply(&[Event::Create(digest(i))]).unwrap();
        cursor = reader.commit(update);
    }
    reader.frames.pop();
    assert!(matches!(Queue::new(cursor, &reader).apply(&[Event::Spend(digest(0))]), Err(1)));
}
