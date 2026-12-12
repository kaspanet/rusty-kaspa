//!
//! Integration tests
//!

use async_channel::unbounded;
use kaspa_alloc::init_allocator_with_default_settings;
use kaspa_consensus::config::{Config, ConfigBuilder};
use kaspa_consensus::consensus::factory::Factory as ConsensusFactory;
use kaspa_consensus::consensus::test_consensus::{TestConsensus, TestConsensusFactory};
use kaspa_consensus::model::services::seq_commit_accessor::seq_commit_within_threshold;
use kaspa_consensus::model::stores::block_transactions::{
    BlockTransactionsStore, BlockTransactionsStoreReader, DbBlockTransactionsStore,
};
use kaspa_consensus::model::stores::ghostdag::{GhostdagStoreReader, KType as GhostdagKType};
use kaspa_consensus::model::stores::headers::HeaderStoreReader;
use kaspa_consensus::model::stores::reachability::DbReachabilityStore;
use kaspa_consensus::model::stores::relations::DbRelationsStore;
use kaspa_consensus::model::stores::selected_chain::SelectedChainStoreReader;
use kaspa_consensus::model::stores::virtual_state::SeqCommit;
use kaspa_consensus::params::{DEVNET_PARAMS, ForkActivation, MAINNET_PARAMS, OverrideParams, SIMNET_PARAMS, TESTNET_PARAMS};
use kaspa_consensus::pipeline::ProcessingCounters;
use kaspa_consensus::pipeline::monitor::ConsensusMonitor;
use kaspa_consensus::processes::difficulty::calc_work;
use kaspa_consensus::processes::reachability::tests::{DagBlock, DagBuilder, StoreValidationExtensions};
use kaspa_consensus::processes::window::{WindowManager, WindowType};
use kaspa_consensus_core::api::args::TransactionValidationArgs;
use kaspa_consensus_core::api::{BlockValidationFutures, ConsensusApi, SeqCommitLaneEntry, SmtExportMetadata};
use kaspa_consensus_core::block::{Block, MutableBlock};
use kaspa_consensus_core::blockhash::{self, ORIGIN, new_unique};
use kaspa_consensus_core::blockstatus::BlockStatus;
use kaspa_consensus_core::coinbase::MinerData;
use kaspa_consensus_core::constants::{BLOCK_VERSION, SOMPI_PER_KASPA, TRANSIENT_BYTE_TO_MASS_FACTOR};
use kaspa_consensus_core::errors::block::{BlockProcessResult, RuleError};
use kaspa_consensus_core::errors::pruning::PruningImportError;
use kaspa_consensus_core::errors::tx::TxRuleError;
use kaspa_consensus_core::hashing;
use kaspa_consensus_core::header::Header;
use kaspa_consensus_core::mass::BlockMassLimits;
use kaspa_consensus_core::merkle::calc_hash_merkle_root;
use kaspa_consensus_core::mining_rules::MiningRules;
use kaspa_consensus_core::pruning::PruningProofMetadata;
use kaspa_consensus_core::sign::sign;
use kaspa_consensus_core::subnets::{SUBNETWORK_ID_NATIVE, SubnetworkId};
use kaspa_consensus_core::trusted::{ExternalGhostdagData, TrustedBlock};
use kaspa_consensus_core::tx::{
    MutableTransaction, ScriptPublicKey, Transaction, TransactionInput, TransactionOutpoint, TransactionOutput, UtxoEntry,
};
use kaspa_consensus_notify::root::ConsensusNotificationRoot;
use kaspa_consensus_notify::service::NotifyService;
use kaspa_consensusmanager::ConsensusManager;
use kaspa_core::task::tick::TickService;
use kaspa_core::time::unix_now;
use kaspa_database::utils::get_kaspa_tempdir;
use kaspa_hashes::{Hash, SeqCommitActiveNode, ZERO_HASH};
use kaspa_rpc_core::RpcHeader;
use kaspa_seq_commit::hashing::{activity_digest_lane, activity_leaf, lane_key, lane_tip_next, mergeset_context_hash, smt_leaf_hash};
use kaspa_seq_commit::types::{LaneTipInput, MergesetContext, SmtLeafInput};
use kaspa_seq_commit::verify::{SmtMetadata, verify_smt_metadata};
use kaspa_txscript::{MAX_SCRIPT_ELEMENT_SIZE, pay_to_script_hash_script};
use kaspa_utils::arc::ArcExtensions;

use crate::common;
use crate::common::json::{json_line_to_block, json_line_to_trusted_block, json_line_to_utxo_pairs};
use flate2::read::GzDecoder;
use futures_util::future::try_join_all;
use itertools::Itertools;
use kaspa_consensus_core::hashing::sighash::calc_schnorr_signature_hash;
use kaspa_consensus_core::muhash::MuHashExtensions;
use kaspa_consensus_core::{
    constants::TX_VERSION_TOCCATA,
    hashing::sighash::SigHashReusedValuesUnsync,
    mass::ComputeBudget,
    tx::{PopulatedTransaction, TransactionId},
};
use kaspa_core::core::Core;
use kaspa_core::signals::Shutdown;
use kaspa_core::task::runtime::AsyncRuntime;
use kaspa_core::{assert_match, info};
use kaspa_database::create_temp_db;
use kaspa_database::prelude::{CachePolicy, ConnBuilder};
use kaspa_index_processor::service::IndexService;
use kaspa_math::Uint256;
use kaspa_muhash::MuHash;
use kaspa_notify::subscription::context::SubscriptionContext;
use kaspa_txscript::caches::TxScriptCacheCounters;
use kaspa_txscript::opcodes::codes::{Op0, OpCat, OpChainblockSeqCommit, OpDrop, OpEqual, OpTrue, OpTxOutputSpk};
use kaspa_txscript::script_builder::{ScriptBuilder, ScriptBuilderResult};
use kaspa_txscript::{
    EngineCtx, TxScriptEngine,
    caches::Cache,
    pay_to_script_hash_signature_script,
    zk_precompiles::{tags::ZkTag, tests::helpers::load_stark_fields},
};
use kaspa_txscript_errors::TxScriptError;
use kaspa_utxoindex::UtxoIndex;
use kaspa_utxoindex::api::{UtxoIndexApi, UtxoIndexProxy};
use serde::{Deserialize, Serialize};
use std::cmp::{Ordering, max};
use std::collections::HashSet;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};
use std::{
    collections::HashMap,
    fs::File,
    future::Future,
    io::{BufRead, BufReader},
    str::from_utf8,
};

#[derive(Serialize, Deserialize, Debug)]
struct JsonBlock {
    id: String,
    parents: Vec<String>,
}

impl From<&JsonBlock> for DagBlock {
    fn from(src: &JsonBlock) -> Self {
        // Apply +1 to ids to avoid the zero hash
        Self::new(
            (src.id.parse::<u64>().unwrap() + 1).into(),
            src.parents.iter().map(|id| (id.parse::<u64>().unwrap() + 1).into()).collect(),
        )
    }
}

// Test configuration
const NUM_BLOCKS_EXPONENT: i32 = 12;

fn reachability_stretch_test(use_attack_json: bool) {
    // Arrange
    let path_str = format!(
        "testdata/reachability/{}attack-dag-blocks--2^{}-delay-factor--1-k--18.json.gz",
        if use_attack_json { "" } else { "no" },
        NUM_BLOCKS_EXPONENT
    );
    let file = common::open_file(Path::new(&path_str));
    let decoder = GzDecoder::new(file);
    let json_blocks: Vec<JsonBlock> = serde_json::from_reader(decoder).unwrap();

    let root = blockhash::ORIGIN;
    let mut map = HashMap::<Hash, DagBlock>::new();
    let mut blocks = Vec::<Hash>::new();

    for json_block in &json_blocks {
        let block: DagBlock = json_block.into();
        blocks.push(block.hash);
        map.insert(block.hash, block);
    }
    // Set root as genesis parent
    map.get_mut(&blocks[0]).unwrap().parents.push(root);

    // Act
    let (_temp_db_lifetime, db) = create_temp_db!(ConnBuilder::default().with_files_limit(10));
    let mut store = DbReachabilityStore::new(db.clone(), CachePolicy::Count(50_000), CachePolicy::Count(50_000));
    let mut relations = DbRelationsStore::new(db, 0, CachePolicy::Count(100_000), CachePolicy::Count(100_000)); // TODO: remove level
    let mut builder = DagBuilder::new(&mut store, &mut relations);

    builder.init();

    for (i, block) in blocks.iter().enumerate() {
        builder.add_block(map[block].clone());
        if i % 100 == 0 {
            builder.store().validate_intervals(root).unwrap();
        }
    }
    builder.store().validate_intervals(root).unwrap();

    let num_chains = if use_attack_json { blocks.len() / 8 } else { blocks.len() / 2 };
    let max_chain = 20;
    let validation_freq = usize::max(1, num_chains / 100);

    use rand::prelude::*;
    let mut rng: StdRng = StdRng::seed_from_u64(22322);

    for i in 0..num_chains {
        let rand_idx = rng.gen_range(0..blocks.len());
        let rand_parent = blocks[rand_idx];
        let new_hash: Hash = ((blocks.len() + 1) as u64).into();
        let new_block = DagBlock::new(new_hash, vec![rand_parent]);
        builder.add_block(new_block.clone());
        blocks.push(new_hash);
        map.insert(new_hash, new_block);

        // Add a random-length chain with probability 1/8
        if rng.gen_range(0..8) == 0 {
            let chain_len = rng.gen_range(0..max_chain);
            let mut chain_tip = new_hash;
            for _ in 0..chain_len {
                let new_hash: Hash = ((blocks.len() + 1) as u64).into();
                let new_block = DagBlock::new(new_hash, vec![chain_tip]);
                builder.add_block(new_block.clone());
                blocks.push(new_hash);
                map.insert(new_hash, new_block);
                chain_tip = new_hash;
            }
        }

        if i % validation_freq == 0 {
            builder.store().validate_intervals(root).unwrap();
        } else {
            // For most iterations, validate intervals for
            // new chain only in order to shorten the test
            builder.store().validate_intervals(new_hash).unwrap();
        }
    }

    // Assert
    store.validate_intervals(root).unwrap();
}

#[test]
fn test_attack_json() {
    init_allocator_with_default_settings();
    reachability_stretch_test(true);
}

#[test]
fn test_noattack_json() {
    init_allocator_with_default_settings();
    reachability_stretch_test(false);
}

#[tokio::test]
async fn consensus_sanity_test() {
    init_allocator_with_default_settings();
    let genesis_child: Hash = 2.into();
    let config = ConfigBuilder::new(MAINNET_PARAMS).skip_proof_of_work().build();
    let consensus = TestConsensus::new(&config);
    let wait_handles = consensus.init();

    consensus
        .validate_and_insert_block(
            consensus.build_header_only_block_with_parents(genesis_child, vec![MAINNET_PARAMS.genesis.hash]).to_immutable(),
        )
        .virtual_state_task
        .await
        .unwrap();

    consensus.shutdown(wait_handles);
}

#[derive(Serialize, Deserialize, Debug)]
struct GhostdagTestDag {
    #[serde(rename = "K")]
    k: GhostdagKType,

    #[serde(rename = "GenesisID")]
    genesis_id: String,

    #[serde(rename = "Blocks")]
    blocks: Vec<GhostdagTestBlock>,
}

#[derive(Serialize, Deserialize, Debug)]
struct GhostdagTestBlock {
    #[serde(rename = "ID")]
    id: String,

    #[serde(rename = "ExpectedScore")]
    score: u64,

    #[serde(rename = "ExpectedSelectedParent")]
    selected_parent: String,

    #[serde(rename = "ExpectedReds")]
    mergeset_reds: Vec<String>,

    #[serde(rename = "ExpectedBlues")]
    mergeset_blues: Vec<String>,

    #[serde(rename = "Parents")]
    parents: Vec<String>,
}

#[tokio::test]
async fn ghostdag_test() {
    init_allocator_with_default_settings();
    let mut path_strings: Vec<String> =
        common::read_dir("testdata/dags").map(|f| f.unwrap().path().to_str().unwrap().to_owned()).collect();
    path_strings.sort();

    for path_str in path_strings.iter() {
        info!("Running test {path_str}");
        let file = File::open(path_str).unwrap();
        let reader = BufReader::new(file);
        let test: GhostdagTestDag = serde_json::from_reader(reader).unwrap();

        let config = ConfigBuilder::new(MAINNET_PARAMS)
            .skip_proof_of_work()
            .edit_consensus_params(|p| {
                p.genesis.hash = string_to_hash(&test.genesis_id);
                p.ghostdag_k = test.k;
                p.min_difficulty_window_size = p.difficulty_window_size;
            })
            .build();
        let consensus = TestConsensus::new(&config);
        let wait_handles = consensus.init();

        for block in test.blocks.iter() {
            info!("Processing block {}", block.id);
            let block_id = string_to_hash(&block.id);
            let block_header = consensus.build_header_with_parents(block_id, strings_to_hashes(&block.parents));

            // Submit to consensus
            consensus.validate_and_insert_block(Block::from_header(block_header)).virtual_state_task.await.unwrap();
        }

        // Clone with a new cache in order to verify correct writes to the DB itself
        let ghostdag_store = consensus.ghostdag_store().clone_with_new_cache(CachePolicy::Count(10_000), CachePolicy::Count(10_000));

        // Assert GHOSTDAG output data
        for block in test.blocks {
            info!("Asserting block {}", block.id);
            let block_id = string_to_hash(&block.id);
            let output_ghostdag_data = ghostdag_store.get_data(block_id).unwrap();

            assert_eq!(
                output_ghostdag_data.selected_parent,
                string_to_hash(&block.selected_parent),
                "selected parent assertion failed for {}",
                block.id,
            );

            assert_eq!(
                output_ghostdag_data.mergeset_reds.to_vec(),
                strings_to_hashes(&block.mergeset_reds),
                "mergeset reds assertion failed for {}",
                block.id,
            );

            assert_eq!(
                output_ghostdag_data.mergeset_blues.to_vec(),
                strings_to_hashes(&block.mergeset_blues),
                "mergeset blues assertion failed for {:?} with SP {:?}",
                string_to_hash(&block.id),
                string_to_hash(&block.selected_parent)
            );

            assert_eq!(output_ghostdag_data.blue_score, block.score, "blue score assertion failed for {}", block.id,);
        }

        consensus.shutdown(wait_handles);
    }
}

fn string_to_hash(s: &str) -> Hash {
    let mut data = s.as_bytes().to_vec();
    data.resize(32, 0);
    Hash::from_slice(&data)
}

fn strings_to_hashes(strings: &Vec<String>) -> Vec<Hash> {
    let mut vec = Vec::with_capacity(strings.len());
    for string in strings {
        vec.push(string_to_hash(string));
    }
    vec
}

#[tokio::test]
async fn block_window_test() {
    init_allocator_with_default_settings();
    let config = ConfigBuilder::new(MAINNET_PARAMS)
        .skip_proof_of_work()
        .edit_consensus_params(|p| {
            p.genesis.hash = string_to_hash("A");
            p.ghostdag_k = 1;
        })
        .build();
    let consensus = TestConsensus::new(&config);
    let wait_handles = consensus.init();

    struct TestBlock {
        parents: Vec<&'static str>,
        id: &'static str,
        expected_window: Vec<&'static str>,
    }

    let test_blocks = vec![
        TestBlock { parents: vec!["A"], id: "B", expected_window: vec![] },
        TestBlock { parents: vec!["B"], id: "C", expected_window: vec!["B"] },
        TestBlock { parents: vec!["B"], id: "D", expected_window: vec!["B"] },
        TestBlock { parents: vec!["D", "C"], id: "E", expected_window: vec!["D", "C", "B"] },
        TestBlock { parents: vec!["D", "C"], id: "F", expected_window: vec!["D", "C", "B"] },
        TestBlock { parents: vec!["A"], id: "G", expected_window: vec![] },
        TestBlock { parents: vec!["G"], id: "H", expected_window: vec!["G"] },
        TestBlock { parents: vec!["H", "F"], id: "I", expected_window: vec!["F", "H", "D", "C", "G", "B"] },
        TestBlock { parents: vec!["I"], id: "J", expected_window: vec!["I", "F", "H", "D", "C", "G", "B"] },
        TestBlock { parents: vec!["J"], id: "K", expected_window: vec!["J", "I", "F", "H", "D", "C", "G", "B"] },
        TestBlock { parents: vec!["K"], id: "L", expected_window: vec!["K", "J", "I", "F", "H", "D", "C", "G", "B"] },
        TestBlock { parents: vec!["L"], id: "M", expected_window: vec!["L", "K", "J", "I", "F", "H", "D", "C", "G", "B"] },
        TestBlock { parents: vec!["M"], id: "N", expected_window: vec!["M", "L", "K", "J", "I", "F", "H", "D", "C", "G"] },
        TestBlock { parents: vec!["N"], id: "O", expected_window: vec!["N", "M", "L", "K", "J", "I", "F", "H", "D", "C"] },
    ];

    for test_block in test_blocks {
        info!("Processing block {}", test_block.id);
        let block_id = string_to_hash(test_block.id);
        let block = consensus.build_header_only_block_with_parents(
            block_id,
            strings_to_hashes(&test_block.parents.iter().map(|parent| String::from(*parent)).collect()),
        );

        // Submit to consensus
        consensus.validate_and_insert_block(block.to_immutable()).virtual_state_task.await.unwrap();

        let window = consensus
            .window_manager()
            .block_window(&consensus.ghostdag_store().get_data(block_id).unwrap(), WindowType::VaryingWindow(10))
            .unwrap()
            .blocks
            .clone();

        let window_hashes: Vec<String> = window
            .into_sorted_vec()
            .iter()
            .map(|item| {
                let slice = &item.0.hash.as_bytes()[..1];
                from_utf8(slice).unwrap().to_owned()
            })
            .collect();

        let expected_window_ids: Vec<String> = test_block.expected_window.iter().map(|id| String::from(*id)).collect();
        assert_eq!(expected_window_ids, window_hashes);
    }

    consensus.shutdown(wait_handles);
}

