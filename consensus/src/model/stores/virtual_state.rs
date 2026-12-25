use std::ops::Deref;
use std::sync::Arc;

use super::ghostdag::GhostdagData;
use super::quhash::SpendSetStore;
use super::utxo_set::DbUtxoSetStore;
use arc_swap::ArcSwap;
use kaspa_consensus_core::api::stats::VirtualStateStats;
use kaspa_consensus_core::utxo::pre_toccata::PreToccataUtxoDiff;
use kaspa_consensus_core::{
    BlockHashMap, BlockHashSet, HashMapCustomHasher, block::VirtualStateApproxId, coinbase::BlockRewardData,
    config::genesis::GenesisBlock, constants::BLOCK_VERSION_PQ, utxo::utxo_diff::UtxoDiff,
};
use kaspa_database::prelude::{BatchDbWriter, CachedDbItem, DirectDbWriter, StoreResultExt};
use kaspa_database::prelude::{CachePolicy, StoreResult};
use kaspa_database::prelude::{DB, StoreError};
use kaspa_database::registry::DatabaseStorePrefixes;
use kaspa_hashes::Hash;
use kaspa_muhash::MuHash;
use kaspa_quhash::Cursor;
use rocksdb::WriteBatch;
use serde::de::{Error as _, SeqAccess, Visitor};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use std::fmt;

/// Toccata stored a bare MuHash under suffix 1. Pre-Toccata rows had no suffix.
pub const POST_TOCCATA_VIRTUAL_STATE_VERSION: u8 = 1;
/// DB v8 uses the same tagged commitment and fixed-size sequencing hash in both modes.
const TAGGED_VIRTUAL_STATE_VERSION: u8 = 2;

/// Virtual keeps MuHash unnormalized until template construction. For QuHash
/// it only needs the root, since the next transition starts at the sink.
/// Variant order fixes the database tags (MuHash = 0, QuHash = 1).
#[derive(Clone, Serialize, Deserialize)]
#[allow(clippy::large_enum_variant)] // Keep MuHash inline as it was in VirtualState.
pub enum UtxoCommitment {
    MuHash(MuHash),
    QuHash(Hash),
}

impl UtxoCommitment {
    pub fn genesis(block_version: u16) -> Self {
        if block_version >= BLOCK_VERSION_PQ { Self::QuHash(Cursor::initial().commitment()) } else { Self::MuHash(MuHash::new()) }
    }

    pub fn hash(&self) -> Hash {
        match self {
            Self::MuHash(multiset) => multiset.clone().finalize(),
            Self::QuHash(hash) => *hash,
        }
    }
}

impl Default for UtxoCommitment {
    fn default() -> Self {
        Self::MuHash(MuHash::new())
    }
}

/// The virtual block's KIP-21 sequencing commitment (the next header's `accepted_id_merkle_root`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
#[repr(transparent)]
pub struct SeqCommit(pub Hash);

impl SeqCommit {
    /// Collapses a pre-Toccata `accepted_id_digests` vector. A lone element is kept; the
    /// pre-KIP21 multi-digest form has no post-Toccata meaning and maps to the zero hash.
    /// Such a row belongs to a node that is far behind activation, and the state is
    /// replaced while it syncs (see `compute_genesis_seq_commit` in the virtual processor).
    fn from_legacy_digests(digests: &[Hash]) -> Self {
        match digests {
            [hash] => Self(*hash),
            _ => Self::default(),
        }
    }
}

/// Toccata encoded the sequencing commitment as a one-element sequence.
/// An empty sequence was used for a placeholder during pruning-point import.
#[derive(Debug, PartialEq, Eq)]
struct ToccataSeqCommit(Hash);

impl Serialize for ToccataSeqCommit {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_seq(std::iter::once(&self.0))
    }
}

impl<'de> Deserialize<'de> for ToccataSeqCommit {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct SeqCommitVisitor;

        impl<'de> Visitor<'de> for SeqCommitVisitor {
            type Value = ToccataSeqCommit;

            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                f.write_str("a sequence of at most one seq_commit hash")
            }

            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<ToccataSeqCommit, A::Error> {
                let Some(hash) = seq.next_element::<Hash>()? else { return Ok(ToccataSeqCommit(Hash::default())) };
                if seq.next_element::<Hash>()?.is_some() {
                    return Err(A::Error::invalid_length(2, &self));
                }
                Ok(ToccataSeqCommit(hash))
            }
        }

        deserializer.deserialize_seq(SeqCommitVisitor)
    }
}

