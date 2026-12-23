use std::{str::FromStr, sync::Arc, time::Duration};

use crate::common::{client_notify::ChannelNotify, daemon::Daemon};
use futures_util::future::try_join_all;
use kaspa_addresses::{Address, Prefix, Version};
use kaspa_consensus::params::SIMNET_GENESIS;
use kaspa_consensus_core::{
    constants::MAX_SOMPI,
    header::Header,
    subnets::{SUBNETWORK_ID_COINBASE, SubnetworkId},
    tx::Transaction,
};
use kaspa_core::{assert_match, info};
use kaspa_grpc_core::ops::KaspadPayloadOps;
use kaspa_hashes::Hash;
use kaspa_notify::{
    connection::{ChannelConnection, ChannelType},
    scope::{
        BlockAddedScope, FinalityConflictScope, NewBlockTemplateScope, PruningPointUtxoSetOverrideScope, Scope,
        SinkBlueScoreChangedScope, UtxosChangedScope, VirtualChainChangedScope, VirtualDaaScoreChangedScope,
    },
};
use kaspa_rpc_core::{Notification, api::rpc::RpcApi, model::*};
use kaspa_utils::{fd_budget, networking::ContextualNetAddress};
use kaspad_lib::args::Args;
use tokio::task::JoinHandle;

#[macro_export]
macro_rules! tst {
    ($op:ident, $test_body:block) => {
        tokio::spawn(async move {
            info!("Testing  {:?}", $op);
            $test_body
        })
    };

    ($op:ident, $reason:literal) => {
        tokio::spawn(async move {
            info!("Skipping {:?} --- {}", $op, $reason);
        })
    };
}

