use alloc::boxed::Box;
use alloc::sync::Arc;
use alloc::vec::Vec;
use futures_util::future::BoxFuture;
use kaspa_muhash::MuHash;

use crate::{
    BlockHashSet, BlueWorkType, ChainPath,
    acceptance_data::{AcceptanceData, MergedBlockContext, MergesetBlockAcceptanceData},
    api::args::{TransactionValidationArgs, TransactionValidationBatchArgs},
    block::{Block, BlockTemplate, TemplateBuildMode, TemplateTransactionSelector, VirtualStateApproxId},
    blockstatus::BlockStatus,
    coinbase::MinerData,
    daa_score_timestamp::DaaScoreTimestamp,
    errors::{
        block::{BlockProcessResult, RuleError},
        coinbase::CoinbaseResult,
        consensus::ConsensusResult,
        pruning::PruningImportResult,
        tx::TxResult,
    },
    header::Header,
    mass::{ContextualMasses, NonContextualMasses},
    pruning::{PruningPointProof, PruningPointTrustedData, PruningPointsList, PruningProofMetadata},
    trusted::{ExternalGhostdagData, TrustedBlock},
    tx::{
        MutableTransaction, Transaction, TransactionId, TransactionIndexType, TransactionOutpoint, TransactionQueryResult,
        TransactionType, UtxoEntry,
    },
};
use kaspa_hashes::Hash;

pub use self::stats::{BlockCount, ConsensusStats};

pub mod args;
#[cfg(feature = "metrics")]
pub mod counters;
pub mod stats;

pub type BlockValidationFuture = BoxFuture<'static, BlockProcessResult<BlockStatus>>;

/// A struct returned by consensus for block validation processing calls
pub struct BlockValidationFutures {
    /// A future triggered when block processing is completed (header and body processing)
    pub block_task: BlockValidationFuture,

    /// A future triggered when DAG state which included this block has been processed by the virtual processor
    /// (exceptions are header-only blocks and trusted blocks which have the future completed before virtual
    /// processing along with the `block_task`)
    pub virtual_state_task: BlockValidationFuture,
}

/// A proof is attached to the first lane and every `SMT_PROOF_INTERVAL`-th lane
/// during IBD SMT export. The importer verifies these against `lanes_root`.
///
/// The end-to-end correctness of the import is already guaranteed by the final
/// `computed_root == lanes_root` check in `streaming_import`. Inline proofs
/// only exist so the receiver can abort a misbehaving peer mid-stream before
/// downloading everything, so a sparse stride is enough — one every ~1M lanes
/// bounds wasted bandwidth and eliminates per-lane `prove_lane` cost on the
/// sender
pub const SMT_PROOF_INTERVAL: usize = 1 << 20;

/// A lane to import during IBD SMT sync.
#[derive(Clone, Debug)]
pub struct ImportLane {
    pub lane_key: Hash,
    pub lane_tip: Hash,
    pub blue_score: u64,
    pub proof: Option<kaspa_smt::proof::OwnedSmtProof>,
}

pub type ImportLaneBatchIterator<'a> = &'a mut (dyn Iterator<Item = Vec<ImportLane>> + Send);

/// SMT metadata for IBD sync, verified against the pruning point header.
///
/// Wire: `lanes_root || payload_and_ctx_digest || parent_seq_commit` (96 bytes).
/// `inactivity_shortcut_block` is derived by the receiver from chain headers; not transmitted.
#[derive(Clone, Copy, Debug)]
pub struct SmtExportMetadata {
    pub lanes_root: Hash,
    pub payload_and_ctx_digest: Hash,
    pub parent_seq_commit: Hash,
    pub active_lanes_count: u64,
}

#[derive(Clone, Debug)]
pub struct SeqCommitLaneEntry {
    pub tip: Hash,
    pub blue_score: u64,
}

