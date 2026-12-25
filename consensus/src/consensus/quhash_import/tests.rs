use crate::{
    consensus::test_consensus::TestConsensus,
    model::stores::{
        headers::{HeaderStore, HeaderStoreReader},
        utxo_set::UtxoSetStoreReader,
    },
};
use kaspa_consensus_core::{
    api::{ConsensusApi, QUHASH_EXPORT_CHUNK_SIZE},
    config::{ConfigBuilder, params::TESTNET14_PARAMS},
    errors::pruning::PruningImportError,
    quhash::hash_utxo,
    tx::{ScriptPublicKey, TransactionOutpoint, UtxoEntry},
};
use kaspa_database::prelude::StoreResultExt;
use kaspa_hashes::Hash;
use kaspa_quhash::{
    BucketHistogram, Cursor, Event, Frame, Hash384, frame_root, link_frame,
    wire::{LINK_SIZE, encode_link, encode_metadata},
};
use kaspa_quhash_store::{ActiveFrameStore, ActiveFrameStoreReader, BlockQueueStore, FrameDataStore, SpendSetStore};
use rocksdb::WriteBatch;
use std::sync::Arc;

type Record = (TransactionOutpoint, UtxoEntry);

fn record(first_byte: u8, index: u32) -> Record {
    let outpoint = TransactionOutpoint::new(Hash::from_bytes([first_byte; 32]), index);
    let entry = UtxoEntry::new(7, ScriptPublicKey::default(), 0, false, Some(Hash::from_bytes([19; 32])));
    (outpoint, entry)
}

fn creation((outpoint, entry): &Record) -> Event {
    Event::create(outpoint.transaction_id, hash_utxo(outpoint, entry))
}

fn spend((outpoint, entry): &Record) -> Event {
    Event::spend(outpoint.transaction_id, hash_utxo(outpoint, entry))
}

fn seal_frame(prev_tail: Hash384, events: &[Event]) -> (Frame, Hash384) {
    let root = frame_root(events).unwrap();
    (Frame::from_storage(prev_tail, root, events), link_frame(&prev_tail, events.len(), &root))
}

fn frame_bytes(frame: &Frame) -> Vec<u8> {
    [encode_link(frame).as_slice(), frame.event_bytes()].concat()
}

fn import_point(cursor: &Cursor) -> (TestConsensus, Hash) {
    let config = ConfigBuilder::new(TESTNET14_PARAMS).build();
    let consensus = TestConsensus::new(&config);
    let genesis = config.genesis.hash;
    let mut header = consensus.headers_store.get_header(genesis).unwrap().as_ref().clone();
    header.parents_by_level = vec![vec![genesis]].try_into().unwrap();
    header.utxo_commitment = cursor.commitment();
    header.finalize();
    let point = header.hash;
    consensus.headers_store.insert(point, Arc::new(header), 0).unwrap();

    let mut batch = WriteBatch::default();
    consensus.pruning_point_store.write().set_batch(&mut batch, point, 1).unwrap();
    consensus.pruning_meta_stores.write().set_pruning_utxoset_stable_flag(&mut batch, false).unwrap();
    consensus.db.write(batch).unwrap();
    (consensus, point)
}

#[test]
fn bucket_histogram_preserves_checkpoint_encoding() {
    let mut counts = vec![0u64; kaspa_quhash::BUCKET_COUNT];
    counts[0] = 2;
    counts[127] = 1;
    let bytes = bincode::serialize(&counts).unwrap();
    let histogram: BucketHistogram = bincode::deserialize(&bytes).unwrap();
    assert_eq!(histogram.first_nonempty_bucket(), Some(0));
    assert_eq!(bincode::serialize(&histogram).unwrap(), bytes);
}