#[tokio::test]
async fn header_in_isolation_validation_test() {
    init_allocator_with_default_settings();
    let config = ConfigBuilder::new(MAINNET_PARAMS).edit_consensus_params(|p| p.skip_proof_of_work = true).build();
    let consensus = TestConsensus::new(&config);
    let wait_handles = consensus.init();
    let block = consensus.build_header_only_block_with_parents(1.into(), vec![config.genesis.hash]);

    {
        let mut block = block.clone();
        let block_version = BLOCK_VERSION - 1;
        block.header.version = block_version;
        match consensus.validate_and_insert_block(block.to_immutable()).virtual_state_task.await {
            Err(RuleError::WrongBlockVersion(wrong_version, expected_version)) => {
                assert_eq!(wrong_version, block_version);
                assert_eq!(expected_version, BLOCK_VERSION);
            }
            res => {
                panic!("Unexpected result: {res:?}")
            }
        }
    }

    {
        let mut block = block.clone();
        block.header.hash = 2.into();

        let now = unix_now();
        // Timestamp deviation tolerance is in seconds so we multiply by 1000 to get milliseconds (without BPS dependency)
        let block_ts = now + config.timestamp_deviation_tolerance * 1000 + 2000;
        block.header.timestamp = block_ts;
        match consensus.validate_and_insert_block(block.to_immutable()).virtual_state_task.await {
            Err(RuleError::TimeTooFarIntoTheFuture(ts, _)) => {
                assert_eq!(ts, block_ts)
            }
            res => {
                panic!("Unexpected result: {res:?}")
            }
        }
    }

    {
        let mut block = block.clone();
        block.header.hash = 3.into();
        block.header.parents_by_level.set_direct_parents(vec![]);
        match consensus.validate_and_insert_block(block.to_immutable()).virtual_state_task.await {
            Err(RuleError::NoParents) => {}
            res => {
                panic!("Unexpected result: {res:?}")
            }
        }
    }

    {
        let mut block = block.clone();
        block.header.hash = 4.into();
        let max_block_parents = config.max_block_parents() as usize;
        let parents = std::iter::repeat_n(config.genesis.hash, max_block_parents + 1).collect();
        block.header.parents_by_level.set_direct_parents(parents);
        match consensus.validate_and_insert_block(block.to_immutable()).virtual_state_task.await {
            Err(RuleError::TooManyParents(num_parents, limit)) => {
                assert_eq!(max_block_parents + 1, num_parents);
                assert_eq!(limit, max_block_parents);
            }
            res => {
                panic!("Unexpected result: {res:?}")
            }
        }
    }

    consensus.shutdown(wait_handles);
}

#[tokio::test]
async fn header_version_is_enforced_test() {
    const WRONG_BLOCK_VERSION: u16 = BLOCK_VERSION - 1;

    fn set_block_version(mut block: MutableBlock, version: u16) -> MutableBlock {
        block.header.version = version;
        block.header.finalize();
        block
    }

    init_allocator_with_default_settings();
    let config = ConfigBuilder::new(MAINNET_PARAMS).skip_proof_of_work().build();
    let consensus = TestConsensus::new(&config);
    let wait_handles = consensus.init();

    let block = consensus.build_header_only_block_with_parents(2.into(), vec![config.genesis.hash]);
    assert_eq!(block.header.version, BLOCK_VERSION);

    let wrong_version_block = set_block_version(block.clone(), WRONG_BLOCK_VERSION);
    assert_match!(
        consensus.validate_and_insert_block(wrong_version_block.to_immutable()).block_task.await,
        Err(RuleError::WrongBlockVersion(WRONG_BLOCK_VERSION, BLOCK_VERSION))
    );

    assert_match!(consensus.validate_and_insert_block(block.to_immutable()).block_task.await, Ok(BlockStatus::StatusHeaderOnly));

    consensus.shutdown(wait_handles);
}

#[tokio::test]
async fn incest_test() {
    init_allocator_with_default_settings();
    let config = ConfigBuilder::new(MAINNET_PARAMS).skip_proof_of_work().build();
    let consensus = TestConsensus::new(&config);
    let wait_handles = consensus.init();
    let block = consensus.build_header_only_block_with_parents(1.into(), vec![config.genesis.hash]);
    let BlockValidationFutures { block_task, virtual_state_task } = consensus.validate_and_insert_block(block.to_immutable());
    block_task.await.unwrap(); // Assert that block task completes as well
    virtual_state_task.await.unwrap();

    let mut block = consensus.build_header_only_block_with_parents(2.into(), vec![config.genesis.hash]);
    block.header.parents_by_level.set_direct_parents(vec![1.into(), config.genesis.hash]);

    let BlockValidationFutures { block_task, virtual_state_task } = consensus.validate_and_insert_block(block.to_immutable());
    match virtual_state_task.await {
        Err(RuleError::InvalidParentsRelation(a, b)) => {
            assert_eq!(a, config.genesis.hash);
            assert_eq!(b, 1.into());
            // Assert that block task returns the same error as well
            assert_match!(block_task.await, Err(RuleError::InvalidParentsRelation(_, _)));
        }
        res => {
            panic!("Unexpected result: {res:?}")
        }
    }

    consensus.shutdown(wait_handles);
}

#[tokio::test]
async fn missing_parents_test() {
    init_allocator_with_default_settings();
    let config = ConfigBuilder::new(MAINNET_PARAMS).skip_proof_of_work().build();
    let consensus = TestConsensus::new(&config);
    let wait_handles = consensus.init();
    let mut block = consensus.build_header_only_block_with_parents(1.into(), vec![config.genesis.hash]);
    block.header.parents_by_level.set_direct_parents(vec![0.into()]);

    let BlockValidationFutures { block_task, virtual_state_task } = consensus.validate_and_insert_block(block.to_immutable());
    match virtual_state_task.await {
        Err(RuleError::MissingParents(missing)) => {
            assert_eq!(missing, vec![0.into()]);
            // Assert that block task returns the same error as well
            assert_match!(block_task.await, Err(RuleError::MissingParents(_)));
        }
        res => {
            panic!("Unexpected result: {res:?}")
        }
    }

    consensus.shutdown(wait_handles);
}

// Errors such as ErrTimeTooOld which happen after DAA and PoW validation should set the block
// as a known invalid.
#[tokio::test]
async fn known_invalid_test() {
    init_allocator_with_default_settings();
    let config = ConfigBuilder::new(MAINNET_PARAMS).skip_proof_of_work().build();
    let consensus = TestConsensus::new(&config);
    let wait_handles = consensus.init();
    let mut block = consensus.build_header_only_block_with_parents(1.into(), vec![config.genesis.hash]);
    block.header.timestamp -= 1;

    match consensus.validate_and_insert_block(block.clone().to_immutable()).virtual_state_task.await {
        Err(RuleError::TimeTooOld(_, _)) => {}
        res => {
            panic!("Unexpected result: {res:?}")
        }
    }

    match consensus.validate_and_insert_block(block.to_immutable()).virtual_state_task.await {
        Err(RuleError::KnownInvalid) => {}
        res => {
            panic!("Unexpected result: {res:?}")
        }
    }

    consensus.shutdown(wait_handles);
}

#[tokio::test]
async fn median_time_test() {
    init_allocator_with_default_settings();
    struct Test {
        name: &'static str,
        config: Config,
    }

    let tests = vec![Test {
        name: "MAINNET with sampled window",
        config: ConfigBuilder::new(MAINNET_PARAMS)
            .skip_proof_of_work()
            .edit_consensus_params(|p| {
                p.crescendo_activation = ForkActivation::always();
                p.timestamp_deviation_tolerance = 120;
                p.past_median_time_sample_rate = 3;
                p.past_median_time_window_size = (2 * 120 - 1) / 3;
            })
            .build(),
    }];

    for test in tests {
        let consensus = TestConsensus::new(&test.config);
        let wait_handles = consensus.init();

        let num_blocks = test.config.past_median_time_window_size as u64 * test.config.past_median_time_sample_rate();
        let timestamp_deviation_tolerance = test.config.timestamp_deviation_tolerance;
        for i in 1..(num_blocks + 1) {
            let parent = if i == 1 { test.config.genesis.hash } else { (i - 1).into() };
            let mut block = consensus.build_header_only_block_with_parents(i.into(), vec![parent]);
            block.header.timestamp = test.config.genesis.timestamp + i;
            consensus.validate_and_insert_block(block.to_immutable()).virtual_state_task.await.unwrap();
        }

        let mut block = consensus.build_header_only_block_with_parents((num_blocks + 2).into(), vec![num_blocks.into()]);
        // We set the timestamp to be less than the median time and expect the block to be rejected
        block.header.timestamp = test.config.genesis.timestamp + num_blocks - timestamp_deviation_tolerance - 1;
        match consensus.validate_and_insert_block(block.to_immutable()).virtual_state_task.await {
            Err(RuleError::TimeTooOld(_, _)) => {}
            res => {
                panic!("{}: Unexpected result: {:?}", test.name, res)
            }
        }

        let mut block = consensus.build_header_only_block_with_parents((num_blocks + 3).into(), vec![num_blocks.into()]);
        // We set the timestamp to be the exact median time and expect the block to be rejected
        block.header.timestamp = test.config.genesis.timestamp + num_blocks - timestamp_deviation_tolerance;
        match consensus.validate_and_insert_block(block.to_immutable()).virtual_state_task.await {
            Err(RuleError::TimeTooOld(_, _)) => {}
            res => {
                panic!("{}: Unexpected result: {:?}", test.name, res)
            }
        }

        let mut block = consensus.build_header_only_block_with_parents((num_blocks + 4).into(), vec![(num_blocks).into()]);
        // We set the timestamp to be bigger than the median time and expect the block to be inserted successfully.
        block.header.timestamp = test.config.genesis.timestamp + timestamp_deviation_tolerance + 1;
        consensus.validate_and_insert_block(block.to_immutable()).virtual_state_task.await.unwrap();

        consensus.shutdown(wait_handles);
    }
}

#[tokio::test]
async fn mergeset_size_limit_test() {
    init_allocator_with_default_settings();
    let config = ConfigBuilder::new(MAINNET_PARAMS).skip_proof_of_work().build();
    let consensus = TestConsensus::new(&config);
    let wait_handles = consensus.init();

    let num_blocks_per_chain = config.mergeset_size_limit() + 1;

    let mut tip1_hash = config.genesis.hash;
    for i in 1..(num_blocks_per_chain + 1) {
        let block = consensus.build_header_only_block_with_parents(i.into(), vec![tip1_hash]);
        tip1_hash = block.header.hash;
        consensus.validate_and_insert_block(block.to_immutable()).virtual_state_task.await.unwrap();
    }

    let mut tip2_hash = config.genesis.hash;
    for i in (num_blocks_per_chain + 2)..(2 * num_blocks_per_chain + 1) {
        let block = consensus.build_header_only_block_with_parents(i.into(), vec![tip2_hash]);
        tip2_hash = block.header.hash;
        consensus.validate_and_insert_block(block.to_immutable()).virtual_state_task.await.unwrap();
    }

    let block = consensus.build_header_only_block_with_parents((3 * num_blocks_per_chain + 1).into(), vec![tip1_hash, tip2_hash]);
    match consensus.validate_and_insert_block(block.to_immutable()).virtual_state_task.await {
        Err(RuleError::MergeSetTooBig(a, b)) => {
            assert_eq!(a, config.mergeset_size_limit() + 1);
            assert_eq!(b, config.mergeset_size_limit());
        }
        res => {
            panic!("Unexpected result: {res:?}")
        }
    }

    consensus.shutdown(wait_handles);
}

#[tokio::test]
async fn goref_custom_pruning_depth_test() {
    init_allocator_with_default_settings();
    json_test("testdata/dags_for_json_tests/goref_custom_pruning_depth", false).await
}

#[tokio::test]
async fn goref_notx_test() {
    init_allocator_with_default_settings();
    json_test("testdata/dags_for_json_tests/goref-notx-5000-blocks", false).await
}

#[tokio::test]
async fn goref_notx_concurrent_test() {
    init_allocator_with_default_settings();
    json_test("testdata/dags_for_json_tests/goref-notx-5000-blocks", true).await
}

#[tokio::test]
async fn goref_tx_small_test() {
    init_allocator_with_default_settings();
    json_test("testdata/dags_for_json_tests/goref-1060-tx-265-blocks", false).await
}

#[tokio::test]
async fn goref_tx_small_concurrent_test() {
    init_allocator_with_default_settings();
    json_test("testdata/dags_for_json_tests/goref-1060-tx-265-blocks", true).await
}

fn gzip_file_lines(path: &Path) -> impl Iterator<Item = String> + 'static {
    let file = common::open_file(path);
    let decoder = GzDecoder::new(file);
    BufReader::new(decoder).lines().map(|line| line.unwrap())
}

