use crate::{consensus::test_consensus::TestConsensus, model::services::reachability::ReachabilityService};
use kaspa_consensus_core::{
    BlockHashSet,
    api::ConsensusApi,
    block::{Block, BlockTemplate, MutableBlock, TemplateBuildMode, TemplateTransactionSelector},
    blockhash,
    blockstatus::BlockStatus,
    coinbase::MinerData,
    config::{
        Config, ConfigBuilder,
        params::{MAINNET_PARAMS, Params, TESTNET14_PARAMS},
    },
    constants::BLOCK_VERSION,
    quhash::hash_utxo,
    tx::{ScriptPublicKey, ScriptVec, Transaction, TransactionOutpoint, UtxoEntry},
    utxo::utxo_collection::{UtxoCollection, UtxoCollectionExtensions},
};
use kaspa_database::prelude::StoreResultExt;
use kaspa_hashes::Hash;
use kaspa_quhash::{Cursor, Event, EventKind, Frame, Hash384, Queue, QueueReader, QueueUpdate, SpendSet};
use kaspa_quhash_store::{ActiveFrameStoreReader, BlockQueueStore, FrameDataStore, SpendSetStore};
use std::{collections::VecDeque, sync::Arc, thread::JoinHandle};

struct OnetimeTxSelector {
    txs: Option<Vec<Transaction>>,
}

impl OnetimeTxSelector {
    fn new(txs: Vec<Transaction>) -> Self {
        Self { txs: Some(txs) }
    }
}

impl TemplateTransactionSelector for OnetimeTxSelector {
    fn select_transactions(&mut self) -> Vec<Transaction> {
        self.txs.take().unwrap()
    }

    fn reject_selection(&mut self, _tx_id: kaspa_consensus_core::tx::TransactionId) {
        unimplemented!()
    }

    fn is_successful(&self) -> bool {
        true
    }
}

struct TestContext {
    consensus: TestConsensus,
    join_handles: Vec<JoinHandle<()>>,
    miner_data: MinerData,
    simulated_time: u64,
    current_templates: VecDeque<BlockTemplate>,
    current_tips: BlockHashSet,
}

impl Drop for TestContext {
    fn drop(&mut self) {
        self.consensus.shutdown(std::mem::take(&mut self.join_handles));
    }
}

impl TestContext {
    fn new(consensus: TestConsensus) -> Self {
        let join_handles = consensus.init();
        let genesis_hash = consensus.params().genesis.hash;
        let simulated_time = consensus.params().genesis.timestamp;
        Self {
            consensus,
            join_handles,
            miner_data: new_miner_data(),
            simulated_time,
            current_templates: Default::default(),
            current_tips: BlockHashSet::from_iter([genesis_hash]),
        }
    }

    pub fn build_block_template_row(&mut self, nonces: impl Iterator<Item = usize>) -> &mut Self {
        for nonce in nonces {
            self.simulated_time += self.consensus.params().target_time_per_block();
            self.current_templates.push_back(self.build_block_template(nonce as u64, self.simulated_time));
        }
        self
    }

    pub fn assert_row_parents(&mut self) -> &mut Self {
        for t in self.current_templates.iter() {
            assert_eq!(self.current_tips, BlockHashSet::from_iter(t.block.header.direct_parents().iter().copied()));
        }
        self
    }

    pub async fn validate_and_insert_row(&mut self) -> &mut Self {
        self.current_tips.clear();
        while let Some(t) = self.current_templates.pop_front() {
            self.current_tips.insert(t.block.header.hash);
            self.validate_and_insert_block(t.block.to_immutable()).await;
        }
        self
    }

    pub async fn build_and_insert_disqualified_chain(&mut self, mut parents: Vec<Hash>, len: usize) -> Hash {
        // The chain will be disqualified since build_block_with_parents builds utxo-invalid blocks
        for _ in 0..len {
            self.simulated_time += self.consensus.params().target_time_per_block();
            let b = self.build_block_with_parents(parents, 0, self.simulated_time);
            parents = vec![b.header.hash];
            self.validate_and_insert_block(b.to_immutable()).await;
        }
        parents[0]
    }

    pub fn build_block_template(&self, nonce: u64, timestamp: u64) -> BlockTemplate {
        let mut t = self
            .consensus
            .build_block_template(
                self.miner_data.clone(),
                Box::new(OnetimeTxSelector::new(Default::default())),
                TemplateBuildMode::Standard,
            )
            .unwrap();
        t.block.header.timestamp = timestamp;
        t.block.header.nonce = nonce;
        t.block.header.finalize();
        t
    }

    pub fn build_block_with_parents(&self, parents: Vec<Hash>, nonce: u64, timestamp: u64) -> MutableBlock {
        let mut b = self.consensus.build_block_with_parents_and_transactions(blockhash::NONE, parents, Default::default());
        // Reach UTXO validation even on networks using the PQ header version.
        b.header.version = self.consensus.params().block_version();
        b.header.timestamp = timestamp;
        b.header.nonce = nonce;
        b.header.finalize(); // This overrides the NONE hash we passed earlier with the actual hash
        b
    }

    pub async fn validate_and_insert_block(&mut self, block: Block) -> &mut Self {
        let status = self.consensus.validate_and_insert_block(block).virtual_state_task.await.unwrap();
        assert!(status.has_block_body());
        self
    }

    pub fn assert_tips(&mut self) -> &mut Self {
        assert_eq!(BlockHashSet::from_iter(self.consensus.get_tips().into_iter()), self.current_tips);
        self
    }

    pub fn assert_tips_num(&mut self, expected_num: usize) -> &mut Self {
        assert_eq!(BlockHashSet::from_iter(self.consensus.get_tips().into_iter()).len(), expected_num);
        self
    }

    pub fn assert_virtual_parents_subset(&mut self) -> &mut Self {
        assert!(self.consensus.get_virtual_parents().is_subset(&self.current_tips));
        self
    }

    pub fn assert_valid_utxo_tip(&mut self) -> &mut Self {
        // Assert that at least one body tip was resolved with valid UTXO
        assert!(self.consensus.body_tips().iter().copied().any(|h| self.consensus.block_status(h) == BlockStatus::StatusUTXOValid));
        self
    }
}

/// Run each DAG through both fixed modes and compare each QuHash header against
/// a separate replay of the selected chain. Check acceptance order separately since
/// MuHash is insensitive to transaction order and a creation and its spend cancel out.
///
/// The final MuHash and sequencing commitments come from upstream `master` at
/// `eb30fc43`, before QuHash development began. The QuHash pins come from
/// an independent FIFO replay of the net events. We matched each digest to
/// its outpoint in the UTXO diff and checked the replay against the original
/// commitments before including the bucket bits.
#[tokio::test]
async fn muhash_quhash_mergeset_commitments_and_acceptance_test() {
    // Each round adds five blocks, three on the selected chain, and 2 * width + 2 regular transactions.
    for (rounds, width, muhash, seq_commit, quhash) in [
        (
            1,
            2,
            "959aba52b97066c707dc1a593f36ff153fa7b1ccae0abd9a7d997fcb95c19cf8",
            "f52ef8f5f2172b4c76382d8e163d10853760f823f8e999898ce6e56e01427b3b",
            "06a468290d82a940080c8fca13506d13051ef293cfb4ed10d4d4f3d1b55e40c6",
        ),
        (
            16,
            7,
            "2a69b81a713a15b9e074a0ea09af04fef67422ec3403dc0c2266f524bbdd588d",
            "92d60a120a716d18f2a25f1be37fdd196750a111398bfd069b3c79fec24fc93c",
            "4610ce24d14f001347d73dcc5bb3adc266f3bfcdb724e99e528b65e6aa254266",
        ),
        (
            10,
            128,
            "d21d9bcc0f629b6cf88975eb3d818dd2ad52e660827d57374973ace22c8e91c9",
            "148620ca38e77fbf21666de7c04a86507647382d5d2675e2a99f46199b5cca6a",
            "c4b05b459e1405757100e10dcd8dd3235157620defb5cd8020b080811396e3e0",
        ),
    ] {
        // Compare every selected-chain block across worker counts. The final pins
        // also catch changes that affect both runs identically.
        let serial = run_muhash_quhash_dag(rounds, width, 1, false).await;
        let parallel = run_muhash_quhash_dag(rounds, width, 8, false).await;
        assert_eq!(serial, parallel, "{rounds} rounds, width {width}");
        let expected = (muhash.parse().unwrap(), seq_commit.parse().unwrap(), quhash.parse().unwrap());
        assert_eq!(serial.last(), Some(&expected), "{rounds} rounds, width {width}");

        for workers in [1, 8] {
            let activated = run_muhash_quhash_dag(rounds, width, workers, true).await;
            assert_eq!(activated.len(), serial.len());
            for ((header, _, replay), (_, _, expected)) in activated.iter().zip(&serial) {
                assert_eq!(header, expected);
                assert_eq!(replay, expected);
            }
        }
    }
}