#[test]
fn resumes_only_whole_frames_and_reconstructs_spends() {
    let skipped = record(0xab, 0);
    let paired = record(0, 1); // Its spend tag [0] must remain distinct from a completed pair [].
    let oldest_live = record(0, 0);
    let newest_live = record(0xff, 0);
    let mut cursor = Cursor::initial();
    let (oldest, oldest_tail) = seal_frame(cursor.head_hash, &[creation(&skipped), creation(&paired), creation(&oldest_live)]);
    let mut events = vec![spend(&skipped), spend(&paired), creation(&newest_live)];
    // Use orphan spends to end the newest frame just before the second chunk boundary.
    let second_boundary = QUHASH_EXPORT_CHUNK_SIZE.strict_mul(2);
    let newest_event_count = second_boundary.strict_sub(LINK_SIZE) / size_of::<Event>();
    let filler_count = u32::try_from(newest_event_count.strict_sub(events.len())).unwrap();
    events.extend((0..filler_count).map(|index| spend(&record(0xa0, index))));
    let (newest, newest_tail) = seal_frame(oldest_tail, &events);
    cursor.tail_hash = newest_tail;
    cursor.length = newest_event_count.strict_add(oldest.events().len()).strict_sub(1) as u64;
    cursor.frame_count = 2;
    cursor.skip = 1;
    cursor.next_seq = 702; // The source's ordinals are not transmitted.

    let (consensus, point) = import_point(&cursor);
    let genesis = TESTNET14_PARAMS.genesis.hash;
    let (old_frame, old_tail) = seal_frame(cursor.head_hash, &[creation(&record(4, 0))]);
    {
        let mut batch = WriteBatch::default();
        let mut active = consensus.active_frame_store.write();
        consensus.frame_data_store.insert_batch(&mut batch, 41, old_tail, old_frame).unwrap();
        active.apply_changes(&mut batch, 41..41, &[old_tail]).unwrap();
        consensus.db.write(batch).unwrap();
    }

    let metadata = encode_metadata(&cursor);
    let newest_bytes = frame_bytes(&newest);
    let oldest_bytes = frame_bytes(&oldest);
    let mut import = consensus.open_quhash_import(point).unwrap();
    assert_eq!(import.queue_start(), Some(0));
    assert!(matches!(import.begin_queue(&metadata[..96]), Err(PruningImportError::InvalidQuHash(_))));
    // Invalid metadata must not clear the previous queue.
    assert!(consensus.block_queue_store.block_cursor(genesis).is_ok());
    assert_eq!(consensus.active_frame_store.read().active_tail(41).unwrap(), old_tail);
    assert!(consensus.frame_data_store.frame(41, old_tail).is_ok());
    drop(import);

    let mut import = consensus.open_quhash_import(point).unwrap();
    let all = [newest_bytes.as_slice(), &oldest_bytes].concat();
    assert_eq!(import.begin_queue(&metadata).unwrap(), all.len() as u64);
    assert!(consensus.block_queue_store.block_cursor(genesis).optional().unwrap().is_none());
    assert!(consensus.active_frame_store.read().active_tail(41).optional().unwrap().is_none());
    assert!(consensus.frame_data_store.frame(41, old_tail).optional().unwrap().is_none());
    import.append_queue(&all[..QUHASH_EXPORT_CHUNK_SIZE]).unwrap();
    drop(import);

    let mut import = consensus.open_quhash_import(point).unwrap();
    assert_eq!(import.queue_start(), Some(0));
    assert_eq!(import.begin_queue(&metadata).unwrap(), all.len() as u64);
    import.append_queue(&all[..QUHASH_EXPORT_CHUNK_SIZE]).unwrap();
    // Finish the newest frame and buffer an incomplete link for the oldest.
    assert!((1..LINK_SIZE).contains(&second_boundary.strict_sub(newest_bytes.len())));
    import.append_queue(&all[QUHASH_EXPORT_CHUNK_SIZE..second_boundary]).unwrap();
    let pair_key = super::index_key(creation(&paired).digest());
    assert_eq!(consensus.db.get(pair_key).unwrap().unwrap(), [0]);
    drop(import);

    let mut import = consensus.open_quhash_import(point).unwrap();
    assert_eq!(import.queue_start(), Some(1));
    let mut wrong_metadata = metadata;
    wrong_metadata[0] ^= 1;
    assert!(matches!(import.begin_queue(&wrong_metadata), Err(PruningImportError::InvalidQuHash(_))));
    drop(import);

    let mut import = consensus.open_quhash_import(point).unwrap();
    assert_eq!(import.begin_queue(&metadata).unwrap(), oldest_bytes.len() as u64);
    let mut wrong_prefix = oldest_bytes.clone();
    wrong_prefix[LINK_SIZE] ^= 1;
    assert!(matches!(import.append_queue(&wrong_prefix), Err(PruningImportError::InvalidQuHash(_))));
    drop(import);

    let mut import = consensus.open_quhash_import(point).unwrap();
    assert_eq!(import.queue_start(), Some(1));
    assert_eq!(import.begin_queue(&metadata).unwrap(), oldest_bytes.len() as u64);
    import.append_queue(&oldest_bytes[..1]).unwrap();
    import.append_queue(&oldest_bytes[1..]).unwrap();
    assert_eq!(import.queue_start(), None);
    assert!(matches!(import.append_queue(&[0]), Err(PruningImportError::InvalidQuHash("queue exceeds expected length"))));
    assert!(consensus.db.get(pair_key).unwrap().unwrap().is_empty());
    assert_eq!(consensus.active_frame_store.read().active_tail(0).unwrap(), oldest_tail);
    assert_eq!(consensus.active_frame_store.read().active_tail(1).unwrap(), newest_tail);
    assert_eq!(consensus.frame_data_store.frame(0, oldest_tail).unwrap().events(), oldest.events());
    assert_eq!(consensus.frame_data_store.frame(1, newest_tail).unwrap().events(), newest.events());
    {
        let virtual_stores = consensus.virtual_stores.read();
        assert!(virtual_stores.spend_set.is_spent(&hash_utxo(&paired.0, &paired.1)).unwrap());
        assert!(!virtual_stores.spend_set.is_spent(&hash_utxo(&skipped.0, &skipped.1)).unwrap());
    }

    assert_eq!(import.begin_utxo_range(), Some(0..128));
    assert!(matches!(import.append_utxos(&[paired]), Err(PruningImportError::InvalidQuHash(_))));
    import.append_utxos(&[oldest_live]).unwrap();
    drop(import);

    let mut import = consensus.open_quhash_import(point).unwrap();
    assert_eq!(import.begin_utxo_range(), Some(127..128));
    import.append_utxos(&[newest_live]).unwrap();
    import.end_utxo_range().unwrap();
    assert_eq!(import.begin_utxo_range(), None);
}

