//! Conflict zone coloring store: per-block k-coloring data of a
//! conflict zone, keyed by (conflict genesis, k, pov, free search).
//! Inserting a conflict registers the version id its evaluator allocated
//! and passed down, which the UMC tree later publishes under.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::{fmt, sync::Arc};

use kaspa_consensus_core::{BlockHashMap, BlueWorkType, HashKTypeMap, HashMapCustomHasher, KType, blockhash::BlockHashes};
use kaspa_database::prelude::{BatchDbWriter, CachePolicy, CachedDbAccess, DB, VersionMap};
use kaspa_database::{
    prelude::{DbKey, StoreError},
    registry::DatabaseStorePrefixes,
};
use kaspa_hashes::Hash;
use kaspa_utils::mem_size::MemSizeEstimator;
use rocksdb::WriteBatch;
use serde::{Deserialize, Serialize};

/// The per-block POV coloring
#[derive(Clone, Serialize, Deserialize, Default, Debug)]
pub struct ColoringData {
    pub blue_score: u64,
    pub blue_work: BlueWorkType,
    pub selected_parent: Hash,
    pub mergeset_blues: BlockHashes,
    pub mergeset_reds: BlockHashes,
    pub blues_anticone_sizes: HashKTypeMap,
}

impl ColoringData {
    pub fn new(
        blue_score: u64,
        blue_work: BlueWorkType,
        selected_parent: Hash,
        mergeset_blues: BlockHashes,
        mergeset_reds: BlockHashes,
        blues_anticone_sizes: HashKTypeMap,
    ) -> Self {
        Self { blue_score, blue_work, selected_parent, mergeset_blues, mergeset_reds, blues_anticone_sizes }
    }

    pub fn new_with_selected_parent(selected_parent: Hash, k: KType) -> Self {
        let mut mergeset_blues: Vec<Hash> = Vec::with_capacity((k + 1) as usize);
        let mut blues_anticone_sizes: BlockHashMap<KType> = BlockHashMap::with_capacity(k as usize);
        mergeset_blues.push(selected_parent);
        blues_anticone_sizes.insert(selected_parent, 0);

        Self {
            blue_score: Default::default(),
            blue_work: Default::default(),
            selected_parent,
            mergeset_blues: BlockHashes::new(mergeset_blues),
            mergeset_reds: Default::default(),
            blues_anticone_sizes: HashKTypeMap::new(blues_anticone_sizes),
        }
    }

    pub fn add_blue(&mut self, block: Hash, blue_anticone_size: KType, block_blues_anticone_sizes: &BlockHashMap<KType>) {
        // Add the new blue block to mergeset blues
        BlockHashes::make_mut(&mut self.mergeset_blues).push(block);

        // Get a mut ref to internal anticone size map
        let blues_anticone_sizes = HashKTypeMap::make_mut(&mut self.blues_anticone_sizes);

        // Insert the new blue block with its blue anticone size to the map
        blues_anticone_sizes.insert(block, blue_anticone_size);

        // Insert/update map entries for blocks affected by this insertion
        for (blue, size) in block_blues_anticone_sizes {
            blues_anticone_sizes.insert(*blue, size + 1);
        }
    }

    pub fn add_red(&mut self, block: Hash) {
        // Add the new red block to mergeset reds
        BlockHashes::make_mut(&mut self.mergeset_reds).push(block);
    }

    pub fn finalize_coloring_data(&mut self, blue_score: u64, blue_work: BlueWorkType) {
        self.blue_score = blue_score;
        self.blue_work = blue_work;
    }
}

impl MemSizeEstimator for ColoringData {
    fn estimate_mem_bytes(&self) -> usize {
        let mut bytes = size_of::<Self>();
        bytes += (self.mergeset_blues.len() + self.mergeset_reds.len()) * size_of::<Hash>();
        bytes += self.blues_anticone_sizes.len() * size_of::<(Hash, KType)>();
        bytes
    }
}

pub struct MemoryConflictZoneColoringStore {
    /// Coloring data of each inserted key.
    coloring_map: RefCell<HashMap<ConflictZoneColoringKey, Arc<ColoringData>>>,
    /// Registered version id of each inserted conflict, mirroring the DB map.
    versions: RefCell<HashMap<ConflictZoneColoringKey, u64>>,
    /// Next version id this store hands out.
    next_version_id: Cell<u64>,
}