#[derive(Clone, Serialize, Deserialize, Default)]
pub struct VirtualState {
    pub parents: Vec<Hash>,
    pub ghostdag_data: GhostdagData,
    pub daa_score: u64,
    pub bits: u32,
    pub past_median_time: u64,
    pub utxo_commitment: UtxoCommitment,
    pub utxo_diff: UtxoDiff, // This is the UTXO diff from the selected tip to the virtual. i.e., if this diff is applied on the past UTXO of the selected tip, we'll get the virtual UTXO set.
    pub seq_commit: SeqCommit,
    pub mergeset_rewards: BlockHashMap<BlockRewardData>,
    pub mergeset_non_daa: BlockHashSet,
}

impl VirtualState {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        parents: Vec<Hash>,
        daa_score: u64,
        bits: u32,
        past_median_time: u64,
        utxo_commitment: UtxoCommitment,
        utxo_diff: UtxoDiff,
        seq_commit: SeqCommit,
        mergeset_rewards: BlockHashMap<BlockRewardData>,
        mergeset_non_daa: BlockHashSet,
        ghostdag_data: GhostdagData,
    ) -> Self {
        Self {
            parents,
            ghostdag_data,
            daa_score,
            bits,
            past_median_time,
            utxo_commitment,
            utxo_diff,
            seq_commit,
            mergeset_rewards,
            mergeset_non_daa,
        }
    }

    /// Build the initial virtual state for genesis. `seq_commit` is the genesis block's
    /// sequencing commitment, pre-computed by the caller (the virtual processor).
    pub fn from_genesis(
        genesis: &GenesisBlock,
        ghostdag_data: GhostdagData,
        utxo_commitment: UtxoCommitment,
        seq_commit: SeqCommit,
    ) -> Self {
        Self {
            parents: vec![genesis.hash],
            ghostdag_data,
            daa_score: genesis.daa_score,
            bits: genesis.bits,
            past_median_time: genesis.timestamp,
            utxo_commitment,
            utxo_diff: UtxoDiff::default(), // Virtual diff is initially empty since genesis receives no reward
            seq_commit,
            mergeset_rewards: BlockHashMap::new(),
            mergeset_non_daa: BlockHashSet::from_iter(std::iter::once(genesis.hash)),
        }
    }

    pub fn to_virtual_state_approx_id(&self) -> VirtualStateApproxId {
        VirtualStateApproxId::new(self.daa_score, self.ghostdag_data.blue_work, self.ghostdag_data.selected_parent)
    }
}

impl From<&VirtualState> for VirtualStateStats {
    fn from(state: &VirtualState) -> Self {
        Self {
            num_parents: state.parents.len() as u32,
            daa_score: state.daa_score,
            bits: state.bits,
            past_median_time: state.past_median_time,
        }
    }
}

/// Both legacy layouts store a bare MuHash and a sequence of digests.
/// Before Toccata, `utxo_diff` decodes through [`PreToccataUtxoDiff`] —
/// whose inner [`crate::tx::UtxoEntry`]-equivalent has no trailing
/// `covenant_id: Option<Hash>` field. The EOF-tolerance trick on the live
/// `UtxoEntry` does not compose inside a `HashMap`, so deserializing a
/// pre-Toccata `VirtualState` blob directly into the live type fails with
/// `Io(UnexpectedEof)`. The DB upgrade must decode it through this shadow.
///
/// All other fields are bincode-stable across the Toccata fork (none of
/// `GhostdagData`, `MuHash`, `BlockRewardData`, `BlockHashSet`, or
/// `Vec<Hash>` touch `UtxoEntry` / `UtxoDiff` / `Transaction`).
#[derive(Deserialize)]
#[cfg_attr(test, derive(Serialize))]
struct LegacyVirtualState<D, S> {
    parents: Vec<Hash>,
    ghostdag_data: GhostdagData,
    daa_score: u64,
    bits: u32,
    past_median_time: u64,
    multiset: MuHash,
    utxo_diff: D,
    accepted_id_digests: S,
    mergeset_rewards: BlockHashMap<BlockRewardData>,
    mergeset_non_daa: BlockHashSet,
}

type PreToccataVirtualState = LegacyVirtualState<PreToccataUtxoDiff, Vec<Hash>>;

