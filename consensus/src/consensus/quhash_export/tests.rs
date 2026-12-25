use super::*;
use crate::{consensus::test_consensus::TestConsensus, model::stores::utxo_set::UtxoSetStore};
use kaspa_consensus_core::{
    api::ConsensusApi,
    config::{ConfigBuilder, params::TESTNET14_PARAMS},
    tx::{ScriptPublicKey, TransactionOutpoint, UtxoEntry},
};
use kaspa_quhash::{Cursor, Event, Frame, Hash384, frame_root, link_frame};
use kaspa_quhash_store::{ActiveFrameStore, BlockQueueStore, FrameDataStore};
use rocksdb::WriteBatch;

#[test]
fn queue_projections_resume_and_stop_on_pruning_point_change() {
    let config = ConfigBuilder::new(TESTNET14_PARAMS).build();
    let consensus = TestConsensus::new(&config);
    let genesis = config.genesis.hash;

    let mut reported_metadata = None;
    consensus
        .stream_pruning_point_quhash(
            genesis,
            0,
            0,
            QuHashExportMode::Combined,
            &mut |metadata| {
                reported_metadata = Some(metadata);
                Ok(())
            },
            &mut |_| panic!("empty cursor produced a chunk"),
        )
        .unwrap();
    assert_eq!(reported_metadata, Some(encode_metadata(&Cursor::initial())));
    assert!(
        consensus
            .stream_pruning_point_quhash(genesis, 0, 1, QuHashExportMode::Combined, &mut |_| panic!(), &mut |_| panic!())
            .is_err()
    );

    let make_frame = |tail, start: u32, end| {
        let events = (start..end)
            .map(|n| {
                let mut bytes = [0; Hash384::SIZE];
                bytes[..4].copy_from_slice(&n.to_le_bytes());
                Event::create(Hash::from_bytes([0xff; 32]), Hash384::from_bytes(bytes))
            })
            .collect::<Vec<_>>();
        let root = frame_root(&events).unwrap();
        (Frame::from_storage(tail, root, &events), link_frame(&tail, events.len(), &root))
    };
    let mut cursor = Cursor::initial();
    let (oldest, oldest_tail) = make_frame(cursor.head_hash, 0, 3);
    let (newest, newest_tail) = make_frame(oldest_tail, 3, 22_003);
    let (fork, fork_tail) = make_frame(cursor.head_hash, 22_003, 22_004);
    cursor.tail_hash = newest_tail;
    cursor.length = 22_001;
    cursor.skip = 2;
    cursor.frame_count = 2;
    cursor.next_seq = 102;

    let point = Hash::from_bytes([14; 32]);
    let expected_links = [encode_link(&newest), encode_link(&oldest)];
    let expected_events = [newest.event_bytes().to_vec(), oldest.event_bytes().to_vec()];
    let mut batch = WriteBatch::default();
    consensus.frame_data_store.insert_batch(&mut batch, 100, oldest_tail, oldest).unwrap();
    consensus.frame_data_store.insert_batch(&mut batch, 100, fork_tail, fork).unwrap();
    consensus.frame_data_store.insert_batch(&mut batch, 101, newest_tail, newest).unwrap();
    consensus.active_frame_store.write().apply_changes(&mut batch, 100..100, &[oldest_tail, newest_tail]).unwrap();
    consensus.block_queue_store.insert_batch(&mut batch, point, cursor).unwrap();
    consensus.pruning_point_store.write().set_batch(&mut batch, point, 1).unwrap();
    consensus.db.write(batch).unwrap();

    // The point can move before its UTXO position catches up.
    assert!(matches!(
        consensus.stream_pruning_point_quhash(point, 0, 0, QuHashExportMode::Combined, &mut |_| panic!(), &mut |_| panic!()),
        Err(ConsensusError::UnexpectedPruningPoint)
    ));
    let mut batch = WriteBatch::default();
    consensus.pruning_meta_stores.write().set_utxoset_position(&mut batch, point).unwrap();
    consensus.db.write(batch).unwrap();

    let collect = |start, end, mode| {
        let mut bytes = Vec::new();
        consensus
            .stream_pruning_point_quhash(
                point,
                start,
                end,
                mode,
                &mut |metadata| {
                    assert_eq!(metadata, encode_metadata(&cursor));
                    Ok(())
                },
                &mut |chunk| {
                    assert!(!chunk.is_empty() && chunk.len() <= QUHASH_EXPORT_CHUNK_SIZE);
                    assert!(bytes.len().is_multiple_of(QUHASH_EXPORT_CHUNK_SIZE));
                    bytes.extend(chunk);
                    Ok(())
                },
            )
            .unwrap();
        bytes
    };
    assert_eq!(collect(0, 0, QuHashExportMode::Links), expected_links.concat());
    assert_eq!(collect(0, 2, QuHashExportMode::Events), expected_events.concat());
    let expected_combined = [expected_links[0].as_slice(), &expected_events[0], &expected_links[1], &expected_events[1]].concat();
    assert_eq!(collect(0, 0, QuHashExportMode::Combined), expected_combined);
    assert_eq!(collect(1, 0, QuHashExportMode::Combined), [expected_links[1].as_slice(), &expected_events[1]].concat());

    // A single frame spans multiple chunks. A slow peer must not keep pruning from advancing.
    let mut chunks = 0;
    let result = consensus.stream_pruning_point_quhash(point, 0, 1, QuHashExportMode::Combined, &mut |_| Ok(()), &mut |_| {
        chunks += 1;
        let _guard = consensus.pruning_lock.blocking_write();
        let mut batch = WriteBatch::default();
        consensus.pruning_point_store.write().set_batch(&mut batch, genesis, 2).unwrap();
        consensus.db.write(batch).unwrap();
        Ok(())
    });
    assert!(matches!(result, Err(ConsensusError::UnexpectedPruningPoint)));
    assert_eq!(chunks, 1);

    // Prune the old rows after metadata and before the first frame read.
    let mut batch = WriteBatch::default();
    consensus.pruning_point_store.write().set_batch(&mut batch, point, 3).unwrap();
    consensus.db.write(batch).unwrap();
    let result = consensus.stream_pruning_point_quhash(
        point,
        0,
        0,
        QuHashExportMode::Combined,
        &mut |_| {
            let _guard = consensus.pruning_lock.blocking_write();
            let mut batch = WriteBatch::default();
            consensus.pruning_point_store.write().set_batch(&mut batch, genesis, 4).unwrap();
            consensus.frame_data_store.prune_below(&mut batch, 102).unwrap();
            consensus.active_frame_store.write().prune_below(&mut batch, 102).unwrap();
            consensus.db.write(batch).unwrap();
            Ok(())
        },
        &mut |_| panic!("sent queue data for a stale pruning point"),
    );
    assert!(matches!(result, Err(ConsensusError::UnexpectedPruningPoint)));
}