pub trait ConflictZoneColoringStoreReader {
    fn get_selected_parent(&self, key: ConflictZoneColoringKey) -> Result<Hash, StoreError>;
    fn get_data(&self, key: ConflictZoneColoringKey) -> Result<Arc<ColoringData>, StoreError>;
    fn has(&self, key: ConflictZoneColoringKey) -> Result<bool, StoreError>;
}

#[derive(Clone, Debug)]
pub struct ConflictZoneColoringKey {
    pub pov_hash: Hash,
    pub root_hash: Hash,
    pub k: KType,
    pub free_search: bool,
    // Precomputed bytes in order: root_hash || k(u16 BE) || pov_hash || free_search
    bytes: [u8; kaspa_hashes::HASH_SIZE * 2 + 3],
}

impl ConflictZoneColoringKey {
    pub fn new(root_hash: Hash, pov_hash: Hash, k: KType, free_search: bool) -> Self {
        // Layout must match DB-level expectations where `k` is encoded as a u16
        // (two bytes). Allocate enough space: root_hash + k(2) + pov_hash + free_search(1).
        let mut bytes = [0u8; kaspa_hashes::HASH_SIZE * 2 + 3];
        let hash_size = kaspa_hashes::HASH_SIZE;
        bytes[..hash_size].copy_from_slice(root_hash.as_ref());

        // Encode k as big-endian u16 to match other code paths that construct
        // DB keys using two bytes for k.
        let k_be = k.to_be_bytes();
        bytes[hash_size] = k_be[0];
        bytes[hash_size + 1] = k_be[1];

        bytes[(hash_size + 2)..(hash_size + 2 + hash_size)].copy_from_slice(pov_hash.as_ref());
        bytes[(2 * hash_size) + 2] = if free_search { 1 } else { 0 };

        Self { pov_hash, root_hash, k, free_search, bytes }
    }
}

impl fmt::Display for ConflictZoneColoringKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:?}", self.bytes)
    }
}

impl AsRef<[u8]> for ConflictZoneColoringKey {
    fn as_ref(&self) -> &[u8] {
        &self.bytes
    }
}

impl Eq for ConflictZoneColoringKey {}

impl std::hash::Hash for ConflictZoneColoringKey {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        // Hash based on the logical key fields
        self.root_hash.hash(state);
        self.k.hash(state);
        self.pov_hash.hash(state);
        self.free_search.hash(state);
    }
}

impl PartialEq for ConflictZoneColoringKey {
    fn eq(&self, other: &Self) -> bool {
        self.pov_hash == other.pov_hash
            && self.k == other.k
            && self.root_hash == other.root_hash
            && self.free_search == other.free_search
    }
}

/// One registration removed by a rooted prune: the key it was registered
/// under and the version id it held.
#[derive(Clone, Debug)]
pub struct PrunedRegistration {
    /// The removed registration's key.
    pub key: ConflictZoneColoringKey,
    /// Version id the key was registered at.
    pub version: u64,
}

/// Reconstruct the key a raw version-map entry key holds; `None` when the
/// slice is not this key type's layout. A wrong-length slice is unreachable
/// from the map's own writes.
fn parse_registration_key(bytes: &[u8]) -> Option<ConflictZoneColoringKey> {
    if bytes.len() != kaspa_hashes::HASH_SIZE * 2 + 3 {
        return None;
    }
    let root = Hash::from_slice(&bytes[0..kaspa_hashes::HASH_SIZE]);
    let k = u16::from_be_bytes([bytes[kaspa_hashes::HASH_SIZE], bytes[kaspa_hashes::HASH_SIZE + 1]]);
    let pov = Hash::from_slice(&bytes[kaspa_hashes::HASH_SIZE + 2..2 * kaspa_hashes::HASH_SIZE + 2]);
    let free_search = bytes[2 * kaspa_hashes::HASH_SIZE + 2] == 1;
    Some(ConflictZoneColoringKey::new(root, pov, k, free_search))
}

pub trait ConflictZoneColoringStore {
    /// Reserve the next version id for a conflict about to be inserted. The
    /// reservation is durable once the insert carrying the id commits (its
    /// batch advances the counter past it); a reserved id whose insert never
    /// commits is burned.
    fn allocate_version(&self) -> Result<u64, StoreError>;

    /// Insert the coloring data of `key` registered at the caller-supplied
    /// `version` (from `allocate_version`): the coloring write, the version
    /// entry and the counter advance commit as one batch.
    fn insert(&self, key: ConflictZoneColoringKey, data: Arc<ColoringData>, version: u64) -> Result<(), StoreError>;
    fn delete(&self, key: ConflictZoneColoringKey) -> Result<(), StoreError>;