/// Each round forks at the previous merge (initially genesis). A2 and B1 each spend
/// `width` independent outputs. B1 adds a conflicting spend and B2 spends an output of B1.
///
/// ```text
///       A1 -- A2
///      /        \
/// base          merge
///      \        /
///       B1 -- B2
/// ```
/// Returns (header UTXO commitment, sequencing commitment, QuHash replay) for each selected-chain block.
async fn run_muhash_quhash_dag(rounds: u64, width: usize, workers: usize, quhash: bool) -> Vec<(Hash, Hash, Hash)> {
    use super::utxo_validation::UtxoProcessingContext;
    use crate::model::stores::{ghostdag::GhostdagStoreReader, utxo_diffs::UtxoDiffsStoreReader};
    use kaspa_consensus_core::{
        config::params::DEVNET_PARAMS,
        constants::SOMPI_PER_KASPA,
        header::Header,
        subnets::SUBNETWORK_ID_NATIVE,
        tx::{TransactionInput, TransactionOutput},
        utxo::UtxoAccumulator,
    };
    use kaspa_muhash::MuHash;
    use kaspa_txscript::opcodes::codes::OpTrue;

    // Give both branches spendable outputs at genesis. Both modes and the
    // independent replay start from the same set in the same funding order.
    let script = ScriptPublicKey::from_vec(0, vec![OpTrue]);
    let funding = (100..100 + 2 * width as u64)
        .map(|id| (TransactionOutpoint::new(id.into(), 0), UtxoEntry::new(SOMPI_PER_KASPA, script.clone(), 0, false, None)))
        .collect::<Vec<_>>();
    let mut config = ConfigBuilder::new(DEVNET_PARAMS).skip_proof_of_work().build();
    config.perf.virtual_processor_num_threads = workers;
    if quhash {
        config.params.pq_activation = kaspa_consensus_core::config::params::ForkActivation::always();
        config.params.genesis.utxo_commitment = genesis_queue(&funding).cursor.commitment();
    } else {
        let mut genesis_multiset = MuHash::new();
        for (outpoint, entry) in &funding {
            genesis_multiset.add_utxo(outpoint, entry);
        }
        config.params.genesis.utxo_commitment = genesis_multiset.finalize();
    }
    config.params.genesis.hash = Header::from(&config.genesis).hash;
    let consensus = TestConsensus::new(&config);
    if quhash {
        seed_quhash_genesis(&consensus, &funding);
    } else {
        let mut imported = MuHash::new();
        consensus.append_imported_pruning_point_utxos(&funding, &mut imported);
        consensus.import_pruning_point_utxo_set(config.genesis.hash, imported).unwrap();
    }

    // Seed the queue in funding order, independent of the UTXO map's iteration order.
    let mut utxos: UtxoCollection = funding.iter().cloned().collect();
    let mut store = TestQueueStore::default();
    let seed = consensus.virtual_processor().thread_pool.install(|| genesis_queue(&funding));
    let mut cursor = store.commit(seed);
    let mut ctx = TestContext::new(consensus);

    let spend = |outpoint, amount| {
        Transaction::new(
            0,
            vec![TransactionInput::new(outpoint, vec![], 0, 0)],
            vec![TransactionOutput::new(amount, script.clone())],
            0,
            SUBNETWORK_ID_NATIVE,
            0,
            vec![],
        )
    };

    // Carry each surviving output forward as the next round's input.
    let advance = |outpoint: &mut TransactionOutpoint| {
        let tx = spend(*outpoint, SOMPI_PER_KASPA);
        *outpoint = TransactionOutpoint::new(tx.id(), 0);
        tx
    };
    let mut inputs = funding.iter().map(|(outpoint, _)| *outpoint).collect::<Vec<_>>();
    let mut base = config.genesis.hash;
    let mut commitments = Vec::new();
    for round in 0..rounds {
        // 1. Build competing branches with deterministic hashes to break the tie at the merge.
        let [b1, a1, b2, a2, merge] = [1, 2, 3, 4, 5].map(|i| Hash::from(5 * round + i));
        // A2 wins the equal-work tie. Its first spend invalidates B1's middle transaction.
        let conflict = spend(inputs[0], SOMPI_PER_KASPA - 1);
        let conflict_id = conflict.id();
        let mut a2_txs = vec![advance(&mut inputs[0])];
        let mut b1_txs = vec![advance(&mut inputs[1])];
        // B2 spends B1's first output within this mergeset.
        let consume = advance(&mut inputs[1]);
        for pair in inputs[2..].as_chunks_mut::<2>().0 {
            b1_txs.push(advance(&mut pair[0]));
            a2_txs.push(advance(&mut pair[1]));
        }
        b1_txs.insert(width / 2, conflict);
        let conflict_index = width / 2 + 1; // Include the coinbase at index 0.

        // 2. Submit each block through the normal consensus pipeline. The test helper
        // waits for virtual_state_task before building the next block.
        for (hash, parents, txs) in [
            (b1, vec![base], b1_txs),
            (a1, vec![base], vec![]),
            (b2, vec![b1], vec![consume]),
            (a2, vec![a1], a2_txs),
            (merge, vec![a2, b2], vec![]),
        ] {
            let miner = MinerData::new(script.clone(), vec![]);
            let mut block = ctx.consensus.build_utxo_valid_block_with_parents(hash, parents, miner, txs);
            // The sequencing commitment includes the selected parent's timestamp.
            ctx.simulated_time += config.target_time_per_block();
            block.header.timestamp = ctx.simulated_time;
            ctx.validate_and_insert_block(block.to_immutable()).await;
        }

        // 3. Check the stored acceptance order. The merge accepts A2 first, so it
        // must omit the conflicting B1 transaction while preserving its neighbors' indices.
        let consensus = &ctx.consensus;
        assert_eq!(consensus.block_status(merge), BlockStatus::StatusUTXOValid);
        // B2 accepted the conflicting spend on its own branch.
        let branch = consensus.get_block_acceptance_data(b2).unwrap();
        assert_eq!(branch[0].accepted_transactions[conflict_index].transaction_id, conflict_id);

        let acceptance = consensus.get_block_acceptance_data(merge).unwrap();
        let expected = [(a2, 0..width + 1), (b1, 1..width + 2), (b2, 1..2)];
        assert_eq!(acceptance.len(), expected.len());
        for (block, (hash, indices)) in acceptance.iter().zip(expected) {
            assert_eq!(block.block_hash, hash);
            let txs = consensus.get_block(hash).unwrap().transactions;
            let expected_txs = indices.filter(|&i| hash != b1 || i != conflict_index).map(|i| (i as u32, txs[i].id()));
            let actual_txs = block.accepted_transactions.iter().map(|tx| (tx.index_within_block, tx.transaction_id));
            assert_eq!(actual_txs.collect::<Vec<_>>(), expected_txs.collect::<Vec<_>>(), "round {round}, block {hash}");
        }

        // 4. Replay the selected chain with QuHash. A1 and A2 process only their
        // selected parent's coinbase. The merge processes A2, B1 and B2 in that order.
        let processor = consensus.virtual_processor();
        for block in [a1, a2, merge] {
            let header = consensus.get_header(block).unwrap();
            let mut utxo_ctx = UtxoProcessingContext::new(processor.ghostdag_store.get_data(block).unwrap().into());
            let queue = Queue::new(cursor, &store);
            let events = processor.calculate_quhash_events(&mut utxo_ctx, &utxos, header.daa_score);
            let update = processor.thread_pool.install(|| queue.apply(&events)).unwrap();

            // Advance the reference UTXO set using the node's stored diff, then
            // check the queue before carrying both states into the next block.
            let diff = processor.utxo_diffs_store.get(block).unwrap();
            assert_eq!(utxo_ctx.mergeset_diff, *diff);
            utxos.remove_collection(&diff.remove);
            utxos.add_collection(&diff.add);
            cursor = store.commit(update);
            store.assert_matches(cursor, &utxos);
            if quhash {
                assert_eq!(processor.block_queue_store.block_cursor(block).unwrap(), cursor);
            }
            commitments.push((header.utxo_commitment, header.accepted_id_merkle_root, cursor.commitment()));
            if block == merge {
                assert_quhash_mergeset(consensus, merge, header.daa_score);
            }
        }
        base = merge;
    }
    commitments
}

fn genesis_queue(funding: &[(TransactionOutpoint, UtxoEntry)]) -> QueueUpdate {
    QueueUpdate::seeded(funding.iter().map(|(outpoint, entry)| (outpoint.transaction_id, hash_utxo(outpoint, entry))))
}

fn seed_quhash_genesis(consensus: &TestConsensus, funding: &[(TransactionOutpoint, UtxoEntry)]) {
    crate::consensus::utxo_set_override::seed_quhash_genesis(consensus, funding, genesis_queue(funding));
}