/// `cargo test --release --package kaspa-testing-integration --lib -- rpc_tests::sanity_test`
#[tokio::test]
async fn sanity_test() {
    kaspa_core::log::try_init_logger("info");
    // As we log the panic, we want to set it up after the logger
    kaspa_core::panic::configure_panic();

    let args = Args {
        simnet: true,
        disable_upnp: true, // UPnP registration might take some time and is not needed for this test
        enable_unsynced_mining: true,
        block_template_cache_lifetime: Some(0),
        utxoindex: true,
        covenant_index: true,
        unsafe_rpc: true,
        ..Default::default()
    };

    let fd_total_budget = fd_budget::test_limit();
    let mut daemon = Daemon::new_random_with_args(args, fd_total_budget);
    let client = daemon.start().await;
    let (sender, _) = async_channel::unbounded();
    let connection = ChannelConnection::new("test", sender, ChannelType::Closable);
    let listener_id = client.register_new_listener(connection);
    let mut tasks: Vec<JoinHandle<()>> = Vec::new();

    // The intent of this for/match design (emphasizing the absence of an arm with fallback pattern in the match)
    // is to force any implementor of a new RpcApi method to add a matching arm here and to strongly incentivize
    // the adding of an actual sanity test of said new method.
    for op in KaspadPayloadOps::iter() {
        let network_id = daemon.network;
        let task: JoinHandle<()> = match op {
            KaspadPayloadOps::SubmitBlock => {
                let rpc_client = client.clone();
                tst!(op, {
                    // Register to basic virtual events in order to keep track of block submission
                    let (sender, event_receiver) = async_channel::unbounded();
                    rpc_client.start(Some(Arc::new(ChannelNotify::new(sender)))).await;
                    rpc_client
                        .start_notify(Default::default(), Scope::VirtualDaaScoreChanged(VirtualDaaScoreChangedScope {}))
                        .await
                        .unwrap();

                    // Before submitting a first block, the sink is the genesis,
                    let response = rpc_client.get_sink_call(None, GetSinkRequest {}).await.unwrap();
                    assert_eq!(response.sink, SIMNET_GENESIS.hash);
                    let response = rpc_client.get_sink_blue_score_call(None, GetSinkBlueScoreRequest {}).await.unwrap();
                    assert_eq!(response.blue_score, 0);

                    // the block count is 0
                    let response = rpc_client.get_block_count_call(None, GetBlockCountRequest {}).await.unwrap();
                    assert_eq!(response.block_count, 0);

                    // and the virtual chain is the genesis only
                    let response = rpc_client
                        .get_virtual_chain_from_block_call(
                            None,
                            GetVirtualChainFromBlockRequest {
                                start_hash: SIMNET_GENESIS.hash,
                                include_accepted_transaction_ids: false,
                                min_confirmation_count: None,
                            },
                        )
                        .await
                        .unwrap();
                    assert!(response.added_chain_block_hashes.is_empty());
                    assert!(response.removed_chain_block_hashes.is_empty());

                    // Get a block template
                    let GetBlockTemplateResponse { block, is_synced } = rpc_client
                        .get_block_template_call(
                            None,
                            GetBlockTemplateRequest {
                                pay_address: Address::new(Prefix::Simnet, Version::PubKey, &[0u8; 32]),
                                extra_data: Vec::new(),
                            },
                        )
                        .await
                        .unwrap();
                    assert!(!is_synced);

                    // Compute the expected block hash for the received block
                    let header: Header = (&block.header).try_into().unwrap();
                    let block_hash = header.hash;

                    // Submit the template (no mining, in simnet PoW is skipped)
                    let response = rpc_client.submit_block(block.clone(), false).await.unwrap();
                    assert_eq!(response.report, SubmitBlockReport::Success);

                    // Wait for virtual event indicating the block was processed and entered past(virtual)
                    while let Ok(notification) = match tokio::time::timeout(Duration::from_secs(1), event_receiver.recv()).await {
                        Ok(res) => res,
                        Err(elapsed) => panic!("expected virtual event before {}", elapsed),
                    } {
                        match notification {
                            Notification::VirtualDaaScoreChanged(msg) if msg.virtual_daa_score == 1 => {
                                break;
                            }
                            Notification::VirtualDaaScoreChanged(msg) if msg.virtual_daa_score > 1 => {
                                panic!("DAA score too high for number of submitted blocks")
                            }
                            Notification::VirtualDaaScoreChanged(_) => {}
                            _ => {}
                        }
                    }

                    // After submitting a first block, the sink is the submitted block,
                    let response = rpc_client.get_sink_call(None, GetSinkRequest {}).await.unwrap();
                    assert_eq!(response.sink, block_hash);

                    // the block count is 1
                    let response = rpc_client.get_block_count_call(None, GetBlockCountRequest {}).await.unwrap();
                    assert_eq!(response.block_count, 1);

                    // and the virtual chain from genesis contains the added block
                    let response = rpc_client
                        .get_virtual_chain_from_block_call(
                            None,
                            GetVirtualChainFromBlockRequest {
                                start_hash: SIMNET_GENESIS.hash,
                                include_accepted_transaction_ids: false,
                                min_confirmation_count: None,
                            },
                        )
                        .await
                        .unwrap();
                    assert!(response.added_chain_block_hashes.contains(&block_hash));
                    assert!(response.removed_chain_block_hashes.is_empty());

                    // VSPC min confirmation count test
                    let vc_min_count_1_response = rpc_client
                        .get_virtual_chain_from_block_call(
                            None,
                            GetVirtualChainFromBlockRequest {
                                start_hash: SIMNET_GENESIS.hash,
                                include_accepted_transaction_ids: false,
                                min_confirmation_count: Some(1),
                            },
                        )
                        .await
                        .unwrap();
                    assert!(vc_min_count_1_response.added_chain_block_hashes.is_empty());

                    let result =
                        rpc_client.get_current_block_color_call(None, GetCurrentBlockColorRequest { hash: SIMNET_GENESIS.hash }).await;

                    // Genesis was merged by the new sink, so we're expecting a positive blueness response
                    assert_match!(result, Ok(GetCurrentBlockColorResponse { blue: true }));

                    // The new sink has no merging block yet, so we expect a MergerNotFound error
                    let result = rpc_client.get_current_block_color_call(None, GetCurrentBlockColorRequest { hash: block_hash }).await;
                    assert!(result.is_err());

                    // Non-existing blocks should return an error
                    let result = rpc_client.get_current_block_color_call(None, GetCurrentBlockColorRequest { hash: 999.into() }).await;
                    assert!(result.is_err());
                })
            }

            KaspadPayloadOps::GetBlockTemplate => {
                tst!(op, "see SubmitBlock")
            }

            KaspadPayloadOps::GetCurrentBlockColor => {
                tst!(op, "see SubmitBlock")
            }

            KaspadPayloadOps::GetBlockRewardInfo => {
                let rpc_client = client.clone();
                tst!(op, {
                    let response = rpc_client
                        .get_block_reward_info_call(None, GetBlockRewardInfoRequest { hash: SIMNET_GENESIS.hash })
                        .await
                        .unwrap();

                    assert_eq!(response.block_color, RpcBlockColor::Unknown);
                    assert_eq!(response.header.hash, SIMNET_GENESIS.hash);
                })
            }

            KaspadPayloadOps::GetCurrentNetwork => {
                let rpc_client = client.clone();
                tst!(op, {
                    let response = rpc_client.get_current_network_call(None, GetCurrentNetworkRequest {}).await.unwrap();
                    assert_eq!(response.network, network_id.network_type);
                })
            }

            KaspadPayloadOps::GetBlock => {
                let rpc_client = client.clone();
                tst!(op, {
                    let result =
                        rpc_client.get_block_call(None, GetBlockRequest { hash: 0.into(), include_transactions: false }).await;
                    assert!(result.is_err());

                    let response = rpc_client
                        .get_block_call(None, GetBlockRequest { hash: SIMNET_GENESIS.hash, include_transactions: false })
                        .await
                        .unwrap();
                    assert_eq!(response.block.header.hash, SIMNET_GENESIS.hash);
                })
            }

            KaspadPayloadOps::GetBlocks => {
                let rpc_client = client.clone();
                tst!(op, {
                    let response = rpc_client
                        .get_blocks_call(None, GetBlocksRequest { include_blocks: true, include_transactions: false, low_hash: None })
                        .await
                        .unwrap();
                    assert_eq!(response.blocks.len(), 1, "genesis block should be returned");
                    assert_eq!(response.blocks[0].header.hash, SIMNET_GENESIS.hash);
                    assert_eq!(response.block_hashes[0], SIMNET_GENESIS.hash);
                })
            }

            KaspadPayloadOps::GetInfo => {
                let rpc_client = client.clone();
                tst!(op, {
                    let response = rpc_client.get_info_call(None, GetInfoRequest {}).await.unwrap();
                    assert_eq!(response.server_version, kaspa_core::kaspad_env::version().to_string());
                    assert_eq!(response.mempool_size, 0);
                    assert!(response.is_utxo_indexed);
                    assert!(response.has_message_id);
                    assert!(response.has_notify_command);
                })
            }

            KaspadPayloadOps::Shutdown => {
                // This test is purposely left blank since shutdown can only be tested after all other
                // tests completed
                tst!(op, "must be run in the end")
            }

            KaspadPayloadOps::GetPeerAddresses => {
                tst!(op, "see AddPeer, Ban")
            }

            KaspadPayloadOps::GetSink => {
                tst!(op, "see SubmitBlock")
            }

            KaspadPayloadOps::GetMempoolEntry => {
                let rpc_client = client.clone();
                tst!(op, {
                    let response_result = rpc_client
                        .get_mempool_entry_call(
                            None,
                            GetMempoolEntryRequest {
                                transaction_id: 0.into(),
                                include_orphan_pool: true,
                                filter_transaction_pool: false,
                            },
                        )
                        .await;
                    // Test Get Mempool Entry:
                    // TODO: Fix by adding actual mempool entries this can get because otherwise it errors out
                    assert!(response_result.is_err());
                })
            }

            KaspadPayloadOps::GetMempoolEntries => {
                let rpc_client = client.clone();
                tst!(op, {
                    let response = rpc_client
                        .get_mempool_entries_call(
                            None,
                            GetMempoolEntriesRequest { include_orphan_pool: true, filter_transaction_pool: false },
                        )
                        .await
                        .unwrap();
                    assert!(response.mempool_entries.is_empty());
                })
            }

            KaspadPayloadOps::GetConnectedPeerInfo => {
                let rpc_client = client.clone();
                tst!(op, {
                    let response = rpc_client.get_connected_peer_info_call(None, GetConnectedPeerInfoRequest {}).await.unwrap();
                    assert!(response.peer_info.is_empty());
                })
            }

            KaspadPayloadOps::AddPeer => {
                let rpc_client = client.clone();
                tst!(op, {
                    let peer_address = ContextualNetAddress::from_str("1.2.3.4").unwrap();
                    let _ = rpc_client.add_peer_call(None, AddPeerRequest { peer_address, is_permanent: true }).await.unwrap();

                    // Add peer only adds the IP to a connection request. It will only be added to known_addresses if it
                    // actually can be connected to. So in this test we can't expect it to be added unless we set up an
                    // actual peer.
                    let response = rpc_client.get_peer_addresses_call(None, GetPeerAddressesRequest {}).await.unwrap();
                    assert!(response.known_addresses.is_empty());
                })
            }

            KaspadPayloadOps::Ban => {
                let rpc_client = client.clone();
                tst!(op, {
                    let peer_address = ContextualNetAddress::from_str("5.6.7.8").unwrap();
                    let ip = peer_address.normalize(1).ip;

                    let _ = rpc_client.add_peer_call(None, AddPeerRequest { peer_address, is_permanent: false }).await.unwrap();
                    let _ = rpc_client.ban_call(None, BanRequest { ip }).await.unwrap();

                    let response = rpc_client.get_peer_addresses_call(None, GetPeerAddressesRequest {}).await.unwrap();
                    assert!(response.banned_addresses.contains(&ip));

                    let _ = rpc_client.unban_call(None, UnbanRequest { ip }).await.unwrap();
                    let response = rpc_client.get_peer_addresses_call(None, GetPeerAddressesRequest {}).await.unwrap();
                    assert!(!response.banned_addresses.contains(&ip));
                })
            }

            KaspadPayloadOps::Unban => {
                tst!(op, "see Ban")
            }

            KaspadPayloadOps::SubmitTransaction => {
                let rpc_client = client.clone();
                tst!(op, {
                    // Build an erroneous transaction...
                    let transaction = Transaction::new(0, vec![], vec![], 0, SubnetworkId::default(), 0, vec![]);
                    let result = rpc_client.submit_transaction((&transaction).into(), false).await;
                    // ...that gets rejected by the consensus
                    assert!(result.is_err());
                })
            }

            KaspadPayloadOps::SubmitTransactionReplacement => {
                let rpc_client = client.clone();
                tst!(op, {
                    // Build an erroneous transaction...
                    let transaction = Transaction::new(0, vec![], vec![], 0, SubnetworkId::default(), 0, vec![]);
                    let result = rpc_client.submit_transaction_replacement((&transaction).into()).await;
                    // ...that gets rejected by the consensus
                    assert!(result.is_err());
                })
            }

            KaspadPayloadOps::GetSubnetwork => {
                let rpc_client = client.clone();
                tst!(op, {
                    let result =
                        rpc_client.get_subnetwork_call(None, GetSubnetworkRequest { subnetwork_id: SubnetworkId::from_byte(0) }).await;

                    // Err because it's currently unimplemented
                    assert!(result.is_err());
                })
            }

            KaspadPayloadOps::GetVirtualChainFromBlock => {
                tst!(op, "see SubmitBlock")
            }

            KaspadPayloadOps::GetBlockCount => {
                tst!(op, "see SubmitBlock")
            }

            KaspadPayloadOps::GetBlockDagInfo => {
                let rpc_client = client.clone();
                tst!(op, {
                    let response = rpc_client.get_block_dag_info_call(None, GetBlockDagInfoRequest {}).await.unwrap();
                    assert_eq!(response.network, network_id);
                })
            }

            KaspadPayloadOps::ResolveFinalityConflict => {
                let rpc_client = client.clone();
                tst!(op, {
                    let response_result = rpc_client
                        .resolve_finality_conflict_call(
                            None,
                            ResolveFinalityConflictRequest { finality_block_hash: Hash::from_bytes([0; 32]) },
                        )
                        .await;

                    // Err because it's currently unimplemented
                    assert!(response_result.is_err());
                })
            }

            KaspadPayloadOps::GetHeaders => {
                let rpc_client = client.clone();
                tst!(op, {
                    let response_result = rpc_client
                        .get_headers_call(None, GetHeadersRequest { start_hash: SIMNET_GENESIS.hash, limit: 1, is_ascending: true })
                        .await;

                    // Err because it's currently unimplemented
                    assert!(response_result.is_err());
                })
            }

            KaspadPayloadOps::GetUtxosByAddresses => {
                let rpc_client = client.clone();
                tst!(op, {
                    let addresses = vec![Address::new(Prefix::Simnet, Version::PubKey, &[0u8; 32])];
                    let response =
                        rpc_client.get_utxos_by_addresses_call(None, GetUtxosByAddressesRequest { addresses }).await.unwrap();
                    assert!(response.entries.is_empty());
                })
            }

            KaspadPayloadOps::GetUtxosByAddressesV2 => {
                let rpc_client = client.clone();
                tst!(op, {
                    let addresses = vec![Address::new(Prefix::Simnet, Version::PubKey, &[0u8; 32])];
                    let response = rpc_client
                        .get_utxos_by_addresses_v2_call(None, GetUtxosByAddressesV2Request::new(addresses, None, None, None, None))
                        .await
                        .unwrap();
                    assert!(response.entries.is_empty());
                })
            }

            KaspadPayloadOps::GetUtxosByCovenantIds => {
                let rpc_client = client.clone();
                tst!(op, {
                    let covenant_ids = vec![Hash::from_bytes([1u8; 32])];
                    let response = rpc_client
                        .get_utxos_by_covenant_ids_call(
                            None,
                            GetUtxosByCovenantIdsRequest::new(covenant_ids, vec![], None, None, None, None),
                        )
                        .await
                        .unwrap();
                    assert!(response.entries.is_empty());
                    assert!(response.next_cursor.is_none());
                })
            }

            KaspadPayloadOps::GetBalanceByAddress => {
                let rpc_client = client.clone();
                tst!(op, {
                    let response = rpc_client
                        .get_balance_by_address_call(
                            None,
                            GetBalanceByAddressRequest { address: Address::new(Prefix::Simnet, Version::PubKey, &[0u8; 32]) },
                        )
                        .await
                        .unwrap();
                    assert_eq!(response.balance, 0);
                })
            }

            KaspadPayloadOps::GetBalancesByAddresses => {
                let rpc_client = client.clone();
                tst!(op, {
                    let addresses = vec![Address::new(Prefix::Simnet, Version::PubKey, &[1u8; 32])];
                    let response = rpc_client
                        .get_balances_by_addresses_call(None, GetBalancesByAddressesRequest::new(addresses.clone()))
                        .await
                        .unwrap();
                    assert_eq!(response.entries.len(), 1);
                    assert_eq!(response.entries[0].address, addresses[0]);
                    assert_eq!(response.entries[0].balance, Some(0));

                    let response =
                        rpc_client.get_balances_by_addresses_call(None, GetBalancesByAddressesRequest::new(vec![])).await.unwrap();
                    assert!(response.entries.is_empty());
                })
            }

            KaspadPayloadOps::GetSinkBlueScore => {
                let rpc_client = client.clone();
                tst!(op, {
                    let response = rpc_client.get_sink_blue_score_call(None, GetSinkBlueScoreRequest {}).await.unwrap();
                    // A concurrent test may have added a single block so the blue score can be either 0 or 1
                    assert!(response.blue_score < 2);
                })
            }

            KaspadPayloadOps::EstimateNetworkHashesPerSecond => {
                let rpc_client = client.clone();
                tst!(op, {
                    let response_result = rpc_client
                        .estimate_network_hashes_per_second_call(
                            None,
                            EstimateNetworkHashesPerSecondRequest { window_size: 1000, start_hash: None },
                        )
                        .await;
                    // The current DAA window is almost empty so an error is expected
                    assert!(response_result.is_err());
                })
            }

            KaspadPayloadOps::GetMempoolEntriesByAddresses => {
                let rpc_client = client.clone();
                tst!(op, {
                    let addresses = vec![Address::new(Prefix::Simnet, Version::PubKey, &[0u8; 32])];
                    let response = rpc_client
                        .get_mempool_entries_by_addresses_call(
                            None,
                            GetMempoolEntriesByAddressesRequest::new(addresses.clone(), true, false),
                        )
                        .await
                        .unwrap();
                    assert_eq!(response.entries.len(), 1);
                    assert_eq!(response.entries[0].address, addresses[0]);
                    assert!(response.entries[0].receiving.is_empty());
                    assert!(response.entries[0].sending.is_empty());
                })
            }

            KaspadPayloadOps::GetCoinSupply => {
                let rpc_client = client.clone();
                tst!(op, {
                    let response = rpc_client.get_coin_supply_call(None, GetCoinSupplyRequest {}).await.unwrap();
                    assert_eq!(response.circulating_sompi, 0);
                    assert_eq!(response.max_sompi, MAX_SOMPI);
                })
            }

            KaspadPayloadOps::Ping => {
                let rpc_client = client.clone();
                tst!(op, {
                    let _ = rpc_client.ping_call(None, PingRequest {}).await.unwrap();
                })
            }

            KaspadPayloadOps::GetConnections => {
                let rpc_client = client.clone();
                tst!(op, {
                    let _ = rpc_client.get_connections_call(None, GetConnectionsRequest { include_profile_data: true }).await.unwrap();
                })
            }

            KaspadPayloadOps::GetMetrics => {
                let rpc_client = client.clone();
                tst!(op, {
                    let get_metrics_call_response = rpc_client
                        .get_metrics_call(
                            None,
                            GetMetricsRequest {
                                consensus_metrics: true,
                                connection_metrics: true,
                                bandwidth_metrics: true,
                                process_metrics: true,
                                storage_metrics: true,
                                custom_metrics: true,
                            },
                        )
                        .await
                        .unwrap();
                    assert!(get_metrics_call_response.process_metrics.is_some());
                    assert!(get_metrics_call_response.consensus_metrics.is_some());

                    let get_metrics_call_response = rpc_client
                        .get_metrics_call(
                            None,
                            GetMetricsRequest {
                                consensus_metrics: false,
                                connection_metrics: true,
                                bandwidth_metrics: true,
                                process_metrics: true,
                                storage_metrics: true,
                                custom_metrics: true,
                            },
                        )
                        .await
                        .unwrap();
                    assert!(get_metrics_call_response.process_metrics.is_some());
                    assert!(get_metrics_call_response.consensus_metrics.is_none());

                    let get_metrics_call_response = rpc_client
                        .get_metrics_call(
                            None,
                            GetMetricsRequest {
                                consensus_metrics: true,
                                connection_metrics: true,
                                bandwidth_metrics: false,
                                process_metrics: false,
                                storage_metrics: false,
                                custom_metrics: true,
                            },
                        )
                        .await
                        .unwrap();
                    assert!(get_metrics_call_response.process_metrics.is_none());
                    assert!(get_metrics_call_response.consensus_metrics.is_some());

                    let get_metrics_call_response = rpc_client
                        .get_metrics_call(
                            None,
                            GetMetricsRequest {
                                consensus_metrics: false,
                                connection_metrics: true,
                                bandwidth_metrics: false,
                                process_metrics: false,
                                storage_metrics: false,
                                custom_metrics: true,
                            },
                        )
                        .await
                        .unwrap();
                    assert!(get_metrics_call_response.process_metrics.is_none());
                    assert!(get_metrics_call_response.consensus_metrics.is_none());
                })
            }

            KaspadPayloadOps::GetSystemInfo => {
                let rpc_client = client.clone();
                tst!(op, {
                    let _response = rpc_client.get_system_info_call(None, GetSystemInfoRequest {}).await.unwrap();
                })
            }

            KaspadPayloadOps::GetServerInfo => {
                let rpc_client = client.clone();
                tst!(op, {
                    let response = rpc_client.get_server_info_call(None, GetServerInfoRequest {}).await.unwrap();
                    assert!(response.has_utxo_index); // we set utxoindex above
                    assert_eq!(response.network_id, network_id);
                })
            }

            KaspadPayloadOps::GetSyncStatus => {
                let rpc_client = client.clone();
                tst!(op, {
                    let _ = rpc_client.get_sync_status_call(None, GetSyncStatusRequest {}).await.unwrap();
                })
            }

            KaspadPayloadOps::GetDaaScoreTimestampEstimate => {
                let rpc_client = client.clone();
                tst!(op, {
                    let results = rpc_client
                        .get_daa_score_timestamp_estimate_call(
                            None,
                            GetDaaScoreTimestampEstimateRequest { daa_scores: vec![0, 500, 2000, u64::MAX] },
                        )
                        .await
                        .unwrap();

                    for timestamp in results.timestamps.iter() {
                        info!("Timestamp estimate is {}", timestamp);
                    }

                    let results = rpc_client
                        .get_daa_score_timestamp_estimate_call(None, GetDaaScoreTimestampEstimateRequest { daa_scores: vec![] })
                        .await
                        .unwrap();

                    for timestamp in results.timestamps.iter() {
                        info!("Timestamp estimate is {}", timestamp);
                    }
                })
            }

            KaspadPayloadOps::GetFeeEstimate => {
                let rpc_client = client.clone();
                tst!(op, {
                    let response = rpc_client.get_fee_estimate().await.unwrap();
                    info!("{:?}", response.priority_bucket);
                    assert!(!response.normal_buckets.is_empty());
                    assert!(!response.low_buckets.is_empty());
                    for bucket in response.ordered_buckets() {
                        info!("{:?}", bucket);
                    }
                })
            }

            KaspadPayloadOps::GetFeeEstimateExperimental => {
                let rpc_client = client.clone();
                tst!(op, {
                    let response = rpc_client.get_fee_estimate_experimental(true).await.unwrap();
                    assert!(!response.estimate.normal_buckets.is_empty());
                    assert!(!response.estimate.low_buckets.is_empty());
                    for bucket in response.estimate.ordered_buckets() {
                        info!("{:?}", bucket);
                    }
                    assert!(response.verbose.is_some());
                    info!("{:?}", response.verbose);
                })
            }

            KaspadPayloadOps::GetUtxoReturnAddress => {
                let rpc_client = client.clone();
                tst!(op, {
                    let results = rpc_client.get_utxo_return_address(RpcHash::from_bytes([0; 32]), 1000).await;

                    assert!(results.is_err_and(|err| {
                        match err {
                            kaspa_rpc_core::RpcError::General(msg) => {
                                info!("Expected error message: {}", msg);
                                true
                            }
                            _ => false,
                        }
                    }));
                })
            }

            KaspadPayloadOps::GetTransactionsByAcceptingBlock => {
                let rpc_client = client.clone();
                tst!(op, {
                    let response = rpc_client
                        .get_transactions_by_accepting_block(
                            RpcAcceptingBlock::Hash(SIMNET_GENESIS.hash),
                            vec![Hash::from_bytes([0; 32])],
                        )
                        .await;
                    assert!(response.is_err());
                })
            }

            KaspadPayloadOps::GetVirtualChainFromBlockV2 => {
                let rpc_client = client.clone();
                tst!(op, {
                    let response = rpc_client
                        .get_virtual_chain_from_block_v2_call(
                            None,
                            GetVirtualChainFromBlockV2Request {
                                start_hash: SIMNET_GENESIS.hash,
                                data_verbosity_level: None,
                                min_confirmation_count: None,
                            },
                        )
                        .await
                        .unwrap();
                    assert!(response.added_chain_block_hashes.is_empty());
                    assert!(response.removed_chain_block_hashes.is_empty());
                })
            }

            KaspadPayloadOps::GetSeqCommitLaneProof => {
                let rpc_client = client.clone();
                tst!(op, {
                    // A non-existent block must yield an error.
                    let result = rpc_client
                        .get_seq_commit_lane_proof_call(
                            None,
                            GetSeqCommitLaneProofRequest { block_hash: 0.into(), lane_key: 0.into() },
                        )
                        .await;
                    assert!(result.is_err());
                })
            }

            KaspadPayloadOps::NotifyBlockAdded => {
                let rpc_client = client.clone();
                let id = listener_id;
                tst!(op, {
                    rpc_client.start_notify(id, BlockAddedScope {}.into()).await.unwrap();
                })
            }

            KaspadPayloadOps::NotifyNewBlockTemplate => {
                let rpc_client = client.clone();
                let id = listener_id;
                tst!(op, {
                    rpc_client.start_notify(id, NewBlockTemplateScope {}.into()).await.unwrap();
                })
            }

            KaspadPayloadOps::NotifyFinalityConflict => {
                let rpc_client = client.clone();
                let id = listener_id;
                tst!(op, {
                    rpc_client.start_notify(id, FinalityConflictScope {}.into()).await.unwrap();
                })
            }
            KaspadPayloadOps::NotifyUtxosChanged => {
                let rpc_client = client.clone();
                let id = listener_id;
                tst!(op, {
                    rpc_client.start_notify(id, UtxosChangedScope::new(vec![]).into()).await.unwrap();
                })
            }
            KaspadPayloadOps::NotifySinkBlueScoreChanged => {
                let rpc_client = client.clone();
                let id = listener_id;
                tst!(op, {
                    rpc_client.start_notify(id, SinkBlueScoreChangedScope {}.into()).await.unwrap();
                })
            }
            KaspadPayloadOps::NotifyPruningPointUtxoSetOverride => {
                let rpc_client = client.clone();
                let id = listener_id;
                tst!(op, {
                    rpc_client.start_notify(id, PruningPointUtxoSetOverrideScope {}.into()).await.unwrap();
                })
            }
            KaspadPayloadOps::NotifyVirtualDaaScoreChanged => {
                let rpc_client = client.clone();
                let id = listener_id;
                tst!(op, {
                    rpc_client.start_notify(id, VirtualDaaScoreChangedScope {}.into()).await.unwrap();
                })
            }
            KaspadPayloadOps::NotifyVirtualChainChanged => {
                let rpc_client = client.clone();
                let id = listener_id;
                tst!(op, {
                    rpc_client
                        .start_notify(id, VirtualChainChangedScope { include_accepted_transaction_ids: false }.into())
                        .await
                        .unwrap();
                })
            }
            KaspadPayloadOps::StopNotifyingUtxosChanged => {
                let rpc_client = client.clone();
                let id = listener_id;
                tst!(op, {
                    rpc_client.stop_notify(id, UtxosChangedScope::new(vec![]).into()).await.unwrap();
                })
            }
            KaspadPayloadOps::StopNotifyingPruningPointUtxoSetOverride => {
                let rpc_client = client.clone();
                let id = listener_id;
                tst!(op, {
                    rpc_client.stop_notify(id, PruningPointUtxoSetOverrideScope {}.into()).await.unwrap();
                })
            }
        };
        tasks.push(task);
    }

    let _results = try_join_all(tasks).await;

    // Unregister the notification listener
    assert!(client.unregister_listener(listener_id).await.is_ok());

    // Shutdown should only be tested after everything
    let rpc_client = client.clone();
    let _ = rpc_client.shutdown_call(None, ShutdownRequest {}).await.unwrap();

    //
    // Fold-up
    //
    client.disconnect().await.unwrap();
    drop(client);
    daemon.shutdown();
}

