use std::{collections::HashMap, fmt, sync::Arc};

use kaspa_consensus_core::KType;
use kaspa_database::{
    prelude::{BatchDbWriter, CachePolicy, CachedDbAccess, DB, DbKey, StoreError},
    registry::DatabaseStorePrefixes,
};
use kaspa_hashes::Hash;
use parking_lot::RwLock;
use rocksdb::WriteBatch;

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub struct RankKey {
    bytes: [u8; kaspa_hashes::HASH_SIZE * 2],
}

impl RankKey {
    pub fn new(block: Hash, conflict_genesis: Hash) -> Self {
        let mut bytes = [0u8; kaspa_hashes::HASH_SIZE * 2];
        bytes[..kaspa_hashes::HASH_SIZE].copy_from_slice(block.as_ref());
        bytes[kaspa_hashes::HASH_SIZE..].copy_from_slice(conflict_genesis.as_ref());
        Self { bytes }
    }
}

impl AsRef<[u8]> for RankKey {
    fn as_ref(&self) -> &[u8] {
        &self.bytes
    }
}

impl fmt::Display for RankKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:?}", self.bytes)
    }
}

pub trait RankStoreReader: Send + Sync {
    fn get_rank(&self, block: Hash, conflict_genesis: Hash) -> Result<KType, StoreError>;
}

pub trait RankStore: RankStoreReader {
    fn insert_rank(&self, block: Hash, conflict_genesis: Hash, rank: KType) -> Result<(), StoreError>;
    fn delete_rank(&self, block: Hash, conflict_genesis: Hash) -> Result<(), StoreError>;
}

#[derive(Default)]
pub struct MemoryRankStore {
    ranks: RwLock<HashMap<RankKey, KType>>,
}

impl MemoryRankStore {
    pub fn new() -> Self {
        Self::default()
    }
}

impl RankStoreReader for MemoryRankStore {
    fn get_rank(&self, block: Hash, conflict_genesis: Hash) -> Result<KType, StoreError> {
        let key = RankKey::new(block, conflict_genesis);
        self.ranks
            .read()
            .get(&key)
            .copied()
            .ok_or_else(|| StoreError::KeyNotFound(DbKey::new(DatabaseStorePrefixes::DagKnightRanks.as_ref(), key)))
    }
}

impl RankStore for MemoryRankStore {
    fn insert_rank(&self, block: Hash, conflict_genesis: Hash, rank: KType) -> Result<(), StoreError> {
        self.ranks.write().insert(RankKey::new(block, conflict_genesis), rank);
        Ok(())
    }

    fn delete_rank(&self, block: Hash, conflict_genesis: Hash) -> Result<(), StoreError> {
        self.ranks.write().remove(&RankKey::new(block, conflict_genesis));
        Ok(())
    }
}

#[derive(Clone)]
// TODO(PRUNING): DEFINE AND IMPLEMENT THE LIFECYCLE FOR RANK RECORDS.
// RANKS ARE KEYED BY BOTH BLOCK AND CONFLICT GENESIS. PRUNING MUST DETERMINE
// WHEN EACH RECORD CAN BE REMOVED AND KEEP THE DATABASE AND CACHE CONSISTENT.
pub struct DbRankStore {
    db: Arc<DB>,
    access: CachedDbAccess<RankKey, KType>,
}

impl DbRankStore {
    pub fn new(db: Arc<DB>, cache_policy: CachePolicy) -> Self {
        Self { db: Arc::clone(&db), access: CachedDbAccess::new(db, cache_policy, DatabaseStorePrefixes::DagKnightRanks.into()) }
    }

    pub fn insert_rank_batch(
        &self,
        batch: &mut WriteBatch,
        block: Hash,
        conflict_genesis: Hash,
        rank: KType,
    ) -> Result<(), StoreError> {
        self.access.write(BatchDbWriter::new(batch), RankKey::new(block, conflict_genesis), rank)
    }

    pub fn delete_rank_batch(&self, batch: &mut WriteBatch, block: Hash, conflict_genesis: Hash) -> Result<(), StoreError> {
        self.access.delete(BatchDbWriter::new(batch), RankKey::new(block, conflict_genesis))
    }
}

impl RankStoreReader for DbRankStore {
    fn get_rank(&self, block: Hash, conflict_genesis: Hash) -> Result<KType, StoreError> {
        self.access.read(RankKey::new(block, conflict_genesis))
    }
}

impl RankStore for DbRankStore {
    fn insert_rank(&self, block: Hash, conflict_genesis: Hash, rank: KType) -> Result<(), StoreError> {
        let mut batch = WriteBatch::default();
        self.insert_rank_batch(&mut batch, block, conflict_genesis, rank)?;
        self.db.write(batch)?;
        Ok(())
    }

    fn delete_rank(&self, block: Hash, conflict_genesis: Hash) -> Result<(), StoreError> {
        let mut batch = WriteBatch::default();
        self.delete_rank_batch(&mut batch, block, conflict_genesis)?;
        self.db.write(batch)?;
        Ok(())
    }
}
