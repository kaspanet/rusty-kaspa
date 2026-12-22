use super::{client::ListeningClient, fee};
use itertools::Itertools;
use kaspa_addresses::Address;
use kaspa_consensus_core::{
    constants::{TX_VERSION, TX_VERSION_TOCCATA},
    header::Header,
    mass::SigopCount,
    sign::sign,
    subnets::{SUBNETWORK_ID_NATIVE, SubnetworkId},
    tx::{
        MutableTransaction, ScriptPublicKey, SignableTransaction, Transaction, TransactionId, TransactionInput, TransactionOutpoint,
        TransactionOutput, UtxoEntry,
    },
    utxo::{
        utxo_collection::{UtxoCollection, UtxoCollectionExtensions},
        utxo_diff::UtxoDiff,
    },
};
use kaspa_core::info;
use kaspa_grpc_client::GrpcClient;
use kaspa_rpc_core::{BlockAddedNotification, Notification, RpcUtxoEntry, VirtualDaaScoreChangedNotification, api::rpc::RpcApi};
use kaspa_txscript::pay_to_address_script;
use rand::{Rng, thread_rng};
use rayon::prelude::{IndexedParallelIterator, IntoParallelIterator, ParallelIterator};
use secp256k1::Keypair;
use std::{
    collections::{HashMap, HashSet, hash_map::Entry::Occupied},
    future::Future,
    sync::Arc,
    time::Duration,
};
use tokio::time::timeout;

pub(crate) const EXPAND_FACTOR: u64 = 2;
pub(crate) const CONTRACT_FACTOR: u64 = 2;

/// Builds a TX DAG based on the initial UTXO set and on constant params
pub fn generate_tx_dag(
    mut utxoset: UtxoCollection,
    schnorr_key: Keypair,
    spk: ScriptPublicKey,
    target_levels: usize,
    target_width: usize,
) -> Vec<Arc<Transaction>> {
    /*
    Algo:
       perform level by level:
           for target txs per level:
               select random utxos (distinctly)
               create and sign a tx
               append tx to level txs
               append tx to utxo diff
           apply level utxo diff to the utxo collection
    */

    let num_inputs = CONTRACT_FACTOR as usize;
    let num_outputs = EXPAND_FACTOR;

    let mut txs = Vec::with_capacity(target_levels * target_width);

    for i in 0..target_levels {
        let mut utxo_diff = UtxoDiff::default();
        utxoset
            .iter()
            .take(num_inputs * target_width)
            .chunks(num_inputs)
            .into_iter()
            .map(|c| c.into_iter().map(|(o, e)| (TransactionInput::new(*o, vec![], 0, 1), e.clone())).unzip())
            .collect::<Vec<(Vec<_>, Vec<_>)>>()
            .into_par_iter()
            .map(|(inputs, entries)| {
                let total_in = entries.iter().map(|e| e.amount).sum::<u64>();
                let total_out = total_in - fee::calc_for_plain_standard_tx(num_inputs, num_outputs);
                let outputs = (0..num_outputs)
                    .map(|_| TransactionOutput { value: total_out / num_outputs, script_public_key: spk.clone(), covenant: None })
                    .collect_vec();
                let unsigned_tx = Transaction::new(TX_VERSION, inputs, outputs, 0, SUBNETWORK_ID_NATIVE, 0, vec![]);
                sign(SignableTransaction::with_entries(unsigned_tx, entries), schnorr_key)
            })
            .collect::<Vec<_>>()
            .into_iter()
            .for_each(|signed_tx| {
                utxo_diff.add_transaction(&signed_tx.as_verifiable(), 0).unwrap();
                txs.push(Arc::new(signed_tx.tx));
            });
        utxoset.remove_collection(&utxo_diff.remove);
        utxoset.add_collection(&utxo_diff.add);

        if i % (target_levels / 10).max(1) == 0 {
            info!("Generated {} txs", txs.len());
        }
    }

    txs
}