#[test]
fn quhash_genesis_seeds_block_and_virtual_in_funding_order() {
    use crate::{
        consensus::storage::ConsensusStorage,
        model::stores::{
            utxo_set::{UtxoSetStore, UtxoSetStoreReader},
            virtual_state::{SeqCommit, UtxoCommitment, VirtualState, VirtualStateStore, VirtualStateStoreReader},
        },
    };
    use itertools::Itertools;
    use kaspa_consensus_core::{config::params::TESTNET14_PARAMS, header::Header};

    // Check the initial store layout independently of virtual processing.
    let funding = [0xfeu8, 1, 0x82].map(|id| {
        (
            TransactionOutpoint::new(Hash::from_bytes([id; 32]), 0),
            UtxoEntry::new(u64::from(id), ScriptPublicKey::default(), 0, false, None),
        )
    });
    for funding in [&funding[..0], &funding[..]] {
        let mut config = ConfigBuilder::new(TESTNET14_PARAMS).build();
        let mut commitment = UtxoCommitment::genesis(config.params.block_version());
        assert_eq!(commitment.hash(), config.genesis.utxo_commitment);
        let seed = genesis_queue(funding);
        if !funding.is_empty() {
            commitment = UtxoCommitment::QuHash(seed.cursor.commitment());
            config.params.genesis.utxo_commitment = commitment.hash();
            config.params.genesis.hash = Header::from(&config.genesis).hash;
        }
        let (_lifetime, db) = TestConsensus::create_temp_db();
        let storage = ConsensusStorage::new(db, Arc::new(config.clone()));
        let mut stores = storage.virtual_stores.write();
        let genesis = &config.genesis;
        let state = VirtualState::from_genesis(genesis, Default::default(), commitment, SeqCommit::default());
        storage.pruning_meta_stores.write().utxo_set.write_many(funding).unwrap();
        stores.utxo_set.write_many(funding).unwrap();
        storage.init_quhash_genesis(genesis.hash, seed.cursor, seed.frame);
        stores.state.set(Arc::new(state)).unwrap();

        let cursor = storage.block_queue_store.block_cursor(genesis.hash).unwrap();
        let state = stores.state.clone_with_new_cache().get().unwrap();
        assert!(matches!(state.utxo_commitment, UtxoCommitment::QuHash(hash) if hash == cursor.commitment()));
        assert_eq!(cursor.commitment(), genesis.utxo_commitment);
        if funding.is_empty() {
            assert!(storage.active_frame_store.read().active_tail(0).optional().unwrap().is_none());
        } else {
            let tail = storage.active_frame_store.read().active_tail(0).unwrap();
            let frame = storage.frame_data_store.frame(0, tail).unwrap();
            for ((outpoint, entry), event) in funding.iter().zip_eq(frame.events()) {
                assert_eq!(*event, Event::create(outpoint.transaction_id, hash_utxo(outpoint, entry)));
                assert_eq!(*stores.utxo_set.get(outpoint).unwrap(), *entry);
                assert_eq!(*storage.pruning_meta_stores.read().utxo_set.get(outpoint).unwrap(), *entry);
            }
        }
    }
}

#[derive(Default)]
struct TestQueueStore {
    frames: Vec<Arc<Frame>>,
    spends: SpendSet,
}

impl QueueReader for TestQueueStore {
    type Error = u64;

    fn frame(&self, seq: u64) -> Result<Arc<Frame>, Self::Error> {
        self.frames.get(seq as usize).cloned().ok_or(seq)
    }

    fn is_spent(&self, digest: &Hash384) -> Result<bool, Self::Error> {
        Ok(self.spends.contains(digest))
    }
}

impl TestQueueStore {
    fn commit(&mut self, update: QueueUpdate) -> Cursor {
        for digest in update.spends.removed {
            assert!(self.spends.remove(&digest));
        }
        for digest in update.spends.added {
            assert!(self.spends.insert(digest));
        }
        if let Some(frame) = update.frame {
            self.frames.push(Arc::new(frame));
        }
        assert_eq!(update.cursor.next_seq, self.frames.len() as u64);
        update.cursor
    }

    // Reconstruct the live set and spend markers from the active suffix alone.
    fn assert_matches(&self, cursor: Cursor, utxos: &UtxoCollection) {
        let mut live = std::collections::HashSet::new();
        let mut spends = SpendSet::new();
        let frames = &self.frames[cursor.first_seq() as usize..];
        assert_eq!(cursor.length + cursor.skip, frames.iter().map(|frame| frame.events().len() as u64).sum::<u64>());
        let events = frames.iter().flat_map(|frame| frame.events()).skip(cursor.skip as usize);
        for &event in events {
            let digest = event.digest();
            match event.kind() {
                EventKind::Create => assert!(live.insert(digest)),
                EventKind::Spend if live.remove(&digest) => assert!(spends.insert(digest)),
                EventKind::Spend => {} // Its creation has already left the queue.
            }
        }
        assert_eq!(spends, self.spends);
        assert_eq!(live, utxos.iter().map(|(outpoint, entry)| hash_utxo(outpoint, entry)).collect());
    }
}

// Check the raw event order before net_events removes the B1/B2 creation and spend.
fn assert_quhash_mergeset(consensus: &TestConsensus, merge: Hash, daa_score: u64) {
    use super::utxo_validation::UtxoProcessingContext;
    use crate::model::stores::{ghostdag::GhostdagStoreReader, utxo_diffs::UtxoDiffsStoreReader};
    use kaspa_consensus_core::{
        quhash::{HashedEvent, net_events},
        utxo::UtxoAccumulator,
    };

    let processor = consensus.virtual_processor();
    let diff = processor.utxo_diffs_store.get(merge).unwrap();
    let mut ctx = UtxoProcessingContext::new(processor.ghostdag_store.get_data(merge).unwrap().into());
    let mut events = Vec::<HashedEvent>::new();
    // Every selected-parent input queried in this DAG is spent by the mergeset.
    // B2's input comes from B1 via the in-progress mergeset diff.
    processor.calculate_utxo_state(&mut ctx, &mut events, &diff.remove, daa_score);
    assert_eq!(ctx.mergeset_diff, *diff);

    // Replay the pinned acceptance order sequentially, including A2's coinbase and excluding B1's conflict.
    let mut expected = Vec::<HashedEvent>::new();
    for tx in processor.get_populated_transactions_by_accepting_block(None, merge).unwrap() {
        expected.add_transaction(&tx.as_verifiable(), daa_score);
    }
    assert_eq!(events, expected);
    // Only the creation in B1 and its spend in B2 cancel.
    assert_eq!(net_events(events, &ctx.mergeset_diff).len(), expected.len() - 2);
}