async fn json_test(file_path: &str, concurrency: bool) {
    kaspa_core::log::try_init_logger("info");
    let main_path = Path::new(file_path);
    let proof_exists = common::file_exists(&main_path.join("proof.json.gz"));

    let mut lines = gzip_file_lines(&main_path.join("blocks.json.gz"));
    let params = {
        let first_line = lines.next().unwrap();
        let parsed_params = if let Ok(override_params) = serde_json::from_str::<OverrideParams>(&first_line) {
            Some(DEVNET_PARAMS.override_params(override_params))
        } else {
            None
        };

        if let Some(mut params) = parsed_params {
            if !proof_exists {
                let second_line = lines.next().unwrap();
                let genesis_block = json_line_to_block(second_line);
                params.genesis = (genesis_block.header.as_ref(), DEVNET_PARAMS.genesis.coinbase_payload).into();
            }
            params
        } else {
            let genesis_block = json_line_to_block(first_line);
            let mut params = DEVNET_PARAMS;
            params.genesis = (genesis_block.header.as_ref(), params.genesis.coinbase_payload).into();
            params.min_difficulty_window_size = params.difficulty_window_size;
            params
        }
    };

    let mut config = Config::new(params);
    if proof_exists {
        config.process_genesis = false;
    }
    let config = Arc::new(config);

    let tick_service = Arc::new(TickService::default());
    let (notification_send, notification_recv) = unbounded();
    let subscription_context = SubscriptionContext::new();
    let tc = Arc::new(TestConsensus::with_notifier(&config, notification_send, subscription_context.clone()));
    let notify_service = Arc::new(NotifyService::new(tc.notification_root(), notification_recv, subscription_context.clone()));

    // External storage for storing block bodies. This allows separating header and body processing phases
    let (_external_db_lifetime, external_storage) = create_temp_db!(ConnBuilder::default().with_files_limit(10));
    let external_block_store = DbBlockTransactionsStore::new(external_storage, CachePolicy::Count(config.perf.block_data_cache_size));
    let (_utxoindex_db_lifetime, utxoindex_db) = create_temp_db!(ConnBuilder::default().with_files_limit(10));
    let consensus_manager = Arc::new(ConsensusManager::new(Arc::new(TestConsensusFactory::new(tc.clone()))));
    let utxoindex = UtxoIndex::new(consensus_manager.clone(), utxoindex_db, false).unwrap();
    let index_service = Arc::new(IndexService::new(
        &notify_service.notifier(),
        subscription_context.clone(),
        Some(UtxoIndexProxy::new(utxoindex.clone())),
    ));

    let async_runtime = Arc::new(AsyncRuntime::new(2));
    async_runtime.register(tick_service.clone());
    async_runtime.register(notify_service.clone());
    async_runtime.register(index_service.clone());
    async_runtime.register(Arc::new(ConsensusMonitor::new(tc.processing_counters().clone(), tick_service)));

    let core = Arc::new(Core::new());
    core.bind(consensus_manager);
    core.bind(async_runtime);
    let joins = core.start();

    let pruning_point = if proof_exists {
        let proof_lines = gzip_file_lines(&main_path.join("proof.json.gz"));
        let proof = proof_lines
            .map(|line| {
                let rpc_headers: Vec<RpcHeader> = serde_json::from_str(&line).unwrap();
                rpc_headers.iter().map(|rh| Arc::new(rh.try_into().unwrap())).collect_vec()
            })
            .collect_vec();

        let trusted_blocks = gzip_file_lines(&main_path.join("trusted.json.gz")).map(json_line_to_trusted_block).collect_vec();
        tc.apply_pruning_proof(proof, &trusted_blocks, &[]).unwrap();

        let past_pruning_points =
            gzip_file_lines(&main_path.join("past-pps.json.gz")).map(|line| json_line_to_block(line).header).collect_vec();
        let pruning_point = past_pruning_points.last().unwrap().hash;

        tc.import_pruning_points(past_pruning_points).unwrap();

        info!("Processing {} trusted blocks...", trusted_blocks.len());
        for tb in trusted_blocks.into_iter() {
            tc.validate_and_insert_trusted_block(tb).virtual_state_task.await.unwrap();
        }
        Some(pruning_point)
    } else {
        None
    };

    info!("Processing block headers...");

    if concurrency {
        let chunks = lines.chunks(1000);
        let mut iter = chunks.into_iter();
        let chunk = iter.next().unwrap();
        let mut prev_joins = submit_header_chunk(&tc, &external_block_store, chunk);

        for chunk in iter {
            let current_joins = submit_header_chunk(&tc, &external_block_store, chunk);
            let statuses = try_join_all(prev_joins).await.unwrap();
            assert!(statuses.iter().all(|s| s.is_header_only()));
            prev_joins = current_joins;
        }

        let statuses = try_join_all(prev_joins).await.unwrap();
        assert!(statuses.iter().all(|s| s.is_header_only()));
    } else {
        for line in lines {
            let block = json_line_to_block(line);
            let hash = block.header.hash;
            // Test our hashing implementation vs the hash accepted from the json source
            assert_eq!(hashing::header::hash(&block.header), hash, "header hashing for block {hash} failed");

            external_block_store.insert(hash, block.transactions).unwrap();
            let block = Block::from_header_arc(block.header);
            let status =
                tc.validate_and_insert_block(block).virtual_state_task.await.unwrap_or_else(|e| panic!("block {hash} failed: {e}"));
            assert!(status.is_header_only());
        }
    }

    if proof_exists {
        info!("Importing the UTXO set...");
        let mut multiset = MuHash::new();
        for outpoint_utxo_pairs in gzip_file_lines(&main_path.join("pp-utxo.json.gz")).map(json_line_to_utxo_pairs) {
            tc.append_imported_pruning_point_utxos(&outpoint_utxo_pairs, &mut multiset);
        }

        tc.import_pruning_point_utxo_set(pruning_point.unwrap(), multiset).unwrap();
        utxoindex.write().resync().unwrap();
        // TODO: Add consensus validation that the pruning point is actually the right block according to the rules (in pruning depth etc).
    }

    let missing_bodies = tc.get_missing_block_body_hashes(tc.get_headers_selected_tip()).unwrap();

    info!("Processing {} block bodies...", missing_bodies.len());

    if concurrency {
        let chunks = missing_bodies.into_iter().chunks(1000);
        let mut iter = chunks.into_iter();
        let chunk = iter.next().unwrap();
        let mut prev_joins = submit_body_chunk(&tc, &external_block_store, chunk);

        for chunk in iter {
            let current_joins = submit_body_chunk(&tc, &external_block_store, chunk);
            let statuses = try_join_all(prev_joins).await.unwrap();
            assert!(statuses.iter().all(|s| s.is_utxo_valid_or_pending()));
            prev_joins = current_joins;
        }

        let statuses = try_join_all(prev_joins).await.unwrap();
        assert!(statuses.iter().all(|s| s.is_utxo_valid_or_pending()));
    } else {
        for hash in missing_bodies {
            let block = Block::from_arcs(tc.get_header(hash).unwrap(), external_block_store.get(hash).unwrap());
            let status =
                tc.validate_and_insert_block(block).virtual_state_task.await.unwrap_or_else(|e| panic!("block {hash} failed: {e}"));
            assert!(status.is_utxo_valid_or_pending());
        }
    }

    core.shutdown();
    core.join(joins);

    // Assert that at least one body tip was resolved with valid UTXO
    assert!(tc.body_tips().iter().copied().any(|h| tc.block_status(h) == BlockStatus::StatusUTXOValid));
    // Assert that the indexed selected chain store matches the virtual chain obtained
    // through the reachability iterator
    assert_selected_chain_store_matches_virtual_chain(&tc);
    let virtual_utxos: HashSet<TransactionOutpoint> =
        HashSet::from_iter(tc.get_virtual_utxos(None, usize::MAX, false).into_iter().map(|(outpoint, _)| outpoint));
    let utxoindex_utxos = utxoindex.read().get_all_outpoints().unwrap();
    assert_eq!(virtual_utxos.len(), utxoindex_utxos.len());
    assert!(virtual_utxos.is_subset(&utxoindex_utxos));
    assert!(utxoindex_utxos.is_subset(&virtual_utxos));
}

fn submit_header_chunk(
    tc: &TestConsensus,
    external_block_store: &DbBlockTransactionsStore,
    chunk: impl Iterator<Item = String>,
) -> Vec<impl Future<Output = BlockProcessResult<BlockStatus>>> {
    let mut futures = Vec::new();
    for line in chunk {
        let block = json_line_to_block(line);
        external_block_store.insert(block.hash(), block.transactions).unwrap();
        let block = Block::from_header_arc(block.header);
        let f = tc.validate_and_insert_block(block).virtual_state_task;
        futures.push(f);
    }
    futures
}

fn submit_body_chunk(
    tc: &TestConsensus,
    external_block_store: &DbBlockTransactionsStore,
    chunk: impl Iterator<Item = Hash>,
) -> Vec<impl Future<Output = BlockProcessResult<BlockStatus>>> {
    let mut futures = Vec::new();
    for hash in chunk {
        let block = Block::from_arcs(tc.get_header(hash).unwrap(), external_block_store.get(hash).unwrap());
        let f = tc.validate_and_insert_block(block).virtual_state_task;
        futures.push(f);
    }
    futures
}

#[tokio::test]
async fn bounded_merge_depth_test() {
    init_allocator_with_default_settings();
    let config = ConfigBuilder::new(DEVNET_PARAMS)
        .skip_proof_of_work()
        .edit_consensus_params(|p| {
            p.ghostdag_k = 5;
            p.merge_depth = 7;
        })
        .build();

    assert!((config.ghostdag_k() as u64) < config.merge_depth(), "K must be smaller than merge depth for this test to run");

    let consensus = TestConsensus::new(&config);
    let wait_handles = consensus.init();

    let mut selected_chain = vec![config.genesis.hash];
    for i in 1..(config.merge_depth + 3) {
        let hash: Hash = (i + 1).into();
        consensus.add_header_only_block_with_parents(hash, vec![*selected_chain.last().unwrap()]).await.unwrap();
        selected_chain.push(hash);
    }

    // The length of block_chain_2 is shorter by one than selected_chain, so selected_chain will remain the selected chain.
    let mut block_chain_2 = vec![config.genesis.hash];
    for i in 1..(config.merge_depth + 2) {
        let hash: Hash = (i + config.merge_depth + 3).into();
        consensus.add_header_only_block_with_parents(hash, vec![*block_chain_2.last().unwrap()]).await.unwrap();
        block_chain_2.push(hash);
    }

    // The merge depth root belongs to selected_chain, and block_chain_2[1] is red and doesn't have it in its past, and is not in the
    // past of any kosherizing block, so we expect the next block to be rejected.
    match consensus.add_header_only_block_with_parents(100.into(), vec![block_chain_2[1], *selected_chain.last().unwrap()]).await {
        Err(RuleError::ViolatingBoundedMergeDepth) => {}
        res => panic!("Unexpected result: {res:?}"),
    }

    // A block that points to tip of both chains will be rejected for similar reasons (since block_chain_2 tip is also red).
    match consensus
        .add_header_only_block_with_parents(101.into(), vec![*block_chain_2.last().unwrap(), *selected_chain.last().unwrap()])
        .await
    {
        Err(RuleError::ViolatingBoundedMergeDepth) => {}
        res => panic!("Unexpected result: {res:?}"),
    }

    let kosherizing_hash: Hash = 102.into();
    // This will pass since now genesis is the mutual merge depth root.
    consensus
        .add_header_only_block_with_parents(
            kosherizing_hash,
            vec![block_chain_2[block_chain_2.len() - 3], selected_chain[selected_chain.len() - 3]],
        )
        .await
        .unwrap();

    let point_at_blue_kosherizing: Hash = 103.into();
    // We expect it to pass because all of the reds are in the past of a blue kosherizing block.
    consensus
        .add_header_only_block_with_parents(point_at_blue_kosherizing, vec![kosherizing_hash, *selected_chain.last().unwrap()])
        .await
        .unwrap();

    // We extend the selected chain until kosherizing_hash will be red from the virtual POV.
    for i in 0..config.ghostdag_k() {
        let hash = Hash::from_u64_word((i + 1) as u64 * 1000);
        consensus.add_header_only_block_with_parents(hash, vec![*selected_chain.last().unwrap()]).await.unwrap();
        selected_chain.push(hash);
    }

    // Since kosherizing_hash is now red, we expect this to fail.
    match consensus.add_header_only_block_with_parents(1200.into(), vec![kosherizing_hash, *selected_chain.last().unwrap()]).await {
        Err(RuleError::ViolatingBoundedMergeDepth) => {}
        res => panic!("Unexpected result: {res:?}"),
    }

    // point_at_blue_kosherizing is kosherizing kosherizing_hash, so this should pass.
    consensus
        .add_header_only_block_with_parents(1201.into(), vec![point_at_blue_kosherizing, *selected_chain.last().unwrap()])
        .await
        .unwrap();

    consensus.shutdown(wait_handles);
}