impl From<Vec<Hash>> for SeqCommit {
    fn from(digests: Vec<Hash>) -> Self {
        Self::from_legacy_digests(&digests)
    }
}

impl From<ToccataSeqCommit> for SeqCommit {
    fn from(commit: ToccataSeqCommit) -> Self {
        Self(commit.0)
    }
}

/// Decode the Toccata layout into the same runtime state as the pre-Toccata layout.
#[derive(Clone, Deserialize)]
#[serde(from = "LegacyVirtualState<UtxoDiff, ToccataSeqCommit>")]
struct ToccataRow(Arc<VirtualState>);

impl<D: Into<UtxoDiff>, S: Into<SeqCommit>> From<LegacyVirtualState<D, S>> for ToccataRow {
    fn from(v: LegacyVirtualState<D, S>) -> Self {
        Self(Arc::new(VirtualState {
            parents: v.parents,
            ghostdag_data: v.ghostdag_data,
            daa_score: v.daa_score,
            bits: v.bits,
            past_median_time: v.past_median_time,
            utxo_commitment: UtxoCommitment::MuHash(v.multiset),
            utxo_diff: v.utxo_diff.into(),
            seq_commit: v.accepted_id_digests.into(),
            mergeset_rewards: v.mergeset_rewards,
            mergeset_non_daa: v.mergeset_non_daa,
        }))
    }
}

#[cfg(test)]
impl Serialize for ToccataRow {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let v = &self.0;
        let UtxoCommitment::MuHash(multiset) = &v.utxo_commitment else {
            return Err(serde::ser::Error::custom("QuHash requires the tagged virtual state layout"));
        };
        // Match LegacyVirtualState's field order, including both MuHash factors.
        (
            &v.parents,
            &v.ghostdag_data,
            v.daa_score,
            v.bits,
            v.past_median_time,
            multiset,
            &v.utxo_diff,
            ToccataSeqCommit(v.seq_commit.0),
            &v.mergeset_rewards,
            &v.mergeset_non_daa,
        )
            .serialize(serializer)
    }
}

/// Represents the "last known good" virtual state. To be used by any logic which does not want to wait
/// for a possible virtual state write to complete but can rather settle with the last known state
#[derive(Clone, Default)]
pub struct LkgVirtualState {
    inner: Arc<ArcSwap<VirtualState>>,
}

/// Guard for accessing the last known good virtual state (lock-free)
/// It's a simple newtype over arc_swap::Guard just to avoid explicit dependency
pub struct LkgVirtualStateGuard(arc_swap::Guard<Arc<VirtualState>>);

impl Deref for LkgVirtualStateGuard {
    type Target = Arc<VirtualState>;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl LkgVirtualState {
    /// Provides a temporary borrow to the last known good virtual state.
    pub fn load(&self) -> LkgVirtualStateGuard {
        LkgVirtualStateGuard(self.inner.load())
    }

    /// Loads the last known good virtual state.
    pub fn load_full(&self) -> Arc<VirtualState> {
        self.inner.load_full()
    }

    // Kept private in order to make sure it is only updated by DbVirtualStateStore
    fn store(&self, virtual_state: Arc<VirtualState>) {
        self.inner.store(virtual_state)
    }
}

/// Used in order to group virtual related stores under a single lock
pub struct VirtualStores {
    pub state: DbVirtualStateStore,
    pub utxo_set: DbUtxoSetStore,
    pub spend_set: SpendSetStore,
}

impl VirtualStores {
    /// Called on the active DB with all existing column families open, before recording v8.
    pub fn upgrade_to_v8(db: &DB) -> StoreResult<()> {
        if db.cf_handle(SpendSetStore::CF_NAME).is_some() {
            return Ok(());
        }
        // A tagged state in v7 already used QuHash. Recreating its spend set as empty
        // would lose live markers, regardless of the node's current activation settings.
        if db.get_pinned(tagged_key())?.is_some() {
            return Err(StoreError::DataInconsistency("missing QuHash spend set column family".into()));
        }
        // No markers are written during the upgrade. The factory configures the family on reopen.
        db.create_cf(SpendSetStore::CF_NAME, &Default::default())?;
        Ok(())
    }