    /// Delete every coloring entry and version registration rooted at
    /// `hash` into `batch` and return the removed registrations; nothing
    /// becomes durable until the batch commits.
    fn delete_rooted_range(&self, batch: &mut WriteBatch, hash: Hash) -> Result<Vec<PrunedRegistration>, StoreError>;
}

impl MemoryConflictZoneColoringStore {
    pub fn new(coloring_map: RefCell<HashMap<ConflictZoneColoringKey, Arc<ColoringData>>>) -> Self {
        Self { coloring_map, versions: RefCell::new(HashMap::new()), next_version_id: Cell::new(0) }
    }

    /// Version id registered for `key`; `None` when it was never inserted.
    /// Test introspection: production observes registrations through the UMC
    /// tree's publish path, never directly.
    #[cfg(test)]
    pub fn registered_version(&self, key: &ConflictZoneColoringKey) -> Option<u64> {
        self.versions.borrow().get(key).copied()
    }
}

impl ConflictZoneColoringStoreReader for MemoryConflictZoneColoringStore {
    fn get_selected_parent(&self, key: ConflictZoneColoringKey) -> Result<Hash, StoreError> {
        Ok(self.get_data(key)?.selected_parent)
    }

    fn get_data(&self, key: ConflictZoneColoringKey) -> Result<Arc<ColoringData>, StoreError> {
        if let Some(pov_block_coloring) = self.coloring_map.borrow().get(&key) {
            Ok(pov_block_coloring.clone())
        } else {
            Err(StoreError::KeyNotFound(DbKey::new(DatabaseStorePrefixes::DagKnight.as_ref(), key)))
        }
    }

    fn has(&self, key: ConflictZoneColoringKey) -> Result<bool, StoreError> {
        Ok(self.coloring_map.borrow().contains_key(&key))
    }
}

impl ConflictZoneColoringStore for MemoryConflictZoneColoringStore {
    fn allocate_version(&self) -> Result<u64, StoreError> {
        let version = self.next_version_id.get();
        self.next_version_id.set(version + 1);
        Ok(version)
    }

    fn insert(&self, key: ConflictZoneColoringKey, data: Arc<ColoringData>, version: u64) -> Result<(), StoreError> {
        // The first insert of a key claims the given version, later ones
        // keep it; the counter lives with the caller's allocation.
        self.versions.borrow_mut().entry(key.clone()).or_insert(version);
        self.coloring_map.borrow_mut().insert(key, data);

        Ok(())
    }

    fn delete(&self, key: ConflictZoneColoringKey) -> Result<(), StoreError> {
        self.coloring_map.borrow_mut().remove(&key);

        Ok(())
    }

    fn delete_rooted_range(&self, _batch: &mut WriteBatch, _hash: Hash) -> Result<Vec<PrunedRegistration>, StoreError> {
        unimplemented!()
    }
}

/// A DB + cache implementation of `ConflictZoneColoringStore` trait, with concurrency support.
#[derive(Clone)]
pub struct DbConflictZoneColoringStore {
    db: Arc<DB>,
    access: CachedDbAccess<ConflictZoneColoringKey, Arc<ColoringData>>,
    /// Version ids registered at insert; shares the namespaces with the UMC
    /// tree's anchor map.
    versions: VersionMap<ConflictZoneColoringKey>,
}

impl DbConflictZoneColoringStore {
    pub fn new(db: Arc<DB>, cache_policy: CachePolicy, versions: VersionMap<ConflictZoneColoringKey>) -> Self {
        // The DB prefix (80) and key layout are unchanged; only the value type
        // (and its layout) changed in place.
        let prefix = DatabaseStorePrefixes::DagKnight.as_ref().to_vec();
        Self { db: Arc::clone(&db), access: CachedDbAccess::new(db, cache_policy, prefix), versions }
    }

    /// The version map this store registers inserted conflicts through.
    pub fn versions(&self) -> &VersionMap<ConflictZoneColoringKey> {
        &self.versions
    }

