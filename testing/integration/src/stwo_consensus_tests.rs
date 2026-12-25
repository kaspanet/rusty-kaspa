#[path = "../../../crypto/txscript/tests/stwo_cairo_verifier.rs"]
mod stwo;

use kaspa_consensus::config::ConfigBuilder;
use kaspa_consensus::consensus::test_consensus::TestConsensus;
use kaspa_consensus::params::{DEVNET_PARAMS, ForkActivation};
use kaspa_consensus_core::api::ConsensusApi;
use kaspa_consensus_core::api::args::TransactionValidationArgs;
use kaspa_consensus_core::blockstatus::BlockStatus;
use kaspa_consensus_core::coinbase::MinerData;
use kaspa_consensus_core::errors::block::RuleError;
use kaspa_consensus_core::tx::{
    GenesisCovenantGroup, MutableTransaction, Transaction, TransactionOutpoint, TransactionOutput, UtxoEntry,
};
use kaspa_hashes::Hash;
use kaspa_txscript::{opcodes::codes::OpTrue, pay_to_script_hash_script};
use kaspa_utils::arc::ArcExtensions;

#[tokio::test]
async fn stwo_proof_verifies_in_parallel_blocks() {
    let config = ConfigBuilder::new(DEVNET_PARAMS)
        .skip_proof_of_work()
        .edit_consensus_params(|p| {
            p.coinbase_maturity = 0;
            p.pq_activation = ForkActivation::always();
        })
        .build();
    let consensus = TestConsensus::new(&config);
    let wait_handles = consensus.init();
    let parts = stwo::build(&stwo::load_proof(), false);
    let n = parts.n_parts();
    let mut ledger = stwo::Ledger::default();
    let mut next_id = 1u64;
    let mut id = || -> Hash {
        next_id += 1;
        next_id.into()
    };

    let miner_spk = pay_to_script_hash_script(&[OpTrue]);
    let mut tip = config.genesis.hash;
    let mut funding = vec![];
    let need = n as u64 * stwo::VALUE + stwo::FEE;
    while funding.iter().map(|(_, v)| v).sum::<u64>() < need {
        let hash = id();
        let block = consensus.build_utxo_valid_block_with_parents(hash, vec![tip], MinerData::new(miner_spk.clone(), vec![]), vec![]);
        consensus.validate_and_insert_block(block.to_immutable()).virtual_state_task.await.unwrap();
        tip = hash;
        let coinbase = &consensus.get_block(hash).unwrap().transactions[0];
        for (i, out) in coinbase.outputs.iter().enumerate().filter(|(_, o)| o.script_public_key == miner_spk) {
            let outpoint = TransactionOutpoint::new(coinbase.id(), i as u32);
            ledger.utxos.insert(outpoint, UtxoEntry::new(out.value, out.script_public_key.clone(), 0, true, None));
            funding.push((outpoint, out.value));
        }
    }

    let commit = |tx: Transaction| -> Transaction {
        let mut tx = MutableTransaction::from_tx(tx);
        consensus
            .validate_mempool_transaction(&mut tx, &TransactionValidationArgs::default())
            .expect("consensus rejects the transaction");
        tx.tx.unwrap_or_clone()
    };

    let outputs = (0..n).map(|k| TransactionOutput::new(stwo::VALUE, pay_to_script_hash_script(&parts.part(k).redeem))).collect();
    let mut start = stwo::new_tx(funding.iter().map(|(o, _)| stwo::spend(*o, &[OpTrue])).collect(), outputs, vec![]);
    start.populate_genesis_covenants(&[GenesisCovenantGroup::new(0, (0..n as u32).collect())]).unwrap();
    start.finalize();
    let start = commit(ledger.accept(start, &[]).expect("start").0);
    let x = start.outputs[0].covenant.unwrap().covenant_id;
    let start_block = id();
    let status = consensus.add_utxo_valid_block_with_parents(start_block, vec![tip], vec![start.clone()]).await;
    assert!(matches!(status, Ok(BlockStatus::StatusUTXOValid)), "start block: {status:?}");

    let middle: Vec<Transaction> = (0..n)
        .map(|k| {
            let tx = stwo::part_tx(&start, k, &parts.part(k).redeem, &parts.part(k).payload, &[&parts.join]);
            commit(ledger.accept(tx, &[]).unwrap_or_else(|e| panic!("part {k}: {e}")).0)
        })
        .collect();

    // Each query transaction uses more than half the block's compute-mass limit at current prices.
    let overfull = consensus.add_utxo_valid_block_with_parents(id(), vec![start_block], middle[1..3].to_vec()).await;
    assert!(
        matches!(overfull, Err(RuleError::ExceedsComputeMassLimit(..) | RuleError::ExceedsTransientMassLimit(..))),
        "two query transactions must exceed one block's mass limit: {overfull:?}"
    );

    let mut siblings = vec![];
    for tx in &middle {
        let hash = id();
        let status = consensus.add_utxo_valid_block_with_parents(hash, vec![start_block], vec![tx.clone()]).await;
        assert!(matches!(status, Ok(BlockStatus::StatusUTXOValid)), "parallel block: {status:?}");
        siblings.push(hash);
    }
    let merge = id();
    let status = consensus.add_utxo_valid_block_with_parents(merge, siblings.clone(), vec![]).await;
    assert!(matches!(status, Ok(BlockStatus::StatusUTXOValid)), "merging block: {status:?}");

    let joins = middle.iter().map(|tx| stwo::spend(TransactionOutpoint::new(tx.id(), 0), &parts.join)).collect();
    let receipt_value = n as u64 * (stwo::VALUE - stwo::FEE) - stwo::FEE;
    let join = stwo::new_tx(joins, vec![stwo::bound(receipt_value, &parts.accepted, x)], vec![]);
    let join = commit(ledger.accept(join, &[]).expect("join").0);
    let join_block = id();
    let status = consensus.add_utxo_valid_block_with_parents(join_block, vec![merge], vec![join.clone()]).await;
    assert!(matches!(status, Ok(BlockStatus::StatusUTXOValid)), "join block: {status:?}");

    let held = stwo::spend(TransactionOutpoint::new(join.id(), 0), &parts.accepted);
    let carried = stwo::new_tx(vec![held], vec![stwo::bound(receipt_value - stwo::FEE, &parts.accepted, x)], vec![]);
    commit(ledger.accept(carried, &[]).expect("receipt").0);

    println!("overfull block rejected with {overfull:?}");
    println!(
        "{} funding blocks, start block, {} parallel blocks with {} verifier transactions, merging block, join block",
        next_id - 1 - (siblings.len() as u64 + 4),
        siblings.len(),
        middle.len()
    );
    consensus.shutdown(wait_handles);
}