#[test]
fn utxo_ranges_follow_native_keys_and_stop_on_pruning_point_change() {
    let config = ConfigBuilder::new(TESTNET14_PARAMS).build();
    let consensus = TestConsensus::new(&config);
    let point = config.genesis.hash;
    let prefix = |first_byte| {
        let mut bytes = [0; 32];
        bytes[0] = first_byte;
        Hash::from_bytes(bytes)
    };
    let mut adjacent = [0; 32];
    adjacent[31] = 1;
    let adjacent = Hash::from_bytes(adjacent);
    let last = Hash::from_bytes([0xff; 32]);
    let keys = [
        TransactionOutpoint::new(prefix(0), 256),
        TransactionOutpoint::new(prefix(0), 1),
        TransactionOutpoint::new(adjacent, 0),
        TransactionOutpoint::new(prefix(2), 0),
        TransactionOutpoint::new(prefix(254), 0),
        TransactionOutpoint::new(last, 0),
    ];
    let entry = UtxoEntry::new(1, ScriptPublicKey::default(), 0, false, None);
    let rows: Vec<_> = keys.iter().rev().map(|&key| (key, entry.clone())).collect();
    consensus.pruning_meta_stores.write().utxo_set.write_many(&rows).unwrap();

    let collect = |start, end| {
        let mut received = Vec::new();
        consensus
            .stream_pruning_point_utxo_range(point, start, end, &mut |rows| {
                for (outpoint, got_entry) in rows {
                    assert_eq!(got_entry, entry);
                    received.push(outpoint);
                }
                Ok(())
            })
            .unwrap();
        received
    };
    // Bounds can differ only in the last byte. All indices of a given transaction stay together.
    assert_eq!(collect(prefix(0), Some(adjacent)), keys[..2]);
    assert_eq!(collect(adjacent, Some(prefix(2))), keys[2..3]);
    assert_eq!(collect(prefix(2), Some(last)), keys[3..5]);
    assert_eq!(collect(last, None), keys[5..]);
    assert_eq!(collect(prefix(0), None), keys);
    assert!(collect(prefix(4), Some(prefix(254))).is_empty());
    for end in [prefix(2), prefix(1)] {
        assert!(consensus.stream_pruning_point_utxo_range(point, prefix(2), Some(end), &mut |_| panic!()).is_err());
    }

    let mut batch = WriteBatch::default();
    consensus.pruning_meta_stores.write().set_pruning_smt_stable_flag(&mut batch, false).unwrap();
    consensus.db.write(batch).unwrap();
    assert!(matches!(
        consensus.stream_pruning_point_utxo_range(point, prefix(0), None, &mut |_| panic!()),
        Err(ConsensusError::UnexpectedPruningPoint)
    ));
    let mut batch = WriteBatch::default();
    consensus.pruning_meta_stores.write().set_pruning_smt_stable_flag(&mut batch, true).unwrap();
    consensus.db.write(batch).unwrap();

    // Put the native key for output 0 at the end of a batch. Output 256 extends that key.
    let mut expected: Vec<_> = (0..UTXO_BATCH_SIZE.strict_sub(1))
        .map(|n| {
            let mut id = [0; 32];
            id[0] = 4;
            id[24..].copy_from_slice(&(n as u64).to_be_bytes());
            TransactionOutpoint::new(Hash::from_bytes(id), 0)
        })
        .collect();
    expected.extend([0, 256, 1].map(|index| TransactionOutpoint::new(prefix(5), index)));
    let rows: Vec<_> = expected.iter().map(|&key| (key, entry.clone())).collect();
    consensus.pruning_meta_stores.write().utxo_set.write_many(&rows).unwrap();
    assert_eq!(collect(prefix(4), Some(prefix(6))), expected);

    let mut batches = 0;
    let result = consensus.stream_pruning_point_utxo_range(point, prefix(4), Some(prefix(6)), &mut |batch_rows| {
        assert_eq!(batch_rows, rows[..UTXO_BATCH_SIZE]);
        batches += 1;
        let _guard = consensus.pruning_lock.blocking_write();
        let mut batch = WriteBatch::default();
        consensus.pruning_point_store.write().set_batch(&mut batch, Hash::from_bytes([14; 32]), 1).unwrap();
        consensus.db.write(batch).unwrap();
        consensus.pruning_meta_stores.write().utxo_set.clear().unwrap();
        Ok(())
    });
    assert!(matches!(result, Err(ConsensusError::UnexpectedPruningPoint)));
    assert_eq!(batches, 1);
}
