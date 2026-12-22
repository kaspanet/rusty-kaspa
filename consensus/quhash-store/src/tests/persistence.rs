use super::{ActiveQueue, digest};
use crate::{
    ActiveFrameStore, ActiveFrameStoreReader, BlockQueueStore, DbActiveFrameStore, DbBlockQueueStore, DbFrameDataStore,
    FrameDataStore, memory::MemoryActiveFrameStore,
};
use kaspa_database::{
    create_temp_db,
    prelude::{CachePolicy, ConnBuilder, StoreError, StoreResultExt, StoreResultUnitExt},
    utils::get_kaspa_tempdir,
};
use kaspa_quhash::{Cursor, Event::Create, Queue, QueueUpdate};
use kaspa_utils::mem_size::MemMode;
use rocksdb::WriteBatch;
use std::{ops::Range, sync::Arc};

fn append(parent: Cursor, i: u8) -> QueueUpdate {
    Queue::new(parent, &ActiveQueue::default()).apply(&[Create(digest(i))]).unwrap()
}

#[test]
fn siblings_share_a_persisted_frame_but_block_keys_are_unique() {
    let (_lifetime, db) = create_temp_db!(ConnBuilder::default().with_files_limit(10));
    let blocks = DbBlockQueueStore::new(db.clone(), CachePolicy::Count(2));
    let frames = DbFrameDataStore::new(db.clone(), CachePolicy::Empty);
    let a = append(Cursor::initial(), 1);
    let mut batch = WriteBatch::default();
    frames.insert_batch(&mut batch, 0, a.cursor.tail_hash, a.frame.unwrap()).unwrap();
    blocks.insert_batch(&mut batch, 1.into(), a.cursor).unwrap();
    db.write(batch).unwrap();

    let b = append(Cursor::initial(), 1);
    let mut batch = WriteBatch::default();
    let duplicate = frames.insert_batch(&mut batch, 0, b.cursor.tail_hash, b.frame.unwrap());
    assert!(matches!(duplicate, Err(StoreError::KeyAlreadyExists(_))));
    duplicate.idempotent().unwrap();
    let duplicate = blocks.insert_batch(&mut batch, 1.into(), b.cursor);
    assert!(matches!(duplicate, Err(StoreError::HashAlreadyExists(hash)) if hash == 1.into()));
    assert!(batch.is_empty());
    blocks.insert_batch(&mut batch, 2.into(), b.cursor).unwrap();
    db.write(batch).unwrap();
    assert_eq!(blocks.block_cursor(1.into()).unwrap(), blocks.block_cursor(2.into()).unwrap());
}

#[test]
fn pruning_keeps_the_boundary_and_invalidates_cached_forks() {
    let (_lifetime, db) = create_temp_db!(ConnBuilder::default().with_files_limit(10));
    let blocks = DbBlockQueueStore::new(db.clone(), CachePolicy::Count(1));
    let frames = DbFrameDataStore::new(db.clone(), CachePolicy::Tracked { max_size: 9, min_items: 0, mem_mode: MemMode::Units });
    let a = append(Cursor::initial(), 1);
    let b = append(Cursor::initial(), 2);
    let c = append(a.cursor, 3);
    let mut batch = WriteBatch::default();
    for (block, update) in [(1, a), (2, b), (3, c)] {
        let cursor = update.cursor;
        frames.insert_batch(&mut batch, cursor.next_seq.strict_sub(1), cursor.tail_hash, update.frame.unwrap()).unwrap();
        blocks.insert_batch(&mut batch, block.into(), cursor).unwrap();
    }
    db.write(batch).unwrap();
    let a = blocks.block_cursor(1.into()).unwrap();
    let b = blocks.block_cursor(2.into()).unwrap();
    let c = blocks.block_cursor(3.into()).unwrap();
    let head = frames.frame(1, c.tail_hash).unwrap();

    let mut batch = WriteBatch::default();
    blocks.delete_batch(&mut batch, 1.into()).unwrap();
    frames.prune_below(&mut batch, 1).unwrap();
    db.write(batch).unwrap();
    assert!(blocks.block_cursor(1.into()).optional().unwrap().is_none());
    assert_eq!(blocks.block_cursor(2.into()).unwrap(), b);
    for tail in [a.tail_hash, b.tail_hash] {
        assert!(frames.frame(0, tail).optional().unwrap().is_none());
    }
    assert!(Arc::ptr_eq(&head, &frames.frame(1, c.tail_hash).unwrap()));
    assert_eq!(head.prev_tail(), a.tail_hash);
}