#[tokio::test]
async fn populated_transactions_by_acceptance_multi_id_test() {
    use kaspa_consensus_core::{
        api::args::TransactionValidationArgs,
        config::params::DEVNET_PARAMS,
        constants::SOMPI_PER_KASPA,
        errors::consensus::ConsensusError,
        header::Header,
        subnets::SUBNETWORK_ID_NATIVE,
        tx::{
            MutableTransaction, TransactionInput, TransactionOutpoint, TransactionOutput, TransactionQueryResult, TransactionType,
            UtxoEntry,
        },
        utxo::{
            UtxoAccumulator,
            utxo_inquirer::{UtxoInquirerError, UtxoInquirerFindTxsFromAcceptanceDataError},
        },
    };
    use kaspa_muhash::MuHash;
    use kaspa_txscript::opcodes::codes::OpTrue;

    let script = ScriptPublicKey::from_vec(0, vec![OpTrue]);
    let funding = (0..5)
        .map(|i| (TransactionOutpoint::new((100 + i).into(), 0), UtxoEntry::new(SOMPI_PER_KASPA + i, script.clone(), 0, false, None)))
        .collect::<Vec<_>>();
    let mut genesis_multiset = MuHash::new();
    for (outpoint, entry) in &funding {
        genesis_multiset.add_utxo(outpoint, entry);
    }
    let genesis_utxo_commitment = genesis_multiset.finalize();
    let config = ConfigBuilder::new(DEVNET_PARAMS)
        .skip_proof_of_work()
        .edit_consensus_params(|p| {
            p.genesis.utxo_commitment = genesis_utxo_commitment;
            p.genesis.hash = Header::from(&p.genesis).hash;
        })
        .build();
    let consensus = TestConsensus::new(&config);
    let mut imported_multiset = MuHash::new();
    consensus.append_imported_pruning_point_utxos(&funding, &mut imported_multiset);
    consensus.import_pruning_point_utxo_set(config.genesis.hash, imported_multiset).unwrap();
    let ctx = TestContext::new(consensus);
    let consensus = &ctx.consensus;

    let transactions = funding
        .iter()
        .map(|(outpoint, entry)| {
            let tx = Transaction::new(
                0,
                vec![TransactionInput::new(*outpoint, vec![], 0, 0)],
                vec![TransactionOutput::new(entry.amount - 5000, script.clone())],
                0,
                SUBNETWORK_ID_NATIVE,
                0,
                vec![],
            );
            let mut tx = MutableTransaction::from_tx(tx);
            consensus.validate_mempool_transaction(&mut tx, &TransactionValidationArgs::default()).unwrap();
            tx.tx.as_ref().clone()
        })
        .collect::<Vec<_>>();

    // One accepting block merges transactions from two parallel blocks.
    let left: Hash = 1.into();
    let right: Hash = 2.into();
    let accepting: Hash = 3.into();
    for (hash, parents, txs) in [
        (left, vec![config.genesis.hash], transactions[..3].to_vec()),
        (right, vec![config.genesis.hash], vec![transactions[3].clone()]),
        (accepting, vec![left, right], vec![transactions[4].clone()]),
    ] {
        assert_eq!(consensus.add_utxo_valid_block_with_parents(hash, parents, txs).await.unwrap(), BlockStatus::StatusUTXOValid);
    }
    let accepting_daa_score = consensus.get_header(accepting).unwrap().daa_score;

    // Exercise cross-block queries, gaps within a block, and the singleton path.
    for indices in [vec![3, 2, 0], vec![2, 0], vec![0]] {
        let ids = indices.iter().map(|&i| transactions[i].id()).collect::<Vec<_>>();
        for result in [
            consensus.get_transactions_by_accepting_block(accepting, Some(ids.clone()), TransactionType::SignableTransaction),
            consensus.get_transactions_by_accepting_daa_score(accepting_daa_score, Some(ids), TransactionType::SignableTransaction),
        ] {
            let TransactionQueryResult::SignableTransaction(txs) = result.unwrap() else {
                panic!("expected populated transactions");
            };
            assert_eq!(txs.len(), indices.len());
            for (tx, &i) in txs.iter().zip(&indices) {
                assert_eq!(tx.tx, transactions[i]);
                assert_eq!(tx.entries, vec![Some(funding[i].1.clone())]);
            }
        }
    }

    for indices in [vec![3, 3], vec![3, 2, 3]] {
        let ids = indices.iter().map(|&i| transactions[i].id()).collect::<Vec<_>>();
        for result in [
            consensus.get_transactions_by_accepting_block(accepting, Some(ids.clone()), TransactionType::SignableTransaction),
            consensus.get_transactions_by_accepting_daa_score(accepting_daa_score, Some(ids), TransactionType::SignableTransaction),
        ] {
            assert!(matches!(
                result,
                Err(ConsensusError::UtxoInquirerError(UtxoInquirerError::UtxoInquirerFindTxsFromAcceptanceDataError(
                    UtxoInquirerFindTxsFromAcceptanceDataError::DuplicateTransactionId(id)
                ))) if id == transactions[3].id()
            ));
        }
    }

    // A transaction included in the accepting block itself is not accepted by that block.
    let missing_ids = vec![transactions[4].id(), 999.into()];
    let query_ids = vec![transactions[0].id(), missing_ids[0], transactions[3].id(), missing_ids[1]];
    match consensus.get_transactions_by_accepting_block(accepting, Some(query_ids), TransactionType::SignableTransaction) {
        Err(ConsensusError::UtxoInquirerError(UtxoInquirerError::MissingQueriedTransactions(ids))) => assert_eq!(ids, missing_ids),
        result => panic!("expected missing transaction IDs, got {result:?}"),
    }
    assert!(matches!(
        consensus.get_transactions_by_accepting_block(accepting, Some(vec![]), TransactionType::SignableTransaction),
        Err(ConsensusError::UtxoInquirerError(UtxoInquirerError::UtxoInquirerFindTxsFromAcceptanceDataError(
            UtxoInquirerFindTxsFromAcceptanceDataError::TxIdsFilterIsEmptyError
        )))
    ));
}

#[tokio::test]
async fn template_mining_sanity_test() {
    let config = ConfigBuilder::new(MAINNET_PARAMS).skip_proof_of_work().build();
    let mut ctx = TestContext::new(TestConsensus::new(&config));
    let rounds = 10;
    let width = 3;
    for _ in 0..rounds {
        ctx.build_block_template_row(0..width)
            .assert_row_parents()
            .validate_and_insert_row()
            .await
            .assert_tips()
            .assert_virtual_parents_subset()
            .assert_valid_utxo_tip();
    }
}

#[test]
#[should_panic(expected = "missing QuHash spend set column family")]
fn tn14_rejects_external_db_without_spend_set() {
    use kaspa_consensus_core::config::params::TESTNET14_PARAMS;
    use kaspa_database::{create_temp_db, prelude::ConnBuilder};

    let (_lifetime, db) = create_temp_db!(ConnBuilder::default().with_files_limit(10));
    TestConsensus::with_db(db, &ConfigBuilder::new(TESTNET14_PARAMS).build(), async_channel::unbounded().0);
}

#[test]
#[should_panic(expected = "missing QuHash sink cursor")]
fn quhash_restart_requires_the_sink_cursor() {
    let config = ConfigBuilder::new(TESTNET14_PARAMS).build();
    let (_lifetime, db) = TestConsensus::create_temp_db();
    let consensus = TestConsensus::with_db(db.clone(), &config, async_channel::unbounded().0);
    let mut batch = rocksdb::WriteBatch::default();
    consensus.storage.block_queue_store.delete_batch(&mut batch, config.genesis.hash).unwrap();
    db.write(batch).unwrap();
    drop(consensus);

    let config = config.to_builder().skip_adding_genesis().build();
    TestConsensus::with_db(db, &config, async_channel::unbounded().0);
}

#[test]
#[should_panic(expected = "QuHash sink cursor does not match its header")]
fn quhash_restart_checks_the_sink_commitment() {
    let config = ConfigBuilder::new(TESTNET14_PARAMS).build();
    let (_lifetime, db) = TestConsensus::create_temp_db();
    let consensus = TestConsensus::with_db(db.clone(), &config, async_channel::unbounded().0);
    // Replace the cursor with a valid queue for a different genesis.
    let seed =
        genesis_queue(&[(TransactionOutpoint::new(1.into(), 0), UtxoEntry::new(1, ScriptPublicKey::default(), 0, false, None))]);
    consensus.storage.init_quhash_genesis(config.genesis.hash, seed.cursor, seed.frame);
    drop(consensus);

    let config = config.to_builder().skip_adding_genesis().build();
    TestConsensus::with_db(db, &config, async_channel::unbounded().0);
}