    pub fn new(db: Arc<DB>, lkg_virtual_state: LkgVirtualState, utxoset_cache_policy: CachePolicy, block_version: u16) -> Self {
        let quhash = block_version >= BLOCK_VERSION_PQ;
        let state = DbVirtualStateStore::open(db.clone(), lkg_virtual_state, quhash);
        if quhash {
            assert!(db.cf_handle(SpendSetStore::CF_NAME).is_some(), "missing QuHash spend set column family");
        }
        Self {
            state,
            utxo_set: DbUtxoSetStore::new(db.clone(), utxoset_cache_policy, DatabaseStorePrefixes::VirtualUtxoset.into()),
            spend_set: SpendSetStore::new(db),
        }
    }
}

/// Reader API for `VirtualStateStore`.
pub trait VirtualStateStoreReader {
    fn get(&self) -> StoreResult<Arc<VirtualState>>;
}

pub trait VirtualStateStore: VirtualStateStoreReader {
    fn set(&mut self, state: Arc<VirtualState>) -> StoreResult<()>;
}

fn tagged_key() -> Vec<u8> {
    let mut key: Vec<u8> = DatabaseStorePrefixes::VirtualState.into();
    key.push(TAGGED_VIRTUAL_STATE_VERSION);
    key
}

#[derive(Clone)]
pub struct DbVirtualStateStore {
    db: Arc<DB>,
    access: CachedDbItem<Arc<VirtualState>>,
    quhash: bool,
    /// The "last known good" virtual state
    lkg_virtual_state: LkgVirtualState,
}

impl DbVirtualStateStore {
    pub fn new(db: Arc<DB>, lkg_virtual_state: LkgVirtualState) -> Self {
        Self::open(db, lkg_virtual_state, false)
    }

    fn open(db: Arc<DB>, lkg_virtual_state: LkgVirtualState, quhash: bool) -> Self {
        let access = CachedDbItem::new(db.clone(), tagged_key());
        let mut store = Self { db, access, quhash, lkg_virtual_state };
        // Initialize the last known good state before publishing the store.
        let state = store.load_or_migrate().unwrap().unwrap_or_else(|| {
            if quhash {
                Arc::new(VirtualState { utxo_commitment: UtxoCommitment::genesis(BLOCK_VERSION_PQ), ..Default::default() })
            } else {
                Arc::default()
            }
        });
        store.lkg_virtual_state.store(state);
        store
    }

    // The management DB can already be at v8 after an interrupted upgrade. The row key
    // determines the layout here. Fall back only on absence, never on a decoding error.
    fn load_or_migrate(&mut self) -> StoreResult<Option<Arc<VirtualState>>> {
        if let Some(state) = self.access.read().optional()? {
            self.check_mode(&state)?;
            return Ok(Some(state));
        }

        let prefix: Vec<u8> = DatabaseStorePrefixes::VirtualState.into();
        let mut toccata_key = prefix.clone();
        toccata_key.push(POST_TOCCATA_VIRTUAL_STATE_VERSION);

        // The Toccata upgrade wrote its row before deleting the old one, so both can exist.
        let state = if let Some(bytes) = self.db.get_pinned(&toccata_key)? {
            bincode::deserialize::<ToccataRow>(&bytes)?.0
        } else if let Some(bytes) = self.db.get_pinned(&prefix)? {
            ToccataRow::from(bincode::deserialize::<PreToccataVirtualState>(&bytes)?).0
        } else {
            return Ok(None);
        };

        self.check_mode(&state)?;
        let mut batch = WriteBatch::default();
        self.access.write(BatchDbWriter::new(&mut batch), &state)?;
        batch.delete(toccata_key);
        batch.delete(prefix);
        self.db.write(batch)?;
        Ok(Some(state))
    }

    fn check_mode(&self, state: &VirtualState) -> StoreResult<()> {
        if self.quhash != matches!(state.utxo_commitment, UtxoCommitment::QuHash(_)) {
            return Err(StoreError::DataInconsistency("virtual UTXO commitment does not match the configured mode".into()));
        }
        Ok(())
    }

    pub fn clone_with_new_cache(&self) -> Self {
        Self::open(self.db.clone(), self.lkg_virtual_state.clone(), self.quhash)
    }

    /// The pruning point anchors virtual during IBD. Its virtual commitment is calculated
    /// after the pruning-point UTXO state has been verified and copied into virtual.
    pub(crate) fn pruning_point_placeholder(&self, pruning_point: Hash, ghostdag_data: GhostdagData) -> Arc<VirtualState> {
        let utxo_commitment = if self.quhash { UtxoCommitment::QuHash(Hash::default()) } else { UtxoCommitment::default() };
        Arc::new(VirtualState { parents: vec![pruning_point], ghostdag_data, utxo_commitment, ..VirtualState::default() })
    }