/// Witness for verifying a single lane against the `seq_commit` of a canonical block.
///
/// Given the block's header (which carries `seq_commit` in `accepted_id_merkle_root`),
/// a client can reconstruct the lane's SMT leaf and verify the proof chain:
/// `smt_leaf → compute_root → lanes_root → activity_root → seq_state_root → seq_commit`.
///
/// `lane` is `None` when the lane is absent at this POV;
/// the SMT proof is then a non-inclusion proof.
///
/// `inactivity_shortcut` (KIP-21 activity_root level): the `accepted_id_merkle_root`
/// (= seq_commit) of the anchor block resolved per KIP-21. Folded into
/// `activity_root = H_activity_root(inactivity_shortcut, lanes_root)`.
#[derive(Clone, Debug)]
pub struct SeqCommitLaneProof {
    pub smt_proof: kaspa_smt::proof::OwnedSmtProof,
    pub lane: Option<SeqCommitLaneEntry>,
    pub payload_and_ctx_digest: Hash,
    pub parent_seq_commit: Hash,
    pub inactivity_shortcut: Hash,
}

/// Selects the part of each frame to include in a pruning-point queue export.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum QuHashExportMode {
    Combined,
    Links,
    Events,
}

pub const QUHASH_EXPORT_CHUNK_SIZE: usize = 1 << 20;
pub const QUHASH_EXPORT_METADATA_SIZE: usize = kaspa_quhash::wire::METADATA_SIZE;

pub type QuHashUtxoRangeConsumer<'a> = dyn FnMut(Vec<(TransactionOutpoint, UtxoEntry)>) -> ConsensusResult<()> + 'a;

/// Abstracts the consensus external API
#[allow(unused_variables)]
pub trait ConsensusApi: Send + Sync {
    fn build_block_template(
        &self,
        miner_data: MinerData,
        tx_selector: Box<dyn TemplateTransactionSelector>,
        build_mode: TemplateBuildMode,
    ) -> Result<BlockTemplate, RuleError> {
        unimplemented!()
    }

    fn validate_and_insert_block(&self, block: Block) -> BlockValidationFutures {
        unimplemented!()
    }

    fn validate_and_insert_trusted_block(&self, tb: TrustedBlock) -> BlockValidationFutures {
        unimplemented!()
    }

    /// Populates the mempool transaction with maximally found UTXO entry data and proceeds to full transaction
    /// validation if all are found. If validation is successful, also `transaction.calculated_fee` is expected to be populated.
    fn validate_mempool_transaction(&self, transaction: &mut MutableTransaction, args: &TransactionValidationArgs) -> TxResult<()> {
        unimplemented!()
    }

    /// Populates the mempool transactions with maximally found UTXO entry data and proceeds to full transactions
    /// validation if all are found. If validation is successful, also `transaction.calculated_fee` is expected to be populated.
    fn validate_mempool_transactions_in_parallel(
        &self,
        transactions: &mut [MutableTransaction],
        args: &TransactionValidationBatchArgs,
    ) -> Vec<TxResult<()>> {
        unimplemented!()
    }

    /// Populates the mempool transaction with maximally found UTXO entry data.
    fn populate_mempool_transaction(&self, transaction: &mut MutableTransaction) -> TxResult<()> {
        unimplemented!()
    }

    /// Populates the mempool transactions with maximally found UTXO entry data.
    fn populate_mempool_transactions_in_parallel(&self, transactions: &mut [MutableTransaction]) -> Vec<TxResult<()>> {
        unimplemented!()
    }

    fn calculate_transaction_non_contextual_masses(&self, transaction: &Transaction) -> TxResult<NonContextualMasses> {
        unimplemented!()
    }

    fn calculate_transaction_contextual_masses(&self, transaction: &MutableTransaction) -> Option<ContextualMasses> {
        unimplemented!()
    }

    /// Returns an aggregation of consensus stats. Designed to be a fast call.
    fn get_stats(&self) -> ConsensusStats {
        unimplemented!()
    }

    fn get_virtual_daa_score(&self) -> u64 {
        unimplemented!()
    }

    fn get_virtual_bits(&self) -> u32 {
        unimplemented!()
    }

    fn get_virtual_past_median_time(&self) -> u64 {
        unimplemented!()
    }

    fn get_virtual_merge_depth_root(&self) -> Option<Hash> {
        unimplemented!()
    }