#[tokio::test]
async fn difficulty_test() {
    init_allocator_with_default_settings();
    async fn add_block(consensus: &TestConsensus, block_time: Option<u64>, parents: Vec<Hash>) -> Header {
        let selected_parent = consensus.ghostdag_manager().find_selected_parent(parents.iter().copied());
        let block_time = block_time.unwrap_or_else(|| {
            consensus.headers_store().get_timestamp(selected_parent).unwrap() + consensus.params().target_time_per_block()
        });
        let mut header = consensus.build_header_with_parents(new_unique(), parents);
        header.timestamp = block_time;
        consensus.validate_and_insert_block(Block::new(header.clone(), vec![])).virtual_state_task.await.unwrap();
        header
    }

    fn past_median_time(consensus: &TestConsensus, parents: &[Hash]) -> u64 {
        let ghostdag_data = consensus.ghostdag_manager().ghostdag(parents);
        consensus.window_manager().calc_past_median_time(&ghostdag_data).unwrap().0
    }

    async fn add_block_with_min_time(consensus: &TestConsensus, parents: Vec<Hash>) -> Header {
        let pmt = past_median_time(consensus, &parents[..]);
        add_block(consensus, Some(pmt + 1), parents).await
    }

    fn compare_bits(a: u32, b: u32) -> Ordering {
        Uint256::from_compact_target_bits(a).cmp(&Uint256::from_compact_target_bits(b))
    }

    fn full_window_bits(consensus: &TestConsensus, hash: Hash) -> u32 {
        let window_size = consensus.params().difficulty_window_size * consensus.params().difficulty_sample_rate() as usize;
        let ghostdag_data = &consensus.ghostdag_store().get_data(hash).unwrap();
        let window = consensus.window_manager().block_window(ghostdag_data, WindowType::VaryingWindow(window_size)).unwrap();
        assert_eq!(window.blocks.len(), window_size);
        let daa_window = consensus.window_manager().calc_daa_window(ghostdag_data, window);
        consensus.window_manager().calculate_difficulty_bits(ghostdag_data, &daa_window)
    }

    struct Test {
        name: &'static str,
        enabled: bool,
        config: Config,
    }

    const SAMPLED_WINDOW_SIZE: usize = 11;
    const SAMPLE_RATE: u64 = 6;
    const PMT_DEVIATION_TOLERANCE: u64 = 20;
    const PMT_SAMPLE_RATE: u64 = 3;
    const PMT_SAMPLED_WINDOW_SIZE: usize = 13;
    const HIGH_BPS_SAMPLED_WINDOW_SIZE: usize = 12;
    const HIGH_BPS: u64 = 4;
    let tests = [
        Test {
            name: "MAINNET with sampled window",
            enabled: true,
            config: ConfigBuilder::new(MAINNET_PARAMS)
                .skip_proof_of_work()
                .edit_consensus_params(|p| {
                    p.ghostdag_k = 1;
                    p.ghostdag_k = 1;
                    p.difficulty_window_size = SAMPLED_WINDOW_SIZE;
                    p.difficulty_sample_rate = SAMPLE_RATE;
                    p.crescendo_activation = ForkActivation::always();
                    // Define past median time so that calls to add_block_with_min_time create blocks
                    // which timestamps fit within the min-max timestamps found in the difficulty window
                    p.past_median_time_sample_rate = PMT_SAMPLE_RATE;
                    p.past_median_time_window_size = PMT_SAMPLED_WINDOW_SIZE;
                    p.timestamp_deviation_tolerance = PMT_DEVIATION_TOLERANCE;
                })
                .build(),
        },
        Test {
            name: "MAINNET with sampled window & high BPS",
            enabled: false,
            config: ConfigBuilder::new(MAINNET_PARAMS)
                .skip_proof_of_work()
                .edit_consensus_params(|p| {
                    p.ghostdag_k = 1;
                    p.ghostdag_k = 1;
                    p.target_time_per_block /= HIGH_BPS;
                    p.difficulty_window_size = HIGH_BPS_SAMPLED_WINDOW_SIZE;
                    p.difficulty_sample_rate = SAMPLE_RATE * HIGH_BPS;
                    p.crescendo_activation = ForkActivation::always();
                    // Define past median time so that calls to add_block_with_min_time create blocks
                    // which timestamps fit within the min-max timestamps found in the difficulty window
                    p.past_median_time_sample_rate = PMT_SAMPLE_RATE * HIGH_BPS;
                    p.past_median_time_window_size = PMT_SAMPLED_WINDOW_SIZE;
                    p.timestamp_deviation_tolerance = PMT_DEVIATION_TOLERANCE;
                })
                .build(),
        },
    ];

    kaspa_core::log::try_init_logger("info");
    for test in tests.iter().filter(|x| x.enabled) {
        let consensus = TestConsensus::new(&test.config);
        let wait_handles = consensus.init();

        let sample_rate = test.config.difficulty_sample_rate();
        let expanded_window_size = test.config.difficulty_window_size * sample_rate as usize;

        let fake_genesis = Header {
            hash: test.config.genesis.hash,
            version: 0,
            parents_by_level: Vec::<Vec<Hash>>::new().try_into().unwrap(),
            hash_merkle_root: 0.into(),
            accepted_id_merkle_root: 0.into(),
            utxo_commitment: 0.into(),
            timestamp: 0,
            bits: 0,
            nonce: 0,
            daa_score: 0,
            blue_work: 0.into(),
            blue_score: 0,
            pruning_point: 0.into(),
        };

        // Stage 0
        info!("{} - Stage 0", test.name);
        let mut tip = fake_genesis;
        for i in 0..expanded_window_size {
            tip = add_block(&consensus, None, vec![tip.hash]).await;
            assert_eq!(
                tip.bits, test.config.genesis.bits,
                "{}: {} until first DAA window is created difficulty should remain unchanged",
                test.name, i
            );
        }

        // Stage 1
        info!("{} - Stage 1", test.name);
        for _ in 0..expanded_window_size + 10 {
            tip = add_block(&consensus, None, vec![tip.hash]).await;
            assert_eq!(
                tip.bits, test.config.genesis.bits,
                "{}: block rate wasn't changed so difficulty is not expected to change",
                test.name
            );
        }
        let stage_1_bits = full_window_bits(&consensus, tip.hash);

        // Stage 2
        // Add exactly one block in the past to the window
        info!("{} - Stage 2", test.name);
        for _ in 0..sample_rate {
            if (tip.daa_score + 1).is_multiple_of(sample_rate) {
                // This block should be part of the sampled window
                let block_in_the_past = add_block_with_min_time(&consensus, vec![tip.hash]).await;
                tip = block_in_the_past;
                break;
            } else {
                tip = add_block(&consensus, None, vec![tip.hash]).await;
            }
        }
        [(tip.bits, test.config.genesis.bits), (full_window_bits(&consensus, tip.hash), stage_1_bits)].iter().for_each(|(a, b)| {
            assert_eq!(*a, *b, "{}: block_in_the_past shouldn't affect its own difficulty, but only its future", test.name);
        });
        for _ in 0..sample_rate {
            tip = add_block(&consensus, None, vec![tip.hash]).await;
        }
        let stage_2_bits = full_window_bits(&consensus, tip.hash);
        [(tip.bits, test.config.genesis.bits), (stage_2_bits, stage_1_bits)].iter().for_each(|(a, b)| {
            assert_eq!(
                compare_bits(*a, *b),
                Ordering::Less,
                "{}: block_in_the_past should affect the difficulty of its future",
                test.name
            );
        });
        let one_block_in_the_past_bits = tip.bits;

        // Stage 3
        // Increase block rate to increase difficulty
        info!("{} - Stage 3", test.name);
        for _ in 0..expanded_window_size {
            let prev_bits = tip.bits;
            tip = add_block_with_min_time(&consensus, vec![tip.hash]).await;
            assert!(
                compare_bits(tip.bits, prev_bits) != Ordering::Greater,
                "{}: because we're increasing the block rate, the difficulty can't decrease",
                test.name
            );
        }
        let stage_3_bits = full_window_bits(&consensus, tip.hash);
        [(tip.bits, one_block_in_the_past_bits), (stage_3_bits, stage_2_bits)].iter().for_each(|(a, b)| {
            assert_eq!(
                compare_bits(*a, *b),
                Ordering::Less,
                "{}: since we increased the block rate in the whole window, we expect the difficulty to be increased",
                test.name
            );
        });

        // Stage 4
        // Add blocks until difficulty stabilizes
        info!("{} - Stage 4", test.name);
        let mut same_bits_count = 0;
        while same_bits_count < expanded_window_size + 1 {
            let prev_bits = tip.bits;
            tip = add_block(&consensus, None, vec![tip.hash]).await;
            if tip.bits == prev_bits {
                same_bits_count += 1;
            } else {
                same_bits_count = 0;
            }
        }
        let stage_4_bits = full_window_bits(&consensus, tip.hash);

        // Stage 5
        // Add a slow block
        info!("{} - Stage 5", test.name);
        let pre_slow_block_bits = tip.bits;
        for _ in 0..sample_rate {
            if (tip.daa_score + 1).is_multiple_of(sample_rate) {
                // This block should be part of the sampled window
                let slow_block_time = tip.timestamp + test.config.target_time_per_block() * 3;
                let slow_block = add_block(&consensus, Some(slow_block_time), vec![tip.hash]).await;
                tip = slow_block;
                break;
            } else {
                tip = add_block(&consensus, None, vec![tip.hash]).await;
            }
        }
        [(tip.bits, pre_slow_block_bits), (full_window_bits(&consensus, tip.hash), stage_4_bits)].iter().for_each(|(a, b)| {
            assert_eq!(*a, *b, "{}: the difficulty should change only when slow_block is in the past", test.name);
        });

        for _ in 0..sample_rate {
            tip = add_block(&consensus, None, vec![tip.hash]).await;
        }
        let stage_5_bits = full_window_bits(&consensus, tip.hash);
        [(tip.bits, pre_slow_block_bits), (stage_5_bits, stage_4_bits)].iter().for_each(|(a, b)| {
            assert_eq!(
                compare_bits(*a, *b),
                Ordering::Greater,
                "{}: block rate was decreased due to slow_block, so we expected difficulty to be reduced",
                test.name
            );
        });

        // Stage 6
        // Here we create two chains: a chain of blue blocks, and a chain of red blocks with
        // very low timestamps. Because the red blocks should be part of the difficulty
        // window, their low timestamps should lower the difficulty, and we check it by
        // comparing the bits of two blocks with the same blue score, one with the red
        // blocks in its past and one without.
        info!("{} - Stage 6", test.name);
        let split_hash = tip.hash;
        let mut blue_tip_hash = split_hash;
        for _ in 0..expanded_window_size {
            blue_tip_hash = add_block(&consensus, None, vec![blue_tip_hash]).await.hash;
        }

        let split_hash = tip.hash;
        let mut red_tip_hash = split_hash;
        let red_chain_len = max(sample_rate as usize * 2, 10);
        for _ in 0..red_chain_len {
            red_tip_hash = add_block(&consensus, None, vec![red_tip_hash]).await.hash;
        }

        let tip_with_red_past = add_block(&consensus, None, vec![red_tip_hash, blue_tip_hash]).await;
        let tip_without_red_past = add_block(&consensus, None, vec![blue_tip_hash]).await;
        [
            (tip_with_red_past.bits, tip_without_red_past.bits),
            (full_window_bits(&consensus, tip_with_red_past.hash), full_window_bits(&consensus, tip_without_red_past.hash)),
        ]
        .iter()
        .for_each(|(a, b)| {
            assert_eq!(
                compare_bits(*a, *b),
                Ordering::Less,
                "{}: we expect the red blocks to increase the difficulty of tip_with_red_past",
                test.name
            );
        });

        // Stage 7
        // We repeat the test, but now we make the blue chain longer in order to filter
        // out the red blocks from the window, and check that the red blocks don't
        // affect the difficulty.
        info!("{} - Stage 7", test.name);
        blue_tip_hash = split_hash;
        for _ in 0..expanded_window_size + red_chain_len + sample_rate as usize {
            blue_tip_hash = add_block(&consensus, None, vec![blue_tip_hash]).await.hash;
        }

        red_tip_hash = split_hash;
        for _ in 0..red_chain_len {
            red_tip_hash = add_block(&consensus, None, vec![red_tip_hash]).await.hash;
        }

        let tip_with_red_past = add_block(&consensus, None, vec![red_tip_hash, blue_tip_hash]).await;
        let tip_without_red_past = add_block(&consensus, None, vec![blue_tip_hash]).await;
        [
            (tip_with_red_past.bits, tip_without_red_past.bits),
            (full_window_bits(&consensus, tip_with_red_past.hash), full_window_bits(&consensus, tip_without_red_past.hash)),
        ]
        .iter()
        .for_each(|(a, b)| {
            assert_eq!(*a, *b, "{}: we expect the red blocks to not affect the difficulty of tip_with_red_past", test.name);
        });

        consensus.shutdown(wait_handles);
    }
}

#[tokio::test]
async fn selected_chain_test() {
    init_allocator_with_default_settings();
    kaspa_core::log::try_init_logger("info");

    let config = ConfigBuilder::new(MAINNET_PARAMS)
        .skip_proof_of_work()
        .edit_consensus_params(|p| {
            p.min_difficulty_window_size = p.difficulty_window_size;
        })
        .build();
    let consensus = TestConsensus::new(&config);
    let wait_handles = consensus.init();

    consensus.add_utxo_valid_block_with_parents(1.into(), vec![config.genesis.hash], vec![]).await.unwrap();
    for i in 2..7 {
        let hash = i.into();
        consensus.add_utxo_valid_block_with_parents(hash, vec![(i - 1).into()], vec![]).await.unwrap();
    }
    consensus.add_utxo_valid_block_with_parents(7.into(), vec![1.into()], vec![]).await.unwrap(); // Adding a non chain block shouldn't affect the selected chain store.

    assert_eq!(consensus.selected_chain_store.read().get_by_index(0).unwrap(), config.genesis.hash);
    for i in 1..7 {
        assert_eq!(consensus.selected_chain_store.read().get_by_index(i).unwrap(), i.into());
    }
    assert!(consensus.selected_chain_store.read().get_by_index(7).is_err());

    consensus.add_utxo_valid_block_with_parents(8.into(), vec![config.genesis.hash], vec![]).await.unwrap();
    for i in 9..15 {
        let hash = i.into();
        consensus.add_utxo_valid_block_with_parents(hash, vec![(i - 1).into()], vec![]).await.unwrap();
    }

    assert_eq!(consensus.selected_chain_store.read().get_by_index(0).unwrap(), config.genesis.hash);
    for i in 1..8 {
        assert_eq!(consensus.selected_chain_store.read().get_by_index(i).unwrap(), (i + 7).into());
    }
    assert!(consensus.selected_chain_store.read().get_by_index(8).is_err());

    // We now check a situation where there's a shorter selected chain (3 blocks) with more blue work
    for i in 15..23 {
        consensus.add_utxo_valid_block_with_parents(i.into(), vec![config.genesis.hash], vec![]).await.unwrap();
    }
    consensus.add_utxo_valid_block_with_parents(23.into(), (15..23).map(|i| i.into()).collect_vec(), vec![]).await.unwrap();

    assert_eq!(consensus.selected_chain_store.read().get_by_index(0).unwrap(), config.genesis.hash);
    assert_eq!(consensus.selected_chain_store.read().get_by_index(1).unwrap(), 22.into()); // We expect 23's selected parent to be 22 because of GHOSTDAG tie-breaking rules.
    assert_eq!(consensus.selected_chain_store.read().get_by_index(2).unwrap(), 23.into());
    assert!(consensus.selected_chain_store.read().get_by_index(3).is_err());
    assert_selected_chain_store_matches_virtual_chain(&consensus);

    consensus.shutdown(wait_handles);
}

fn assert_selected_chain_store_matches_virtual_chain(consensus: &TestConsensus) {
    let pruning_point = consensus.pruning_point();
    let iter1 = selected_chain_store_iterator(consensus, pruning_point);
    let iter2 = consensus.reachability_service().backward_chain_iterator(consensus.get_sink(), pruning_point, false);
    itertools::assert_equal(iter1, iter2);
}

fn selected_chain_store_iterator(consensus: &TestConsensus, pruning_point: Hash) -> impl Iterator<Item = Hash> + '_ {
    let selected_chain_read = consensus.selected_chain_store.read();
    let (idx, current) = selected_chain_read.get_tip().unwrap();
    std::iter::once(current)
        .chain((0..idx).rev().map(move |i| selected_chain_read.get_by_index(i).unwrap()))
        .take_while(move |&h| h != pruning_point)
}

// Minimal KIP-21 proof check for these activation tests: mine the virtual view into
// a chain block, reconstruct the target lane activity, and verify its SMT proof.
struct ChainSeqCommitLaneActivity {
    lane_key: Hash,
    activity_leaves: Vec<Hash>,
    contains_tx: bool,
}

fn chain_seq_commit_lane_activity_for_tx(
    consensus: &TestConsensus,
    accepting_block: Hash,
    tx: &Transaction,
) -> ChainSeqCommitLaneActivity {
    let target_id = tx.id();
    let target_lane = *tx.subnetwork_id.as_bytes();
    let mut activity_leaves = Vec::new();
    let mut contains_tx = false;
    let mut merge_idx = 0u32;

    for block_acceptance in consensus.get_block_acceptance_data(accepting_block).unwrap().iter() {
        let block_transactions = consensus.get_block_body(block_acceptance.block_hash).unwrap();
        for accepted in block_acceptance.accepted_transactions.iter() {
            let accepted_tx = &block_transactions[accepted.index_within_block as usize];
            assert_eq!(accepted_tx.id(), accepted.transaction_id);
            let lane_id = *accepted_tx.subnetwork_id.as_bytes();
            if lane_id == target_lane {
                activity_leaves.push(activity_leaf(&accepted.transaction_id, accepted_tx.version, merge_idx));
            }
            if accepted.transaction_id == target_id {
                contains_tx = true;
            }
            merge_idx += 1;
        }
    }

    ChainSeqCommitLaneActivity { lane_key: lane_key(&target_lane), activity_leaves, contains_tx }
}

fn chain_seq_commit_context_hash(consensus: &TestConsensus, accepting_block: Hash) -> Hash {
    let header = consensus.get_header(accepting_block).unwrap();
    let parent_header = consensus.get_header(header.direct_parents()[0]).unwrap();
    mergeset_context_hash(&MergesetContext {
        timestamp: parent_header.timestamp,
        daa_score: header.daa_score,
        blue_score: header.blue_score,
    })
}

fn assert_chain_seq_commit_lane(consensus: &TestConsensus, accepting_block: Hash, activity: &ChainSeqCommitLaneActivity) {
    let proof = consensus.seq_commit_lane_proof(accepting_block, activity.lane_key);
    verify_smt_metadata(
        &SmtMetadata {
            lanes_root: &proof.lanes_root,
            payload_and_ctx_digest: &proof.payload_and_ctx_digest,
            parent_seq_commit: &proof.parent_seq_commit,
        },
        proof.inactivity_shortcut,
        proof.expected_seq_commit,
        proof.parent_seq_commit,
    )
    .unwrap();

    let leaf = if activity.activity_leaves.is_empty() {
        proof
            .current_lane
            .map(|SeqCommitLaneEntry { tip: lane_tip, blue_score }| smt_leaf_hash(&SmtLeafInput { lane_tip: &lane_tip, blue_score }))
    } else {
        let parent_ref = proof.parent_lane_tip.unwrap_or(proof.parent_seq_commit);
        let activity_digest = activity_digest_lane(activity.activity_leaves.iter().copied());
        let context_hash = chain_seq_commit_context_hash(consensus, accepting_block);
        let lane_tip = lane_tip_next(&LaneTipInput {
            parent_ref: &parent_ref,
            lane_key: &activity.lane_key,
            activity_digest: &activity_digest,
            context_hash: &context_hash,
        });
        let stored_lane = proof.current_lane.expect("accepted lane activity must have a persisted SMT lane");
        assert_eq!(stored_lane.tip, lane_tip);
        assert_eq!(stored_lane.blue_score, proof.blue_score);
        Some(smt_leaf_hash(&SmtLeafInput { lane_tip: &lane_tip, blue_score: stored_lane.blue_score }))
    };

    assert!(proof.smt_proof.verify::<SeqCommitActiveNode>(&activity.lane_key, leaf, proof.lanes_root).unwrap());
}

fn assert_tx_in_chain_seq_commit(consensus: &TestConsensus, accepting_block: Hash, tx: &Transaction) {
    let activity = chain_seq_commit_lane_activity_for_tx(consensus, accepting_block, tx);
    assert!(activity.contains_tx, "tx {} is missing from chain seq-commit activity input", tx.id());
    assert_chain_seq_commit_lane(consensus, accepting_block, &activity);
}

fn assert_tx_not_in_chain_seq_commit(consensus: &TestConsensus, accepting_block: Hash, tx: &Transaction) {
    let activity = chain_seq_commit_lane_activity_for_tx(consensus, accepting_block, tx);
    assert!(!activity.contains_tx, "tx {} unexpectedly appears in chain seq-commit activity input", tx.id());
    assert_chain_seq_commit_lane(consensus, accepting_block, &activity);
}