    pub fn is_initialized(&self) -> StoreResult<bool> {
        match self.access.read() {
            Ok(_) => Ok(true),
            Err(StoreError::KeyNotFound(_)) => Ok(false),
            Err(e) => Err(e),
        }
    }

    pub fn set_batch(&mut self, batch: &mut WriteBatch, state: Arc<VirtualState>) -> StoreResult<()> {
        self.check_mode(&state)?;
        self.access.write(BatchDbWriter::new(batch), &state)?;
        self.lkg_virtual_state.store(state);
        Ok(())
    }
}

impl VirtualStateStoreReader for DbVirtualStateStore {
    fn get(&self) -> StoreResult<Arc<VirtualState>> {
        self.access.read()
    }
}

impl VirtualStateStore for DbVirtualStateStore {
    fn set(&mut self, state: Arc<VirtualState>) -> StoreResult<()> {
        self.check_mode(&state)?;
        self.access.write(DirectDbWriter::new(&self.db), &state)?;
        self.lkg_virtual_state.store(state);
        Ok(())
    }
}

#[cfg(test)]
mod seq_commit_tests {
    //! Encoding compat tests for [`ToccataSeqCommit`]: it must be byte-identical to the
    //! one-element `Vec<Hash>` it replaced, and tolerate the empty vector that the
    //! placeholder `VirtualState::default()` used to persist.
    use super::*;
    use kaspa_hashes::ZERO_HASH;

    fn hash(byte: u8) -> Hash {
        Hash::from_bytes([byte; 32])
    }

    #[test]
    fn encodes_as_one_element_vec() {
        let commit = ToccataSeqCommit(hash(0x42));
        let bytes = bincode::serialize(&commit).unwrap();
        assert_eq!(bytes, bincode::serialize(&vec![hash(0x42)]).unwrap());
        assert_eq!(bincode::deserialize::<ToccataSeqCommit>(&bytes).unwrap(), commit);
    }

    #[test]
    fn decodes_one_element_vec() {
        let bytes = bincode::serialize(&vec![hash(0x42)]).unwrap();
        assert_eq!(bincode::deserialize::<ToccataSeqCommit>(&bytes).unwrap(), ToccataSeqCommit(hash(0x42)));
    }

    #[test]
    fn decodes_empty_vec_as_zero_hash() {
        let bytes = bincode::serialize(&Vec::<Hash>::new()).unwrap();
        assert_eq!(bincode::deserialize::<ToccataSeqCommit>(&bytes).unwrap().0, ZERO_HASH);
        assert_eq!(SeqCommit::default().0, ZERO_HASH);
    }

    #[test]
    fn rejects_multi_element_vec() {
        let bytes = bincode::serialize(&vec![hash(1), hash(2)]).unwrap();
        assert!(bincode::deserialize::<ToccataSeqCommit>(&bytes).is_err());
    }

    #[test]
    fn placeholder_virtual_state_round_trips() {
        // The state written while a pruning point is applied (`..VirtualState::default()`).
        let state = ToccataRow(Arc::default());
        let decoded: ToccataRow = bincode::deserialize(&bincode::serialize(&state).unwrap()).unwrap();
        assert_eq!(decoded.0.seq_commit, SeqCommit::default());
    }