#[tokio::test]
async fn quhash_restarts_and_retries_pruning_point_virtual_installation() {
    use crate::model::stores::{
        pruning::PruningStoreReader,
        virtual_state::{UtxoCommitment, VirtualStateStoreReader},
    };
    use kaspa_consensus_core::errors::{consensus::ConsensusError, pruning::PruningImportError};
    use kaspa_quhash::wire::{encode_link, encode_metadata};

    let config = ConfigBuilder::new(TESTNET14_PARAMS).skip_proof_of_work().build();
    let (_lifetime, db) = TestConsensus::create_temp_db();
    let mut ctx = TestContext::new(TestConsensus::with_db(db.clone(), &config, async_channel::unbounded().0));
    for _ in 0..3 {
        ctx.build_block_template_row(0..1).validate_and_insert_row().await.assert_valid_utxo_tip();
    }

    // The pruning-point header commits to these UTXOs, before applying its own coinbase.
    let pruning_utxos = ctx.consensus.get_virtual_utxos(None, 100, false);
    assert!(!pruning_utxos.is_empty());
    ctx.build_block_template_row(0..1).validate_and_insert_row().await.assert_valid_utxo_tip();
    let pruning_point = ctx.consensus.get_sink();
    let expected_utxos = ctx.consensus.get_virtual_utxos(None, 100, false);
    assert_ne!(pruning_utxos, expected_utxos);
    let expected_state = ctx.consensus.virtual_stores.read().state.get().unwrap();
    let cursor = ctx.consensus.block_queue_store.block_cursor(pruning_point).unwrap();
    let tail = ctx.consensus.active_frame_store.read().active_tail(cursor.next_seq - 1).unwrap();

    let advance_from_genesis = || {
        ctx.consensus.intrusive_pruning_point_store_writes(
            config.genesis.hash,
            pruning_point,
            pruning_point,
            VecDeque::from([pruning_point]),
        )
    };
    // A target that virtual already processed no longer needs pruning catch-up.
    assert!(matches!(advance_from_genesis(), Err(ConsensusError::PruningPointAlreadyUtxoValid)));
    assert_eq!(ctx.consensus.pruning_point_store.read().pruning_point().unwrap(), config.genesis.hash);
    assert_eq!(ctx.consensus.block_queue_store.block_cursor(pruning_point).unwrap(), cursor);

    // Simulate the same target before virtual has validated its body.
    let mut batch = rocksdb::WriteBatch::default();
    ctx.consensus.statuses_store.write().set_batch(&mut batch, pruning_point, BlockStatus::StatusUTXOPendingVerification).unwrap();
    ctx.consensus.block_queue_store.delete_batch(&mut batch, pruning_point).unwrap();
    db.write(batch).unwrap();
    advance_from_genesis().unwrap();
    // A second writer validated the same path before the first committed.
    assert!(matches!(advance_from_genesis(), Err(ConsensusError::UnexpectedPruningPoint)));
    assert_eq!(ctx.consensus.pruning_point_store.read().pruning_point_index().unwrap(), 1);
    drop(ctx);

    let config = config.to_builder().skip_adding_genesis().build();
    let reopen = || TestConsensus::with_db(db.clone(), &config, async_channel::unbounded().0);
    let consensus = reopen();
    assert!(!consensus.is_pruning_smt_stable());
    assert!(!consensus.is_pruning_utxoset_stable());
    let placeholder = consensus.virtual_stores.read().state.get().unwrap();
    assert_eq!(placeholder.parents, [pruning_point]);
    assert_eq!(consensus.get_sink(), pruning_point);
    assert!(matches!(placeholder.utxo_commitment, UtxoCommitment::QuHash(hash) if hash == Hash::default()));
    assert!(consensus.block_queue_store.block_cursor(pruning_point).optional().unwrap().is_none());
    assert!(matches!(
        consensus.virtual_processor().import_quhash_pruning_point(pruning_point),
        Err(PruningImportError::InvalidQuHash(_))
    ));

    // Reuse the retained frames to serve the exact opening of P. The SMT from
    // the uninterrupted run is already in place.
    consensus.set_pruning_smt_stable_flag(true);
    let mut bytes = vec![];
    for seq in (cursor.first_seq()..cursor.next_seq).rev() {
        let hash = consensus.active_frame_store.read().active_tail(seq).unwrap();
        let frame = consensus.frame_data_store.frame(seq, hash).unwrap();
        bytes.extend_from_slice(&encode_link(&frame));
        bytes.extend_from_slice(frame.event_bytes());
    }
    let mut import = consensus.open_quhash_import(pruning_point).unwrap();
    assert!(consensus.open_quhash_import(pruning_point).is_err());
    import.begin_queue(&encode_metadata(&cursor)).unwrap();
    import.append_queue(&bytes).unwrap();
    assert_eq!(import.begin_utxo_range(), Some(0..128));
    import.append_utxos(&pruning_utxos).unwrap();
    import.end_utxo_range().unwrap();
    drop(import);

    // Simulate interruption between installation and the index reset.
    let imported = Cursor { next_seq: cursor.frame_count, ..cursor };
    let mut batch = rocksdb::WriteBatch::default();
    consensus.block_queue_store.insert_batch(&mut batch, pruning_point, imported).unwrap();
    db.write(batch).unwrap();

    consensus.virtual_processor().import_quhash_pruning_point(pruning_point).unwrap();
    assert!(!consensus.is_pruning_utxoset_stable());
    drop(consensus);

    // A crash after installation but before publication must allow the same state to be installed again.
    let consensus = reopen();
    assert!(consensus.is_pruning_smt_stable());
    assert!(!consensus.is_pruning_utxoset_stable());
    let mut import = consensus.open_quhash_import(pruning_point).unwrap();
    assert_eq!(import.queue_start(), None);
    assert_eq!(import.begin_utxo_range(), None);
    let reset = std::cell::Cell::new(false);
    import
        .finish(&|| {
            assert!(!consensus.is_pruning_utxoset_stable());
            assert_eq!(consensus.get_virtual_utxos(None, 100, false), expected_utxos);
            reset.set(true);
        })
        .unwrap();
    assert!(reset.get());
    assert!(consensus.is_pruning_utxoset_stable());
    let installed_state = consensus.virtual_stores.read().state.get().unwrap();
    assert_eq!(installed_state.utxo_commitment.hash(), expected_state.utxo_commitment.hash());
    assert_eq!(installed_state.seq_commit, expected_state.seq_commit);
    assert_eq!(consensus.get_virtual_utxos(None, 100, false), expected_utxos);
    assert_eq!(consensus.block_status(pruning_point), BlockStatus::StatusUTXOValid);
    assert_eq!(consensus.pruning_meta_stores.read().utxoset_position().unwrap(), pruning_point);
    assert_eq!(consensus.active_frame_store.read().active_tail(imported.next_seq - 1).unwrap(), tail);

    drop(consensus);
    let consensus = reopen();
    assert!(consensus.is_pruning_utxoset_stable());
    assert_eq!(consensus.pruning_point_store.read().pruning_point().unwrap(), pruning_point);
    assert_eq!(consensus.get_virtual_utxos(None, 100, false), expected_utxos);
}

#[cfg(feature = "devnet-prealloc")]
#[tokio::test]
async fn quhash_preallocated_genesis() {
    use crate::consensus::utxo_set_override::{set_genesis_utxo_commitment_from_config, set_initial_utxo_set};
    use kaspa_consensus_core::{
        config::params::{DEVNET_PARAMS, ForkActivation},
        constants::SOMPI_PER_KASPA,
        subnets::SUBNETWORK_ID_NATIVE,
        tx::{TransactionInput, TransactionOutput},
    };
    use kaspa_txscript::opcodes::codes::OpTrue;

    let script = ScriptPublicKey::from_vec(0, vec![OpTrue]);
    let funding = (0u64..8)
        .map(|i| {
            let outpoint = TransactionOutpoint::new((100 + i / 2).into(), (i % 2) as u32);
            (outpoint, UtxoEntry::new(SOMPI_PER_KASPA, script.clone(), 0, false, None))
        })
        .collect::<Vec<_>>();
    // Compare both insertion orders with Queue::apply in canonical outpoint order.
    let expected = genesis_queue(&funding).cursor;
    let mut config = ConfigBuilder::new(DEVNET_PARAMS)
        .skip_proof_of_work()
        .edit_consensus_params(|p| p.pq_activation = ForkActivation::always())
        .build();
    config.initial_utxo_set = Arc::new(funding.iter().cloned().collect());
    set_genesis_utxo_commitment_from_config(&mut config);
    let genesis = config.genesis.hash;
    assert_eq!(config.genesis.utxo_commitment, expected.commitment());
    config.initial_utxo_set = Arc::new(funding.iter().rev().cloned().collect());
    set_genesis_utxo_commitment_from_config(&mut config);
    assert_eq!(config.genesis.hash, genesis);

    let (_lifetime, db) = TestConsensus::create_temp_db();
    let consensus = TestConsensus::with_db(db.clone(), &config, async_channel::unbounded().0);
    assert_eq!(consensus.block_queue_store.block_cursor(genesis).unwrap(), Cursor::initial());
    set_initial_utxo_set(&config.initial_utxo_set, Arc::clone(&consensus), genesis);
    let mut ctx = TestContext::new(consensus);
    let processor = ctx.consensus.virtual_processor().clone();
    assert_eq!(ctx.consensus.get_pruning_point_utxos(genesis, None, 10, false).unwrap(), funding);
    assert_eq!(ctx.consensus.get_virtual_utxos(None, 10, false), funding);
    assert_eq!(processor.block_queue_store.block_cursor(genesis).unwrap(), expected);
    assert_eq!(processor.active_frame_store.read().active_tail(0).unwrap(), expected.tail_hash);

    // Spend the last creation. Six inspections leave it in the genesis frame.
    let (outpoint, entry) = &funding[7];
    let spend = Transaction::new(
        0,
        vec![TransactionInput::new(*outpoint, vec![], 0, 0)],
        vec![TransactionOutput::new(SOMPI_PER_KASPA, script)],
        0,
        SUBNETWORK_ID_NATIVE,
        0,
        vec![],
    );
    let template = ctx
        .consensus
        .build_block_template(ctx.miner_data.clone(), Box::new(OnetimeTxSelector::new(vec![spend])), TemplateBuildMode::Standard)
        .unwrap();
    assert_eq!(template.block.header.utxo_commitment, expected.commitment());
    ctx.simulated_time = template.block.header.timestamp;
    ctx.validate_and_insert_block(template.block.to_immutable()).await;
    ctx.build_block_template_row(0..1).validate_and_insert_row().await.assert_valid_utxo_tip();
    let marker = hash_utxo(outpoint, entry);
    assert!(processor.virtual_stores.read().spend_set.is_spent(&marker).unwrap());

    // Reopen the stores without replaying the factory's one-time funding hook.
    drop(processor);
    drop(ctx);
    let reopened = TestConsensus::with_db(db, &config.to_builder().skip_adding_genesis().build(), async_channel::unbounded().0);
    assert!(reopened.virtual_stores.read().spend_set.is_spent(&marker).unwrap());
}