#[tokio::test]
async fn seqcommit_sp_context_threshold_edge_test() {
    init_allocator_with_default_settings();

    // This test covers the selected-parent seqcommit context boundary documented in the comments around
    // validate_block_template_transaction, verify_expected_utxo_state, and calculate_utxo_state.
    //
    // Three-block chain:
    // target <- spend block with OpChainblockSeqCommit(target) <- child.
    //
    // The spend tx is valid when the spend block is built and chain-qualified, because both BBT and
    // verify_expected_utxo_state validate scripts using the spend block's selected parent as seqcommit
    // context. However, the spend block itself crosses the seqcommit threshold for the same target.
    // Therefore, when the child later replays the spend block as its selected parent, the spend tx must
    // remain accepted without re-running scripts in the child's UTXO-state calculation.
    //
    // If selected-parent transactions are replayed with full script checks, this test fails because the
    // spend tx is filtered out of the child's acceptance data.
    let target_hash: Hash = 1.into();
    let spend_block_hash: Hash = 2.into();
    let child_hash: Hash = 3.into();
    let redeem_script = ScriptBuilder::new()
        .add_data(&target_hash.as_bytes())
        .unwrap()
        .add_op(OpChainblockSeqCommit)
        .unwrap()
        .add_op(OpDrop)
        .unwrap()
        .add_op(OpTrue)
        .unwrap()
        .drain();
    let seqcommit_spk = pay_to_script_hash_script(&redeem_script);
    let initial_utxo = (
        TransactionOutpoint::new(100.into(), 0),
        UtxoEntry {
            amount: SOMPI_PER_KASPA,
            script_public_key: seqcommit_spk.clone(),
            block_daa_score: 0,
            is_coinbase: false,
            covenant_id: None,
        },
    );
    let initial_utxo_collection = [initial_utxo.clone()];

    let config = ConfigBuilder::new(DEVNET_PARAMS)
        .skip_proof_of_work()
        .edit_consensus_params(|p| {
            let mut genesis_multiset = MuHash::new();
            initial_utxo_collection.iter().for_each(|(outpoint, utxo)| {
                genesis_multiset.add_utxo(outpoint, utxo);
            });
            p.genesis.utxo_commitment = genesis_multiset.finalize();
            let genesis_header: Header = (&p.genesis).into();
            p.genesis.hash = genesis_header.hash;

            // Keep the threshold minimal so the selected-parent edge is reached by the next block.
            // KIP-21: the seqcommit look-back equals `finality_depth`; set it to 1 so a
            // single follow-up block is still within the threshold during template validation.
            p.finality_depth = 1;
        })
        .build();

    let consensus = TestConsensus::new(&config);
    let mut genesis_multiset = MuHash::new();
    consensus.append_imported_pruning_point_utxos(&initial_utxo_collection, &mut genesis_multiset);
    consensus.import_pruning_point_utxo_set(config.genesis.hash, genesis_multiset).unwrap();
    let wait_handles = consensus.init();

    let miner_data = MinerData::new(ScriptPublicKey::from_vec(0, vec![]), vec![]);

    // Mine the target block first so the seqcommit opcode can refer to a real chain ancestor.
    let status = consensus.add_utxo_valid_block_with_parents(target_hash, vec![config.genesis.hash], vec![]).await;
    assert!(matches!(status, Ok(BlockStatus::StatusUTXOValid)), "status = {:?}", status);

    let mut tx = Transaction::new(
        0,
        vec![TransactionInput::new(
            initial_utxo.0,
            pay_to_script_hash_signature_script(redeem_script, vec![]).expect("canonical signature script"),
            0,
            0,
        )],
        vec![TransactionOutput::new(initial_utxo.1.amount - 5000, ScriptPublicKey::from_vec(0, vec![OpTrue]))],
        0,
        SUBNETWORK_ID_NATIVE,
        0,
        vec![],
    );
    tx.finalize();
    let tx_id = tx.id();
    let mut tx = MutableTransaction::from_tx(tx);
    consensus.validate_mempool_transaction(&mut tx, &TransactionValidationArgs::default()).unwrap();
    let tx = tx.tx.unwrap_or_clone();

    let target_blue_score = consensus.get_header(target_hash).unwrap().blue_score;
    let threshold = config.finality_depth();
    assert!(seq_commit_within_threshold(target_blue_score, target_blue_score, threshold));

    // Build through the test BBT path. Since the spend block's selected parent is the target,
    // the seqcommit target is still within threshold during template validation.
    let spend_block = consensus.build_utxo_valid_block_with_parents(spend_block_hash, vec![target_hash], miner_data.clone(), vec![tx]);
    let spend_block_blue_score = spend_block.header.blue_score;
    assert_eq!(spend_block_blue_score, target_blue_score + threshold);
    assert!(!seq_commit_within_threshold(spend_block_blue_score, target_blue_score, threshold));

    let status = consensus.validate_and_insert_block(spend_block.to_immutable()).virtual_state_task.await;
    assert!(matches!(status, Ok(BlockStatus::StatusUTXOValid)), "status = {:?}", status);

    // The child accepts the spend block only if selected-parent tx replay skips script checks.
    let status = consensus.add_utxo_valid_block_with_parents(child_hash, vec![spend_block_hash], vec![]).await;
    assert!(matches!(status, Ok(BlockStatus::StatusUTXOValid)), "status = {:?}", status);
    let child_acceptance = consensus.get_block_acceptance_data(child_hash).unwrap();
    let spend_block_acceptance =
        child_acceptance.iter().find(|data| data.block_hash == spend_block_hash).expect("missing spend block acceptance data");
    assert!(spend_block_acceptance.accepted_transactions.iter().any(|accepted| accepted.transaction_id == tx_id));

    consensus.shutdown(wait_handles);
}

#[tokio::test]
async fn staging_consensus_lifecycle_test() {
    init_allocator_with_default_settings();
    let config = ConfigBuilder::new(MAINNET_PARAMS).build();

    let db_tempdir = get_kaspa_tempdir();
    let db_path = db_tempdir.path().to_owned();
    let consensus_db_dir = db_path.join("consensus");
    let meta_db_dir = db_path.join("meta");

    let meta_db = kaspa_database::prelude::ConnBuilder::default().with_db_path(meta_db_dir).with_files_limit(5).build().unwrap();

    let (notification_send, _notification_recv) = unbounded();
    let notification_root = Arc::new(ConsensusNotificationRoot::new(notification_send));
    let counters = Arc::new(ProcessingCounters::default());
    let tx_script_cache_counters = Arc::new(TxScriptCacheCounters::default());

    let consensus_factory = Arc::new(ConsensusFactory::new(
        meta_db,
        &config,
        consensus_db_dir,
        4,
        notification_root,
        counters,
        tx_script_cache_counters,
        200,
        Arc::new(MiningRules::default()),
        kaspa_database::prelude::RocksDbPreset::Default,
        kaspa_database::prelude::RocksDbPreset::Default.mem_budget(1.0),
        None,
        None,
    ));
    let consensus_manager = Arc::new(ConsensusManager::new(consensus_factory));

    let core = Arc::new(Core::new());
    core.bind(consensus_manager.clone());
    let joins = core.start();

    let staging = consensus_manager.new_staging_consensus();
    let staging_session = staging.session().await;
    let genesis_hash = config.genesis.hash;

    // A fresh staging consensus skips normal genesis processing, so genesis is
    // absent from both the headers store and the status store before import.
    assert!(staging_session.async_get_header(genesis_hash).await.is_err());
    assert_eq!(staging_session.async_get_block_status(genesis_hash).await, None);

    let mut genesis_header: Header = (&config.genesis).into();
    genesis_header.hash = genesis_hash;
    let genesis_header = Arc::new(genesis_header);
    staging_session.clone().spawn_blocking(move |c| c.import_pruning_points(vec![genesis_header])).await.unwrap();

    // Importing pruning points stores headers without assigning block statuses.
    // Header access must keep working for headers-proof IBD in this state.
    assert_eq!(staging_session.async_get_header(genesis_hash).await.unwrap().hash, genesis_hash);
    assert_eq!(staging_session.async_get_block_status(genesis_hash).await, None);

    drop(staging_session);
    staging.commit();
    core.shutdown();
    core.join(joins);
}

/// Tests the KIP-10 transaction introspection opcodes by verifying that:
/// 1. Transactions using these opcodes are accepted from genesis (DAA score 0)
/// 2. The introspection opcodes (like OpInputSpk) function correctly in transaction validation
///
/// KIP-10 is now enabled by default from the genesis block, allowing scripts to access
/// transaction data through introspection opcodes for advanced smart contract capabilities.
#[tokio::test]
async fn kip10_test() {
    use kaspa_consensus_core::subnets::SUBNETWORK_ID_NATIVE;
    use kaspa_txscript::opcodes::codes::{Op0, OpTxInputSpk};
    use kaspa_txscript::pay_to_script_hash_script;
    use kaspa_txscript::script_builder::ScriptBuilder;

    init_allocator_with_default_settings();

    // Create P2SH script that attempts to use OpInputSpk - this will be our test subject
    // The script should fail before KIP-10 activation and succeed after
    let redeem_script = ScriptBuilder::new()
            .add_op(Op0).unwrap() // Push 0 for input index
            .add_op(OpTxInputSpk).unwrap() // Get the input's script pubkey
            .drain();
    let spk = pay_to_script_hash_script(&redeem_script);

    // Set up initial UTXO with our test script
    let initial_utxo_collection = [(
        TransactionOutpoint::new(1.into(), 0),
        UtxoEntry {
            amount: SOMPI_PER_KASPA,
            script_public_key: spk.clone(),
            block_daa_score: 0,
            is_coinbase: false,
            covenant_id: None,
        },
    )];

    // Initialize consensus with KIP-10 activation point
    let config = ConfigBuilder::new(DEVNET_PARAMS)
        .skip_proof_of_work()
        .edit_consensus_params(|p| {
            let mut genesis_multiset = MuHash::new();
            initial_utxo_collection.iter().for_each(|(outpoint, utxo)| {
                genesis_multiset.add_utxo(outpoint, utxo);
            });
            p.genesis.utxo_commitment = genesis_multiset.finalize();
            let genesis_header: Header = (&p.genesis).into();
            p.genesis.hash = genesis_header.hash;

            p.crescendo_activation = ForkActivation::always();
        })
        .build();

    let consensus = TestConsensus::new(&config);
    let mut genesis_multiset = MuHash::new();
    consensus.append_imported_pruning_point_utxos(&initial_utxo_collection, &mut genesis_multiset);
    consensus.import_pruning_point_utxo_set(config.genesis.hash, genesis_multiset).unwrap();
    consensus.init();

    // Start from genesis block
    let index = 0;

    // Create transaction that attempts to use the KIP-10 opcode
    let mut tx = Transaction::new(
        0,
        vec![TransactionInput::new(
            initial_utxo_collection[0].0,
            ScriptBuilder::new().add_data(&redeem_script).unwrap().drain(),
            0,
            0,
        )],
        vec![TransactionOutput::new(initial_utxo_collection[0].1.amount - 5000, spk)],
        0,
        SUBNETWORK_ID_NATIVE,
        0,
        vec![],
    );
    tx.finalize();

    let mut tx = MutableTransaction::from_tx(tx);
    // This triggers storage mass population
    let _ = consensus.validate_mempool_transaction(&mut tx, &TransactionValidationArgs::default());
    let tx = tx.tx.unwrap_or_clone();
    // Verify the transaction with KIP-10 opcodes is accepted
    let tx_block_hash: Hash = (index + 1).into();
    let status = consensus.add_utxo_valid_block_with_parents(tx_block_hash, vec![config.genesis.hash], vec![tx.clone()]).await;
    assert!(matches!(status, Ok(BlockStatus::StatusUTXOValid)));

    // Mine virtual so seqcommit data is available in the SMT stores.
    let accepting_block: Hash = (index + 2).into();
    let status = consensus.add_utxo_valid_block_with_parents(accepting_block, vec![tx_block_hash], vec![]).await;
    assert!(matches!(status, Ok(BlockStatus::StatusUTXOValid)));
    assert_tx_in_chain_seq_commit(&consensus, accepting_block, &tx);
}

#[tokio::test]
async fn covenant_opcode_accepted_test() {
    let config = ConfigBuilder::new(DEVNET_PARAMS).skip_proof_of_work().edit_consensus_params(|p| p.coinbase_maturity = 0).build();

    let consensus = TestConsensus::new(&config);
    let wait_handles = consensus.init();

    // Mine a funding block whose reward will later pay to the covenant P2SH
    let mut next_id: u64 = 1;
    let mut tip = config.genesis.hash;

    // Redeem script that uses the OpCat covenant opcode
    let redeem_script = ScriptBuilder::new()
        .add_data(&[0xaa])
        .unwrap()
        .add_data(&[0xbb])
        .unwrap()
        .add_op(OpCat)
        .unwrap()
        .add_data(&[0xaa, 0xbb])
        .unwrap()
        .add_op(OpEqual)
        .unwrap()
        .drain();
    let miner_spk = pay_to_script_hash_script(&redeem_script);

    // First block sets the miner script to the covenant P2SH
    let block1_hash = next_id.into();
    let block1 =
        consensus.build_utxo_valid_block_with_parents(block1_hash, vec![tip], MinerData::new(miner_spk.clone(), vec![]), vec![]);
    consensus.validate_and_insert_block(block1.to_immutable()).virtual_state_task.await.unwrap();
    tip = block1_hash;
    next_id += 1;

    // Second block creates the coinbase that pays to the previous block's miner SPK.
    let block2_hash = next_id.into();
    let block2 = consensus.build_utxo_valid_block_with_parents(
        block2_hash,
        vec![tip],
        MinerData::new(ScriptPublicKey::from_vec(0, vec![]), vec![]),
        vec![],
    );
    consensus.validate_and_insert_block(block2.to_immutable()).virtual_state_task.await.unwrap();
    let (funding_outpoint, funding_amount) = {
        let cb = &consensus.get_block(block2_hash).unwrap().transactions[0];
        (TransactionOutpoint::new(cb.id(), 0), cb.outputs[0].value)
    };
    tip = block2_hash;
    next_id += 1;

    // Transaction spending the test UTXO using the covenant opcode
    let mut tx = Transaction::new(
        0,
        vec![TransactionInput::new(funding_outpoint, ScriptBuilder::new().add_data(&redeem_script).unwrap().drain(), 0, 0)],
        vec![TransactionOutput::new(funding_amount - 5000, ScriptPublicKey::from_vec(0, vec![OpTrue]))],
        0,
        SUBNETWORK_ID_NATIVE,
        0,
        vec![],
    );
    tx.finalize();
    let mut tx = MutableTransaction::from_tx(tx);
    // This triggers storage mass population
    let _ = consensus.validate_mempool_transaction(&mut tx, &TransactionValidationArgs::default());
    let tx = tx.tx.unwrap_or_clone();

    let tx_block_hash = next_id.into();
    let status = consensus.add_utxo_valid_block_with_parents(tx_block_hash, vec![tip], vec![tx.clone()]).await;
    assert!(matches!(status, Ok(BlockStatus::StatusUTXOValid)), "status = {:?}", status);
    tip = tx_block_hash;
    next_id += 1;

    // Mine virtual so seqcommit data is available in the SMT stores.
    let accepting_block = next_id.into();
    let status = consensus.add_utxo_valid_block_with_parents(accepting_block, vec![tip], vec![]).await;
    assert!(matches!(status, Ok(BlockStatus::StatusUTXOValid)), "status = {:?}", status);
    // Use the persisted SMT stores to verify tx inclusion in the seqcommit.
    assert_tx_in_chain_seq_commit(&consensus, accepting_block, &tx);

    // Post-KIP21: the virtual state carries the seq_commit the next block template commits to
    assert_ne!(consensus.lkg_virtual_state.load().seq_commit, SeqCommit::default());

    consensus.shutdown(wait_handles);
}