#[test]
fn rejects_a_third_event_in_the_same_batch_and_after_resume() {
    let x = record(0, 0);
    let key = super::index_key(creation(&x).digest());
    for resume in [false, true] {
        // The active queue is +x, +x, -x. A consumed prefix can push the oldest
        // frame across a chunk boundary so the pair is committed before retry.
        let skip = if resume { QUHASH_EXPORT_CHUNK_SIZE / size_of::<Event>() } else { 0 };
        let mut cursor = Cursor::initial();
        let (oldest, tail) = seal_frame(cursor.head_hash, &vec![creation(&x); skip + 1]);
        let (newest, tail) = seal_frame(tail, &[creation(&x), spend(&x)]);
        cursor.tail_hash = tail;
        cursor.frame_count = 2;
        cursor.next_seq = 2;
        cursor.length = 3;
        cursor.skip = skip as u64;
        let (consensus, point) = import_point(&cursor);
        let mut import = consensus.open_quhash_import(point).unwrap();
        let metadata = encode_metadata(&cursor);
        import.begin_queue(&metadata).unwrap();
        let mut bytes = frame_bytes(&newest);
        let oldest_offset = bytes.len();
        bytes.extend(frame_bytes(&oldest));
        let remaining = if resume {
            import.append_queue(&bytes[..QUHASH_EXPORT_CHUNK_SIZE]).unwrap();
            drop(import);
            import = consensus.open_quhash_import(point).unwrap();
            assert_eq!(import.queue_start(), Some(1));
            import.begin_queue(&metadata).unwrap();
            &bytes[oldest_offset..]
        } else {
            &bytes[..]
        };
        let result = remaining.chunks(QUHASH_EXPORT_CHUNK_SIZE).try_for_each(|chunk| import.append_queue(chunk));
        assert!(matches!(result, Err(PruningImportError::InvalidQuHash("digest repeated after a spend pair"))), "{result:?}");
        assert_eq!(consensus.db.get(key).unwrap().is_some(), resume);
    }
}