#[tokio::test]
async fn tn14_templates_and_validation_use_only_quhash() {
    use crate::model::stores::{
        utxo_multisets::UtxoMultisetsStoreReader,
        virtual_state::{UtxoCommitment, VirtualStateStoreReader},
    };
    use kaspa_consensus_core::{config::params::TESTNET14_PARAMS, constants::BLOCK_VERSION_PQ};

    let config = ConfigBuilder::new(TESTNET14_PARAMS).skip_proof_of_work().build();
    let mut ctx = TestContext::new(TestConsensus::new(&config));
    let processor = ctx.consensus.virtual_processor().clone();
    let virtual_root = || {
        let state = processor.virtual_stores.read().state.get().unwrap();
        let UtxoCommitment::QuHash(hash) = state.utxo_commitment else { panic!("expected a QuHash virtual state") };
        hash
    };
    let mut sink = config.genesis.hash;
    assert_eq!(virtual_root(), Cursor::initial().commitment());
    assert_eq!(processor.block_queue_store.block_cursor(sink).unwrap(), Cursor::initial());
    assert!(processor.utxo_multisets_store.get(sink).optional().unwrap().is_none());

    // Each new block commits to the previous virtual state. Its own coinbase
    // only enters the queue in the next transition.
    for _ in 0..10 {
        let expected = virtual_root();
        ctx.build_block_template_row(0..1);
        let header = &ctx.current_templates[0].block.header;
        assert_eq!(header.version, BLOCK_VERSION_PQ);
        assert_eq!(header.utxo_commitment, expected);
        sink = header.hash;
        ctx.validate_and_insert_row().await.assert_valid_utxo_tip();
        assert_eq!(ctx.consensus.get_sink(), sink);
        assert_eq!(processor.block_queue_store.block_cursor(sink).unwrap().commitment(), expected);
        assert!(processor.utxo_multisets_store.get(sink).optional().unwrap().is_none());
    }

    // A bad commitment must not publish a block cursor or advance the active queue.
    let before = virtual_root();
    let cursor = processor.block_queue_store.block_cursor(sink).unwrap();
    assert!(cursor.length > 0);
    let mut bad = ctx.build_block_template(0, ctx.simulated_time + config.target_time_per_block()).block;
    bad.header.utxo_commitment = Hash::from(42u64);
    bad.header.finalize();
    let hash = bad.header.hash;
    ctx.validate_and_insert_block(bad.to_immutable()).await;
    assert_eq!(ctx.consensus.block_status(hash), BlockStatus::StatusDisqualifiedFromChain);
    assert_eq!(ctx.consensus.get_sink(), sink);
    assert_eq!(virtual_root(), before);
    assert!(processor.block_queue_store.block_cursor(hash).optional().unwrap().is_none());
    assert_eq!(processor.block_queue_store.block_cursor(sink).unwrap(), cursor);
    let active_frames = processor.active_frame_store.read();
    assert_eq!(active_frames.active_tail(cursor.next_seq - 1).unwrap(), cursor.tail_hash);
    assert!(active_frames.active_tail(cursor.next_seq).optional().unwrap().is_none());
}