fn make_lane_id(level_idx: usize, lane_idx: usize) -> SubnetworkId {
    // KIP-21 user-lane shape: `[namespace (4 bytes), 0×16]` with a non-zero
    // namespace. Keep bytes[1..4] non-zero even for (level, lane) = (0, 0),
    // otherwise `[x, 0×19]` is interpreted as a reserved system ID before the
    // user-lane rule is reached.
    assert!(level_idx <= u16::MAX as usize, "level_idx must fit in u16");
    assert!(lane_idx <= u8::MAX as usize, "lane_idx must fit in u8");
    let mut bytes = [0u8; 20];
    bytes[0..2].copy_from_slice(&(level_idx as u16).to_be_bytes());
    bytes[2] = 0xFF;
    bytes[3] = lane_idx as u8;
    SubnetworkId::from_bytes(bytes)
}

fn generate_level_lane_assignments<R: Rng + ?Sized>(
    level_idx: usize,
    target_width: usize,
    lanes_per_level: usize,
    rng: &mut R,
) -> Vec<SubnetworkId> {
    assert!(lanes_per_level > 0, "lanes_per_level must be positive");

    let lane_ids = (0..lanes_per_level).map(|lane_idx| make_lane_id(level_idx, lane_idx)).collect_vec();
    (0..target_width).map(|_| lane_ids[rng.gen_range(0..lanes_per_level)]).collect()
}

/// Like [`generate_tx_dag`] but each level draws tx lanes from a level-local pool
/// of `lanes_per_level` unique subnetwork IDs.
///
/// Uses `TX_VERSION_TOCCATA` so non-native subnetworks pass validation.
pub fn generate_tx_dag_with_lanes(
    mut utxoset: UtxoCollection,
    schnorr_key: Keypair,
    spk: ScriptPublicKey,
    target_levels: usize,
    target_width: usize,
    lanes_per_level: usize,
) -> Vec<Arc<Transaction>> {
    let num_inputs = CONTRACT_FACTOR as usize;
    let num_outputs = EXPAND_FACTOR;
    let mut rng = thread_rng();

    let mut txs = Vec::with_capacity(target_levels * target_width);

    for i in 0..target_levels {
        let level_lane_assignments = generate_level_lane_assignments(i, target_width, lanes_per_level, &mut rng);
        let mut utxo_diff = UtxoDiff::default();
        utxoset
            .iter()
            .take(num_inputs * target_width)
            .chunks(num_inputs)
            .into_iter()
            .map(|c| c.into_iter().map(|(o, e)| (TransactionInput::new(*o, vec![], 0, 1), e.clone())).unzip())
            .collect::<Vec<(Vec<_>, Vec<_>)>>()
            .into_par_iter()
            .enumerate()
            .map(|(j, (inputs, entries))| {
                let subnetwork = level_lane_assignments[j];
                let total_in = entries.iter().map(|e| e.amount).sum::<u64>();
                let total_out = total_in - fee::calc_for_plain_standard_tx(num_inputs, num_outputs);
                let outputs = (0..num_outputs)
                    .map(|_| TransactionOutput { value: total_out / num_outputs, script_public_key: spk.clone(), covenant: None })
                    .collect_vec();
                let unsigned_tx = Transaction::new(TX_VERSION_TOCCATA, inputs, outputs, 0, subnetwork, 0, vec![]);
                sign(SignableTransaction::with_entries(unsigned_tx, entries), schnorr_key)
            })
            .collect::<Vec<_>>()
            .into_iter()
            .for_each(|signed_tx| {
                utxo_diff.add_transaction(&signed_tx.as_verifiable(), 0).unwrap();
                txs.push(Arc::new(signed_tx.tx));
            });
        utxoset.remove_collection(&utxo_diff.remove);
        utxoset.add_collection(&utxo_diff.add);

        if i % (target_levels / 10).max(1) == 0 {
            info!(
                "Generated {} txs ({} lane ids per level, {} unique level lane ids so far)",
                txs.len(),
                lanes_per_level,
                (i + 1) * lanes_per_level
            );
        }
    }

    txs
}

/// Sanity test verifying that the generated TX DAG is valid, topologically ordered and has no double spends
pub fn verify_tx_dag(initial_utxoset: &UtxoCollection, txs: &[Arc<Transaction>]) {
    let mut prev_txs: HashMap<TransactionId, Arc<Transaction>> = HashMap::new();
    let mut used_outpoints = HashSet::with_capacity(txs.len() * 2);
    for tx in txs.iter() {
        for input in tx.inputs.iter() {
            assert!(used_outpoints.insert(input.previous_outpoint));
            if let Occupied(e) = prev_txs.entry(input.previous_outpoint.transaction_id) {
                assert!(e.get().outputs.len() > input.previous_outpoint.index as usize);
            } else {
                assert!(initial_utxoset.contains_key(&input.previous_outpoint));
            }
        }
        assert!(prev_txs.insert(tx.id(), tx.clone()).is_none());
    }
}