// Reconnect at the bottom of an unfinished bucket even when the last stored key was higher.
#[test]
fn resumes_missing_utxos_in_native_key_order() {
    // The little-endian index orders 256 (00 01) before 1 (01).
    let rows = [record(0, 256), record(0, 1), record(1, 0), record(2, 0), record(0xff, 0)];
    let mut cursor = Cursor::initial();
    let (frame, tail) = seal_frame(cursor.head_hash, &rows.each_ref().map(creation));
    cursor.tail_hash = tail;
    cursor.length = rows.len() as u64;
    cursor.frame_count = 1;
    cursor.next_seq = 1;
    let (consensus, point) = import_point(&cursor);

    let mut import = consensus.open_quhash_import(point).unwrap();
    import.begin_queue(&encode_metadata(&cursor)).unwrap();
    import.append_queue(&frame_bytes(&frame)).unwrap();
    assert_eq!(import.begin_utxo_range(), Some(0..128));
    import.append_utxos(&rows[1..3]).unwrap();
    assert!(matches!(import.append_utxos(&rows[2..3]), Err(PruningImportError::InvalidQuHash(_))));
    drop(import);

    let mut import = consensus.open_quhash_import(point).unwrap();
    assert_eq!(import.queue_start(), None);
    assert_eq!(import.begin_utxo_range(), Some(0..128));
    // No later bucket can hide the omitted first outpoint.
    assert!(matches!(import.append_utxos(&rows[3..4]), Err(PruningImportError::InvalidQuHash(_))));
    drop(import);

    let mut import = consensus.open_quhash_import(point).unwrap();
    assert_eq!(import.begin_utxo_range(), Some(0..128));
    let mut conflict = rows[1].clone();
    conflict.1.amount = 99;
    assert!(matches!(import.append_utxos(&[conflict]), Err(PruningImportError::InvalidQuHash(_))));
    drop(import);

    let mut import = consensus.open_quhash_import(point).unwrap();
    assert_eq!(import.begin_utxo_range(), Some(0..128));
    import.append_utxos(&rows[..3]).unwrap();
    // The first record was missing. The other two are replays and must not decrement the count.
    assert!(matches!(import.end_utxo_range(), Err(PruningImportError::InvalidQuHash(_))));
    drop(import);

    let mut import = consensus.open_quhash_import(point).unwrap();
    assert_eq!(import.begin_utxo_range(), Some(1..128));
    // Buckets 1 and 127 arrive in the same scan despite the empty buckets between them.
    import.append_utxos(&rows[3..]).unwrap();
    import.end_utxo_range().unwrap();
    assert_eq!(import.begin_utxo_range(), None);

    let meta = consensus.pruning_meta_stores.read();
    for (outpoint, entry) in rows {
        assert_eq!(meta.utxo_set.get(&outpoint).unwrap().as_ref(), &entry);
    }
}

// Even if two expected digests are presented for one outpoint, a retry
// cannot replace the stored record to make the bucket appear complete.
#[test]
fn retry_cannot_overwrite_an_outpoint() {
    let a = record(2, 0);
    let mut b = a.clone();
    b.1.amount = 42;
    let mut cursor = Cursor::initial();
    let (frame, tail) = seal_frame(cursor.head_hash, &[creation(&a), creation(&b)]);
    cursor.tail_hash = tail;
    cursor.length = 2;
    cursor.frame_count = 1;
    cursor.next_seq = 1;
    let (consensus, point) = import_point(&cursor);
    let mut import = consensus.open_quhash_import(point).unwrap();
    import.begin_queue(&encode_metadata(&cursor)).unwrap();
    import.append_queue(&frame_bytes(&frame)).unwrap();
    assert_eq!(import.begin_utxo_range(), Some(0..128));
    import.append_utxos(std::slice::from_ref(&a)).unwrap();
    drop(import);

    let mut retry = consensus.open_quhash_import(point).unwrap();
    assert_eq!(retry.begin_utxo_range(), Some(1..128));
    assert!(retry.append_utxos(&[b]).is_err());
    assert!(retry.end_utxo_range().is_err());
    assert_eq!(consensus.pruning_meta_stores.read().utxo_set.get(&a.0).unwrap().as_ref(), &a.1);
}