    /// Insert into the caller's `batch`, registering `key` at the given
    /// `version`: the coloring entry, the version-map entry and the counter
    /// advance ride that one batch. Nothing becomes durable or visible until
    /// the batch owner commits, and the version cache is not touched here:
    /// only committed registrations enter it.
    pub fn insert_batch(
        &self,
        batch: &mut WriteBatch,
        key: ConflictZoneColoringKey,
        data: Arc<ColoringData>,
        version: u64,
    ) -> Result<(), StoreError> {
        if self.access.has(key.clone())? {
            return Err(StoreError::KeyAlreadyExists(key.to_string()));
        }
        self.access.write(BatchDbWriter::new(batch), key.clone(), data)?;
        self.versions.register_into(&mut BatchDbWriter::new(batch), &key, version)?;
        Ok(())
    }

    pub fn delete_batch(&self, batch: &mut WriteBatch, key: ConflictZoneColoringKey) -> Result<(), StoreError> {
        self.access.delete(BatchDbWriter::new(batch), key)
    }

    /// Drop the pruned registrations' coloring entries from the read cache. Call
    /// it only after the batch built by `delete_rooted_range` committed, so a
    /// concurrent read cannot refill what it removed.
    pub fn forget_rooted(&self, pruned: &[PrunedRegistration]) {
        self.access.remove_cached_many(pruned.iter().map(|r| r.key.clone()));
    }
}

impl ConflictZoneColoringStoreReader for DbConflictZoneColoringStore {
    fn get_selected_parent(&self, key: ConflictZoneColoringKey) -> Result<Hash, StoreError> {
        Ok(self.get_data(key)?.selected_parent)
    }

    fn get_data(&self, key: ConflictZoneColoringKey) -> Result<Arc<ColoringData>, StoreError> {
        self.access.read(key)
    }

    fn has(&self, key: ConflictZoneColoringKey) -> Result<bool, StoreError> {
        self.access.has(key)
    }
}

impl ConflictZoneColoringStore for DbConflictZoneColoringStore {
    fn allocate_version(&self) -> Result<u64, StoreError> {
        self.versions.reserve()
    }

    fn insert(&self, key: ConflictZoneColoringKey, data: Arc<ColoringData>, version: u64) -> Result<(), StoreError> {
        // The has-check runs before the batch, so a rejected insert leaves
        // nothing durable: the coloring entry, the given version's
        // registration and the counter advance commit as one batch, and only
        // then does the registration enter the version cache.
        if self.access.has(key.clone())? {
            return Err(StoreError::KeyAlreadyExists(key.to_string()));
        }
        let mut batch = WriteBatch::default();
        self.access.write(BatchDbWriter::new(&mut batch), key.clone(), data)?;
        self.versions.register_into(&mut BatchDbWriter::new(&mut batch), &key, version)?;
        self.db.write(batch)?;
        self.versions.write_through(&key, version);
        Ok(())
    }

    fn delete(&self, key: ConflictZoneColoringKey) -> Result<(), StoreError> {
        let mut batch = WriteBatch::default();
        self.access.delete(BatchDbWriter::new(&mut batch), key)?;
        self.db.write(batch)?;
        Ok(())
    }