    /// Returns the `BlueWork` threshold at which blocks with lower or equal blue work are considered
    /// to be un-mergeable by current virtual state.
    /// (Note: in some rare cases when the node is unsynced the function might return zero as the threshold)
    fn get_virtual_merge_depth_blue_work_threshold(&self) -> BlueWorkType {
        unimplemented!()
    }

    fn get_sink(&self) -> Hash {
        unimplemented!()
    }

    fn get_sink_timestamp(&self) -> u64 {
        unimplemented!()
    }

    fn get_sink_blue_score(&self) -> u64 {
        unimplemented!()
    }

    fn get_sink_daa_score_timestamp(&self) -> DaaScoreTimestamp {
        unimplemented!()
    }

    fn get_merged_block_context(&self, hash: Hash) -> ConsensusResult<Option<MergedBlockContext>> {
        unimplemented!()
    }

    fn get_virtual_state_approx_id(&self) -> VirtualStateApproxId {
        unimplemented!()
    }

    /// retention period root refers to the earliest block from which the current node has full header & block data
    fn get_retention_period_root(&self) -> Hash {
        unimplemented!()
    }

    fn estimate_block_count(&self) -> BlockCount {
        unimplemented!()
    }

    /// Gets the virtual chain paths from `low` to the `sink` hash, or until `chain_path_added_limit` is reached
    ///
    /// Note:
    ///     1) `chain_path_added_limit` will populate removed fully, and then the added chain path, up to `chain_path_added_limit` amount of hashes.
    ///     1.1) use `None to impose no limit with optimized backward chain iteration, for better performance in cases where batching is not required.
    fn get_virtual_chain_from_block(&self, low: Hash, chain_path_added_limit: Option<usize>) -> ConsensusResult<ChainPath> {
        unimplemented!()
    }

    fn get_chain_block_samples(&self) -> Vec<DaaScoreTimestamp> {
        unimplemented!()
    }

    /// Returns the fully populated transaction with the given txid which was accepted at the provided accepting_block_daa_score.
    /// The argument `accepting_block_daa_score` is expected to be the DAA score of the accepting chain block of `txid`.
    /// Note: If the transaction vec is None, the function returns all accepted transactions.
    fn get_transactions_by_accepting_daa_score(
        &self,
        accepting_daa_score: u64,
        tx_ids: Option<Vec<TransactionId>>,
        tx_type: TransactionType,
    ) -> ConsensusResult<TransactionQueryResult> {
        unimplemented!()
    }

    fn get_transactions_by_block_acceptance_data(
        &self,
        accepting_block: Hash,
        block_acceptance_data: MergesetBlockAcceptanceData,
        tx_ids: Option<Vec<TransactionId>>,
        tx_type: TransactionType,
    ) -> ConsensusResult<TransactionQueryResult> {
        unimplemented!()
    }

    fn get_transactions_by_accepting_block(
        &self,
        accepting_block: Hash,
        tx_ids: Option<Vec<TransactionId>>,
        tx_type: TransactionType,
    ) -> ConsensusResult<TransactionQueryResult> {
        unimplemented!()
    }

    fn get_virtual_parents(&self) -> BlockHashSet {
        unimplemented!()
    }

    fn get_virtual_parents_len(&self) -> usize {
        unimplemented!()
    }

    fn get_virtual_utxos(
        &self,
        from_outpoint: Option<TransactionOutpoint>,
        chunk_size: usize,
        skip_first: bool,
    ) -> Vec<(TransactionOutpoint, UtxoEntry)> {
        unimplemented!()
    }

    fn get_tips(&self) -> Vec<Hash> {
        unimplemented!()
    }

    fn get_tips_len(&self) -> usize {
        unimplemented!()
    }

    fn modify_coinbase_payload(&self, payload: Vec<u8>, miner_data: &MinerData) -> CoinbaseResult<Vec<u8>> {
        unimplemented!()
    }

    fn calc_transaction_hash_merkle_root(&self, txs: &[Transaction]) -> Hash {
        unimplemented!()
    }

    fn validate_pruning_proof(&self, proof: &PruningPointProof, proof_metadata: &PruningProofMetadata) -> PruningImportResult<()> {
        unimplemented!()
    }