/// Full populated transactions through gRPC, wRPC Borsh, and wRPC JSON.
#[tokio::test]
async fn transactions_by_accepting_block_test() {
    use kaspa_consensus_core::{
        config::params::SIMNET_PARAMS,
        merkle::calc_hash_merkle_root,
        subnets::SUBNETWORK_ID_NATIVE,
        tx::{
            MutableTransaction, ScriptPublicKey, TransactionInput, TransactionOutpoint, TransactionOutput, TransactionQueryResult,
            TransactionType, UtxoEntry,
        },
    };
    use kaspa_consensusmanager::ConsensusManager;
    use kaspa_rpc_core::api::rpc::MAX_GET_TRANSACTIONS_BY_ACCEPTING_BLOCK_TX_IDS;
    use kaspa_txscript::{
        extract_script_pub_key_address, opcodes::codes::OpTrue, pay_to_script_hash_script, script_builder::ScriptBuilder,
    };
    use kaspa_wrpc_client::{KaspaRpcClient, WrpcEncoding, prelude::ConnectOptions};
    use kaspa_wrpc_server::address::WrpcNetAddress;

    async fn mine(client: &dyn RpcApi, address: &Address, txs: &[Transaction]) -> (Header, Transaction) {
        let mut block = client.get_block_template(address.clone(), vec![]).await.unwrap().block;
        block.transactions.extend(txs.iter().map(RpcTransaction::from));
        let transactions = block.transactions.iter().cloned().map(Transaction::try_from).collect::<Result<Vec<_>, _>>().unwrap();
        block.header.hash_merkle_root = calc_hash_merkle_root(transactions.iter());
        let header = Header::try_from(&block.header).unwrap();
        assert_eq!(client.submit_block(block, false).await.unwrap().report, kaspa_rpc_core::SubmitBlockReport::Success);
        crate::common::utils::wait_for(
            10,
            500,
            || async { client.get_sink().await.unwrap().sink == header.hash },
            "submitted block did not become sink",
        )
        .await;
        (header, transactions[0].clone())
    }

    // Keep this test small by making its coinbase rewards immediately spendable.
    let mut blockrate = SIMNET_PARAMS.blockrate.clone();
    blockrate.coinbase_maturity = 0;
    let overrides = tempfile::NamedTempFile::new().unwrap();
    serde_json::to_writer(&overrides, &serde_json::json!({ "blockrate": blockrate })).unwrap();
    let args = Args {
        simnet: true,
        disable_upnp: true,
        enable_unsynced_mining: true,
        block_template_cache_lifetime: Some(0),
        override_params_file: Some(overrides.path().to_str().unwrap().to_string()),
        ..Default::default()
    };
    let mut daemon = Daemon::new_random_with_args(args, fd_budget::test_limit());
    let grpc = daemon.start().await;
    let manager = Arc::downcast::<ConsensusManager>(daemon.core.find(ConsensusManager::IDENT).unwrap().into_any_arc()).unwrap();
    let redeem_script = vec![OpTrue];
    let funding_script = pay_to_script_hash_script(&redeem_script);
    let address = extract_script_pub_key_address(&funding_script, Prefix::Simnet).unwrap();
    let mut blocks = Vec::new();
    for _ in 0..4 {
        blocks.push(mine(&grpc, &address, &[]).await);
    }

    let session = manager.consensus().unguarded_session();
    let transactions = (1..3)
        .map(|i| {
            let coinbase = &blocks[i].1;
            let output = &coinbase.outputs[0];
            let entry = UtxoEntry::new(output.value, output.script_public_key.clone(), blocks[i + 1].0.daa_score, true, None);
            let tx = Transaction::new(
                1,
                vec![TransactionInput::new_with_compute_budget(
                    TransactionOutpoint::new(coinbase.id(), 0),
                    ScriptBuilder::new().add_data(&redeem_script).unwrap().drain(),
                    0,
                    10,
                )],
                vec![TransactionOutput::new(output.value - 100_000, ScriptPublicKey::from_vec(0, vec![OpTrue]))],
                0,
                SUBNETWORK_ID_NATIVE,
                0,
                vec![],
            );
            let populated = MutableTransaction::with_entries(Arc::new(tx), vec![entry]);
            let mass = session.calculate_transaction_contextual_masses(&populated).unwrap();
            populated.tx.set_storage_mass(mass.storage_mass);
            populated.tx.as_ref().clone()
        })
        .collect::<Vec<_>>();
    mine(&grpc, &address, &transactions).await;
    let (accepting, _) = mine(&grpc, &address, &[]).await;
    // Query after the chain advances, when the input UTXOs have already been spent.
    for _ in 0..3 {
        mine(&grpc, &address, &[]).await;
    }
    let ids = transactions.iter().rev().map(Transaction::id).collect::<Vec<_>>();
    let TransactionQueryResult::SignableTransaction(expected) = session
        .async_get_transactions_by_accepting_block(accepting.hash, Some(ids.clone()), TransactionType::SignableTransaction)
        .await
        .unwrap()
    else {
        panic!("expected populated consensus transactions")
    };
    let expected = serde_json::to_value(GetTransactionsByAcceptingBlockResponse {
        transactions: expected.iter().map(RpcOptionalTransaction::from).collect(),
    })
    .unwrap();

    let borsh = daemon.client_manager().new_wrpc_client();
    let json_port = match daemon.args.read().rpclisten_json.clone().unwrap() {
        WrpcNetAddress::Custom(address) => address.normalize(0).port,
        _ => unreachable!(),
    };
    let json =
        KaspaRpcClient::new(WrpcEncoding::SerdeJson, Some(&format!("ws://localhost:{json_port}")), None, Some(daemon.network), None)
            .unwrap();
    for client in [&borsh, &json] {
        client.connect(Some(ConnectOptions { block_async_connect: true, ..Default::default() })).await.unwrap();
    }
    for client in [&grpc as &dyn RpcApi, &borsh, &json] {
        for selector in [RpcAcceptingBlock::Hash(accepting.hash), RpcAcceptingBlock::DaaScore(accepting.daa_score)] {
            let response = client
                .get_transactions_by_accepting_block_call(None, GetTransactionsByAcceptingBlockRequest::new(selector, ids.clone()))
                .await
                .unwrap();
            assert_eq!(serde_json::to_value(response).unwrap(), expected);
            for (query_ids, message) in [
                (vec![], "not allowed to be empty"),
                (vec![ids[0], ids[0]], "duplicate transaction id"),
                (vec![ids[0]; MAX_GET_TRANSACTIONS_BY_ACCEPTING_BLOCK_TX_IDS], "duplicate transaction id"),
                (vec![ids[0]; MAX_GET_TRANSACTIONS_BY_ACCEPTING_BLOCK_TX_IDS + 1], "accepts at most 8192 transaction IDs (got 8193)"),
                (vec![ids[0], Hash::from_bytes([0xfe; 32])], "Did not find queried transactions"),
            ] {
                let error = client.get_transactions_by_accepting_block(selector, query_ids).await.unwrap_err();
                assert!(error.to_string().contains(message), "unexpected error: {error}");
            }
        }
    }
    borsh.disconnect().await.unwrap();
    json.disconnect().await.unwrap();
    grpc.disconnect().await.unwrap();
    daemon.shutdown();
}