pub async fn wait_for<Fut>(sleep_millis: u64, max_iterations: u64, success: impl Fn() -> Fut, panic_message: &'static str)
where
    Fut: Future<Output = bool>,
{
    let mut i: u64 = 0;
    loop {
        i += 1;
        tokio::time::sleep(Duration::from_millis(sleep_millis)).await;
        if success().await {
            break;
        } else if i >= max_iterations {
            panic!("{}", panic_message);
        }
    }
}

/// Waits (bounded) until the value behind `weak` is dropped.
pub async fn wait_dropped<T>(weak: std::sync::Weak<T>, panic_message: &'static str) {
    async fn dropped<T>(weak: std::sync::Weak<T>) -> bool {
        weak.strong_count() == 0
    }
    wait_for(50, 200, move || Box::pin(dropped(weak.clone())), panic_message).await;
}

pub fn generate_tx(
    schnorr_key: Keypair,
    utxos: &[(TransactionOutpoint, UtxoEntry)],
    amount: u64,
    num_outputs: u64,
    address: &Address,
) -> Transaction {
    let total_in = utxos.iter().map(|x| x.1.amount).sum::<u64>();
    assert!(amount <= total_in - fee::calc_for_plain_standard_tx(utxos.len(), num_outputs));
    let script_public_key = pay_to_address_script(address);
    let inputs = utxos
        .iter()
        .map(|(op, _)| TransactionInput {
            previous_outpoint: *op,
            signature_script: vec![],
            sequence: 0,
            compute_commit: SigopCount(1).into(),
        })
        .collect_vec();

    let outputs = (0..num_outputs)
        .map(|_| TransactionOutput { value: amount / num_outputs, script_public_key: script_public_key.clone(), covenant: None })
        .collect_vec();
    let unsigned_tx = Transaction::new(TX_VERSION, inputs, outputs, 0, SUBNETWORK_ID_NATIVE, 0, vec![]);
    let signed_tx =
        sign(MutableTransaction::with_entries(unsigned_tx, utxos.iter().map(|(_, entry)| entry.clone()).collect_vec()), schnorr_key);
    signed_tx.tx
}

pub async fn fetch_spendable_utxos(
    client: &impl RpcApi,
    address: Address,
    coinbase_maturity: u64,
) -> Vec<(TransactionOutpoint, UtxoEntry)> {
    let resp = client.get_utxos_by_addresses(vec![address.clone()]).await.unwrap();
    let virtual_daa_score = client.get_server_info().await.unwrap().virtual_daa_score;
    let mut utxos = Vec::with_capacity(resp.len());
    for resp_entry in
        resp.into_iter().filter(|resp_entry| is_utxo_spendable(&resp_entry.utxo_entry, virtual_daa_score, coinbase_maturity))
    {
        assert!(resp_entry.address.is_some());
        assert_eq!(*resp_entry.address.as_ref().unwrap(), address);
        utxos.push((TransactionOutpoint::from(resp_entry.outpoint), UtxoEntry::from(resp_entry.utxo_entry)));
    }
    utxos.sort_by_key(|(_, entry)| std::cmp::Reverse(entry.amount));
    utxos
}

pub fn is_utxo_spendable(entry: &RpcUtxoEntry, virtual_daa_score: u64, coinbase_maturity: u64) -> bool {
    let needed_confirmations = if !entry.is_coinbase { 10 } else { coinbase_maturity };
    entry.block_daa_score + needed_confirmations <= virtual_daa_score
}

/// Mines a block through `submitting_client` without waiting for notifications. Returns the block hash.
pub async fn mine_block_alone(pay_address: Address, submitting_client: &GrpcClient) -> kaspa_hashes::Hash {
    let template = submitting_client.get_block_template(pay_address, vec![]).await.unwrap();
    let hash: kaspa_hashes::Hash = (&template.block.header).try_into().map(|header: Header| header.hash).unwrap();
    submitting_client.submit_block(template.block, false).await.unwrap();
    hash
}

/// Mines blocks through `submitting_client` until `receiver` gets a BlockAdded notification.
/// Subscription commands are processed asynchronously, so the first notification may lag.
pub async fn mine_until_block_added(
    pay_address: Address,
    submitting_client: &GrpcClient,
    receiver: &async_channel::Receiver<Notification>,
) {
    for _ in 0..10 {
        mine_block_alone(pay_address.clone(), submitting_client).await;
        if let Ok(Ok(Notification::BlockAdded(_))) = timeout(Duration::from_secs(2), receiver.recv()).await {
            return;
        }
    }
    panic!("no BlockAdded notification after mining 10 blocks");
}

/// Waits (bounded) until the next notification on `receiver` is the BlockAdded notification for `hash`.
pub async fn expect_block_added(hash: kaspa_hashes::Hash, receiver: &async_channel::Receiver<Notification>) {
    match timeout(Duration::from_secs(10), receiver.recv()).await.expect("no notification within 10 seconds").unwrap() {
        Notification::BlockAdded(notification) => assert_eq!(notification.block.header.hash, hash, "wrong block notified"),
        notification => panic!("unexpected notification {notification:?}"),
    }
}

pub async fn mine_block(pay_address: Address, submitting_client: &GrpcClient, listening_clients: &[ListeningClient]) {
    // Discard notifications from previous blocks so this helper waits only for the block it submits.
    listening_clients.iter().for_each(|x| {
        x.block_added_listener().unwrap().drain();
        x.virtual_daa_score_changed_listener().unwrap().drain();
    });

    // Mine a block
    let template = submitting_client.get_block_template(pay_address.clone(), vec![]).await.unwrap();
    let header: Header = (&template.block.header).try_into().unwrap();
    let block_hash = header.hash;
    submitting_client.submit_block(template.block, false).await.unwrap();

    let timeout_duration = Duration::from_millis(10_000);

    // Wait for each listening client to get notified the submitted block was added to the DAG
    for client in listening_clients.iter() {
        let block_daa_score: u64 =
            match timeout(timeout_duration, client.block_added_listener().unwrap().receiver.recv()).await.unwrap().unwrap() {
                Notification::BlockAdded(BlockAddedNotification { block }) => {
                    assert_eq!(block.header.hash, block_hash);
                    block.header.daa_score
                }
                _ => panic!("wrong notification type"),
            };
        match timeout(timeout_duration, client.virtual_daa_score_changed_listener().unwrap().receiver.recv()).await.unwrap().unwrap() {
            Notification::VirtualDaaScoreChanged(VirtualDaaScoreChangedNotification { virtual_daa_score }) => {
                assert_eq!(virtual_daa_score, block_daa_score + 1);
            }
            _ => panic!("wrong notification type"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{generate_level_lane_assignments, make_lane_id};
    use rand::{SeedableRng, rngs::SmallRng};
    use std::collections::HashSet;

    #[test]
    fn level_lane_assignments_use_level_local_lane_pools() {
        let mut rng = SmallRng::seed_from_u64(42);
        let lanes_per_level = 4;

        let level_0_assignments = generate_level_lane_assignments(0, 128, lanes_per_level, &mut rng);
        let level_1_assignments = generate_level_lane_assignments(1, 128, lanes_per_level, &mut rng);

        let level_0_pool: HashSet<_> = (0..lanes_per_level).map(|lane_idx| make_lane_id(0, lane_idx)).collect();
        let level_1_pool: HashSet<_> = (0..lanes_per_level).map(|lane_idx| make_lane_id(1, lane_idx)).collect();

        assert_eq!(level_0_pool.len(), lanes_per_level);
        assert_eq!(level_1_pool.len(), lanes_per_level);
        assert!(level_0_pool.is_disjoint(&level_1_pool));
        assert!(level_0_assignments.iter().all(|lane_id| level_0_pool.contains(lane_id)));
        assert!(level_1_assignments.iter().all(|lane_id| level_1_pool.contains(lane_id)));
    }

    #[test]
    #[should_panic(expected = "lanes_per_level must be positive")]
    fn level_lane_assignments_require_positive_lane_count() {
        let mut rng = SmallRng::seed_from_u64(7);
        let _ = generate_level_lane_assignments(0, 1, 0, &mut rng);
    }
}
