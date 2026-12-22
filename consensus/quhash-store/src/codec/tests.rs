use super::*;
use crate::tests::{ActiveQueue, digest};
use kaspa_database::{
    create_temp_db,
    prelude::{CachePolicy, CachedDbAccess, ConnBuilder, DbKey, DirectDbWriter},
    registry::DatabaseStorePrefixes::*,
};
use kaspa_hashes::Hash;
use kaspa_quhash::{Event::*, Queue};
use kaspa_utils::mem_size::MemMode;

#[test]
fn keys_have_fixed_prefixes_and_sort_by_frame_ordinal() {
    let block = Hash::from_bytes(std::array::from_fn(|i| i as u8));
    let tail = Hash384::from_bytes(std::array::from_fn(|i| i as u8));
    let frame = |seq, tail| DbKey::new(QuHashFrameData.as_ref(), FrameKey::new(seq, tail));
    let active = |seq| DbKey::new(QuHashActiveFrame.as_ref(), FrameSeq::from(seq));
    assert_eq!(DbKey::new(QuHashBlockQueue.as_ref(), block).as_ref(), [&[80][..], block.as_slice()].concat());
    assert_eq!(frame(255, tail).as_ref(), [&[81, 0, 0, 0, 0, 0, 0, 0, 255][..], tail.as_bytes()].concat());
    assert_eq!(active(256).as_ref(), &[82, 0, 0, 0, 0, 0, 0, 1, 0]);
    assert_ne!(frame(255, tail).as_ref(), frame(255, digest(1)).as_ref());
    assert!(frame(255, digest(255)).as_ref() < frame(256, digest(0)).as_ref());
    assert!(active(255).as_ref() < active(256).as_ref());
}

#[test]
fn active_tail_codec_is_the_raw_digest() {
    let tail = Hash384::from_bytes(std::array::from_fn(|i| i as u8));
    assert_eq!(StoredTail(tail).encode().unwrap(), tail.as_bytes());
    assert_eq!(StoredTail::decode(tail.as_bytes()).unwrap().0, tail);
}

#[test]
fn cursor_codec_uses_fixed_little_endian_values() {
    let cursor =
        Cursor { head_hash: digest(1), tail_hash: digest(2), length: 258, frame_count: 3, skip: 5, next_seq: 0x0102_0304_0506_0708 };
    let values = [258, 3, 5, 0x0102_0304_0506_0708].map(u64::to_le_bytes).concat();
    let expected = [&[1; Hash384::SIZE][..], &[2; Hash384::SIZE], &values].concat();
    assert_eq!(StoredCursor(cursor).encode().unwrap(), expected);
    assert_eq!(StoredCursor::decode(&expected).unwrap().0, cursor);

    // Draining a queue preserves its last endpoint and the next ordinal.
    let empty = Cursor { head_hash: digest(3), tail_hash: digest(3), length: 0, frame_count: 0, skip: 0, next_seq: 321 };
    assert_eq!(StoredCursor::decode(&StoredCursor(empty).encode().unwrap()).unwrap().0, empty);
}

#[test]
fn frame_cache_units_cover_frame_payload() {
    let frame = StoredFrame(Arc::new(Frame::from_storage(digest(1), digest(2), &[Create(digest(3))])));
    // Exclude the Vec descriptor, but include any future fields added to Frame.
    let fixed_bytes = size_of::<Frame>() - size_of::<Vec<Event>>();
    let payload_bytes = fixed_bytes + std::mem::size_of_val(frame.0.events());
    assert!(frame.estimate_mem_units() * size_of::<Event>() >= payload_bytes);
}