/// End-to-end test for `get_seq_commit_lane_proof` over both gRPC and wRPC.
///
/// `cargo test --release --package kaspa-testing-integration --lib -- rpc_tests::seq_commit_lane_proof_test`
#[tokio::test]
async fn seq_commit_lane_proof_test() {
    kaspa_core::log::try_init_logger("info");
    kaspa_core::panic::configure_panic();

    let args = Args {
        simnet: true,
        disable_upnp: true,
        enable_unsynced_mining: true,
        block_template_cache_lifetime: Some(0),
        unsafe_rpc: true,
        ..Default::default()
    };

    let fd_total_budget = fd_budget::test_limit();
    let mut daemon = Daemon::new_random_with_args(args, fd_total_budget);
    let grpc = daemon.start().await;

    // Mine one block on top of genesis so there's a chain block with a selected parent.
    let GetBlockTemplateResponse { block, .. } = grpc
        .get_block_template_call(
            None,
            GetBlockTemplateRequest { pay_address: Address::new(Prefix::Simnet, Version::PubKey, &[0u8; 32]), extra_data: Vec::new() },
        )
        .await
        .unwrap();
    let header: Header = (&block.header).try_into().unwrap();
    let block_hash = header.hash;
    let submit = grpc.submit_block(block, false).await.unwrap();
    assert_eq!(submit.report, kaspa_rpc_core::SubmitBlockReport::Success);

    // Wait for the submitted block to become the sink.
    for _ in 0..50 {
        let sink = grpc.get_sink_call(None, GetSinkRequest {}).await.unwrap().sink;
        if sink == block_hash {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert_eq!(grpc.get_sink_call(None, GetSinkRequest {}).await.unwrap().sink, block_hash);

    // Pick an arbitrary lane key. If the lane is absent, we still get a valid non-inclusion proof.
    let lane_key = kaspa_seq_commit::hashing::lane_key(&[0x77; 20]);

    // ---- gRPC path ----
    let grpc_proof = grpc.get_seq_commit_lane_proof_call(None, GetSeqCommitLaneProofRequest { block_hash, lane_key }).await.unwrap();
    verify_lane_proof_locally(&header, lane_key, &grpc_proof);

    // ---- wRPC path ----
    let wrpc = daemon.client_manager().new_wrpc_client();
    wrpc.connect(Some(kaspa_wrpc_client::prelude::ConnectOptions {
        block_async_connect: true,
        strategy: kaspa_wrpc_client::prelude::ConnectStrategy::Retry,
        ..Default::default()
    }))
    .await
    .unwrap();
    let wrpc_proof = wrpc.get_seq_commit_lane_proof_call(None, GetSeqCommitLaneProofRequest { block_hash, lane_key }).await.unwrap();
    verify_lane_proof_locally(&header, lane_key, &wrpc_proof);

    // Sanity: both transports returned the same proof.
    assert_eq!(grpc_proof.smt_proof, wrpc_proof.smt_proof);
    assert_eq!(grpc_proof.lane, wrpc_proof.lane);
    assert_eq!(grpc_proof.payload_and_ctx_digest, wrpc_proof.payload_and_ctx_digest);
    assert_eq!(grpc_proof.parent_seq_commit, wrpc_proof.parent_seq_commit);
    assert_eq!(grpc_proof.inactivity_shortcut, wrpc_proof.inactivity_shortcut);

    // Negative: unknown block hash. gRPC stringifies RpcError, so the typed
    // ConsensusError::HeaderNotFound becomes RpcError::General with the Display
    // text of HeaderNotFound ("cannot find header ...").
    let unknown = Hash::from_bytes([0xDE; 32]);
    let err =
        grpc.get_seq_commit_lane_proof_call(None, GetSeqCommitLaneProofRequest { block_hash: unknown, lane_key }).await.unwrap_err();
    let kaspa_rpc_core::RpcError::General(msg) = &err else {
        panic!("unexpected error: {err:?}");
    };
    assert!(msg.contains("cannot find header"), "unexpected message: {msg}");

    // Negative: genesis has no selected parent. Same gRPC stringification — the
    // ConsensusError::BlockIsGenesis Display text is carried in RpcError::General.
    let err = grpc
        .get_seq_commit_lane_proof_call(None, GetSeqCommitLaneProofRequest { block_hash: SIMNET_GENESIS.hash, lane_key })
        .await
        .unwrap_err();
    let kaspa_rpc_core::RpcError::General(msg) = &err else {
        panic!("unexpected error: {err:?}");
    };
    assert!(msg.contains("is genesis"), "unexpected message: {msg}");

    // Mine a second block so the first block's coinbase becomes an accepted
    // tx at the second block — that populates the coinbase-subnetwork lane.
    let GetBlockTemplateResponse { block: block2, .. } = grpc
        .get_block_template_call(
            None,
            GetBlockTemplateRequest { pay_address: Address::new(Prefix::Simnet, Version::PubKey, &[0u8; 32]), extra_data: Vec::new() },
        )
        .await
        .unwrap();
    let header2: Header = (&block2.header).try_into().unwrap();
    let block_hash2 = header2.hash;
    let submit2 = grpc.submit_block(block2, false).await.unwrap();
    assert_eq!(submit2.report, kaspa_rpc_core::SubmitBlockReport::Success);
    for _ in 0..50 {
        let sink = grpc.get_sink_call(None, GetSinkRequest {}).await.unwrap().sink;
        if sink == block_hash2 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert_eq!(grpc.get_sink_call(None, GetSinkRequest {}).await.unwrap().sink, block_hash2);

    // Inclusion proof for the coinbase lane at B2.
    let coinbase_lane_key = kaspa_seq_commit::hashing::lane_key(SUBNETWORK_ID_COINBASE.as_bytes());
    let coinbase_proof = grpc
        .get_seq_commit_lane_proof_call(None, GetSeqCommitLaneProofRequest { block_hash: block_hash2, lane_key: coinbase_lane_key })
        .await
        .unwrap();
    assert!(coinbase_proof.lane.is_some(), "coinbase lane must be populated at B2");
    verify_lane_proof_locally(&header2, coinbase_lane_key, &coinbase_proof);

    wrpc.disconnect().await.unwrap();
    drop(wrpc);
    grpc.disconnect().await.unwrap();
    drop(grpc);
    daemon.shutdown();
}

fn verify_lane_proof_locally(header: &Header, lane_key: Hash, response: &GetSeqCommitLaneProofResponse) {
    use kaspa_hashes::SeqCommitActiveNode;
    use kaspa_seq_commit::{
        hashing::smt_leaf_hash,
        types::SmtLeafInput,
        verify::{SmtMetadata, verify_smt_metadata},
    };
    use kaspa_smt::proof::OwnedSmtProof;

    // Parse wire-format proof.
    let proof = OwnedSmtProof::from_bytes(&response.smt_proof).expect("proof wire format");

    // Reconstruct the SMT leaf (None = non-inclusion proof).
    let leaf = response.lane.as_ref().map(|l| smt_leaf_hash(&SmtLeafInput { lane_tip: &l.tip, blue_score: l.blue_score }));

    // Compute lanes_root from the proof.
    let lanes_root = proof.as_proof().compute_root::<SeqCommitActiveNode>(&lane_key, leaf).expect("compute_root");

    // Verify metadata chains to the header's seq_commit.
    verify_smt_metadata(
        &SmtMetadata {
            lanes_root: &lanes_root,
            payload_and_ctx_digest: &response.payload_and_ctx_digest,
            parent_seq_commit: &response.parent_seq_commit,
        },
        response.inactivity_shortcut,
        header.accepted_id_merkle_root,
        response.parent_seq_commit,
    )
    .expect("verify_smt_metadata");
}

/// Connects a client to the daemon. The client state is the sole owner of its connection counters, so
/// the returned future completes once the state is dropped.
async fn drop_test_grpc_client(
    daemon: &Daemon,
    notification_mode: kaspa_rpc_core::notify::mode::NotificationMode,
    reconnect: bool,
    panic_message: &'static str,
) -> (kaspa_grpc_client::GrpcClient, impl std::future::Future<Output = ()> + use<>) {
    let counters = Default::default();
    let weak = Arc::downgrade(&counters);
    let client = kaspa_grpc_client::GrpcClient::connect_with_args(
        notification_mode,
        format!("grpc://localhost:{}", daemon.rpc_port),
        Some(daemon.context.clone()),
        reconnect,
        None,
        false,
        Some(500_000),
        counters,
    )
    .await
    .unwrap();
    (client, crate::common::utils::wait_dropped(weak, panic_message))
}

/// Dropping the last `GrpcClient` handle frees the client state: while still connected, in both
/// notification modes, after `disconnect()` with or without `join()`, and with automatic
/// reconnection enabled once the connection was lost.
#[tokio::test(flavor = "multi_thread", worker_threads = 1)]
async fn grpc_client_drop_test() {
    use kaspa_rpc_core::notify::mode::NotificationMode;

    kaspa_alloc::init_allocator_with_default_settings();

    let mut daemon = Daemon::new_random(fd_budget::test_limit());
    let _keep_alive = daemon.start().await;

    for (notification_mode, started, disconnected, joined, panic_message) in [
        (
            NotificationMode::MultiListeners,
            true,
            false,
            false,
            "client state should be freed after dropping a started multi-listener client",
        ),
        (
            NotificationMode::MultiListeners,
            true,
            true,
            false,
            "client state should be freed after dropping a multi-listener client after disconnect() without join()",
        ),
        (
            NotificationMode::MultiListeners,
            true,
            true,
            true,
            "client state should be freed after dropping a multi-listener client after disconnect() and join()",
        ),
        (NotificationMode::Direct, false, false, false, "client state should be freed after dropping a connected direct-mode client"),
        (
            NotificationMode::Direct,
            false,
            true,
            false,
            "client state should be freed after dropping a direct-mode client after disconnect()",
        ),
    ] {
        let (client, freed) = drop_test_grpc_client(&daemon, notification_mode, false, panic_message).await;
        if started {
            client.start(None).await;
        }
        if disconnected {
            client.disconnect().await.unwrap();
        }
        if joined {
            client.join().await.unwrap();
        }
        drop(client);
        freed.await;
    }

    // Multi-listener mode with reconnection, dropped after the connection was lost.
    let (client, freed) = drop_test_grpc_client(
        &daemon,
        NotificationMode::MultiListeners,
        true,
        "client state should be freed after dropping a reconnecting client",
    )
    .await;
    client.start(None).await;
    daemon.shutdown();
    async fn disconnected(client: &kaspa_grpc_client::GrpcClient) -> bool {
        !client.is_connected()
    }
    let probe = &client;
    crate::common::utils::wait_for(50, 200, move || Box::pin(disconnected(probe)), "the client should notice the lost connection")
        .await;
    drop(client);
    freed.await;
}

/// Dropping a started `GrpcClient` outside of an async runtime neither panics nor leaks the client state.
#[test]
fn grpc_client_drop_outside_runtime_test() {
    use kaspa_rpc_core::notify::mode::NotificationMode;

    kaspa_alloc::init_allocator_with_default_settings();

    let daemon_runtime = tokio::runtime::Builder::new_multi_thread().worker_threads(1).enable_all().build().unwrap();
    let (mut daemon, _keep_alive) = daemon_runtime.block_on(async {
        let mut daemon = Daemon::new_random(fd_budget::test_limit());
        let keep_alive = daemon.start().await;
        (daemon, keep_alive)
    });

    // Started on a runtime that is dropped before the client.
    let (client, freed) = {
        let client_runtime = tokio::runtime::Builder::new_multi_thread().worker_threads(1).enable_all().build().unwrap();
        let (client, freed) = client_runtime.block_on(async {
            let (client, freed) = drop_test_grpc_client(
                &daemon,
                NotificationMode::MultiListeners,
                false,
                "client state should be freed when dropped outside of a runtime",
            )
            .await;
            client.start(None).await;
            (client, freed)
        });
        drop(client_runtime);
        (client, freed)
    };
    drop(client);
    daemon_runtime.block_on(freed);

    daemon.shutdown();
}

/// A gRPC client with automatic reconnection reconnects once the server is back, and its
/// subscriptions are renewed: block notifications resume without subscribing again.
#[tokio::test(flavor = "multi_thread", worker_threads = 1)]
async fn grpc_client_reconnect_test() {
    use crate::common::utils::{expect_block_added, mine_block_alone, mine_until_block_added, wait_for};
    use kaspa_rpc_core::notify::mode::NotificationMode;

    kaspa_alloc::init_allocator_with_default_settings();

    let args = Args { simnet: true, enable_unsynced_mining: true, disable_upnp: true, ..Default::default() };
    let fd_total_budget = fd_budget::test_limit();
    let mut daemon = Daemon::new_random_with_args(args, fd_total_budget);
    let submitter = daemon.start().await;
    let pay_address = Address::new(daemon.network.into(), Version::PubKey, &[0; 32]);
    let client = kaspa_grpc_client::GrpcClient::connect_with_args(
        NotificationMode::MultiListeners,
        format!("grpc://localhost:{}", daemon.rpc_port),
        Some(daemon.context.clone()),
        true,
        None,
        false,
        Some(500_000),
        Default::default(),
    )
    .await
    .unwrap();
    client.start(None).await;
    let (sender, block_added) = async_channel::unbounded();
    let connection = ChannelConnection::new("reconnect", sender, ChannelType::Closable);
    let listener_id = client.register_new_listener(connection);
    client.start_notify(listener_id, Scope::BlockAdded(BlockAddedScope {})).await.unwrap();

    async fn connected(client: &kaspa_grpc_client::GrpcClient) -> bool {
        client.is_connected()
    }
    async fn disconnected(client: &kaspa_grpc_client::GrpcClient) -> bool {
        !client.is_connected()
    }

    mine_until_block_added(pay_address.clone(), &submitter, &block_added).await;
    expect_block_added(mine_block_alone(pay_address.clone(), &submitter).await, &block_added).await;

    // Restart the daemon on the same ports.
    let client_manager = daemon.client_manager();
    daemon.shutdown();
    drop(daemon);
    let probe = &client;
    wait_for(50, 200, move || Box::pin(disconnected(probe)), "the client should notice the shutdown").await;
    let mut daemon = Daemon::with_manager(client_manager, fd_total_budget);
    let submitter = daemon.start().await;
    let probe = &client;
    wait_for(50, 400, move || Box::pin(connected(probe)), "the client should reconnect").await;

    // Subscribed again by the reconnect: no new start_notify() call.
    mine_until_block_added(pay_address.clone(), &submitter, &block_added).await;
    expect_block_added(mine_block_alone(pay_address.clone(), &submitter).await, &block_added).await;

    client.disconnect().await.unwrap();
    client.join().await.unwrap();
    daemon.shutdown();
}
