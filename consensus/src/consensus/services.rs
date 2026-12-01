use super::storage::ConsensusStorage;
use crate::{
    config::Config,
    model::{
        services::{reachability::MTReachabilityService, relations::MTRelationsService, statuses::MTStatusesService},
        stores::{
            DB, block_window_cache::BlockWindowCacheStore, conflict_zone_coloring::DbConflictZoneColoringStore, daa::DbDaaStore,
            dagknight_rank::DbRankStore,
            depth::DbDepthStore, ghostdag::DbGhostdagStore, headers::DbHeadersStore, headers_selected_tip::DbHeadersSelectedTipStore,
            past_pruning_points::DbPastPruningPointsStore, pruning::DbPruningStore, pruning_samples::DbPruningSamplesStore,
            reachability::DbReachabilityStore, relations::DbRelationsStore, selected_chain::DbSelectedChainStore,
            statuses::DbStatusesStore,
        },
    },
    processes::{
        block_depth::BlockDepthManager, coinbase::CoinbaseManager, dagknight::DagknightCounters,
        dagknight::protocol::DagknightExecutor, dagknight::umc_cascade_persistence::DbUmcCascadeStore,
        ghostdag::protocol::GhostdagManager, parents_builder::ParentsManager, pruning::PruningPointManager,
        pruning_proof::PruningProofManager, sync::SyncManager, transaction_validator::TransactionValidator,
        traversal_manager::DagTraversalManager, window::SampledWindowManager,
    },
};
use kaspa_consensus_core::mass::MassCalculator;
use kaspa_txscript::caches::TxScriptCacheCounters;
use parking_lot::RwLock;
use std::sync::{Arc, atomic::AtomicBool};

pub type DbGhostdagManager =
    GhostdagManager<DbGhostdagStore, MTRelationsService<DbRelationsStore>, MTReachabilityService<DbReachabilityStore>, DbHeadersStore>;

pub type DbDagTraversalManager = DagTraversalManager<DbGhostdagStore, DbReachabilityStore, MTRelationsService<DbRelationsStore>>;

pub type DbWindowManager = SampledWindowManager<DbGhostdagStore, BlockWindowCacheStore, DbHeadersStore, DbDaaStore>;

pub type DbSyncManager = SyncManager<
    MTRelationsService<DbRelationsStore>,
    DbReachabilityStore,
    DbGhostdagStore,
    DbSelectedChainStore,
    DbHeadersSelectedTipStore,
    DbPruningStore,
    DbStatusesStore,
>;

pub type DbPruningPointManager = PruningPointManager<
    DbGhostdagStore,
    DbReachabilityStore,
    DbHeadersStore,
    DbPastPruningPointsStore,
    DbHeadersSelectedTipStore,
    DbPruningSamplesStore,
>;
pub type DbBlockDepthManager = BlockDepthManager<DbDepthStore, DbReachabilityStore, DbGhostdagStore, DbHeadersStore>;
pub type DbParentsManager = ParentsManager<DbHeadersStore, DbReachabilityStore, MTRelationsService<DbRelationsStore>>;
pub type DbDagknightExecutor = DagknightExecutor<
    DbConflictZoneColoringStore,
    DbHeadersStore,
    MTRelationsService<DbRelationsStore>,
    DbUmcCascadeStore,
    DbReachabilityStore,
    DbRankStore,
>;

pub struct ConsensusServices {
    // Underlying storage
    _storage: Arc<ConsensusStorage>,

    // Services and managers
    pub statuses_service: MTStatusesService<DbStatusesStore>,
    pub relations_service: MTRelationsService<DbRelationsStore>,
    pub reachability_service: MTReachabilityService<DbReachabilityStore>,
    pub window_manager: DbWindowManager,
    pub dag_traversal_manager: DbDagTraversalManager,
    pub ghostdag_manager: DbGhostdagManager,
    pub coloring_ghostdag_manager: DbGhostdagManager,
    pub coinbase_manager: CoinbaseManager,
    pub pruning_point_manager: DbPruningPointManager,
    pub pruning_proof_manager: Arc<PruningProofManager>,
    pub parents_manager: DbParentsManager,
    pub sync_manager: DbSyncManager,
    pub depth_manager: DbBlockDepthManager,
    pub mass_calculator: MassCalculator,
    pub transaction_validator: TransactionValidator,
    pub dagknight_executor: DbDagknightExecutor,
    pub dagknight_counters: Arc<DagknightCounters>,
}