#[test]
fn frame_codec_preserves_events_across_page_boundaries() {
    let mut active = ActiveQueue::default();
    let first = (1..=7).map(|i| Create(digest(i))).collect::<Vec<_>>();
    let parent = active.publish_block(1.into(), Cursor::initial(), &first);
    let events = std::iter::once(Spend(digest(7))).chain((8..=71).map(|i| Create(digest(i)))).collect::<Vec<_>>();
    let update = Queue::new(parent, &active).apply(&events).unwrap();
    let frame = StoredFrame(Arc::new(update.frame.unwrap()));

    // The spend rotates the first six creations. The next page starts in the same event stream.
    let mut expected = [&parent.tail_hash.as_bytes()[..], frame.0.frame_root().as_bytes()].concat();
    expected.push(0);
    expected.extend([7; Hash384::SIZE]);
    for i in (1..=6).chain(8..=71) {
        expected.push(1);
        expected.extend([i; Hash384::SIZE]);
    }
    assert_eq!(frame.encode().unwrap(), expected);
    let frame = frame.0;
    let decoded = StoredFrame::decode(&expected).unwrap().0;
    assert_eq!(decoded.prev_tail(), frame.prev_tail());
    assert_eq!(decoded.frame_root(), frame.frame_root());
    assert_eq!(decoded.events(), frame.events());
}

#[test]
fn frame_codec_rejects_invalid_sizes_and_tags() {
    let active = ActiveQueue::default();
    let update = Queue::new(Cursor::initial(), &active).apply(&[Create(digest(1))]).unwrap();
    let mut bytes = StoredFrame(Arc::new(update.frame.unwrap())).encode().unwrap();
    const HEADER_SIZE: usize = size_of::<FrameHeader>();
    const FRAME_SIZE: usize = HEADER_SIZE + size_of::<Event>();
    assert!(StoredFrame::decode(&bytes[..HEADER_SIZE - 1]).is_err());
    assert!(StoredFrame::decode(&bytes[..FRAME_SIZE - 1]).is_err());
    bytes.push(0);
    assert!(StoredFrame::decode(&bytes).is_err());
    bytes.pop();
    bytes[HEADER_SIZE] = 2;
    assert!(StoredFrame::decode(&bytes).is_err());
}

#[test]
fn cached_access_reads_stored_rows_and_shares_frames() {
    let (_lifetime, db) = create_temp_db!(ConnBuilder::default().with_files_limit(10));
    let active = ActiveQueue::default();
    let update = Queue::new(Cursor::initial(), &active).apply(&[Create(digest(1))]).unwrap();
    let block = Hash::from_u64_word(1);
    let cursor = StoredCursor(update.cursor);
    let key = FrameKey::new(0, update.cursor.tail_hash);
    let frame = StoredFrame(Arc::new(update.frame.unwrap()));

    let blocks = CachedDbAccess::<Hash, StoredCursor>::new(db.clone(), CachePolicy::Empty, QuHashBlockQueue.into());
    let frames = CachedDbAccess::<FrameKey, StoredFrame>::new(db.clone(), CachePolicy::Empty, QuHashFrameData.into());
    blocks.write(DirectDbWriter::new(&db), block, cursor).unwrap();
    frames.write(DirectDbWriter::new(&db), key, frame.clone()).unwrap();
    assert_eq!(db.get(DbKey::new(QuHashBlockQueue.as_ref(), block)).unwrap().unwrap(), cursor.encode().unwrap());
    assert_eq!(db.get(DbKey::new(QuHashFrameData.as_ref(), key)).unwrap().unwrap(), frame.encode().unwrap());
    assert_eq!(blocks.read(block).unwrap().0, update.cursor);

    // The first read decodes the DB value. A cache hit shares the same event buffer.
    let policy = CachePolicy::Tracked { max_size: 64, min_items: 0, mem_mode: MemMode::Units };
    let frames = CachedDbAccess::<FrameKey, StoredFrame>::new(db.clone(), policy, QuHashFrameData.into());
    let first = frames.read(key).unwrap().0;
    let second = frames.read(key).unwrap().0;
    assert_eq!(first.events(), &[Create(digest(1))]);
    assert!(Arc::ptr_eq(&first, &second));
}