    fn delete_rooted_range(&self, batch: &mut WriteBatch, hash: Hash) -> Result<Vec<PrunedRegistration>, StoreError> {
        // delete records that have a prefix rooted at this coloring store key + hash
        let root_bytes_prefix = {
            let mut bytes = Vec::with_capacity(kaspa_hashes::HASH_SIZE + 1);
            bytes.extend(DatabaseStorePrefixes::DagKnight.as_ref());
            bytes.extend_from_slice(hash.as_ref());
            bytes
        };
        let start_conflict_genesis_bytes = {
            let mut bytes = Vec::with_capacity(kaspa_hashes::HASH_SIZE + 2);
            bytes.extend_from_slice(&root_bytes_prefix);
            bytes.push(0); // k = 0 u16 first byte
            bytes.push(0); // k = 0 u16 second byte
            bytes
        };
        let end_conflict_genesis_bytes = {
            let mut bytes = Vec::with_capacity(kaspa_hashes::HASH_SIZE + 2);
            bytes.extend_from_slice(&root_bytes_prefix);
            // TODO[DK]: This range check misses entries where k = u16::MAX. However, we don't expect k to reach that value anyway
            // in practice so we don't expect records to exist here as well. In the DK implementation, k may be clamped to max out
            // lower than k = u16::MAX
            bytes.push(0xFF); // k = 0xFFFF u16 first byte
            bytes.push(0xFF); // k = 0xFFFF u16 second byte
            bytes
        };
        // Perform the range delete
        batch.delete_range(start_conflict_genesis_bytes, end_conflict_genesis_bytes);
        // The registrations under the same root join the batch: their entries
        // and id markers leave with the coloring entries they belong to.
        let pruned_raw = self.versions.prune_prefix_into(&mut BatchDbWriter::new(batch), hash.as_ref())?;
        pruned_raw
            .into_iter()
            .map(|(raw_key, version)| {
                let key = parse_registration_key(&raw_key).ok_or_else(|| {
                    StoreError::DataInconsistency(format!(
                        "conflict-zone version map entry key does not match the coloring key layout ({} bytes)",
                        raw_key.len()
                    ))
                })?;
                Ok(PrunedRegistration { key, version })
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Version map over `db` with the production namespaces.
    fn versions_map(db: &Arc<DB>) -> VersionMap<ConflictZoneColoringKey> {
        use kaspa_database::prelude::VersionNamespaces;
        VersionMap::new(
            db.clone(),
            VersionNamespaces {
                entries: DatabaseStorePrefixes::DagKnightConflictZoneVersions.into(),
                counter: DatabaseStorePrefixes::DagKnightConflictZoneCounter.into(),
            },
            16,
        )
    }

    /// Raw coloring-entry key `DagKnight | key`.
    fn coloring_entry(key: &ConflictZoneColoringKey) -> Vec<u8> {
        let mut raw = vec![u8::from(DatabaseStorePrefixes::DagKnight)];
        raw.extend_from_slice(key.as_ref());
        raw
    }

    /// Raw registration entry key `DagKnightConflictZoneVersions | key`.
    fn version_entry(key: &ConflictZoneColoringKey) -> Vec<u8> {
        let mut raw = vec![u8::from(DatabaseStorePrefixes::DagKnightConflictZoneVersions)];
        raw.extend_from_slice(key.as_ref());
        raw
    }

    /// Raw id-marker key `DagKnightConflictZoneCounter | id (u64 BE)`.
    fn id_marker(id: u64) -> Vec<u8> {
        let mut raw = vec![u8::from(DatabaseStorePrefixes::DagKnightConflictZoneCounter)];
        raw.extend_from_slice(&id.to_be_bytes());
        raw
    }

    #[test]
    fn test_dagknight_key_encodes_free_search_flag() {
        use kaspa_hashes::Hash;

        let root: Hash = 0xAA_u64.into();
        let pov: Hash = 0xBB_u64.into();
        let k: KType = 5;

        let key_committed = ConflictZoneColoringKey::new(root, pov, k, false);
        let key_free = ConflictZoneColoringKey::new(root, pov, k, true);

        // Keys with different free_search values must be distinct
        assert_ne!(key_committed.as_ref(), key_free.as_ref());

        // Verify the free_search flag is encoded as the last byte
        assert_eq!(key_committed.as_ref().last().unwrap(), &0u8);
        assert_eq!(key_free.as_ref().last().unwrap(), &1u8);
    }

    #[test]
    fn test_coloring_key_encodes_k() {
        let root: Hash = 0xAA_u64.into();
        let pov: Hash = 0xBB_u64.into();
        let k1: KType = 0x0001;
        let k2: KType = 0x0101; // 2nd byte is the same as above

        let key1 = ConflictZoneColoringKey::new(root, pov, k1, false);
        let key2 = ConflictZoneColoringKey::new(root, pov, k2, false);

        // The DB key bytes must differ when k differs. This captures the previous
        // bug where `k` was encoded incorrectly and keys collided across k values.
        println!("key1 bytes: {:?}", key1.as_ref());
        println!("key2 bytes: {:?}", key2.as_ref());
        assert_ne!(key1.as_ref(), key2.as_ref(), "ConflictZoneColoringKey DB bytes must encode k uniquely");

        // Also assert that the differing two-byte `k` slot differs (sanity check on layout)
        let hash_size = kaspa_hashes::HASH_SIZE;
        // k is encoded as two bytes after root_hash
        assert_ne!(
            &key1.as_ref()[hash_size..hash_size + 2],
            &key2.as_ref()[hash_size..hash_size + 2],
            "k slot (two bytes) must differ for different k values"
        );
    }

    #[test]
    fn test_db_coloring_store_isolates_by_k() {
        use kaspa_database::prelude::CachePolicy;
        use kaspa_database::prelude::ConnBuilder;
        use std::sync::Arc;

        // Create a temporary RocksDB
        let (_lifetime, db) = kaspa_database::create_temp_db!(ConnBuilder::default().with_files_limit(10));

        let store = DbConflictZoneColoringStore::new(db.clone(), CachePolicy::Count(16), versions_map(&db));

        let root: Hash = 0xAA_u64.into();
        let pov: Hash = 0xBB_u64.into();

        let k1 = 0x0001;
        let k2 = 0x0101; // 2nd byte is the same as above

        // Two distinct ColoringData values with non-zero cumulative fields
        let cd1 = ColoringData {
            blue_score: 10,
            blue_work: Default::default(),
            selected_parent: Hash::from_u64_word(1),
            mergeset_blues: Default::default(),
            mergeset_reds: Default::default(),
            blues_anticone_sizes: Default::default(),
        };
        let cd2 = ColoringData {
            blue_score: 20,
            blue_work: Default::default(),
            selected_parent: Hash::from_u64_word(2),
            mergeset_blues: Default::default(),
            mergeset_reds: Default::default(),
            blues_anticone_sizes: Default::default(),
        };

        let key1 = ConflictZoneColoringKey::new(root, pov, k1, false);
        let key2 = ConflictZoneColoringKey::new(root, pov, k2, false);

        // Insert both into the DB-backed store, each at its allocated version
        let v1 = store.allocate_version().expect("allocate k1");
        store.insert(key1.clone(), Arc::new(cd1), v1).expect("insert k1");
        let v2 = store.allocate_version().expect("allocate k2");
        store.insert(key2.clone(), Arc::new(cd2), v2).expect("insert k2");

        // Read them back and verify isolation
        let read1 = store.get_data(key1).expect("read k1");
        let read2 = store.get_data(key2).expect("read k2");

        assert_eq!(read1.blue_score, 10);
        assert_eq!(read2.blue_score, 20);
    }

    /// A DB insert persists the caller-supplied version: the raw map entry
    /// holds it, its id marker exists, allocation is monotonic, a duplicate
    /// insert is the unchanged error and marks no id, and a map reopened over
    /// the same database resolves the same id.
    #[test]
    fn test_db_insert_registers_given_version_id() {
        use kaspa_database::prelude::{CachePolicy, ConnBuilder};

        let (_lifetime, db) = kaspa_database::create_temp_db!(ConnBuilder::default().with_files_limit(10));
        let store = DbConflictZoneColoringStore::new(db.clone(), CachePolicy::Count(16), versions_map(&db));

        assert_eq!(store.allocate_version().unwrap(), 0, "allocation is monotonic from zero");
        let id = store.allocate_version().unwrap();
        assert_eq!(id, 1);

        let key = ConflictZoneColoringKey::new(Hash::from_u64_word(1), Hash::from_u64_word(2), 4, false);
        let data = Arc::new(ColoringData::new_with_selected_parent(key.pov_hash, 4));
        store.insert(key.clone(), data, id).expect("insert");

        assert_eq!(store.versions().get(&key).expect("registration read").expect("registered id"), id);
        let entries: u8 = DatabaseStorePrefixes::DagKnightConflictZoneVersions.into();
        let mut raw = vec![entries];
        raw.extend_from_slice(key.as_ref());
        assert_eq!(db.get(raw).unwrap().unwrap(), id.to_be_bytes());
        let counter: u8 = DatabaseStorePrefixes::DagKnightConflictZoneCounter.into();
        let mut marker = vec![counter];
        marker.extend_from_slice(&id.to_be_bytes());
        assert!(db.get(marker).unwrap().is_some_and(|value| value.is_empty()), "the id marker rides the insert batch");

        // A duplicate insert is the unchanged error and marks no id.
        let again = Arc::new(ColoringData::new_with_selected_parent(key.pov_hash, 4));
        let error = store.insert(key.clone(), again, id + 5).unwrap_err();
        assert!(matches!(error, StoreError::KeyAlreadyExists(_)));
        let mut rejected = vec![counter];
        rejected.extend_from_slice(&(id + 5).to_be_bytes());
        assert_eq!(db.get(rejected).unwrap(), None, "a rejected insert marks no id");

        // A map reopened over the same database resolves the same id.
        assert_eq!(versions_map(&db).get(&key).unwrap(), Some(id));
    }

    /// `insert_batch` rides the caller's batch with the given version: nothing
    /// is durable or cached before that batch commits, and the committed
    /// registration resolves at that version.
    #[test]
    fn test_db_insert_batch_registers_with_callers_batch() {
        use kaspa_database::prelude::CachePolicy;
        use kaspa_database::prelude::ConnBuilder;

        let (_lifetime, db) = kaspa_database::create_temp_db!(ConnBuilder::default().with_files_limit(10));
        let store = DbConflictZoneColoringStore::new(db.clone(), CachePolicy::Count(16), versions_map(&db));

        let id = store.allocate_version().unwrap();
        let key = ConflictZoneColoringKey::new(Hash::from_u64_word(3), Hash::from_u64_word(4), 2, true);
        let mut batch = WriteBatch::default();
        let data = Arc::new(ColoringData::new_with_selected_parent(key.pov_hash, 2));
        store.insert_batch(&mut batch, key.clone(), data, id).expect("insert_batch");

        assert_eq!(store.versions().get(&key).unwrap(), None, "nothing is visible before the batch commits");
        db.write(batch).unwrap();
        assert_eq!(store.versions().get(&key).unwrap(), Some(id), "the committed registration resolves");
    }

    /// A memory insert registers the given version without advancing the
    /// counter: allocation advances it, the first insert of a key claims the
    /// version, later ones keep it, and ids increase across keys.
    #[test]
    fn test_memory_insert_registers_version_id() {
        let store = MemoryConflictZoneColoringStore::new(RefCell::new(HashMap::new()));
        let first = ConflictZoneColoringKey::new(Hash::from_u64_word(1), Hash::from_u64_word(2), 4, false);
        let second = ConflictZoneColoringKey::new(Hash::from_u64_word(1), Hash::from_u64_word(3), 4, false);
        let data = || Arc::new(ColoringData::new_with_selected_parent(Hash::from_u64_word(9), 4));

        let id = store.allocate_version().unwrap();
        store.insert(first.clone(), data(), id).unwrap();
        store.insert(first.clone(), data(), id + 5).unwrap();
        assert_eq!(store.registered_version(&first), Some(id), "a re-insert keeps the first version");

        let next = store.allocate_version().unwrap();
        assert_eq!(next, id + 1, "inserting advanced no id; only allocation does");
        store.insert(second.clone(), data(), next).unwrap();
        assert_eq!(store.registered_version(&second), Some(next), "ids increase across keys");
        assert_eq!(store.registered_version(&first), Some(id), "the first registration stands");
    }

    /// A committed rooted prune removes the root's coloring entries, version
    /// entries and id markers in one batch while another root survives all
    /// three namespaces untouched, and the returned registrations carry the
    /// removed keys (including `k` and `free_search`) and their versions.
    #[test]
    fn delete_rooted_range_prunes_registrations_and_markers() {
        use kaspa_database::prelude::{CachePolicy, ConnBuilder};

        let (_lifetime, db) = kaspa_database::create_temp_db!(ConnBuilder::default().with_files_limit(10));
        let store = DbConflictZoneColoringStore::new(db.clone(), CachePolicy::Count(16), versions_map(&db));

        let root_a = Hash::from_u64_word(0xAAAA);
        let root_b = Hash::from_u64_word(0xBBBB);
        let mut inserted: Vec<(ConflictZoneColoringKey, u64)> = Vec::new();
        for (root, pov_word, k, free_search) in
            [(root_a, 1u64, 2u16, false), (root_a, 2, 5, false), (root_a, 3, 2, true), (root_b, 4, 2, false), (root_b, 5, 9, true)]
        {
            let key = ConflictZoneColoringKey::new(root, Hash::from_u64_word(pov_word), k, free_search);
            let version = store.allocate_version().unwrap();
            let data = Arc::new(ColoringData::new_with_selected_parent(key.pov_hash, k));
            store.insert(key.clone(), data, version).unwrap();
            inserted.push((key, version));
        }
        let root_a_keys: Vec<_> = inserted.iter().filter(|(key, _)| key.root_hash == root_a).collect();
        let root_b_keys: Vec<_> = inserted.iter().filter(|(key, _)| key.root_hash == root_b).collect();

        let mut batch = WriteBatch::default();
        let pruned = store.delete_rooted_range(&mut batch, root_a).unwrap();
        for (key, version) in &root_a_keys {
            assert!(db.get(coloring_entry(key)).unwrap().is_some(), "nothing is deleted before the batch commits");
            assert!(db.get(version_entry(key)).unwrap().is_some());
            assert!(db.get(id_marker(*version)).unwrap().is_some());
        }
        db.write(batch).unwrap();

        assert_eq!(pruned.len(), root_a_keys.len(), "every root-a registration is returned");
        for (key, version) in &root_a_keys {
            let registration = pruned.iter().find(|r| r.key == *key).expect("the registration is returned");
            assert_eq!(registration.version, *version, "the registration carries its version");
            assert_eq!(db.get(coloring_entry(key)).unwrap(), None, "the coloring entry is gone");
            assert_eq!(db.get(version_entry(key)).unwrap(), None, "the version entry is gone");
            assert_eq!(db.get(id_marker(*version)).unwrap(), None, "the id marker is gone");
        }
        for (key, version) in &root_b_keys {
            assert!(db.get(coloring_entry(key)).unwrap().is_some(), "another root's coloring entry stands");
            assert!(db.get(version_entry(key)).unwrap().is_some(), "another root's version entry stands");
            assert!(db.get(id_marker(*version)).unwrap().is_some_and(|value| value.is_empty()), "another root's id marker stands");
        }
    }

    /// `forget_rooted` drops the pruned keys from the read cache: before it a
    /// stale cache still answers `has`, after it the key is gone and reads are
    /// `KeyNotFound`.
    #[test]
    fn forget_rooted_clears_cached_coloring_entries() {
        use kaspa_database::prelude::{CachePolicy, ConnBuilder};

        let (_lifetime, db) = kaspa_database::create_temp_db!(ConnBuilder::default().with_files_limit(10));
        let store = DbConflictZoneColoringStore::new(db.clone(), CachePolicy::Count(16), versions_map(&db));

        let root_a = Hash::from_u64_word(0xAAAA);
        let key = ConflictZoneColoringKey::new(root_a, Hash::from_u64_word(1), 2, false);
        let version = store.allocate_version().unwrap();
        let data = Arc::new(ColoringData::new_with_selected_parent(key.pov_hash, 2));
        store.insert(key.clone(), data, version).unwrap();
        store.get_data(key.clone()).expect("the entry cache is warm before the prune");

        let mut batch = WriteBatch::default();
        let pruned = store.delete_rooted_range(&mut batch, root_a).unwrap();
        db.write(batch).unwrap();

        assert!(store.has(key.clone()).unwrap(), "the stale cache still answers has after the commit");
        store.forget_rooted(&pruned);
        assert!(!store.has(key.clone()).unwrap(), "the pruned key is gone from the cache");
        assert!(matches!(store.get_data(key), Err(StoreError::KeyNotFound(_))), "a read after the forget is KeyNotFound");
    }

    /// After a committed prune the same key inserts again under a fresh
    /// registration: no `KeyAlreadyExists`, the map resolves the new id, the
    /// old id keeps no entry or marker, and allocation continues past both.
    #[test]
    fn reinsert_after_prune_registers_fresh() {
        use kaspa_database::prelude::{CachePolicy, ConnBuilder};

        let (_lifetime, db) = kaspa_database::create_temp_db!(ConnBuilder::default().with_files_limit(10));
        let store = DbConflictZoneColoringStore::new(db.clone(), CachePolicy::Count(16), versions_map(&db));

        let root_a = Hash::from_u64_word(0xAAAA);
        let key = ConflictZoneColoringKey::new(root_a, Hash::from_u64_word(1), 2, false);
        let old_version = store.allocate_version().unwrap();
        let data = Arc::new(ColoringData::new_with_selected_parent(key.pov_hash, 2));
        store.insert(key.clone(), data.clone(), old_version).unwrap();

        let mut batch = WriteBatch::default();
        let pruned = store.delete_rooted_range(&mut batch, root_a).unwrap();
        db.write(batch).unwrap();
        store.forget_rooted(&pruned);

        let new_version = store.allocate_version().unwrap();
        store.insert(key.clone(), data, new_version).expect("the pruned key inserts again");
        assert_eq!(store.versions().get(&key).unwrap(), Some(new_version), "the map resolves the new id");
        assert_eq!(db.get(version_entry(&key)).unwrap().unwrap(), new_version.to_be_bytes(), "the stored entry holds the new id");
        assert_eq!(db.get(id_marker(old_version)).unwrap(), None, "the old id keeps no marker");
        assert!(db.get(id_marker(new_version)).unwrap().is_some(), "the new id is marked");

        let next = store.allocate_version().unwrap();
        assert!(next > old_version.max(new_version), "allocation continues past both ids");
    }
}