#[test]
fn oversized_frame_is_readable_after_cache_eviction() {
    let (_lifetime, db) = create_temp_db!(ConnBuilder::default().with_files_limit(10));
    let frames = DbFrameDataStore::new(db.clone(), CachePolicy::Tracked { max_size: 2, min_items: 0, mem_mode: MemMode::Units });
    let a = append(Cursor::initial(), 1);
    let mut batch = WriteBatch::default();
    frames.insert_batch(&mut batch, 0, a.cursor.tail_hash, a.frame.unwrap()).unwrap();
    db.write(batch).unwrap();

    let first = frames.frame(0, a.cursor.tail_hash).unwrap();
    let second = frames.frame(0, a.cursor.tail_hash).unwrap();
    assert_eq!(first.events(), second.events());
    assert!(!Arc::ptr_eq(&first, &second));
}

#[test]
fn active_frame_changes_match_memory() {
    let (_lifetime, db) = create_temp_db!(ConnBuilder::default().with_files_limit(10));
    let mut active = DbActiveFrameStore::new(db.clone(), CachePolicy::Count(8));
    let mut memory = MemoryActiveFrameStore::default();

    // Old suffix, replacement tails, expected number of puts and point deletes.
    let changes: &[(Range<u64>, &[u8], usize)] = &[
        (254..254, &[1, 2, 3], 3),
        (257..257, &[4], 1),    // Append
        (256..258, &[5, 6], 2), // Replace in place
        (257..258, &[7, 8], 2), // Longer fork
        (259..259, &[], 0),     // Unchanged sink
        (258..259, &[], 1),     // Roll back
        (255..258, &[9], 3),    // Shorter fork
    ];
    for (old_suffix, tails, writes) in changes {
        let tails = tails.iter().copied().map(digest).collect::<Vec<_>>();
        let mut batch = WriteBatch::default();
        memory.apply_changes(&mut batch, old_suffix.clone(), &tails).unwrap();
        active.apply_changes(&mut batch, old_suffix.clone(), &tails).unwrap();
        assert_eq!(batch.len(), *writes);
        db.write(batch).unwrap();
        for seq in 254..260 {
            assert_eq!(active.active_tail(seq).optional().unwrap(), memory.active_tail(seq).optional().unwrap());
        }
    }
}

#[test]
fn active_frame_reorg_and_pruning_survive_reopen() {
    let dir = get_kaspa_tempdir();
    let open = |create| {
        ConnBuilder::default().with_db_path(dir.path().to_owned()).with_create_if_missing(create).with_files_limit(10).build().unwrap()
    };
    {
        let db = open(true);
        let mut active = DbActiveFrameStore::new(db.clone(), CachePolicy::Count(4));
        let mut batch = WriteBatch::default();
        active.apply_changes(&mut batch, 255..255, &[digest(1), digest(2), digest(3)]).unwrap();
        db.write(batch).unwrap();

        // Overwrite 256 and detach 257, then prune 255 across the byte boundary.
        let mut batch = WriteBatch::default();
        active.apply_changes(&mut batch, 256..258, &[digest(4)]).unwrap();
        active.prune_below(&mut batch, 256).unwrap();
        db.write(batch).unwrap();
        assert_eq!(active.active_tail(255).optional().unwrap(), None);
        assert_eq!(active.active_tail(256).unwrap(), digest(4));
        assert_eq!(active.active_tail(257).optional().unwrap(), None);
    }
    let active = DbActiveFrameStore::new(open(false), CachePolicy::Empty);
    assert_eq!(active.active_tail(255).optional().unwrap(), None);
    assert_eq!(active.active_tail(256).unwrap(), digest(4));
    assert_eq!(active.active_tail(257).optional().unwrap(), None);
}