    #[test]
    fn legacy_digest_vectors_collapse_to_a_single_commit() {
        assert_eq!(SeqCommit::from_legacy_digests(&[hash(0x88)]), SeqCommit(hash(0x88)));
        assert_eq!(SeqCommit::from_legacy_digests(&[]), SeqCommit::default());
        assert_eq!(SeqCommit::from_legacy_digests(&[hash(1), hash(2)]), SeqCommit::default());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use kaspa_consensus_core::HashMap;
    use kaspa_consensus_core::tx::{ScriptPublicKey, TransactionOutpoint, UtxoEntry};
    use kaspa_consensus_core::utxo::pre_toccata::{PreToccataUtxoDiff, PreToccataUtxoEntry};
    use kaspa_consensus_core::utxo::utxo_diff::UtxoDiff;
    use kaspa_database::create_temp_db;
    use kaspa_database::prelude::ConnBuilder;
    use kaspa_hashes::Hash;

    fn legacy_row_key() -> Vec<u8> {
        DatabaseStorePrefixes::VirtualState.into()
    }

    fn versioned_row_key() -> Vec<u8> {
        let mut key: Vec<u8> = DatabaseStorePrefixes::VirtualState.into();
        key.push(POST_TOCCATA_VIRTUAL_STATE_VERSION);
        key
    }

    fn tagged_row_key() -> Vec<u8> {
        let mut key = legacy_row_key();
        key.push(2);
        key
    }

    #[test]
    fn upgrade_does_not_recreate_a_missing_quhash_spend_set() {
        let (_lifetime, db) = create_temp_db!(ConnBuilder::default().with_files_limit(10));
        let state = VirtualState { utxo_commitment: UtxoCommitment::genesis(BLOCK_VERSION_PQ), ..Default::default() };
        db.put(tagged_row_key(), bincode::serialize(&state).unwrap()).unwrap();
        assert!(matches!(VirtualStores::upgrade_to_v8(&db), Err(StoreError::DataInconsistency(_))));
        assert!(db.cf_handle(SpendSetStore::CF_NAME).is_none());
    }

    #[test]
    #[should_panic(expected = "virtual UTXO commitment does not match the configured mode")]
    fn quhash_rejects_a_muhash_database() {
        let (_lifetime, db) = create_temp_db!(ConnBuilder::default().with_files_limit(10));
        DbVirtualStateStore::new(db.clone(), LkgVirtualState::default()).set(Arc::default()).unwrap();
        DbVirtualStateStore::open(db, LkgVirtualState::default(), true);
    }

    #[test]
    fn invalid_row_does_not_fall_back_to_an_older_layout() {
        let (_lifetime, db) = create_temp_db!(ConnBuilder::default().with_files_limit(10));
        let mut store = DbVirtualStateStore::new(db.clone(), LkgVirtualState::default());
        // With an empty UTXO diff the default row is valid in both legacy layouts.
        let bytes = bincode::serialize(&ToccataRow(Arc::default())).unwrap();
        db.put(legacy_row_key(), &bytes).unwrap();
        db.put(versioned_row_key(), []).unwrap();
        assert!(matches!(store.load_or_migrate(), Err(StoreError::DeserializationError(_))));
        assert!(db.get_pinned(tagged_row_key()).unwrap().is_none());
        assert_eq!(&*db.get_pinned(legacy_row_key()).unwrap().unwrap(), bytes);

        db.put(versioned_row_key(), &bytes).unwrap();
        db.put(tagged_row_key(), []).unwrap();
        assert!(matches!(store.load_or_migrate(), Err(StoreError::DeserializationError(_))));
        assert_eq!(&*db.get_pinned(versioned_row_key()).unwrap().unwrap(), bytes);
    }

    #[test]
    fn quhash_rejects_legacy_state_before_rewriting_it() {
        let (_lifetime, db) = create_temp_db!(ConnBuilder::default().with_files_limit(10));
        let mut store = DbVirtualStateStore::open(db.clone(), LkgVirtualState::default(), true);
        let bytes = bincode::serialize(&ToccataRow(Arc::default())).unwrap();
        db.put(versioned_row_key(), &bytes).unwrap();
        assert!(matches!(store.load_or_migrate(), Err(StoreError::DataInconsistency(_))));
        assert_eq!(&*db.get_pinned(versioned_row_key()).unwrap().unwrap(), bytes);
        assert!(db.get_pinned(tagged_row_key()).unwrap().is_none());
    }

    fn pre_toccata_entry(amount: u64, daa: u64, coinbase: bool, spk: &[u8]) -> PreToccataUtxoEntry {
        PreToccataUtxoEntry {
            amount,
            script_public_key: ScriptPublicKey::new(0, spk.iter().copied().collect()),
            block_daa_score: daa,
            is_coinbase: coinbase,
        }
    }

    fn outpoint(byte: u8, index: u32) -> TransactionOutpoint {
        TransactionOutpoint::new(Hash::from_bytes([byte; 32]), index)
    }

    /// The live UTXO entry decoder cannot handle missing covenant IDs inside the diff maps.
    #[test]
    fn migrates_pre_toccata_state_to_tagged_layout() {
        let (_lifetime, db) = create_temp_db!(ConnBuilder::default().with_files_limit(10));

        let mut add = HashMap::default();
        add.insert(outpoint(0x11, 0), pre_toccata_entry(0x0123_4567_89ab_cdef, 42, true, &[0x76, 0xa9, 0x14]));
        add.insert(outpoint(0x33, 4), pre_toccata_entry(500, 100, false, &[0xaa, 0xbb]));
        let mut remove = HashMap::default();
        remove.insert(outpoint(0x22, 7), pre_toccata_entry(2_000_000, 99, false, &[0x51, 0x52]));
        remove.insert(outpoint(0x44, 11), pre_toccata_entry(777, 12, true, &[0xde, 0xad, 0xbe, 0xef]));
        let pre_diff = PreToccataUtxoDiff { add, remove };

        let pre_state = PreToccataVirtualState {
            parents: vec![Hash::from_bytes([0x77; 32])],
            ghostdag_data: GhostdagData::default(),
            daa_score: 999,
            bits: 0x1f00ffff,
            past_median_time: 1_700_000_000,
            multiset: MuHash::new(),
            utxo_diff: pre_diff,
            accepted_id_digests: vec![Hash::from_bytes([0x88; 32])],
            mergeset_rewards: BlockHashMap::new(),
            mergeset_non_daa: BlockHashSet::default(),
        };

        // Plant raw pre-Toccata bytes at the unversioned key.
        db.put(legacy_row_key(), bincode::serialize(&pre_state).unwrap()).unwrap();

        let lkg = LkgVirtualState::default();
        let store = DbVirtualStateStore::new(db.clone(), lkg.clone());
        let loaded = store.get().unwrap();
        assert!(Arc::ptr_eq(&loaded, &lkg.load_full()));
        assert_eq!(loaded.daa_score, 999);
        assert_eq!(loaded.bits, 0x1f00ffff);
        assert_eq!(loaded.past_median_time, 1_700_000_000);
        assert_eq!(loaded.seq_commit, SeqCommit(Hash::from_bytes([0x88; 32])));
        assert_eq!(loaded.utxo_diff.add.len(), 2);
        assert_eq!(loaded.utxo_diff.remove.len(), 2);
        for entry in loaded.utxo_diff.add.values().chain(loaded.utxo_diff.remove.values()) {
            assert_eq!(entry.covenant_id, None, "every legacy entry must come back with covenant_id == None");
        }

        assert!(db.get_pinned(legacy_row_key()).unwrap().is_none());
        assert!(db.get_pinned(versioned_row_key()).unwrap().is_none());
        assert!(db.get_pinned(tagged_row_key()).unwrap().is_some());
        let fresh = DbVirtualStateStore::new(db, LkgVirtualState::default());
        assert_eq!(fresh.get().unwrap().utxo_diff, loaded.utxo_diff);
    }

    #[test]
    fn toccata_upgrade_preserves_unnormalized_muhash_and_utxo_diff() {
        let (_lifetime, db) = create_temp_db!(ConnBuilder::default().with_files_limit(10));
        let mut add = HashMap::default();
        add.insert(
            outpoint(0x77, 3),
            UtxoEntry::new(
                1_234_567,
                ScriptPublicKey::new(0, [0xa1, 0xa2, 0xa3].as_slice().iter().copied().collect()),
                88,
                false,
                Some(Hash::from_bytes([0x5a; 32])),
            ),
        );
        let diff = UtxoDiff { add, remove: Default::default() };

        let mut multiset = MuHash::new();
        multiset.add_element(b"created");
        multiset.remove_element(b"spent");
        let state = Arc::new(VirtualState {
            parents: vec![Hash::from_bytes([0x99; 32])],
            ghostdag_data: GhostdagData::default(),
            daa_score: 1234,
            bits: 0x1e00ffff,
            past_median_time: 1_710_000_000,
            utxo_commitment: UtxoCommitment::MuHash(multiset.clone()),
            utxo_diff: diff,
            seq_commit: SeqCommit(Hash::from_bytes([0x10; 32])),
            mergeset_rewards: BlockHashMap::new(),
            mergeset_non_daa: BlockHashSet::default(),
        });

        // Decode the Toccata field layout, including both MuHash factors and the sequencing vector.
        let expected = LegacyVirtualState {
            parents: state.parents.clone(),
            ghostdag_data: state.ghostdag_data.clone(),
            daa_score: state.daa_score,
            bits: state.bits,
            past_median_time: state.past_median_time,
            multiset: multiset.clone(),
            utxo_diff: state.utxo_diff.clone(),
            accepted_id_digests: vec![state.seq_commit.0],
            mergeset_rewards: state.mergeset_rewards.clone(),
            mergeset_non_daa: state.mergeset_non_daa.clone(),
        };
        let bytes = bincode::serialize(&expected).unwrap();
        let decoded: ToccataRow = bincode::deserialize(&bytes).unwrap();
        assert_eq!(bincode::serialize(&decoded).unwrap(), bytes);

        // A Toccata upgrade interrupted before the delete can leave a stale unversioned row.
        db.put(legacy_row_key(), []).unwrap();
        db.put(versioned_row_key(), bytes).unwrap();
        let lkg = LkgVirtualState::default();
        let store = DbVirtualStateStore::new(db.clone(), lkg.clone());
        assert!(Arc::ptr_eq(&store.get().unwrap(), &lkg.load_full()));
        assert_eq!(&*db.get_pinned(tagged_row_key()).unwrap().unwrap(), bincode::serialize(&state).unwrap());
        assert!(db.get_pinned(versioned_row_key()).unwrap().is_none());
        assert!(db.get_pinned(legacy_row_key()).unwrap().is_none());

        // Round-trip via a fresh store (forces a DB hit, bypassing any cache).
        let fresh = DbVirtualStateStore::new(db, LkgVirtualState::default());
        let round = fresh.get().unwrap();
        let UtxoCommitment::MuHash(loaded) = &round.utxo_commitment else { panic!("expected MuHash") };
        assert_eq!(bincode::serialize(loaded).unwrap(), bincode::serialize(&multiset).unwrap());
        assert_eq!(round.utxo_commitment.hash(), multiset.finalize());
        assert_eq!(round.daa_score, state.daa_score);
        assert_eq!(round.bits, state.bits);
        assert_eq!(round.seq_commit, state.seq_commit);
        assert_eq!(round.utxo_diff.add.len(), 1);
        let entry = round.utxo_diff.add.values().next().unwrap();
        assert_eq!(entry.covenant_id, Some(Hash::from_bytes([0x5a; 32])));
    }

    #[test]
    fn tagged_state_preserves_fixed_size_quhash_and_seq_commit() {
        let (_lifetime, db) = create_temp_db!(ConnBuilder::default().with_files_limit(10));
        let lkg = LkgVirtualState::default();
        let mut store = DbVirtualStateStore::open(db.clone(), lkg.clone(), true);
        assert!(!store.is_initialized().unwrap());
        assert_eq!(lkg.load().utxo_commitment.hash(), Cursor::initial().commitment());
        let root = Hash::from_bytes([0x11; 32]);
        let seq_commit = SeqCommit(Hash::from_bytes([0x33; 32]));
        let state = Arc::new(VirtualState { utxo_commitment: UtxoCommitment::QuHash(root), seq_commit, ..Default::default() });
        let mut batch = WriteBatch::default();
        store.set_batch(&mut batch, state.clone()).unwrap();
        assert!(db.get_pinned(tagged_row_key()).unwrap().is_none());
        db.write(batch).unwrap();
        assert!(db.get_pinned(versioned_row_key()).unwrap().is_none());
        assert!(db.get_pinned(legacy_row_key()).unwrap().is_none());

        let mut expected = 1u32.to_le_bytes().to_vec();
        expected.extend([0x11; 32]);
        assert_eq!(bincode::serialize(&state.utxo_commitment).unwrap(), expected);
        assert_eq!(&bincode::serialize(&UtxoCommitment::default()).unwrap()[..4], &0u32.to_le_bytes());
        assert_eq!(bincode::serialize(&seq_commit).unwrap(), [0x33; 32]);

        let mut fresh = store.clone_with_new_cache();
        let round = fresh.get().unwrap();
        assert!(matches!(round.utxo_commitment, UtxoCommitment::QuHash(hash) if hash == root));
        assert_eq!(round.seq_commit, seq_commit);
        assert_eq!(lkg.load().utxo_commitment.hash(), root);
        assert!(matches!(fresh.set(Arc::default()), Err(StoreError::DataInconsistency(_))));
        assert!(Arc::ptr_eq(&fresh.get().unwrap(), &round));
        assert!(Arc::ptr_eq(&lkg.load_full(), &round));
    }
}
