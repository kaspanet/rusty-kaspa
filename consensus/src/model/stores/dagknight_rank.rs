use std::{collections::HashMap, fmt, sync::Arc};

use kaspa_consensus_core::KType;
use kaspa_database::{
    prelude::{BatchDbWriter, CachePolicy, CachedDbAccess, DB, DbKey, StoreError},
    registry::DatabaseStorePrefixes,
};
use kaspa_hashes::Hash;
use parking_lot::RwLock;
use rocksdb::{IterateBounds, WriteBatch};

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub struct RankKey {
    bytes: [u8; kaspa_hashes::HASH_SIZE * 2],
}

impl RankKey {
    pub fn new(conflict_genesis: Hash, block: Hash) -> Self {
        let mut bytes = [0u8; kaspa_hashes::HASH_SIZE * 2];
        bytes[..kaspa_hashes::HASH_SIZE].copy_from_slice(conflict_genesis.as_ref());
        bytes[kaspa_hashes::HASH_SIZE..].copy_from_slice(block.as_ref());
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
    fn get_rank(&self, block: Hash, conflict_genesis: Hash) -> Result<Option<KType>, StoreError>;
}

pub trait RankStore: RankStoreReader {
    fn insert_rank(&self, block: Hash, conflict_genesis: Hash, rank: KType) -> Result<(), StoreError>;
    fn prune_by_conflict_genesis(&self, batch: &mut WriteBatch, conflict_genesis: Hash) -> Result<u32, StoreError>;
}

#[derive(Clone, Default)]
pub struct MemoryRankStore {
    ranks: Arc<RwLock<HashMap<RankKey, KType>>>,
}

impl MemoryRankStore {
    pub fn new() -> Self {
        Self::default()
    }
}

impl RankStoreReader for MemoryRankStore {
    fn get_rank(&self, block: Hash, conflict_genesis: Hash) -> Result<Option<KType>, StoreError> {
        let key = RankKey::new(conflict_genesis, block);
        Ok(self.ranks.read().get(&key).copied())
    }
}

impl RankStore for MemoryRankStore {
    fn insert_rank(&self, block: Hash, conflict_genesis: Hash, rank: KType) -> Result<(), StoreError> {
        self.ranks.write().insert(RankKey::new(conflict_genesis, block), rank);
        Ok(())
    }

    fn prune_by_conflict_genesis(&self, _batch: &mut WriteBatch, conflict_genesis: Hash) -> Result<u32, StoreError> {
        let mut ranks = self.ranks.write();
        let before = ranks.len();
        ranks.retain(|key, _| !key.bytes.starts_with(&conflict_genesis.as_bytes()));
        Ok((before - ranks.len()) as u32)
    }
}

#[derive(Clone)]
pub struct DbRankStore {
    db: Arc<DB>,
    access: CachedDbAccess<RankKey, KType>,
}

impl DbRankStore {
    pub fn new(db: Arc<DB>, cache_policy: CachePolicy) -> Self {
        Self { db: Arc::clone(&db), access: CachedDbAccess::new(db, cache_policy, DatabaseStorePrefixes::DagKnightRanks.into()) }
    }
}

impl RankStoreReader for DbRankStore {
    fn get_rank(&self, block: Hash, conflict_genesis: Hash) -> Result<Option<KType>, StoreError> {
        match self.access.read(RankKey::new(conflict_genesis, block)) {
            Ok(rank) => Ok(Some(rank)),
            Err(StoreError::KeyNotFound(_)) => Ok(None),
            Err(e) => Err(e),
        }
    }
}

impl RankStore for DbRankStore {
    fn insert_rank(&self, block: Hash, conflict_genesis: Hash, rank: KType) -> Result<(), StoreError> {
        let mut batch = WriteBatch::default();
        self.access.write(BatchDbWriter::new(&mut batch), RankKey::new(conflict_genesis, block), rank)?;
        self.db.write(batch)?;
        Ok(())
    }

    fn prune_by_conflict_genesis(&self, batch: &mut WriteBatch, conflict_genesis: Hash) -> Result<u32, StoreError> {
        // Build range prefix: DagKnightRanks_prefix || conflict_genesis
        // mimics equivalent code in `prune_by_conflict_genesis` of `DbUmcCascadeStore`
        let mut prefix: Vec<u8> = DatabaseStorePrefixes::DagKnightRanks.into();
        prefix.extend_from_slice(conflict_genesis.as_ref());
        // `PrefixRange` propagates the carry across trailing 0xFF bytes; incrementing only the
        // final byte yields `end == start` for a conflict genesis ending in 0xFF.
        let (start, end) = rocksdb::PrefixRange(prefix.as_slice()).into_bounds();
        // Neither bound can be absent: the leading store-prefix byte is 82, not 0xFF.
        let (start, end) = (start.expect("prefix is non-empty"), end.expect("prefix is not all-0xFF"));
        let mut count = 0u32;
        let mut iter = self.db.raw_iterator();
        iter.seek(&start);
        while iter.valid() {
            let key = iter.key().ok_or(StoreError::KeyNotFound(DbKey::new(
                DatabaseStorePrefixes::DagKnightRanks.as_ref(),
                RankKey::new(Hash::from_u64_word(0), Hash::from_u64_word(0)),
            )))?;
            if key >= end.as_slice() {
                break;
            }
            count += 1;
            iter.next();
        }
        batch.delete_range(start, end);
        Ok(count)
    }
}