    fn apply_pruning_proof(
        &self,
        proof: PruningPointProof,
        trusted_set: &[TrustedBlock],
        header_only_chain_segment: &[Arc<Header>],
    ) -> PruningImportResult<()> {
        unimplemented!()
    }

    fn import_pruning_points(&self, pruning_points: PruningPointsList) -> PruningImportResult<()> {
        unimplemented!()
    }

    fn open_quhash_import(&self, pruning_point: Hash) -> PruningImportResult<Box<dyn QuHashImport>> {
        unimplemented!()
    }

    fn append_imported_pruning_point_utxos(&self, utxoset_chunk: &[(TransactionOutpoint, UtxoEntry)], current_multiset: &mut MuHash) {
        unimplemented!()
    }

    fn import_pruning_point_utxo_set(&self, new_pruning_point: Hash, imported_utxo_multiset: MuHash) -> PruningImportResult<()> {
        unimplemented!()
    }

    /// Import SMT lane state at the pruning point. Builds the tree from lane
    /// preimages, verifies root matches `lanes_root`, and flushes to DB.
    ///
    /// The iterator yields lane chunks already sized by the wire-level chunker
    /// each element is up to `SMT_CHUNK_SIZE` lanes. The importer does not
    /// re-batch.
    ///
    /// `inactivity_shortcut_block` is resolved by the caller during metadata verification.
    fn import_pruning_point_smt(
        &self,
        _new_pruning_point: Hash,
        _metadata: SmtExportMetadata,
        _inactivity_shortcut_block: Hash,
        _lane_batches: ImportLaneBatchIterator<'_>,
    ) -> PruningImportResult<()> {
        unimplemented!()
    }

    /// Compute SMT metadata for the pruning point (for P2P streaming).
    fn get_pruning_point_smt_metadata(&self, _expected_pruning_point: Hash) -> ConsensusResult<SmtExportMetadata> {
        unimplemented!()
    }

    /// Resolve the `inactivity_shortcut_block` (the block hash anchoring the
    /// `activity_root` shortcut) from the POV of `pov_block`. Uses headers +
    /// reachability only; safe to call at the IBD PP boundary before the SMT
    /// is imported. Callers resolve to the seq_commit Hash themselves (the
    /// block-to-seq_commit fold is just a header read + activation check).
    fn inactivity_shortcut_block_for_pov(&self, _pov_block: Hash) -> ConsensusResult<Hash> {
        unimplemented!()
    }