#[tokio::test]
async fn quhash_pruning_follows_the_retention_root() {
    use crate::{
        consensus::factory::configure_consensus_db,
        model::stores::pruning::{DbPruningStore, PruningStoreReader},
    };
    use kaspa_consensus_core::{
        constants::SOMPI_PER_KASPA,
        header::Header,
        subnets::SUBNETWORK_ID_NATIVE,
        tx::{TransactionInput, TransactionOutput},
    };
    use kaspa_database::{prelude::ConnBuilder, utils::get_kaspa_tempdir};
    use kaspa_txscript::opcodes::codes::OpTrue;
    use std::time::Duration;

    let mut config = ConfigBuilder::new(TESTNET14_PARAMS)
        .enable_sanity_checks()
        .skip_proof_of_work()
        .edit_consensus_params(|p| {
            p.finality_depth = 4;
            p.pruning_depth = 32;
            p.ghostdag_k = 2;
            p.merge_depth = 3;
            p.mergeset_size_limit = 2;
        })
        .build();
    // Sample every four blocks. Retaining 34 block intervals keeps one sample behind the pruning point.
    config.retention_period_days = Some(34.0 * config.target_time_per_block() as f64 / 86_400_000.0);
    let script = ScriptPublicKey::from_vec(0, vec![OpTrue]);
    let funding = (100u64..108)
        .map(|id| (TransactionOutpoint::new(id.into(), 0), UtxoEntry::new(SOMPI_PER_KASPA, script.clone(), 0, false, None)))
        .collect::<Vec<_>>();
    config.params.genesis.utxo_commitment = genesis_queue(&funding).cursor.commitment();
    config.params.genesis.hash = Header::from(&config.genesis).hash;
    let dir = get_kaspa_tempdir();
    let open = |is_new| {
        let builder = ConnBuilder::default().with_db_path(dir.path().to_owned()).with_files_limit(32);
        configure_consensus_db(builder, is_new).build().unwrap()
    };
    let start = |consensus: TestConsensus| {
        seed_quhash_genesis(&consensus, &funding);
        TestContext::new(consensus)
    };
    let mut ctx = start(TestConsensus::with_db(open(true), &config, async_channel::unbounded().0));
    let mut archive = start(TestConsensus::new(&config.to_builder().set_archival().build()));
    let mut processor = ctx.consensus.virtual_processor().clone();
    let restart = |ctx: TestContext, interrupted: bool| {
        drop(ctx);
        let db = open(false);
        if interrupted {
            // Simulate a crash after deleting the old frames but before publishing the checkpoint.
            let mut batch = rocksdb::WriteBatch::default();
            DbPruningStore::new(db.clone()).set_retention_checkpoint(&mut batch, 4.into()).unwrap();
            db.write(batch).unwrap();
        }
        let config = config.to_builder().skip_adding_genesis().build();
        TestContext::new(TestConsensus::with_db(db, &config, async_channel::unbounded().0))
    };
    let genesis_tail = processor.active_frame_store.read().active_tail(0).unwrap();
    let spend = |i: usize| {
        Transaction::new(
            0,
            vec![TransactionInput::new(funding[i].0, vec![], 0, 0)],
            vec![TransactionOutput::new(SOMPI_PER_KASPA, script.clone())],
            0,
            SUBNETWORK_ID_NATIVE,
            0,
            vec![],
        )
    };

    // Virtual resolution returns before the pruning worker finishes. Wait for its checkpoint.
    async fn wait_for_pruning(ctx: &TestContext, pp: u64, root: u64) {
        let store = &ctx.consensus.virtual_processor().pruning_point_store;
        tokio::time::timeout(Duration::from_secs(10), async {
            while store.read().retention_checkpoint().unwrap() != root.into() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("pruning did not reach the expected retention root");
        assert_eq!(ctx.consensus.pruning_point(), pp.into());
    }

    // Both nodes see the same blocks. After block 44 the chain forks into
    // 45 -> 46 (with a spend) and 47 -> 48 -> 49 (without it).
    let marker = hash_utxo(&funding[5].0, &funding[5].1);
    for id in 1u64..=49 {
        let parent = match id {
            1 => config.genesis.hash,
            47 => 44.into(),
            _ => (id - 1).into(),
        };
        let txs = match id {
            1 => vec![spend(7)],
            5 => vec![spend(5)],
            45 => vec![spend(2)],
            _ => vec![],
        };
        let mut block = ctx.consensus.build_utxo_valid_block_with_parents(id.into(), vec![parent], ctx.miner_data.clone(), txs);
        block.header.timestamp = config.genesis.timestamp + id * config.target_time_per_block();
        let block = block.to_immutable();
        ctx.validate_and_insert_block(block.clone()).await;
        archive.validate_and_insert_block(block).await;

        match id {
            40 => {
                // PP 8 has consumed frame 0. Root 4 still needs its last two events.
                wait_for_pruning(&ctx, 8, 4).await;
                let root = processor.block_queue_store.block_cursor(4.into()).unwrap();
                assert_eq!((root.first_seq(), root.skip), (0, 6));
                assert_eq!(processor.block_queue_store.block_cursor(8.into()).unwrap().first_seq(), 1);
                assert_eq!(processor.active_frame_store.read().active_tail(0).unwrap(), genesis_tail);
                assert!(processor.frame_data_store.frame(0, genesis_tail).is_ok());
            }
            44 => {
                // Root 8 has moved into frame 1. Only frame 0 is now reclaimable.
                wait_for_pruning(&ctx, 12, 8).await;
                let stores = processor.virtual_stores.read();
                let active_frames = processor.active_frame_store.read();
                assert!(processor.block_queue_store.block_cursor(4.into()).optional().unwrap().is_none());
                assert!(active_frames.active_tail(0).optional().unwrap().is_none());
                assert!(processor.frame_data_store.frame(0, genesis_tail).optional().unwrap().is_none());
                let root = processor.block_queue_store.block_cursor(8.into()).unwrap();
                assert!(root.skip > 0);
                let tail = active_frames.active_tail(1).unwrap();
                assert_eq!(processor.frame_data_store.frame(1, tail).unwrap().prev_tail(), root.head_hash);
                assert!(stores.spend_set.is_spent(&marker).unwrap());
                drop(active_frames);
                drop(stores);
                drop(processor);
                ctx = restart(ctx, true);
                processor = ctx.consensus.virtual_processor().clone();
            }
            45 => wait_for_pruning(&ctx, 12, 8).await,
            // Scanning the retained head consumes the marker. Detaching restores it.
            46 => assert!(!processor.virtual_stores.read().spend_set.is_spent(&marker).unwrap()),
            49 => assert!(processor.virtual_stores.read().spend_set.is_spent(&marker).unwrap()),
            _ => {}
        }
    }

    assert_eq!(ctx.consensus.get_sink(), 49.into());
    assert_eq!(archive.consensus.get_sink(), 49.into());
    assert!(archive.consensus.virtual_processor().frame_data_store.frame(0, genesis_tail).is_ok());
    let time = config.genesis.timestamp + 50 * config.target_time_per_block();
    let expected = archive.build_block_template(0, time).block.header.utxo_commitment;
    assert_eq!(ctx.build_block_template(0, time).block.header.utxo_commitment, expected);

    // Reopen after the reorg. The marker restored on detach must also survive a cold start.
    drop(processor);
    ctx = restart(ctx, false);
    assert_eq!(ctx.consensus.get_sink(), 49.into());
    assert!(ctx.consensus.virtual_stores().read().spend_set.is_spent(&marker).unwrap());
    let block = ctx.build_block_template(0, time).block;
    assert_eq!(block.header.utxo_commitment, expected);
    let hash = block.header.hash;
    ctx.validate_and_insert_block(block.to_immutable()).await;
    assert_eq!(ctx.consensus.get_sink(), hash);
}

/// Three siblings spend distinct genesis outputs. Block 3 wins the equal-work tie.
async fn quhash_spending_siblings(mut config: Config) -> (TestContext, Vec<Hash384>) {
    use crate::model::stores::virtual_state::{UtxoCommitment, VirtualStateStoreReader};
    use kaspa_consensus_core::{
        constants::SOMPI_PER_KASPA,
        header::Header,
        subnets::SUBNETWORK_ID_NATIVE,
        tx::{TransactionInput, TransactionOutput},
    };
    use kaspa_txscript::opcodes::codes::OpTrue;

    // Spend the last three entries so their creations survive all 18 head inspections.
    let script = ScriptPublicKey::from_vec(0, vec![OpTrue]);
    let funding = (100u64..124)
        .map(|id| (TransactionOutpoint::new(id.into(), 0), UtxoEntry::new(SOMPI_PER_KASPA, script.clone(), 0, false, None)))
        .collect::<Vec<_>>();
    config.params.genesis.utxo_commitment = genesis_queue(&funding).cursor.commitment();
    config.params.genesis.hash = Header::from(&config.genesis).hash;
    let consensus = TestConsensus::new(&config);
    seed_quhash_genesis(&consensus, &funding);
    let mut ctx = TestContext::new(consensus);
    let processor = ctx.consensus.virtual_processor().clone();
    let mut spends = Vec::new();
    let mut expected = config.genesis.utxo_commitment;
    let initial_frames = ctx.consensus.storage.quhash_frame_count();

    // The first sibling wins every equal-work tie. Each new spend changes virtual
    // but neither its frame nor its spend markers belong in the sink's queue yet.
    for (id, (outpoint, entry)) in (1u64..=3).rev().zip(funding.iter().rev()) {
        let tx = Transaction::new(
            0,
            vec![TransactionInput::new(*outpoint, vec![], 0, 0)],
            vec![TransactionOutput::new(SOMPI_PER_KASPA, script.clone())],
            0,
            SUBNETWORK_ID_NATIVE,
            0,
            vec![],
        );
        let mut block =
            ctx.consensus.build_utxo_valid_block_with_parents(id.into(), vec![config.genesis.hash], ctx.miner_data.clone(), vec![tx]);
        ctx.simulated_time += config.target_time_per_block();
        block.header.timestamp = ctx.simulated_time;
        ctx.validate_and_insert_block(block.to_immutable()).await;
        assert_eq!(ctx.consensus.get_sink(), 3u64.into());

        let stores = processor.virtual_stores.read();
        let state = stores.state.get().unwrap();
        let UtxoCommitment::QuHash(root) = state.utxo_commitment else { panic!("expected QuHash") };
        spends.push(hash_utxo(outpoint, entry));
        assert_eq!(state.utxo_diff.remove.len(), spends.len());
        assert_ne!(root, expected);
        let seq = processor.block_queue_store.block_cursor(3u64.into()).unwrap().next_seq;
        assert!(processor.active_frame_store.read().active_tail(seq).optional().unwrap().is_none());
        assert_eq!(ctx.consensus.storage.quhash_frame_count(), initial_frames);
        assert!(stores.spend_set.is_spent_batch(&spends).map(Result::unwrap).eq(std::iter::repeat_n(false, spends.len())));
        expected = root;
    }
    (ctx, spends)
}

#[tokio::test]
async fn quhash_queue_stays_at_sink_while_virtual_mergeset_grows() {
    use crate::model::stores::virtual_state::VirtualStateStoreReader;

    let (mut ctx, spends) = quhash_spending_siblings(ConfigBuilder::new(TESTNET14_PARAMS).skip_proof_of_work().build()).await;
    let processor = ctx.consensus.virtual_processor().clone();
    let expected = processor.virtual_stores.read().state.get().unwrap().utxo_commitment.hash();
    let initial_frames = ctx.consensus.storage.quhash_frame_count();

    // The next block commits to the last virtual root and makes its frame active.
    ctx.build_block_template_row(0..1);
    let header = &ctx.current_templates[0].block.header;
    assert_eq!(header.utxo_commitment, expected);
    let merge = header.hash;
    ctx.validate_and_insert_row().await;
    assert_eq!(ctx.consensus.get_sink(), merge);
    let stores = processor.virtual_stores.read();
    let cursor = processor.block_queue_store.block_cursor(merge).unwrap();
    assert_eq!(cursor.commitment(), expected);
    assert_eq!(ctx.consensus.storage.quhash_frame_count(), initial_frames + 1);
    assert_eq!(processor.active_frame_store.read().active_tail(cursor.next_seq - 1).unwrap(), cursor.tail_hash);
    assert!(processor.frame_data_store.frame(cursor.next_seq - 1, cursor.tail_hash).is_ok());
    assert!(stores.spend_set.is_spent_batch(&spends).map(Result::unwrap).eq([true; 3]));
}

#[tokio::test]
async fn block_template_uses_current_block_version() {
    let config = ConfigBuilder::new(MAINNET_PARAMS).skip_proof_of_work().build();
    let consensus = TestConsensus::new(&config);
    let join_handles = consensus.init();
    let miner_data = new_miner_data();

    let template = consensus
        .build_block_template(miner_data, Box::new(OnetimeTxSelector::new(Default::default())), TemplateBuildMode::Standard)
        .unwrap();
    assert_eq!(template.block.header.version, BLOCK_VERSION);

    consensus.shutdown(join_handles);
}

#[tokio::test]
async fn antichain_merge_test() {
    let config = ConfigBuilder::new(MAINNET_PARAMS)
        .skip_proof_of_work()
        .edit_consensus_params(|p| {
            p.max_block_parents = 4;
            p.mergeset_size_limit = 10;
        })
        .build();

    let mut ctx = TestContext::new(TestConsensus::new(&config));

    // Build a large 32-wide antichain
    ctx.build_block_template_row(0..32)
        .validate_and_insert_row()
        .await
        .assert_tips()
        .assert_virtual_parents_subset()
        .assert_valid_utxo_tip();

    // Mine a long enough chain s.t. the antichain is fully merged
    for _ in 0..32 {
        ctx.build_block_template_row(0..1).validate_and_insert_row().await.assert_valid_utxo_tip();
    }
    ctx.assert_tips_num(1);
}

#[tokio::test]
async fn basic_utxo_disqualified_test() {
    kaspa_core::log::try_init_logger("info");
    let config = ConfigBuilder::new(MAINNET_PARAMS)
        .skip_proof_of_work()
        .edit_consensus_params(|p| {
            p.max_block_parents = 4;
            p.mergeset_size_limit = 10;
        })
        .build();

    let mut ctx = TestContext::new(TestConsensus::new(&config));

    // Mine a valid chain
    for _ in 0..10 {
        ctx.build_block_template_row(0..1).validate_and_insert_row().await.assert_valid_utxo_tip();
    }

    // Get current sink
    let sink = ctx.consensus.get_sink();

    // Mine a longer disqualified chain
    let disqualified_tip = ctx.build_and_insert_disqualified_chain(vec![config.genesis.hash], 20).await;

    assert_ne!(sink, disqualified_tip);
    assert_eq!(sink, ctx.consensus.get_sink());
    assert_eq!(BlockHashSet::from_iter([sink, disqualified_tip]), BlockHashSet::from_iter(ctx.consensus.get_tips().into_iter()));
    assert!(!ctx.consensus.get_virtual_parents().contains(&disqualified_tip));
}

fn double_search_config(params: Params) -> Config {
    ConfigBuilder::new(params)
        .skip_proof_of_work()
        .edit_consensus_params(|p| {
            p.max_block_parents = 4;
            p.mergeset_size_limit = 10;
            p.min_difficulty_window_size = p.difficulty_window_size;
        })
        .build()
}

#[tokio::test]
async fn double_search_disqualified_test() {
    // TODO: add non-coinbase transactions and concurrency in order to complicate the test

    kaspa_core::log::try_init_logger("info");
    let config = double_search_config(MAINNET_PARAMS);
    let mut ctx = TestContext::new(TestConsensus::new(&config));

    // Mine 3 valid blocks over genesis
    ctx.build_block_template_row(0..3)
        .validate_and_insert_row()
        .await
        .assert_tips()
        .assert_virtual_parents_subset()
        .assert_valid_utxo_tip();

    // Mark the one expected to remain on virtual chain
    let original_sink = ctx.consensus.get_sink();

    // Find the roots to be used for the disqualified chains
    let mut virtual_parents = ctx.consensus.get_virtual_parents();
    assert!(virtual_parents.remove(&original_sink));
    let mut iter = virtual_parents.into_iter();
    let root_1 = iter.next().unwrap();
    let root_2 = iter.next().unwrap();
    assert_eq!(iter.next(), None);

    // Mine a valid chain
    for _ in 0..10 {
        ctx.build_block_template_row(0..1).validate_and_insert_row().await.assert_valid_utxo_tip();
    }

    // Get current sink
    let sink = ctx.consensus.get_sink();

    assert!(ctx.consensus.reachability_service().is_chain_ancestor_of(original_sink, sink));

    // Mine a long disqualified chain
    let disqualified_tip_1 = ctx.build_and_insert_disqualified_chain(vec![root_1], 30).await;

    // And another shorter disqualified chain
    let disqualified_tip_2 = ctx.build_and_insert_disqualified_chain(vec![root_2], 20).await;

    assert_eq!(ctx.consensus.get_block_status(root_1), Some(BlockStatus::StatusUTXOValid));
    assert_eq!(ctx.consensus.get_block_status(root_2), Some(BlockStatus::StatusUTXOValid));
    assert_disqualified_chains_merge(&mut ctx, sink, disqualified_tip_1, disqualified_tip_2).await;
}

#[tokio::test]
async fn quhash_double_search_disqualified_test() {
    let (mut ctx, spends) = quhash_spending_siblings(double_search_config(TESTNET14_PARAMS)).await;
    // Merge all three spends, then extend the winning chain well past the fork.
    for _ in 0..10 {
        ctx.build_block_template_row(0..1).validate_and_insert_row().await.assert_valid_utxo_tip();
    }
    let sink = ctx.consensus.get_sink();
    let processor = ctx.consensus.virtual_processor().clone();
    let cursor = processor.block_queue_store.block_cursor(sink).unwrap();
    let active_tails = || {
        let active_frames = processor.active_frame_store.read();
        (0..cursor.next_seq).map(|seq| active_frames.active_tail(seq).unwrap()).collect::<Vec<_>>()
    };
    let original_tails = {
        let stores = processor.virtual_stores.read();
        assert!(stores.spend_set.is_spent_batch(&spends).map(Result::unwrap).eq([true; 3]));
        active_tails()
    };

    // A sibling's spend first enters its child's frame. Give each losing sibling
    // a valid child so each failed search must visit a different queue.
    let mut tips = Vec::new();
    for (sibling, spent, len) in [(2u64, spends[1], 30), (1u64, spends[2], 20)] {
        let mut child =
            ctx.consensus.build_utxo_valid_block_with_parents(blockhash::NONE, vec![sibling.into()], ctx.miner_data.clone(), vec![]);
        ctx.simulated_time += ctx.consensus.params().target_time_per_block();
        child.header.timestamp = ctx.simulated_time;
        child.header.finalize();
        let root = child.header.hash;
        ctx.validate_and_insert_block(child.to_immutable()).await;
        assert_eq!(ctx.consensus.block_status(root), BlockStatus::StatusUTXOPendingVerification);

        let tip = ctx.build_and_insert_disqualified_chain(vec![root], len).await;
        tips.push(tip);
        assert_eq!(ctx.consensus.block_status(root), BlockStatus::StatusUTXOValid);
        assert_eq!(ctx.consensus.block_status(tip), BlockStatus::StatusDisqualifiedFromChain);
        assert_eq!(ctx.consensus.get_sink(), sink);
        let stores = processor.virtual_stores.read();
        assert_eq!(active_tails(), original_tails);
        let branch = processor.block_queue_store.block_cursor(root).unwrap();
        let frame = processor.frame_data_store.frame(branch.next_seq - 1, branch.tail_hash).unwrap();
        assert!(frame.events().iter().any(|event| event.kind() == EventKind::Spend && event.digest() == spent));
        assert!(processor.block_queue_store.block_cursor(tip).optional().unwrap().is_none());
        assert!(stores.spend_set.is_spent_batch(&spends).map(Result::unwrap).eq([true; 3]));
    }
    assert_disqualified_chains_merge(&mut ctx, sink, tips[0], tips[1]).await;
}

async fn assert_disqualified_chains_merge(ctx: &mut TestContext, sink: Hash, disqualified_tip_1: Hash, disqualified_tip_2: Hash) {
    assert_ne!(sink, disqualified_tip_1);
    assert_ne!(sink, disqualified_tip_2);
    assert_eq!(sink, ctx.consensus.get_sink());
    assert_eq!(
        BlockHashSet::from_iter([sink, disqualified_tip_1, disqualified_tip_2]),
        BlockHashSet::from_iter(ctx.consensus.get_tips().into_iter())
    );
    assert!(!ctx.consensus.get_virtual_parents().contains(&disqualified_tip_1));
    assert!(!ctx.consensus.get_virtual_parents().contains(&disqualified_tip_2));

    // Mine a long enough valid chain s.t. both disqualified chains are fully merged
    for _ in 0..30 {
        ctx.build_block_template_row(0..1).validate_and_insert_row().await.assert_valid_utxo_tip();
    }
    ctx.assert_tips_num(1);
}

fn new_miner_data() -> MinerData {
    let secp = secp256k1::Secp256k1::new();
    let mut rng = rand::thread_rng();
    let (_sk, pk) = secp.generate_keypair(&mut rng);
    let script = ScriptVec::from_slice(&pk.serialize());
    MinerData::new(ScriptPublicKey::new(0, script), vec![])
}

fn inactivity_shortcut_config() -> kaspa_consensus_core::config::Config {
    ConfigBuilder::new(MAINNET_PARAMS)
        .skip_proof_of_work()
        .edit_consensus_params(|p| {
            p.finality_depth = 2;
        })
        .build()
}

/// Blocks with `bs <= finality_depth` have no older chain block at the target
/// depth, so the recorded `inactivity_shortcut_block` clamps to genesis. Forward
/// walks begin advancing it once descendants cross `bs = finality_depth + 1`.
#[tokio::test]
async fn inactivity_shortcut_block_clamps_to_genesis_within_finality_depth() {
    let config = inactivity_shortcut_config();
    let mut ctx = TestContext::new(TestConsensus::new(&config));
    let finality_depth = config.finality_depth();
    assert_eq!(finality_depth, 2);

    let mut chain = vec![config.genesis.hash];
    for _ in 0..2 {
        ctx.build_block_template_row(0..1).validate_and_insert_row().await;
        chain.push(ctx.consensus.get_sink());
    }

    for hash in chain.iter().copied().skip(1) {
        let header = ctx.consensus.get_header(hash).unwrap();
        assert!(header.blue_score <= finality_depth);
        let meta = ctx.consensus.smt_block_metadata(hash);
        assert_eq!(meta.inactivity_shortcut_block(), config.genesis.hash, "bs={}", header.blue_score);
    }
}

/// Tip at `bs = finality_depth + 4` records the chain block at
/// `bs = target_bs = tip_bs - finality_depth - 1` as its
/// inactivity_shortcut block hash.
#[tokio::test]
async fn inactivity_shortcut_resolves_to_chain_block_at_target_bs() {
    let config = inactivity_shortcut_config();
    let mut ctx = TestContext::new(TestConsensus::new(&config));
    let finality_depth = config.finality_depth();

    let mut chain = Vec::new();
    for _ in 0..6 {
        ctx.build_block_template_row(0..1).validate_and_insert_row().await;
        chain.push(ctx.consensus.get_sink());
    }

    let tip = *chain.last().unwrap();
    let tip_header = ctx.consensus.get_header(tip).unwrap();
    assert_eq!(tip_header.blue_score, 6);
    let target_bs = tip_header.blue_score - finality_depth - 1; // = 3

    let expected_block = *chain.iter().find(|h| ctx.consensus.get_header(**h).unwrap().blue_score == target_bs).unwrap();
    let recorded = ctx.consensus.smt_block_metadata(tip).inactivity_shortcut_block();
    assert_eq!(recorded, expected_block);
}

/// Consecutive chain blocks: the inactivity_shortcut advances by one chain
/// block per parent-to-child step, since `target_bs` grows in lockstep with
/// `blue_score` on a no-merge chain.
#[tokio::test]
async fn inactivity_shortcut_advances_one_block_per_chain_step() {
    let config = inactivity_shortcut_config();
    let mut ctx = TestContext::new(TestConsensus::new(&config));

    let mut chain = vec![config.genesis.hash];
    for _ in 0..6 {
        ctx.build_block_template_row(0..1).validate_and_insert_row().await;
        chain.push(ctx.consensus.get_sink());
    }

    for (i, hash) in chain.iter().copied().enumerate().skip(4) {
        let expected = chain[i - 3];
        assert_eq!(ctx.consensus.smt_block_metadata(hash).inactivity_shortcut_block(), expected, "block index {i}");
    }
}