#[tokio::test]
async fn push_limit_enforced_test() {
    kaspa_core::log::try_init_logger("info");

    let config = ConfigBuilder::new(DEVNET_PARAMS)
        .skip_proof_of_work()
        .edit_consensus_params(|p| {
            p.coinbase_maturity = 0;
            let mass_limit = 100 * MAX_SCRIPT_ELEMENT_SIZE as u64;
            p.block_mass_limits = kaspa_consensus_core::mass::BlockMassLimits::with_shared_limit(mass_limit);
            p.max_script_public_key_len = 10 * MAX_SCRIPT_ELEMENT_SIZE;
            p.storage_mass_parameter = 1;
        })
        .build();

    let consensus = TestConsensus::new(&config);
    let wait_handles = consensus.init();

    // Mine a funding block whose reward will later pay to the covenant P2SH
    let mut next_id: u64 = 1;
    let mut tip = config.genesis.hash;

    // Redeem script that pushes the script pubkey onto the stack
    let redeem_script = ScriptBuilder::new()
        .add_op(Op0)
        .unwrap()
        .add_op(OpTxOutputSpk)
        .unwrap()
        .add_op(OpDrop)
        .unwrap()
        .add_op(OpTrue)
        .unwrap()
        .drain();
    let miner_spk = pay_to_script_hash_script(&redeem_script);
    let miner_data = MinerData::new(miner_spk.clone(), vec![]);

    // First block sets the miner script to the covenant P2SH
    let block1_hash = next_id.into();
    let block1 = consensus.build_utxo_valid_block_with_parents(block1_hash, vec![tip], miner_data.clone(), vec![]);
    consensus.validate_and_insert_block(block1.to_immutable()).virtual_state_task.await.unwrap();
    tip = block1_hash;
    next_id += 1;

    // Second block creates the coinbase that pays to the previous block's miner SPK.
    let block2_hash = next_id.into();
    let block2 = consensus.build_utxo_valid_block_with_parents(block2_hash, vec![tip], miner_data.clone(), vec![]);
    consensus.validate_and_insert_block(block2.to_immutable()).virtual_state_task.await.unwrap();
    let (funding_outpoint, funding_amount) = {
        let cb = &consensus.get_block(block2_hash).unwrap().transactions[0];
        (TransactionOutpoint::new(cb.id(), 0), cb.outputs[0].value)
    };
    tip = block2_hash;
    next_id += 1;

    // A transaction that pushes more than the max script element size onto the stack is rejected
    {
        let mut tx = Transaction::new(
            0,
            vec![TransactionInput::new(funding_outpoint, ScriptBuilder::new().add_data(&redeem_script).unwrap().drain(), 0, 0)],
            vec![TransactionOutput::new(funding_amount - 5000, ScriptPublicKey::from_vec(0, vec![0u8; MAX_SCRIPT_ELEMENT_SIZE + 1]))],
            0,
            SUBNETWORK_ID_NATIVE,
            0,
            vec![],
        );
        tx.finalize();
        let mut tx = MutableTransaction::from_tx(tx);
        // This triggers storage mass population
        let _ = consensus.validate_mempool_transaction(&mut tx, &TransactionValidationArgs::default());
        let tx = tx.tx.unwrap_or_clone();

        let miner_data = MinerData::new(ScriptPublicKey::from_vec(0, vec![]), vec![]);
        let mut block = consensus.build_utxo_valid_block_with_parents(next_id.into(), vec![tip], miner_data.clone(), vec![]);

        block.transactions.push(tx.clone());
        block.header.hash_merkle_root = calc_hash_merkle_root(block.transactions.iter());

        let block_status = consensus.validate_and_insert_block(block.to_immutable()).virtual_state_task.await;
        assert!(matches!(block_status, Ok(BlockStatus::StatusDisqualifiedFromChain)));
        next_id += 1;

        // Mine virtual so seqcommit data is available in the SMT stores.
        let accepting_block = next_id.into();
        let block_status = consensus.add_utxo_valid_block_with_parents(accepting_block, vec![tip], vec![]).await;
        assert!(matches!(block_status, Ok(BlockStatus::StatusUTXOValid)));
        // Use the persisted SMT stores to verify tx exclusion from the seqcommit.
        assert_tx_not_in_chain_seq_commit(&consensus, accepting_block, &tx);
    }

    consensus.shutdown(wait_handles);
}

#[tokio::test]
async fn payload_test() {
    let config = ConfigBuilder::new(DEVNET_PARAMS)
        .skip_proof_of_work()
        .edit_consensus_params(|p| {
            p.coinbase_maturity = 0;
            p.crescendo_activation = ForkActivation::always()
        })
        .build();
    let consensus = TestConsensus::new(&config);
    let wait_handles = consensus.init();

    let miner_data = MinerData::new(ScriptPublicKey::from_vec(0, vec![OpTrue]), vec![]);
    let b = consensus.build_utxo_valid_block_with_parents(1.into(), vec![config.genesis.hash], miner_data.clone(), vec![]);
    consensus.validate_and_insert_block(b.to_immutable()).virtual_state_task.await.unwrap();
    let funding_block = consensus.build_utxo_valid_block_with_parents(2.into(), vec![1.into()], miner_data, vec![]);
    let (cb_id, cb_amount) = {
        let mut cb = funding_block.transactions[0].clone();
        cb.finalize();
        (cb.id(), cb.outputs[0].value)
    };

    consensus.validate_and_insert_block(funding_block.to_immutable()).virtual_state_task.await.unwrap();
    let transient_limit = config.params.block_mass_limits.transient;
    let mut txx = Transaction::new(
        0,
        vec![TransactionInput::new(TransactionOutpoint { transaction_id: cb_id, index: 0 }, vec![], 0, 0)],
        vec![TransactionOutput::new(cb_amount / 2, ScriptPublicKey::default())],
        0,
        SubnetworkId::default(),
        0,
        vec![0; (transient_limit / TRANSIENT_BYTE_TO_MASS_FACTOR / 2) as usize],
    );

    // Create a tx with transient mass over the block limit
    txx.payload = vec![0; (transient_limit / TRANSIENT_BYTE_TO_MASS_FACTOR + 100) as usize];
    let mut tx = MutableTransaction::from_tx(txx.clone());
    // This triggers storage mass population
    consensus.validate_mempool_transaction(&mut tx, &TransactionValidationArgs::default()).unwrap();
    let consensus_res = consensus.add_utxo_valid_block_with_parents(4.into(), vec![2.into()], vec![tx.tx.unwrap_or_clone()]).await;
    assert_match!(consensus_res, Err(RuleError::ExceedsTransientMassLimit(_, _)));

    // Fix the payload to be below the limit
    txx.payload = vec![0; (transient_limit / TRANSIENT_BYTE_TO_MASS_FACTOR / 2) as usize];
    let mut tx = MutableTransaction::from_tx(txx.clone());
    // This triggers storage mass population
    consensus.validate_mempool_transaction(&mut tx, &TransactionValidationArgs::default()).unwrap();
    let status = consensus.add_utxo_valid_block_with_parents(3.into(), vec![2.into()], vec![tx.tx.unwrap_or_clone()]).await;
    assert!(matches!(status, Ok(BlockStatus::StatusUTXOValid)));

    consensus.shutdown(wait_handles);
}

#[tokio::test]
async fn payload_for_native_tx_test() {
    use kaspa_consensus_core::subnets::SUBNETWORK_ID_NATIVE;

    init_allocator_with_default_settings();

    // Create initial UTXO to fund our test transactions
    let initial_utxo_collection = [(
        TransactionOutpoint::new(1.into(), 0),
        UtxoEntry {
            amount: SOMPI_PER_KASPA,
            script_public_key: ScriptPublicKey::from_vec(0, vec![OpTrue]),
            block_daa_score: 0,
            is_coinbase: false,
            covenant_id: None,
        },
    )];

    // Initialize consensus with payload activation point
    let config = ConfigBuilder::new(DEVNET_PARAMS)
        .skip_proof_of_work()
        .edit_consensus_params(|p| {
            let mut genesis_multiset = MuHash::new();
            initial_utxo_collection.iter().for_each(|(outpoint, utxo)| {
                genesis_multiset.add_utxo(outpoint, utxo);
            });
            p.genesis.utxo_commitment = genesis_multiset.finalize();
            let genesis_header: Header = (&p.genesis).into();
            p.genesis.hash = genesis_header.hash;
        })
        .build();

    let consensus = TestConsensus::new(&config);
    let mut genesis_multiset = MuHash::new();
    consensus.append_imported_pruning_point_utxos(&initial_utxo_collection, &mut genesis_multiset);
    consensus.import_pruning_point_utxo_set(config.genesis.hash, genesis_multiset).unwrap();
    consensus.init();

    // Create transaction with large payload
    let transient_limit = config.params.block_mass_limits.transient;
    let large_payload = vec![0u8; (transient_limit / TRANSIENT_BYTE_TO_MASS_FACTOR / 2) as usize];
    let mut tx_with_payload = Transaction::new(
        0,
        vec![TransactionInput::new(
            initial_utxo_collection[0].0,
            vec![], // Empty signature script since we're using OpTrue
            0,
            0,
        )],
        vec![TransactionOutput::new(initial_utxo_collection[0].1.amount - 5000, ScriptPublicKey::from_vec(0, vec![OpTrue]))],
        0,
        SUBNETWORK_ID_NATIVE,
        0,
        large_payload,
    );
    tx_with_payload.finalize();

    let mut tx = MutableTransaction::from_tx(tx_with_payload.clone());
    // This triggers storage mass population
    let _ = consensus.validate_mempool_transaction(&mut tx, &TransactionValidationArgs::default());
    let tx = tx.tx.unwrap_or_clone();

    // Verify the transaction carrying a large native payload is accepted
    let tx_block_hash: Hash = 1.into();
    let status = consensus.add_utxo_valid_block_with_parents(tx_block_hash, vec![config.genesis.hash], vec![tx.clone()]).await;
    assert!(matches!(status, Ok(BlockStatus::StatusUTXOValid)));

    // Mine virtual so seqcommit data is available in the SMT stores.
    let accepting_block: Hash = 2.into();
    let status = consensus.add_utxo_valid_block_with_parents(accepting_block, vec![tx_block_hash], vec![]).await;
    assert!(matches!(status, Ok(BlockStatus::StatusUTXOValid)));
    assert_tx_in_chain_seq_commit(&consensus, accepting_block, &tx);
}

fn build_p2pk_block(
    mass_per_sig_op: u64,
    tx_count: usize,
) -> (TestConsensus, Vec<std::thread::JoinHandle<()>>, Vec<Transaction>, Block) {
    let secp = secp256k1::Secp256k1::new();
    let (secret_key, _) = secp.generate_keypair(&mut rand::thread_rng());
    let keypair = secp256k1::Keypair::from_seckey_slice(secp256k1::SECP256K1, &secret_key.secret_bytes()).unwrap();
    let p2pk_script = ScriptPublicKey::from_vec(
        0,
        std::iter::once(0x20).chain(keypair.x_only_public_key().0.serialize()).chain(std::iter::once(0xac)).collect(),
    );
    let initial_utxo_collection = (0..16)
        .map(|i| {
            (
                TransactionOutpoint::new((i as u64 + 1).into(), 0),
                UtxoEntry {
                    amount: SOMPI_PER_KASPA / 10,
                    script_public_key: p2pk_script.clone(),
                    block_daa_score: 0,
                    is_coinbase: false,
                    covenant_id: None,
                },
            )
        })
        .collect::<Vec<_>>();

    let config = ConfigBuilder::new(DEVNET_PARAMS)
        .skip_proof_of_work()
        .edit_consensus_params(|p| {
            let mut genesis_multiset = MuHash::new();
            initial_utxo_collection.iter().for_each(|(outpoint, utxo)| {
                genesis_multiset.add_utxo(outpoint, utxo);
            });
            p.genesis.utxo_commitment = genesis_multiset.finalize();
            let genesis_header: Header = (&p.genesis).into();
            p.genesis.hash = genesis_header.hash;
            p.mass_per_sig_op = mass_per_sig_op;
            p.block_mass_limits = BlockMassLimits { compute: 10_000, storage: u64::MAX, transient: u64::MAX };
        })
        .build();

    let consensus = TestConsensus::new(&config);
    let mut genesis_multiset = MuHash::new();
    consensus.append_imported_pruning_point_utxos(&initial_utxo_collection, &mut genesis_multiset);
    consensus.import_pruning_point_utxo_set(config.genesis.hash, genesis_multiset).unwrap();
    let wait_handles = consensus.init();

    let transactions = initial_utxo_collection
        .iter()
        .take(tx_count)
        .map(|(outpoint, utxo)| {
            let unsigned_tx = Transaction::new(
                0,
                vec![TransactionInput::new(*outpoint, vec![], 0, 0)],
                vec![TransactionOutput::new(utxo.amount, p2pk_script.clone())],
                0,
                SUBNETWORK_ID_NATIVE,
                0,
                vec![],
            );
            let signed_tx = sign(MutableTransaction::with_entries(unsigned_tx, vec![utxo.clone()]), keypair).tx;
            assert_eq!(signed_tx.inputs[0].compute_commit.sig_op_count(), Some(1));
            signed_tx
        })
        .collect::<Vec<_>>();

    let mut block = consensus.build_utxo_valid_block_with_parents(
        1.into(),
        vec![config.genesis.hash],
        MinerData::new(ScriptPublicKey::from_vec(0, vec![]), vec![]),
        vec![],
    );
    block.transactions.extend(transactions.iter().cloned());
    block.header.hash_merkle_root = calc_hash_merkle_root(block.transactions.iter());

    (consensus, wait_handles, transactions, block.to_immutable())
}

#[allow(deprecated)]
fn init_stark_fixture() -> (TestConsensus, Vec<std::thread::JoinHandle<()>>, Hash, Vec<Transaction>) {
    use kaspa_txscript::opcodes::codes::OpZkPrecompile;

    let redeem_script = ScriptBuilder::new().add_op(OpZkPrecompile).unwrap().drain();
    let stark_spk = pay_to_script_hash_script(&redeem_script);
    let output_spk = ScriptPublicKey::from_vec(0, vec![OpTrue]);

    let (control_id, seal, claim, hashfn, control_index, control_digests, journal, image_id) = load_stark_fields();
    let stark_tag = ZkTag::R0Succinct as u8;
    let stark_signature_prefix = ScriptBuilder::with_flags(Default::default())
        .add_data(&claim)
        .unwrap()
        .add_data(&control_index)
        .unwrap()
        .add_data(&control_digests)
        .unwrap()
        .add_data(&seal)
        .unwrap()
        .add_data(&journal)
        .unwrap()
        .add_data(&image_id)
        .unwrap()
        .add_data(&control_id)
        .unwrap()
        .add_data(&hashfn)
        .unwrap()
        .add_data(&[stark_tag])
        .unwrap()
        .drain();
    let stark_signature_script =
        pay_to_script_hash_signature_script(redeem_script.clone(), stark_signature_prefix).expect("canonical signature script");

    let required_script_units = {
        let input = TransactionInput::new_with_compute_budget(
            TransactionOutpoint { transaction_id: TransactionId::from_bytes([0u8; 32]), index: 0 },
            stark_signature_script.clone(),
            0,
            0,
        );
        let tx = Transaction::new(TX_VERSION_TOCCATA, vec![input.clone()], vec![], 0, Default::default(), 0, vec![]);
        let utxo_entry = UtxoEntry::new(10 * SOMPI_PER_KASPA, stark_spk.clone(), 0, false, None);
        let populated_tx = PopulatedTransaction::new(&tx, vec![utxo_entry.clone()]);
        let sig_cache = Cache::new(10_000);
        let reused_values = SigHashReusedValuesUnsync::new();
        let mut vm = TxScriptEngine::from_transaction_input(
            &populated_tx,
            &input,
            0,
            &utxo_entry,
            EngineCtx::new(&sig_cache).with_reused(&reused_values),
            Default::default(),
        );
        vm.execute().expect("expected Stark proof to verify");
        vm.used_script_units()
    };
    let compute_budget = ComputeBudget::checked_covering_script_units(required_script_units)
        .expect("expected Stark script units to fit in compute budget");

    let initial_utxo_collection = (0..2)
        .map(|i| {
            (
                TransactionOutpoint::new((i as u64 + 1).into(), 0),
                UtxoEntry {
                    amount: 10 * SOMPI_PER_KASPA,
                    script_public_key: stark_spk.clone(),
                    block_daa_score: 0,
                    is_coinbase: false,
                    covenant_id: None,
                },
            )
        })
        .collect::<Vec<_>>();

    let mut params = TESTNET_PARAMS;
    params.crescendo_activation = ForkActivation::always();

    let config = ConfigBuilder::new(params)
        .skip_proof_of_work()
        .edit_consensus_params(|p| {
            let mut genesis_multiset = MuHash::new();
            initial_utxo_collection.iter().for_each(|(outpoint, utxo)| {
                genesis_multiset.add_utxo(outpoint, utxo);
            });
            p.genesis.utxo_commitment = genesis_multiset.finalize();
            let genesis_header: Header = (&p.genesis).into();
            p.genesis.hash = genesis_header.hash;
        })
        .build();

    let consensus = TestConsensus::new(&config);
    let mut genesis_multiset = MuHash::new();
    consensus.append_imported_pruning_point_utxos(&initial_utxo_collection, &mut genesis_multiset);
    consensus.import_pruning_point_utxo_set(config.genesis.hash, genesis_multiset).unwrap();
    let wait_handles = consensus.init();

    let transactions = initial_utxo_collection
        .iter()
        .map(|(outpoint, utxo)| {
            let tx = Transaction::new(
                TX_VERSION_TOCCATA,
                vec![TransactionInput::new_with_compute_budget(*outpoint, stark_signature_script.clone(), 0, compute_budget.into())],
                vec![TransactionOutput::new(utxo.amount, output_spk.clone())],
                0,
                SUBNETWORK_ID_NATIVE,
                0,
                vec![],
            );
            let mut tx = MutableTransaction::from_tx(tx);
            // This runs the script engine and populates the storage mass commitment.
            consensus
                .validate_mempool_transaction(&mut tx, &TransactionValidationArgs::default())
                .expect("expected Stark tx to be valid");
            tx.tx.unwrap_or_clone()
        })
        .collect::<Vec<_>>();

    (consensus, wait_handles, config.genesis.hash, transactions)
}