    /// Open a live canonical-lane stream for the pruning point. The returned
    /// iterator yields every canonical lane once, holds its own owned
    /// pruning-lock guard internally so data stays pinned for its full
    /// lifetime, and can be moved across `spawn_blocking` boundaries.
    ///
    /// Every [`SMT_PROOF_INTERVAL`]-th lane carries an inline SMT proof so the
    /// receiver can abort a misbehaving peer mid-stream. Correctness is still
    /// anchored by the final `lanes_root == computed_root` check in the
    /// importer.
    fn open_pruning_point_smt_lane_stream(
        &self,
        _expected_pruning_point: Hash,
    ) -> ConsensusResult<Box<dyn Iterator<Item = ConsensusResult<ImportLane>> + Send + 'static>> {
        unimplemented!()
    }

    /// Serve a half-open range in newest-first order. Zero `end_frame` selects the whole remaining queue.
    /// Callbacks run outside the pruning lock. A change of pruning point interrupts subsequent reads.
    fn stream_pruning_point_quhash(
        &self,
        expected_pruning_point: Hash,
        start_frame: u64,
        end_frame: u64,
        mode: QuHashExportMode,
        send_metadata: &mut dyn FnMut([u8; QUHASH_EXPORT_METADATA_SIZE]) -> ConsensusResult<()>,
        send_chunk: &mut dyn FnMut(Vec<u8>) -> ConsensusResult<()>,
    ) -> ConsensusResult<()> {
        unimplemented!()
    }

    /// Serve UTXOs in native key order for the half-open range of 32-byte outpoint prefixes.
    /// An absent end includes the rest of the set. Release the iterator and pruning lock before each callback.
    fn stream_pruning_point_utxo_range(
        &self,
        expected_pruning_point: Hash,
        start_outpoint_prefix: Hash,
        end_outpoint_prefix: Option<Hash>,
        consume: &mut QuHashUtxoRangeConsumer<'_>,
    ) -> ConsensusResult<()> {
        unimplemented!()
    }

    fn is_chain_ancestor_of(&self, low: Hash, high: Hash) -> ConsensusResult<bool> {
        unimplemented!()
    }

    fn get_hashes_between(&self, low: Hash, high: Hash, max_blocks: usize) -> ConsensusResult<(Vec<Hash>, Hash)> {
        unimplemented!()
    }

    fn get_header(&self, hash: Hash) -> ConsensusResult<Arc<Header>> {
        unimplemented!()
    }

    fn get_headers_selected_tip(&self) -> Hash {
        unimplemented!()
    }

    /// Returns the antipast of block `hash` from the POV of `context`, i.e. `antipast(hash) ∩ past(context)`.
    /// Since this might be an expensive operation for deep blocks, we allow the caller to specify a limit
    /// `max_traversal_allowed` on the maximum amount of blocks to traverse for obtaining the answer
    fn get_antipast_from_pov(&self, hash: Hash, context: Hash, max_traversal_allowed: Option<u64>) -> ConsensusResult<Vec<Hash>> {
        unimplemented!()
    }

    /// Returns the anticone of block `hash` from the POV of `virtual`
    fn get_anticone(&self, hash: Hash) -> ConsensusResult<Vec<Hash>> {
        unimplemented!()
    }

    fn get_pruning_point_proof(&self) -> Arc<PruningPointProof> {
        unimplemented!()
    }

    fn create_virtual_selected_chain_block_locator(&self, low: Option<Hash>, high: Option<Hash>) -> ConsensusResult<Vec<Hash>> {
        unimplemented!()
    }

    fn create_block_locator_from_pruning_point(&self, high: Hash, limit: usize) -> ConsensusResult<Vec<Hash>> {
        unimplemented!()
    }

    fn pruning_point_headers(&self) -> Vec<Arc<Header>> {
        unimplemented!()
    }

    fn get_pruning_point_anticone_and_trusted_data(&self) -> ConsensusResult<Arc<PruningPointTrustedData>> {
        unimplemented!()
    }

    fn get_block(&self, hash: Hash) -> ConsensusResult<Block> {
        unimplemented!()
    }

    fn get_block_transactions(&self, hash: Hash, indices: Option<Vec<TransactionIndexType>>) -> ConsensusResult<Vec<Transaction>> {
        unimplemented!()
    }

    fn get_block_body(&self, hash: Hash) -> ConsensusResult<Arc<Vec<Transaction>>> {
        unimplemented!()
    }

    fn get_block_even_if_header_only(&self, hash: Hash) -> ConsensusResult<Block> {
        unimplemented!()
    }

    fn get_ghostdag_data(&self, hash: Hash) -> ConsensusResult<ExternalGhostdagData> {
        unimplemented!()
    }

    fn get_block_children(&self, hash: Hash) -> Option<Vec<Hash>> {
        unimplemented!()
    }

    fn get_block_parents(&self, hash: Hash) -> Option<Arc<Vec<Hash>>> {
        unimplemented!()
    }

    fn get_block_status(&self, hash: Hash) -> Option<BlockStatus> {
        unimplemented!()
    }

    fn get_block_acceptance_data(&self, hash: Hash) -> ConsensusResult<Arc<AcceptanceData>> {
        unimplemented!()
    }

    /// Returns acceptance data for a set of blocks belonging to the selected parent chain.
    ///
    /// See `self::get_virtual_chain`
    fn get_blocks_acceptance_data(
        &self,
        hashes: &[Hash],
        merged_blocks_limit: Option<usize>,
    ) -> ConsensusResult<Vec<Arc<AcceptanceData>>> {
        unimplemented!()
    }

    fn is_chain_block(&self, hash: Hash) -> ConsensusResult<bool> {
        unimplemented!()
    }

    /// Returns a self-contained witness for verifying the lane `lane_key` against
    /// the `seq_commit` carried in `block_hash`'s header. The block must be a
    /// chain (selected-parent) block at or after the current pruning point;
    /// non-canonical blocks are rejected with [`ConsensusError::BlockNotInSelectedChain`],
    /// too-deep blocks with [`ConsensusError::BlockTooDeep`], and genesis with
    /// [`ConsensusError::BlockIsGenesis`].
    fn get_seq_commit_lane_proof(&self, block_hash: Hash, lane_key: Hash) -> ConsensusResult<SeqCommitLaneProof> {
        unimplemented!()
    }

    fn get_pruning_point_utxos(
        &self,
        expected_pruning_point: Hash,
        from_outpoint: Option<TransactionOutpoint>,
        chunk_size: usize,
        skip_first: bool,
    ) -> ConsensusResult<Vec<(TransactionOutpoint, UtxoEntry)>> {
        unimplemented!()
    }

    fn get_missing_block_body_hashes(&self, high: Hash) -> ConsensusResult<Vec<Hash>> {
        unimplemented!()
    }
    fn get_body_missing_anticone(&self) -> Vec<Hash> {
        unimplemented!()
    }
    fn clear_body_missing_anticone_set(&self) {
        unimplemented!()
    }

    fn pruning_point(&self) -> Hash {
        unimplemented!()
    }

    fn estimate_network_hashes_per_second(&self, start_hash: Option<Hash>, window_size: usize) -> ConsensusResult<u64> {
        unimplemented!()
    }

    fn validate_pruning_points(&self, syncer_virtual_selected_parent: Hash) -> ConsensusResult<()> {
        unimplemented!()
    }

    fn are_pruning_points_violating_finality(&self, pp_list: PruningPointsList) -> bool {
        unimplemented!()
    }

    fn creation_timestamp(&self) -> u64 {
        unimplemented!()
    }

    fn finality_point(&self) -> Hash {
        unimplemented!()
    }

    fn clear_pruning_utxo_set(&self) {
        unimplemented!()
    }

    fn clear_pruning_smt_stores(&self) {
        unimplemented!()
    }

    fn set_pruning_smt_stable_flag(&self, _val: bool) {
        unimplemented!()
    }

    fn is_pruning_smt_stable(&self) -> bool {
        unimplemented!()
    }

    fn set_pruning_utxoset_stable_flag(&self, val: bool) {
        unimplemented!()
    }

    fn is_pruning_utxoset_stable(&self) -> bool {
        unimplemented!()
    }

    fn is_pruning_point_anticone_fully_synced(&self) -> bool {
        unimplemented!()
    }

    fn is_consensus_in_transitional_ibd_state(&self) -> bool {
        unimplemented!()
    }

    fn intrusive_pruning_point_update(&self, new_pruning_point: Hash, syncer_sink: Hash) -> ConsensusResult<()> {
        unimplemented!()
    }

    /// Returns the n most recent pruning points (including the current pruning point)
    fn get_n_last_pruning_points(&self, n: usize) -> Vec<Hash> {
        unimplemented!()
    }
}

#[cfg(feature = "std")]
pub type DynConsensus = Arc<dyn ConsensusApi>;

/// One pruning-point import. Dropping the handle discards only incomplete work.
/// Resume by opening another handle for the same validated point.
pub trait QuHashImport: Send {
    /// Number of complete frames already persisted, or None once the queue is complete.
    fn queue_start(&self) -> Option<u64>;
    /// Check the cursor opening and return the remaining combined stream size in bytes.
    fn begin_queue(&mut self, metadata: &[u8]) -> PruningImportResult<u64>;
    fn append_queue(&mut self, chunk: &[u8]) -> PruningImportResult<()>;

    /// Start the UTXO scan, resuming at the first incomplete bucket. The upper bound is exclusive.
    fn begin_utxo_range(&mut self) -> Option<core::ops::Range<u32>>;
    fn append_utxos(&mut self, records: &[(TransactionOutpoint, UtxoEntry)]) -> PruningImportResult<()>;
    fn end_utxo_range(&mut self) -> PruningImportResult<()>;

    /// Install virtual and reset dependent indexes before publishing stability.
    /// The callback sees the installed state and can run again after a restart.
    fn finish(self: Box<Self>, reset_indexes: &dyn Fn()) -> PruningImportResult<()>;
}