impl ConsensusServices {
    pub fn new(
        db: Arc<DB>,
        storage: Arc<ConsensusStorage>,
        config: Arc<Config>,
        tx_script_cache_counters: Arc<TxScriptCacheCounters>,
        is_consensus_exiting: Arc<AtomicBool>,
    ) -> Arc<Self> {
        let params = &config.params;

        let statuses_service = MTStatusesService::new(storage.statuses_store.clone());
        let relations_service = MTRelationsService::new(storage.relations_store.clone());
        let reachability_service = MTReachabilityService::new(storage.reachability_store.clone());
        let dag_traversal_manager = DagTraversalManager::new(
            params.genesis.hash,
            storage.coloring_ghostdag_store.clone(),
            relations_service.clone(),
            reachability_service.clone(),
        );
        let window_manager = SampledWindowManager::new(
            &params.genesis,
            storage.topology_ghostdag_store.clone(),
            storage.coloring_ghostdag_store.clone(),
            storage.headers_store.clone(),
            storage.daa_excluded_store.clone(),
            storage.block_window_cache_for_difficulty.clone(),
            storage.block_window_cache_for_past_median_time.clone(),
            params.max_difficulty_target,
            params.target_time_per_block(),
            params.difficulty_window_size,
            params.min_difficulty_window_size.min(params.difficulty_window_size),
            params.difficulty_sample_rate,
            params.past_median_time_window_size,
            params.past_median_time_sample_rate,
        );
        let depth_manager = BlockDepthManager::new(
            params.merge_depth(),
            params.finality_depth(),
            params.genesis.hash,
            storage.depth_store.clone(),
            reachability_service.clone(),
            storage.coloring_ghostdag_store.clone(),
            storage.headers_store.clone(),
        );
        let ghostdag_manager = GhostdagManager::new(
            params.genesis.hash,
            params.ghostdag_k(),
            storage.topology_ghostdag_store.clone(),
            relations_service.clone(),
            storage.headers_store.clone(),
            reachability_service.clone(),
        );
        let coloring_ghostdag_manager = GhostdagManager::with_custom_topology_store(
            params.genesis.hash,
            params.ghostdag_k(),
            storage.coloring_ghostdag_store.clone(),
            relations_service.clone(),
            storage.headers_store.clone(),
            reachability_service.clone(),
            storage.topology_ghostdag_store.clone(),
        );

        let dagknight_counters = Arc::<crate::processes::dagknight::DagknightCounters>::default();
        let dagknight_executor = DagknightExecutor {
            genesis_hash: params.genesis.hash,
            coloring_store: storage.coloring_store.clone(),
            rank_store: storage.dagknight_rank_store.clone(),
            headers_store: storage.headers_store.clone(),
            relations_store: Arc::new(RwLock::new(relations_service.clone())),
            reachability_service: reachability_service.clone(),
            counters: dagknight_counters.clone(),
            umc_persistence_store: storage.umc_persistence_store.clone(),
        };

        let coinbase_manager = CoinbaseManager::new(
            params.coinbase_payload_script_public_key_max_len,
            params.max_coinbase_payload_len,
            params.deflationary_phase_daa_score,
            params.pre_deflationary_phase_base_subsidy,
            params.bps_history(),
        );

        let mass_calculator =
            MassCalculator::new(params.mass_per_tx_byte, params.mass_per_script_pub_key_byte, params.storage_mass_parameter);

        let transaction_validator = TransactionValidator::new(
            params.max_tx_inputs,
            params.max_tx_outputs,
            params.max_signature_script_len,
            params.max_script_public_key_len,
            params.coinbase_payload_script_public_key_max_len,
            params.coinbase_maturity(),
            params.ghostdag_k(),
            tx_script_cache_counters,
            mass_calculator.clone(),
            params.mass_per_sig_op,
        );

        let pruning_point_manager = PruningPointManager::new(
            params.pruning_depth(),
            params.finality_depth(),
            params.genesis.hash,
            reachability_service.clone(),
            storage.coloring_ghostdag_store.clone(),
            storage.headers_store.clone(),
            storage.past_pruning_points_store.clone(),
            storage.headers_selected_tip_store.clone(),
            storage.pruning_samples_store.clone(),
        );

        let parents_manager = ParentsManager::new(
            params.max_block_level,
            params.genesis.hash,
            storage.headers_store.clone(),
            reachability_service.clone(),
            relations_service.clone(),
        );

        let pruning_proof_manager = Arc::new(PruningProofManager::new(
            db,
            &storage,
            parents_manager.clone(),
            reachability_service.clone(),
            coloring_ghostdag_manager.clone(),
            ghostdag_manager.clone(),
            dag_traversal_manager.clone(),
            window_manager.clone(),
            params.max_block_level,
            params.genesis.hash,
            params.pruning_proof_m,
            params.anticone_finalization_depth(),
            params.finality_depth(),
            params.ghostdag_k(),
            params.skip_proof_of_work,
            is_consensus_exiting,
        ));

        let sync_manager = SyncManager::new(
            params.mergeset_size_limit(),
            reachability_service.clone(),
            dag_traversal_manager.clone(),
            storage.coloring_ghostdag_store.clone(),
            storage.selected_chain_store.clone(),
            storage.headers_selected_tip_store.clone(),
            storage.pruning_point_store.clone(),
            storage.statuses_store.clone(),
        );

        Arc::new(Self {
            _storage: storage,
            statuses_service,
            relations_service,
            reachability_service,
            window_manager,
            dag_traversal_manager,
            ghostdag_manager,
            coloring_ghostdag_manager,
            coinbase_manager,
            pruning_point_manager,
            pruning_proof_manager,
            parents_manager,
            sync_manager,
            depth_manager,
            mass_calculator,
            transaction_validator,
            dagknight_executor,
            dagknight_counters,
        })
    }
}