#[tokio::test]
async fn mass_per_sig_op_does_not_change_block_capacity() {
    init_allocator_with_default_settings();

    for mass_per_sig_op in [0, 500, 1000] {
        let (consensus, wait_handles, _, six_tx_block) = build_p2pk_block(mass_per_sig_op, 6);
        assert_match!(
            consensus.validate_and_insert_block(six_tx_block).virtual_state_task.await,
            Ok(BlockStatus::StatusUTXOValid),
            "expected 6 p2pk txs to fit for mass_per_sig_op={mass_per_sig_op}"
        );
        consensus.shutdown(wait_handles);

        let (consensus, wait_handles, _, seven_tx_block) = build_p2pk_block(mass_per_sig_op, 7);
        assert_match!(
            consensus.validate_and_insert_block(seven_tx_block).virtual_state_task.await,
            Err(RuleError::ExceedsComputeMassLimit(_, 10_000))
        );
        consensus.shutdown(wait_handles);
    }

    // We check that once mass_per_sig_op is raised to 2000, 6 transactions still fit into a block, but the script engine rejects them since the previous budget is not enough to cover the sig ops.
    let (consensus, wait_handles, transactions, six_tx_block) = build_p2pk_block(2000, 6);
    let mut tx = MutableTransaction::from_tx(transactions[0].clone());
    assert_match!(
        consensus.validate_mempool_transaction(&mut tx, &TransactionValidationArgs::default()),
        Err(TxRuleError::SignatureInvalid(TxScriptError::ExceededCommittedScriptUnits { .. }))
    );
    assert_match!(
        consensus.validate_and_insert_block(six_tx_block).virtual_state_task.await,
        Ok(BlockStatus::StatusDisqualifiedFromChain)
    );
    consensus.shutdown(wait_handles);
}

#[tokio::test]
async fn accepts_one_valid_stark_proof_but_rejects_two() {
    init_allocator_with_default_settings();

    let (consensus, wait_handles, genesis_hash, transactions) = init_stark_fixture();
    let miner_data = MinerData::new(ScriptPublicKey::from_vec(0, vec![]), vec![]);
    let one_stark_block = consensus
        .build_utxo_valid_block_with_parents(new_unique(), vec![genesis_hash], miner_data.clone(), vec![transactions[0].clone()])
        .to_immutable();
    assert_match!(consensus.validate_and_insert_block(one_stark_block).virtual_state_task.await, Ok(BlockStatus::StatusUTXOValid));

    let two_stark_block = consensus
        .build_utxo_valid_block_with_parents(
            new_unique(),
            vec![genesis_hash],
            miner_data,
            vec![transactions[0].clone(), transactions[1].clone()],
        )
        .to_immutable();
    assert_match!(
        consensus.validate_and_insert_block(two_stark_block).virtual_state_task.await,
        Err(RuleError::ExceedsComputeMassLimit(_, limit)) if limit == consensus.params().block_mass_limits.compute
    );
    consensus.shutdown(wait_handles);
}

/// Tests runtime signature operation counting by verifying that:
/// 1. Transactions are validated using runtime (execution-time) sig op counting from genesis (DAA score 0)
/// 2. Only executed signature operations are counted, not all opcodes in the script
///
/// Runtime sig op counting is now enabled by default from genesis. This allows scripts with
/// multiple signature opcodes to pass validation if only a subset are actually executed
/// (e.g., in if-branches), as opposed to static counting which counts all sig ops regardless
/// of execution path.
///
/// Test scenario: A P2SH script with sig_op_count=1 contains 3 CheckSig opcodes, but only 1
/// is executed due to conditional logic. With runtime counting enabled from genesis, this
/// transaction is accepted because only 1 sig op is actually executed, even though static
/// analysis would see 3 sig ops.
#[tokio::test]
async fn runtime_sig_op_counting_test() {
    use kaspa_consensus_core::{
        hashing::sighash::SigHashReusedValuesUnsync, hashing::sighash_type::SIG_HASH_ALL, subnets::SUBNETWORK_ID_NATIVE,
    };
    use kaspa_txscript::{opcodes::codes::*, script_builder::ScriptBuilder};

    init_allocator_with_default_settings();

    // Set up signing key for signature verification
    let secp = secp256k1::Secp256k1::new();
    let (secret_key, _) = secp.generate_keypair(&mut rand::thread_rng());
    let keypair = secp256k1::Keypair::from_seckey_slice(secp256k1::SECP256K1, &secret_key.secret_bytes()).unwrap();
    let pub_key = keypair.x_only_public_key().0.serialize();

    let reused_values = SigHashReusedValuesUnsync::new();

    // Create redeem script that has 1 sig op in the executed branch (true)
    // and 3 sig ops in the non-executed branch (false)
    let redeem_script = || -> ScriptBuilderResult<Vec<u8>> {
        Ok(ScriptBuilder::new()
            .add_op(OpTrue)?
            .add_op(OpIf)?
            .add_op(OpCheckSig)?     // This sig op gets executed
            .add_op(OpElse)?
            .add_op(OpCheckSig)?     // These sig ops are skipped
            .add_op(OpCheckSig)?
            .add_op(OpCheckSig)?
            .add_op(OpEndIf)?
            .drain())
    }()
    .unwrap();

    let script_pub_key = kaspa_txscript::pay_to_script_hash_script(&redeem_script);

    // Set up initial UTXO with P2SH script
    let initial_utxo_collection = [(
        TransactionOutpoint::new(1.into(), 0),
        UtxoEntry {
            amount: SOMPI_PER_KASPA,
            script_public_key: script_pub_key.clone(),
            block_daa_score: 0,
            is_coinbase: false,
            covenant_id: None,
        },
    )];

    let config = ConfigBuilder::new(DEVNET_PARAMS)
        .skip_proof_of_work()
        .edit_consensus_params(|p| {
            let mut genesis_multiset = MuHash::new();
            initial_utxo_collection.iter().for_each(|(outpoint, utxo)| {
                genesis_multiset.add_utxo(outpoint, utxo);
            });
            p.genesis.utxo_commitment = genesis_multiset.finalize();
            let genesis_header: Header = (&p.genesis).into();
            p.genesis.hash = genesis_header.hash;

            p.crescendo_activation = ForkActivation::always();
        })
        .build();

    let consensus = TestConsensus::new(&config);
    let mut genesis_multiset = MuHash::new();
    consensus.append_imported_pruning_point_utxos(&initial_utxo_collection, &mut genesis_multiset);
    consensus.import_pruning_point_utxo_set(config.genesis.hash, genesis_multiset).unwrap();
    consensus.init();

    // Build blockchain up to one block before activation
    let index = 0;

    // Create transaction spending P2SH with 1 sig op limit
    let mut tx = Transaction::new(
        0,
        vec![TransactionInput::new(
            initial_utxo_collection[0].0,
            vec![], // Placeholder for signature script
            0,
            1, // Script declares 1 sig op (will execute only 1 despite having 3 CheckSig opcodes)
        )],
        vec![TransactionOutput::new(initial_utxo_collection[0].1.amount - 5000, ScriptPublicKey::from_vec(0, vec![OpTrue]))],
        0,
        SUBNETWORK_ID_NATIVE,
        0,
        vec![],
    );

    // Sign transaction
    let mut tx_for_signing = MutableTransaction::new(tx.clone());
    tx_for_signing.entries = vec![Some(initial_utxo_collection[0].1.clone())];

    let signature = {
        let hash = calc_schnorr_signature_hash(&tx_for_signing.as_verifiable(), 0, SIG_HASH_ALL, &reused_values);
        let msg = secp256k1::Message::from_digest_slice(hash.as_bytes().as_slice()).unwrap();
        let sig = keypair.sign_schnorr(msg);
        let mut signature = sig.as_ref().to_vec();
        signature.push(SIG_HASH_ALL.to_u8());
        signature
    };

    // Complete transaction with signature script
    tx.inputs[0].signature_script =
        ScriptBuilder::new().add_data(&signature).unwrap().add_data(&pub_key).unwrap().add_data(&redeem_script).unwrap().drain();

    tx.finalize();

    let mut tx = MutableTransaction::from_tx(tx);
    // This triggers storage mass population
    let _ = consensus.validate_mempool_transaction(&mut tx, &TransactionValidationArgs::default());
    let tx = tx.tx.unwrap_or_clone();

    // Verify transaction is accepted with runtime sig op counting from genesis
    // Runtime counting sees only 1 executed sig op (in the IF branch), not the 3 total CheckSig opcodes
    let status = consensus.add_utxo_valid_block_with_parents((index + 1).into(), vec![config.genesis.hash], vec![tx]).await;
    assert!(matches!(status, Ok(BlockStatus::StatusUTXOValid)));
}

#[tokio::test]
async fn sighash_type_commitment_test() {
    use kaspa_consensus_core::hashing::sighash::SigHashReusedValuesUnsync;
    use kaspa_consensus_core::hashing::sighash_type::{
        SIG_HASH_ALL, SIG_HASH_ANY_ONE_CAN_PAY, SIG_HASH_NONE, SIG_HASH_SINGLE, SigHashType,
    };
    use kaspa_consensus_core::subnets::SUBNETWORK_ID_NATIVE;
    use kaspa_txscript::opcodes::codes::*;
    use kaspa_txscript::pay_to_script_hash_script;
    use kaspa_txscript::script_builder::ScriptBuilder;
    use secp256k1::Keypair;

    init_allocator_with_default_settings();

    let secp = secp256k1::Secp256k1::new();
    let (secret_key, _) = secp.generate_keypair(&mut rand::thread_rng());
    let keypair = Keypair::from_seckey_slice(secp256k1::SECP256K1, &secret_key.secret_bytes()).unwrap();
    let pub_key = keypair.x_only_public_key().0.serialize();

    // Basic redeem script: check a single Schnorr signature against the generated pubkey
    let redeem_script = ScriptBuilder::new().add_data(&pub_key).unwrap().add_op(OpCheckSig).unwrap().drain();
    let p2sh_script = pay_to_script_hash_script(&redeem_script);
    let op_true_spk = ScriptPublicKey::from_vec(0, vec![OpTrue]);

    let mut initial_utxo_collection: Vec<(TransactionOutpoint, UtxoEntry)> = Vec::new();
    for i in 0..6 {
        initial_utxo_collection.push((
            TransactionOutpoint::new((i + 1).into(), 0),
            UtxoEntry {
                amount: SOMPI_PER_KASPA / 10,
                script_public_key: p2sh_script.clone(),
                block_daa_score: 0,
                is_coinbase: false,
                covenant_id: None,
            },
        ));
    }
    for i in 0..3 {
        initial_utxo_collection.push((
            TransactionOutpoint::new((i + 7).into(), 0),
            UtxoEntry {
                amount: SOMPI_PER_KASPA / 20,
                script_public_key: op_true_spk.clone(),
                block_daa_score: 0,
                is_coinbase: false,
                covenant_id: None,
            },
        ));
    }

    let config = ConfigBuilder::new(DEVNET_PARAMS)
        .skip_proof_of_work()
        .edit_consensus_params(|p| {
            let mut genesis_multiset = MuHash::new();
            initial_utxo_collection.iter().for_each(|(outpoint, utxo)| {
                genesis_multiset.add_utxo(outpoint, utxo);
            });
            p.genesis.utxo_commitment = genesis_multiset.finalize();
            let genesis_header: Header = (&p.genesis).into();
            p.genesis.hash = genesis_header.hash;
        })
        .build();

    let consensus = TestConsensus::new(&config);
    let mut genesis_multiset = MuHash::new();
    consensus.append_imported_pruning_point_utxos(&initial_utxo_collection, &mut genesis_multiset);
    consensus.import_pruning_point_utxo_set(config.genesis.hash, genesis_multiset).unwrap();
    consensus.init();

    let make_sig_script = |tx: &Transaction, utxo: &UtxoEntry, sig_hash: SigHashType| -> Vec<u8> {
        let reused_values = SigHashReusedValuesUnsync::new();
        let mut tx_for_signing = MutableTransaction::from_tx(tx.clone());
        tx_for_signing.entries[0] = Some(utxo.clone());
        let hash = calc_schnorr_signature_hash(&tx_for_signing.as_verifiable(), 0, sig_hash, &reused_values);
        let msg = secp256k1::Message::from_digest_slice(hash.as_bytes().as_slice()).unwrap();
        let sig = keypair.sign_schnorr(msg);
        let mut signature = sig.as_ref().to_vec();
        signature.push(sig_hash.to_u8());
        ScriptBuilder::new().add_data(&signature).unwrap().add_data(&redeem_script).unwrap().drain()
    };

    let mut block_index: u64 = 0;

    // SIGHASH_ALL commits to every input and output. Signed transaction is accepted as-is.
    let mut tx_all = Transaction::new(
        0,
        vec![TransactionInput::new(initial_utxo_collection[0].0, vec![], 0, 1)],
        vec![TransactionOutput::new(initial_utxo_collection[0].1.amount - 1_000, op_true_spk.clone())],
        0,
        SUBNETWORK_ID_NATIVE,
        0,
        vec![],
    );
    let sig_script = make_sig_script(&tx_all, &initial_utxo_collection[0].1, SIG_HASH_ALL);
    tx_all.inputs[0].signature_script = sig_script;
    tx_all.finalize();
    let mut tx_all = MutableTransaction::from_tx(tx_all);
    let _ = consensus.validate_mempool_transaction(&mut tx_all, &TransactionValidationArgs::default());
    let tx_all = tx_all.tx.unwrap_or_clone();
    let status = consensus.add_utxo_valid_block_with_parents((block_index + 1).into(), vec![config.genesis.hash], vec![tx_all]).await;
    block_index += 1;
    assert!(matches!(status, Ok(BlockStatus::StatusUTXOValid)));

    // SIGHASH_NONE commits to inputs only; outputs can be added after signing.
    let mut tx_none = Transaction::new(
        0,
        vec![TransactionInput::new(initial_utxo_collection[1].0, vec![], 0, 1)],
        vec![],
        0,
        SUBNETWORK_ID_NATIVE,
        0,
        vec![],
    );
    let sig_script = make_sig_script(&tx_none, &initial_utxo_collection[1].1, SIG_HASH_NONE);
    tx_none.inputs[0].signature_script = sig_script;
    tx_none.outputs.push(TransactionOutput::new(initial_utxo_collection[1].1.amount - 2_000, op_true_spk.clone()));
    tx_none.finalize();
    let mut tx_none = MutableTransaction::from_tx(tx_none);
    let _ = consensus.validate_mempool_transaction(&mut tx_none, &TransactionValidationArgs::default());
    let tx_none = tx_none.tx.unwrap_or_clone();
    let status = consensus.add_utxo_valid_block_with_parents((block_index + 1).into(), vec![config.genesis.hash], vec![tx_none]).await;
    block_index += 1;
    assert!(matches!(status, Ok(BlockStatus::StatusUTXOValid)));

    // SIGHASH_SINGLE commits input 0 to output 0 only; later outputs do not invalidate the signature.
    let mut tx_single = Transaction::new(
        0,
        vec![TransactionInput::new(initial_utxo_collection[2].0, vec![], 0, 1)],
        vec![TransactionOutput::new(initial_utxo_collection[2].1.amount - 5_500_000, op_true_spk.clone())],
        0,
        SUBNETWORK_ID_NATIVE,
        0,
        vec![],
    );
    let sig_script = make_sig_script(&tx_single, &initial_utxo_collection[2].1, SIG_HASH_SINGLE);
    tx_single.inputs[0].signature_script = sig_script;
    tx_single.outputs.push(TransactionOutput::new(5_000_000, op_true_spk.clone()));
    tx_single.finalize();
    let mut tx_single = MutableTransaction::from_tx(tx_single);
    let _ = consensus.validate_mempool_transaction(&mut tx_single, &TransactionValidationArgs::default());
    let tx_single = tx_single.tx.unwrap_or_clone();
    let status =
        consensus.add_utxo_valid_block_with_parents((block_index + 1).into(), vec![config.genesis.hash], vec![tx_single]).await;
    block_index += 1;
    assert!(matches!(status, Ok(BlockStatus::StatusUTXOValid)));

    // SIGHASH_ALL | ANYONECANPAY commits to this input and all outputs; adding inputs later remains valid.
    let mut tx_all_acp = Transaction::new(
        0,
        vec![TransactionInput::new(initial_utxo_collection[3].0, vec![], 0, 1)],
        vec![TransactionOutput::new(
            initial_utxo_collection[3].1.amount + initial_utxo_collection[6].1.amount - 4_000, // The first inputs signs an output that will be feasible only after adding the second input
            op_true_spk.clone(),
        )],
        0,
        SUBNETWORK_ID_NATIVE,
        0,
        vec![],
    );
    let sig_script = make_sig_script(&tx_all_acp, &initial_utxo_collection[3].1, SIG_HASH_ALL | SIG_HASH_ANY_ONE_CAN_PAY);
    tx_all_acp.inputs[0].signature_script = sig_script;
    tx_all_acp.inputs.push(TransactionInput::new(initial_utxo_collection[6].0, vec![], 0, 0));
    tx_all_acp.finalize();
    let mut tx_all_acp = MutableTransaction::from_tx(tx_all_acp);
    let _ = consensus.validate_mempool_transaction(&mut tx_all_acp, &TransactionValidationArgs::default());
    let tx_all_acp = tx_all_acp.tx.unwrap_or_clone();
    let status =
        consensus.add_utxo_valid_block_with_parents((block_index + 1).into(), vec![config.genesis.hash], vec![tx_all_acp]).await;
    block_index += 1;
    assert!(matches!(status, Ok(BlockStatus::StatusUTXOValid)));

    // SIGHASH_NONE | ANYONECANPAY commits to this input only; outputs and additional inputs may be appended after signing.
    let mut tx_none_acp = Transaction::new(
        0,
        vec![TransactionInput::new(initial_utxo_collection[4].0, vec![], 0, 1)],
        vec![],
        0,
        SUBNETWORK_ID_NATIVE,
        0,
        vec![],
    );
    let sig_script = make_sig_script(&tx_none_acp, &initial_utxo_collection[4].1, SIG_HASH_NONE | SIG_HASH_ANY_ONE_CAN_PAY);
    tx_none_acp.inputs[0].signature_script = sig_script;
    tx_none_acp.inputs.push(TransactionInput::new(initial_utxo_collection[7].0, vec![], 0, 0));
    tx_none_acp.outputs.push(TransactionOutput::new(initial_utxo_collection[4].1.amount - 5_000, op_true_spk.clone()));
    tx_none_acp.finalize();
    let mut tx_none_acp = MutableTransaction::from_tx(tx_none_acp);
    let _ = consensus.validate_mempool_transaction(&mut tx_none_acp, &TransactionValidationArgs::default());
    let tx_none_acp = tx_none_acp.tx.unwrap_or_clone();
    let status =
        consensus.add_utxo_valid_block_with_parents((block_index + 1).into(), vec![config.genesis.hash], vec![tx_none_acp]).await;
    block_index += 1;
    assert!(matches!(status, Ok(BlockStatus::StatusUTXOValid)));

    // SIGHASH_SINGLE | ANYONECANPAY commits to this input and its matching output; other outputs and inputs are free to change.
    let mut tx_single_acp = Transaction::new(
        0,
        vec![TransactionInput::new(initial_utxo_collection[5].0, vec![], 0, 1)],
        vec![TransactionOutput::new(initial_utxo_collection[5].1.amount - 5_500_000, op_true_spk.clone())],
        0,
        SUBNETWORK_ID_NATIVE,
        0,
        vec![],
    );
    let sig_script = make_sig_script(&tx_single_acp, &initial_utxo_collection[5].1, SIG_HASH_SINGLE | SIG_HASH_ANY_ONE_CAN_PAY);
    tx_single_acp.inputs[0].signature_script = sig_script;
    tx_single_acp.inputs.push(TransactionInput::new(initial_utxo_collection[8].0, vec![], 0, 0));
    tx_single_acp.outputs.push(TransactionOutput::new(5_000_000, op_true_spk.clone()));
    tx_single_acp.finalize();
    let mut tx_single_acp = MutableTransaction::from_tx(tx_single_acp);
    let _ = consensus.validate_mempool_transaction(&mut tx_single_acp, &TransactionValidationArgs::default());
    let tx_single_acp = tx_single_acp.tx.unwrap_or_clone();
    let status =
        consensus.add_utxo_valid_block_with_parents((block_index + 1).into(), vec![config.genesis.hash], vec![tx_single_acp]).await;
    assert!(matches!(status, Ok(BlockStatus::StatusUTXOValid)));
}

// Checks that pruning works and that we do not allow attaching a body to a pruned block
#[tokio::test]
async fn pruning_test() {
    init_allocator_with_default_settings();
    let config = ConfigBuilder::new(MAINNET_PARAMS)
        .skip_proof_of_work()
        .edit_consensus_params(|p| {
            p.finality_depth = 2;
            p.mergeset_size_limit = 2;
            p.ghostdag_k = 2;
            p.merge_depth = 3;
            p.pruning_depth = 100;
        })
        .build();

    assert!((config.ghostdag_k() as u64) < config.merge_depth(), "K must be smaller than merge depth for this test to run");

    let consensus = TestConsensus::new(&config);
    let wait_handles = consensus.init();

    let mut selected_chain = vec![config.genesis.hash];

    let genesis_child = 1.into();
    consensus.add_empty_utxo_valid_block_with_parents(genesis_child, vec![*selected_chain.last().unwrap()]).await.unwrap();
    selected_chain.push(genesis_child);
    let genesis_child_block = consensus.get_block(genesis_child).unwrap();

    let genesis_child_child = 2.into();
    consensus.add_empty_utxo_valid_block_with_parents(genesis_child_child, vec![*selected_chain.last().unwrap()]).await.unwrap();
    selected_chain.push(genesis_child_child);
    let genesis_child_child_block = consensus.get_block(genesis_child_child).unwrap();

    for i in 3..config.pruning_depth() + config.finality_depth() + 100 {
        let hash: Hash = i.into();
        consensus.add_empty_utxo_valid_block_with_parents(hash, vec![*selected_chain.last().unwrap()]).await.unwrap();
        selected_chain.push(hash);
    }

    // Waiting for genesis_child_child to get pruned
    let start = Instant::now();
    while consensus.get_block_status(genesis_child_child).unwrap() == BlockStatus::StatusUTXOValid {
        if start.elapsed() > Duration::from_secs(10) {
            panic!("Timed out waiting 10 seconds for pruning to occur");
        }

        tokio::time::sleep(Duration::from_millis(100)).await;
    }

    // Since pruning happens topologically from older to later blocks, we expect both blocks to be pruned at this point
    assert_match!(
        consensus.validate_and_insert_block(genesis_child_block).virtual_state_task.await,
        Err(RuleError::MissingParents(_))
    );

    assert_match!(
        consensus.validate_and_insert_block(genesis_child_child_block).virtual_state_task.await,
        Err(RuleError::MissingParents(_))
    );

    consensus.shutdown(wait_handles);
}

// Checks that consensus can handle blocks from multiple levels
#[tokio::test]
async fn indirect_parents_test() {
    init_allocator_with_default_settings();
    let config = ConfigBuilder::new(DEVNET_PARAMS).skip_proof_of_work().build();
    let consensus = TestConsensus::new(&config);
    let wait_handles = consensus.init();

    let mut level_3_count = 3;
    let mut selected_chain = vec![config.genesis.hash];
    for i in 1.. {
        let hash: Hash = i.into();
        consensus.add_header_only_block_with_parents(hash, vec![*selected_chain.last().unwrap()]).await.unwrap();
        selected_chain.push(hash);
        if consensus.get_header(*selected_chain.last().unwrap()).unwrap().parents_by_level.expanded_len() >= 3 {
            level_3_count += 1;
        }

        if level_3_count > 5 {
            break;
        }
    }

    consensus.shutdown(wait_handles);
}

/// A PoW-valid pruning-point header with a forged blue score must be rejected
/// without panicking during proof validation or application.
#[test]
fn pruning_proof_with_overflowing_blue_score_is_rejected() {
    let config = ConfigBuilder::new(MAINNET_PARAMS).skip_proof_of_work().build();
    let consensus = TestConsensus::new(&config);
    let genesis = consensus.headers_store().get_header(config.params.genesis.hash).unwrap();

    let mut pruning_point = (*genesis).clone();
    pruning_point.parents_by_level = vec![vec![genesis.hash]].try_into().unwrap();
    pruning_point.bits = 0x207f_ffff;
    pruning_point.blue_work = calc_work(pruning_point.bits);
    pruning_point.blue_score = u64::MAX;

    pruning_point.finalize();
    let pruning_point = Arc::new(pruning_point);

    let mut proof = vec![vec![genesis.clone()]; config.params.max_block_level as usize + 1];
    proof[0].push(pruning_point.clone());

    assert!(matches!(
        consensus.validate_pruning_proof(&proof, &PruningProofMetadata::new(pruning_point.blue_work)),
        Err(PruningImportError::BlueScoreTooLarge(hash, score, limit))
            if hash == pruning_point.hash && score == u64::MAX && limit == u64::MAX / 2
    ));
}

#[test]
fn pruning_proof_header_at_daa_score_limit_is_rejected() {
    let config = Config::new(MAINNET_PARAMS);
    let consensus = TestConsensus::new(&config);
    let genesis = consensus.headers_store().get_header(config.params.genesis.hash).unwrap();
    let mut header = (*genesis).clone();
    header.daa_score = u64::MAX / 2;
    header.finalize();
    let header = Arc::new(header);
    let proof = vec![vec![header.clone()]; config.params.max_block_level as usize + 1];

    assert!(matches!(
        consensus.validate_pruning_proof(&proof, &PruningProofMetadata::new(0.into())),
        Err(PruningImportError::DaaScoreTooLarge(hash, score, limit))
            if hash == header.hash && score == limit && limit == u64::MAX / 2
    ));
}

fn trusted_block(header: Arc<Header>, blue_score: u64) -> TrustedBlock {
    TrustedBlock::new(
        Block::from_header_arc(header),
        ExternalGhostdagData {
            blue_score,
            blue_work: 0.into(),
            selected_parent: ORIGIN,
            mergeset_blues: vec![],
            mergeset_reds: vec![],
            blues_anticone_sizes: Default::default(),
        },
    )
}

#[test]
fn apply_pruning_proof_rejects_large_scores_in_trusted_set() {
    let config = Config::new(MAINNET_PARAMS);
    let consensus = TestConsensus::new(&config.to_builder().skip_adding_genesis().build());
    let genesis = Arc::new(Header::from(&config.params.genesis));
    let proof = vec![vec![genesis.clone()]; config.params.max_block_level as usize + 1];
    let limit = u64::MAX / 2;

    let mut large_blue = (*genesis).clone();
    large_blue.blue_score = limit;
    large_blue.finalize();
    let large_blue = Arc::new(large_blue);
    assert!(matches!(
        consensus.apply_pruning_proof(proof.clone(), &[trusted_block(large_blue.clone(), 0)], &[]),
        Err(PruningImportError::BlueScoreTooLarge(hash, score, _)) if hash == large_blue.hash && score == limit
    ));

    let mut large_daa = (*genesis).clone();
    large_daa.daa_score = limit;
    large_daa.finalize();
    let large_daa = Arc::new(large_daa);
    assert!(matches!(
        consensus.apply_pruning_proof(proof.clone(), &[trusted_block(large_daa.clone(), 0)], &[]),
        Err(PruningImportError::DaaScoreTooLarge(hash, score, _)) if hash == large_daa.hash && score == limit
    ));

    assert!(matches!(
        consensus.apply_pruning_proof(proof, &[trusted_block(genesis.clone(), limit)], &[]),
        Err(PruningImportError::BlueScoreTooLarge(hash, score, _)) if hash == genesis.hash && score == limit
    ));
}

#[test]
fn apply_pruning_proof_rejects_large_scores_in_chain_segment() {
    let config = Config::new(MAINNET_PARAMS);
    let consensus = TestConsensus::new(&config.to_builder().skip_adding_genesis().build());
    let genesis = Arc::new(Header::from(&config.params.genesis));
    let proof = vec![vec![genesis.clone()]; config.params.max_block_level as usize + 1];
    let limit = u64::MAX / 2;

    let mut large_blue = (*genesis).clone();
    large_blue.blue_score = limit;
    large_blue.finalize();
    let large_blue = Arc::new(large_blue);
    assert!(matches!(
        consensus.apply_pruning_proof(proof.clone(), &[], std::slice::from_ref(&large_blue)),
        Err(PruningImportError::BlueScoreTooLarge(hash, score, _)) if hash == large_blue.hash && score == limit
    ));

    let mut large_daa = (*genesis).clone();
    large_daa.daa_score = limit;
    large_daa.finalize();
    let large_daa = Arc::new(large_daa);
    assert!(matches!(
        consensus.apply_pruning_proof(proof, &[], std::slice::from_ref(&large_daa)),
        Err(PruningImportError::DaaScoreTooLarge(hash, score, _)) if hash == large_daa.hash && score == limit
    ));
}

#[tokio::test]
async fn peer_chosen_non_pruning_point_cannot_become_virtual_utxo_anchor() {
    init_allocator_with_default_settings();
    let config = ConfigBuilder::new(SIMNET_PARAMS).skip_proof_of_work().build();
    let consensus = TestConsensus::new(&config);
    let workers = consensus.init();
    let actual_pruning_point = consensus.pruning_point();

    // The attacker chooses both a UTXO set and the commitment in an unrelated block X.
    let fabricated_outpoint = TransactionOutpoint::new(42u64.into(), 0);
    let fabricated_entry = UtxoEntry::new(2_870_000_000_000_000_000, ScriptPublicKey::from_vec(0, vec![0x51]), 0, false, None);
    let invented_utxos = [(fabricated_outpoint, fabricated_entry.clone())];
    let mut committed_multiset = MuHash::new();
    committed_multiset.add_utxo(&fabricated_outpoint, &fabricated_entry);

    let mut x = consensus.build_block_with_parents_and_transactions(blockhash::NONE, vec![actual_pruning_point], vec![]);
    x.header.utxo_commitment = committed_multiset.finalize();
    x.header.finalize();
    let x = x.to_immutable();
    let x_hash = x.hash();
    assert_ne!(x_hash, actual_pruning_point);

    // Store X's header, then supply its body through the trusted-block entry point.
    let header_status =
        consensus.validate_and_insert_block(Block::from_header_arc(x.header.clone())).virtual_state_task.await.unwrap();
    assert_eq!(header_status, BlockStatus::StatusHeaderOnly);
    let ghostdag = consensus.get_ghostdag_data(x_hash).unwrap();
    let body_status = consensus.validate_and_insert_trusted_block(TrustedBlock::new(x, ghostdag)).virtual_state_task.await.unwrap();
    assert_eq!(body_status, BlockStatus::StatusUTXOPendingVerification);
    assert_eq!(consensus.pruning_point(), actual_pruning_point);

    // The real pruning point still rejects a set with the wrong commitment.
    assert!(matches!(
        consensus.import_pruning_point_utxo_set(actual_pruning_point, committed_multiset),
        Err(PruningImportError::ImportedMultisetHashMismatch(..))
    ));

    // A matching commitment in X is insufficient: X is not the local pruning point.
    let mut imported_multiset = MuHash::new();
    consensus.append_imported_pruning_point_utxos(&invented_utxos, &mut imported_multiset);
    assert!(matches!(
        consensus.import_pruning_point_utxo_set(x_hash, imported_multiset),
        Err(PruningImportError::UnexpectedPruningPoint { expected, actual })
            if expected == actual_pruning_point && actual == x_hash
    ));
    let mut no_lanes = std::iter::empty();
    let metadata = SmtExportMetadata {
        lanes_root: ZERO_HASH,
        payload_and_ctx_digest: ZERO_HASH,
        parent_seq_commit: ZERO_HASH,
        active_lanes_count: 0,
    };
    assert!(matches!(
        consensus.import_pruning_point_smt(x_hash, metadata, actual_pruning_point, &mut no_lanes),
        Err(PruningImportError::UnexpectedPruningPoint { expected, actual })
            if expected == actual_pruning_point && actual == x_hash
    ));
    assert_eq!(consensus.pruning_point(), actual_pruning_point);
    assert_eq!(consensus.block_status(x_hash), BlockStatus::StatusUTXOPendingVerification);
    assert_eq!(consensus.get_virtual_parents().into_iter().collect::<Vec<_>>(), vec![actual_pruning_point]);
    let virtual_utxos = consensus.get_virtual_utxos(None, usize::MAX, false);
    assert!(!virtual_utxos.iter().any(|(outpoint, _)| *outpoint == fabricated_outpoint));

    consensus.shutdown(workers);
}
