//! Insert-once map from a key to the `u64` version registered under it, with
//! the id counter that hands those versions out.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use parking_lot::Mutex;
use rocksdb::WriteBatch;

use crate::prelude::{BatchDbWriter, Cache, CachePolicy, DB, DbKey, DbWriter, StoreError, StoreResult};
use crate::registry::DatabaseStorePrefixes;

/// Database namespaces of a version map: the entries and the id markers.
#[derive(Clone, Copy, Debug)]
pub struct VersionNamespaces {
    /// Key prefix byte of the entries' namespace: `prefix | key` to the version.
    pub entries: u8,
    /// Key prefix byte of the id-marker namespace: `prefix | id (u64 BE)`, one
    /// empty-valued marker per id whose batch committed.
    pub counter: u8,
}

impl VersionNamespaces {
    /// The conflict-zone pair, shared by the coloring store and the UMC tree:
    /// one id image must serve both.
    pub const CONFLICT_ZONES: VersionNamespaces = VersionNamespaces {
        entries: DatabaseStorePrefixes::DagKnightConflictZoneVersions as u8,
        counter: DatabaseStorePrefixes::DagKnightConflictZoneCounter as u8,
    };
}

/// Value of the counter image before the first reservation reads the database.
const UNLOADED: u64 = u64::MAX;

/// Id a reservation handed out: the only currency accepted when staging a new
/// id's entry or marker, so a staged marker always came off a map's image.
/// The numeric id, for records keyed under it, is [`Self::get`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ReservedId(u64);

impl ReservedId {
    /// The reserved id, for records keyed under it.
    pub fn get(self) -> u64 {
        self.0
    }

    /// An id an allocator outside this map handed out of an id space of its
    /// own; never an id this map should resolve or mark.
    pub fn new(id: u64) -> Self {
        Self(id)
    }
}

/// A staged prefix prune awaiting its batch's commit: the removed entries,
/// readable through [`Self::removed`], and the obligation to settle the entry
/// cache once that batch committed.
#[must_use]
#[derive(Debug)]
pub struct PruneStaged {
    /// Raw entry keys (namespace byte stripped) and versions the prune removes.
    removed: Vec<(Vec<u8>, u64)>,
}

impl PruneStaged {
    /// The removed raw entry keys (namespace byte stripped) and their
    /// versions, for the reclamation bookkeeping above this map.
    pub fn removed(&self) -> &[(Vec<u8>, u64)] {
        &self.removed
    }
}

/// Insert-once map from a key to the `u64` version registered under it: one
/// entry per key, `prefix | key` to the version as eight big-endian bytes.
///
/// The map owns the id space: a reservation hands out the next id from an
/// in-memory image over the durable id markers (`counter | id`, one empty-valued
/// marker per id) and the batch that carries the id puts its marker, so an id
/// becomes durable atomically with the records it names, and is taken into the
/// cache only once that batch committed. Markers are additive (no commit order
/// can remove or lower another batch's marker), so concurrent writers over one
/// database never regress each other's catch-up. An entry never changes
/// afterwards, so a cached entry always equals the stored one, and a version
/// read from the database enters the cache as well. A clone is the same storage
/// as its original: one entries namespace, one cache and one id image. Two
/// independently constructed maps over the same namespaces carry two id images
/// and can hand out the same id, so share one instance through clones instead.
/// Registration keeps the id the first registration of a key committed, so a caller that read the key as a miss can never move the entry by registering again.
///
/// Keys that are equal must have equal bytes: the cache identifies a key by
/// `Hash` and `Eq`, the database by its bytes.
///
/// # How to use
///
/// A key the map may register on its own needs [`Self::register`] alone. When
/// other writes must commit with the registration, reserve an id, stage the
/// registration into the caller's batch, and commit the batch (the entry cache
/// fills on the first read after the commit):
///
/// ```
/// use kaspa_database::create_temp_db;
/// use kaspa_database::prelude::{BatchDbWriter, ConnBuilder, VersionMap, VersionNamespaces};
/// use rocksdb::WriteBatch;
///
/// let (_lt, db) = create_temp_db!(ConnBuilder::default().with_files_limit(10));
/// let map = VersionMap::<[u8; 8]>::new(db.clone(), VersionNamespaces::CONFLICT_ZONES, 16);
///
/// let id = map.reserve().unwrap();
/// let mut batch = WriteBatch::default();
/// map.register_into(&mut BatchDbWriter::new(&mut batch), &id.get().to_be_bytes(), id).unwrap();
/// // ... stage the records naming the id into the same batch ...
/// db.write(batch).unwrap(); // the registration and its records commit together
/// assert_eq!(map.get(&id.get().to_be_bytes()).unwrap(), Some(id.get()));
/// ```
///
/// Marking an id no key holds, so the records published under it own it:
///
/// ```
/// use kaspa_database::create_temp_db;
/// use kaspa_database::prelude::{BatchDbWriter, ConnBuilder, VersionMap, VersionNamespaces};
/// use rocksdb::WriteBatch;
///
/// let (_lt, db) = create_temp_db!(ConnBuilder::default().with_files_limit(10));
/// let map = VersionMap::<[u8; 8]>::new(db.clone(), VersionNamespaces::CONFLICT_ZONES, 16);
///
/// let id = map.reserve().unwrap();
/// let mut batch = WriteBatch::default();
/// map.mark_into(&mut BatchDbWriter::new(&mut batch), id).unwrap();
/// // ... stage the records published under the id into the same batch ...
/// db.write(batch).unwrap(); // the id becomes durable with them
/// assert_eq!(map.get(&id.get().to_be_bytes()).unwrap(), None);
/// ```
///
/// Reclaiming the registrations under a key prefix, once their records are
/// gone; settle the entry cache after the commit, so a read cannot refill
/// what the prune removed:
///
/// ```
/// use kaspa_database::create_temp_db;
/// use kaspa_database::prelude::{BatchDbWriter, ConnBuilder, VersionMap, VersionNamespaces};
/// use rocksdb::WriteBatch;
///
/// let (_lt, db) = create_temp_db!(ConnBuilder::default().with_files_limit(10));
/// let map = VersionMap::<[u8; 8]>::new(db.clone(), VersionNamespaces::CONFLICT_ZONES, 16);
///
/// let prune_me = [0x01, 0, 0, 0, 0, 0, 0, 1];
/// let survivor = [0x02, 0, 0, 0, 0, 0, 0, 1];
/// for key in [&prune_me, &survivor] {
///     let id = map.reserve().unwrap();
///     let mut batch = WriteBatch::default();
///     map.register_into(&mut BatchDbWriter::new(&mut batch), key, id).unwrap();
///     db.write(batch).unwrap();
/// }
///
/// let mut batch = WriteBatch::default();
/// let staged = map.prune_prefix_into(&mut BatchDbWriter::new(&mut batch), &[0x01]).unwrap();
/// db.write(batch).unwrap();
/// map.settle();
/// assert_eq!(staged.removed().len(), 1);
/// assert_eq!(map.get(&prune_me).unwrap(), None);
/// assert!(map.get(&survivor).unwrap().is_some());
/// ```
#[derive(Clone)]
pub struct VersionMap<K>
where
    K: Clone + std::hash::Hash + Eq + Send + Sync,
{
    /// Database holding the entries and the id markers.
    db: Arc<DB>,
    /// Database namespaces of the entries and the id markers.
    namespaces: VersionNamespaces,
    /// Bounded cache in front of the entries; holds nothing at capacity `0`.
    cache: Cache<K, u64>,
    /// Image of the reserved ids: the next id to hand out, or `UNLOADED` until
    /// the first reservation reads the markers. Shared by every clone.
    counter: Arc<AtomicU64>,
    /// Serializes registrations so one key keeps the id its first registration committed. Shared by every clone.
    registering: Arc<Mutex<()>>,
}

impl<K> VersionMap<K>
where
    K: Clone + std::hash::Hash + Eq + Send + Sync + AsRef<[u8]>,
{
    /// Map over `db` under `namespaces`, caching at most `cache_capacity` entries.
    pub fn new(db: Arc<DB>, namespaces: VersionNamespaces, cache_capacity: usize) -> Self {
        Self {
            db,
            namespaces,
            cache: Cache::new(CachePolicy::Count(cache_capacity)),
            counter: Arc::new(AtomicU64::new(UNLOADED)),
            registering: Arc::new(Mutex::new(())),
        }
    }

    /// Version registered for `key`; `None` when no version claims it. A
    /// cached entry answers directly; any other key is read from the database
    /// and, when it has a version, enters the cache. A stored value that is
    /// not eight bytes is a `DataInconsistency`, never a missing key, and is
    /// not cached.
    pub fn get(&self, key: &K) -> StoreResult<Option<u64>> {
        if let Some(version) = self.cache.get(key) {
            return Ok(Some(version));
        }
        let Some(bytes) = self.db.get(DbKey::new(&[self.namespaces.entries], key.as_ref())).map_err(StoreError::DbError)? else {
            return Ok(None);
        };
        let value: [u8; 8] =
            bytes.try_into().map_err(|_| StoreError::DataInconsistency("version map entry must be 8 big-endian bytes".to_string()))?;
        let version = u64::from_be_bytes(value);
        self.cache.insert(key.clone(), version);
        Ok(Some(version))
    }

    /// Put the entry of `key` at `version` into `writer`; nothing is visible until those writes commit.
    fn put(&self, writer: &mut impl DbWriter, key: &K, version: u64) -> StoreResult<()> {
        writer.put(DbKey::new(&[self.namespaces.entries], key.as_ref()), version.to_be_bytes()).map_err(StoreError::DbError)
    }

    /// Take the registration of `key` at `version` into the cache. Call it only
    /// after the batch that put the entry committed: a cached registration that
    /// was never committed would resolve a version that does not exist.
    ///
    /// Test introspection: production never fills the cache ahead of a read.
    #[cfg(any(test, feature = "test-util"))]
    pub fn write_through(&self, key: &K, version: u64) {
        self.cache.insert(key.clone(), version);
    }

    /// Put the registration of `key` at the reserved `id` and its id marker
    /// into `writer`. Nothing is visible until that batch commits,
    /// and the entry cache is not touched here: a registration enters the cache
    /// through its first read. The marker rides the same batch as the entry, so
    /// a crash cannot strand an entry without its marker, and markers being additive,
    /// no commit order regresses the markers a later map instance catches up from.
    pub fn register_into(&self, writer: &mut impl DbWriter, key: &K, id: ReservedId) -> StoreResult<()> {
        self.put(writer, key, id.get())?;
        self.mark_into(writer, id)
    }

    /// Register `key` in a batch of the map's own and return the version id: an already-registered key answers its standing id without writing, otherwise reserves an id, stages its entry and marker, commits, fills the cache, and returns the id.
    ///
    /// The read and the write sit inside one critical section, so concurrent callers for one key cannot overwrite each other's entry: the first committed entry stands whatever order their earlier reads happened in.
    pub fn register(&self, key: &K) -> StoreResult<u64> {
        let _registration = self.registering.lock();
        if let Some(version) = self.get(key)? {
            return Ok(version);
        }
        let id = self.reserve()?;
        let mut batch = WriteBatch::default();
        self.register_into(&mut BatchDbWriter::new(&mut batch), key, id)?;
        self.db.write(batch).map_err(StoreError::DbError)?;
        self.cache.insert(key.clone(), id.get());
        Ok(id.get())
    }

    /// Put the marker of `id` (an empty value) into `writer`, for an id no
    /// key is registered under: the batch that carries the marker makes the id durable.
    pub fn mark_into(&self, writer: &mut impl DbWriter, id: ReservedId) -> StoreResult<()> {
        writer.put(self.marker_key(id.get()), [0u8; 0]).map_err(StoreError::DbError)
    }

    /// Delete the id marker of `version` into `writer`, for an id whose state
    /// a reclaim removed; an already-absent marker is a no-op.
    pub fn delete_marker_into(&self, writer: &mut impl DbWriter, version: u64) -> StoreResult<()> {
        writer.delete(self.marker_key(version)).map_err(StoreError::DbError)
    }

    /// Delete every entry whose key starts with `key_prefix`, and the id marker
    /// of each version it held, from `writer`, returning the staged prune.
    /// Nothing becomes visible until the caller's batch commits; settle the
    /// entry cache through [`Self::settle`] once it did.
    pub fn prune_prefix_into(&self, writer: &mut impl DbWriter, key_prefix: &[u8]) -> StoreResult<PruneStaged> {
        let mut seek = Vec::with_capacity(1 + key_prefix.len());
        seek.push(self.namespaces.entries);
        seek.extend_from_slice(key_prefix);
        let mut removed = Vec::new();
        let mut iter = self.db.raw_iterator();
        iter.seek(&seek);
        while iter.valid() {
            let Some(key_bytes) = iter.key() else { break };
            if !key_bytes.starts_with(&seek) {
                break;
            }
            let Some(value_bytes) = iter.value() else { break };
            let value: [u8; 8] = value_bytes
                .try_into()
                .map_err(|_| StoreError::DataInconsistency("version map entry must be 8 big-endian bytes".to_string()))?;
            let version = u64::from_be_bytes(value);
            writer.delete(key_bytes).map_err(StoreError::DbError)?;
            writer.delete(self.marker_key(version)).map_err(StoreError::DbError)?;
            removed.push((key_bytes[1..].to_vec(), version));
            iter.next();
        }
        iter.status().map_err(StoreError::DbError)?;
        drop(iter);
        Ok(PruneStaged { removed })
    }

    /// Settle a staged prune after its batch committed: drop every cached
    /// entry, so a read cannot serve what the prune removed. The cache clear
    /// paired with a prune; settling before the commit lets a read refill the
    /// cache with rows the database still serves.
    pub fn settle(&self) {
        self.clear_entry_cache();
    }

    /// Drop every cached entry. Call it only after the batch that deleted the
    /// entries committed: a cache cleared before the commit can be refilled
    /// with rows the database still serves.
    fn clear_entry_cache(&self) {
        self.cache.remove_all();
    }

    /// Reserve the next id: install the image from the durable markers on
    /// first use (the largest marked id plus one; an empty namespace counts
    /// from zero) and hand ids out one at a time from the shared in-memory
    /// image. A reserved id whose batch never commits has neither marker nor
    /// entry, so its later re-issue is safe; uniqueness comes from the atomic
    /// increment alone.
    pub fn reserve(&self) -> StoreResult<ReservedId> {
        if self.counter.load(Ordering::Relaxed) == UNLOADED {
            let next = self.last_marked_id()?.map_or(0, |id| id + 1);
            debug_assert!(next != UNLOADED, "the id space is exhausted");
            let _ = self.counter.compare_exchange(UNLOADED, next, Ordering::Acquire, Ordering::Relaxed);
        }
        Ok(ReservedId::new(self.counter.fetch_add(1, Ordering::Relaxed)))
    }

    /// Key of the id marker `counter | version (u64 BE)`.
    fn marker_key(&self, version: u64) -> DbKey {
        DbKey::new(&[self.namespaces.counter], version.to_be_bytes())
    }

    /// Largest id marked in the counter namespace: a backward seek from the
    /// top of the `counter | id (u64 BE)` key range, or `None` while no id is
    /// marked.
    fn last_marked_id(&self) -> StoreResult<Option<u64>> {
        let mut seek = Vec::with_capacity(9);
        seek.push(self.namespaces.counter);
        seek.extend_from_slice(&u64::MAX.to_be_bytes());
        let mut iter = self.db.raw_iterator();
        iter.seek_for_prev(seek);
        if !iter.valid() {
            iter.status().map_err(StoreError::DbError)?;
            return Ok(None);
        }
        let Some(key_bytes) = iter.key() else { return Ok(None) };
        if key_bytes.first() != Some(&self.namespaces.counter) || key_bytes.len() != 9 {
            return Ok(None);
        }
        let id = u64::from_be_bytes(key_bytes[1..9].try_into().expect("nine-byte marker key"));
        Ok(Some(id))
    }

    /// Whether `key` is in the cache. Test introspection: production code
    /// observes the cache through read and write behavior, never directly.
    #[cfg(any(test, feature = "test-util"))]
    pub fn is_cached(&self, key: &K) -> bool {
        self.cache.contains_key(key)
    }
}

#[cfg(test)]
mod tests {
    use rocksdb::WriteBatch;

    use super::{VersionMap, VersionNamespaces};
    use crate::prelude::{BatchDbWriter, ConnBuilder, DB, DbKey, StoreError};
    use crate::{create_temp_db, registry::DatabaseStorePrefixes};

    /// Test key type: eight bytes, the big-endian image of a `u64`.
    type Key = [u8; 8];

    /// Eight-byte key of `n`.
    fn key(n: u8) -> Key {
        (n as u64).to_be_bytes()
    }

    /// Commit `batch`.
    fn commit(db: &DB, batch: WriteBatch) {
        db.write(batch).unwrap();
    }

    /// Commit the entry of `key` at `version`, with no id marker.
    fn put(db: &DB, map: &VersionMap<Key>, key: &Key, version: u64) {
        let mut batch = WriteBatch::default();
        map.put(&mut BatchDbWriter::new(&mut batch), key, version).unwrap();
        commit(db, batch);
    }

    /// Register `key` the way a store inserts on its own; returns the id.
    fn register(_db: &DB, map: &VersionMap<Key>, key: &Key) -> u64 {
        map.register(key).unwrap()
    }

    /// Raw id-marker key `counter | id (u64 BE)`.
    fn marker(id: u64) -> Vec<u8> {
        let mut raw = vec![u8::from(DatabaseStorePrefixes::DagKnightConflictZoneCounter)];
        raw.extend_from_slice(&id.to_be_bytes());
        raw
    }

    /// Raw entry key `entries | key`.
    fn entry(key: &Key) -> Vec<u8> {
        let mut raw = vec![u8::from(DatabaseStorePrefixes::DagKnightConflictZoneVersions)];
        raw.extend_from_slice(key);
        raw
    }

    /// The production pair names the registry's two conflict-zone namespaces.
    #[test]
    fn conflict_zone_namespaces_are_the_registry_pair() {
        let namespaces = VersionNamespaces::CONFLICT_ZONES;
        assert_eq!(namespaces.entries, u8::from(DatabaseStorePrefixes::DagKnightConflictZoneVersions));
        assert_eq!(namespaces.counter, u8::from(DatabaseStorePrefixes::DagKnightConflictZoneCounter));
        assert_ne!(namespaces.entries, namespaces.counter);
    }

    /// An entry is `prefix | key` to the version as eight big-endian bytes; a
    /// map opened later over the same database, with or without a cache, reads
    /// it, and an unknown key reads as absent.
    #[test]
    fn put_layout_and_restart() {
        let (_lt, db) = create_temp_db!(ConnBuilder::default().with_files_limit(10));
        let map = VersionMap::new(db.clone(), VersionNamespaces::CONFLICT_ZONES, 4);
        let version = 0x0102_0304_0506_0708;
        put(&db, &map, &key(1), version);

        assert_eq!(db.get(entry(&key(1))).unwrap().unwrap(), version.to_be_bytes());
        assert_eq!(map.get(&key(1)).unwrap(), Some(version));
        assert_eq!(map.get(&key(2)).unwrap(), None);
        assert_eq!(VersionMap::<Key>::new(db, VersionNamespaces::CONFLICT_ZONES, 0).get(&key(1)).unwrap(), Some(version));
    }

    /// A stored value that is not eight bytes is a data inconsistency, never a missing key.
    #[test]
    fn malformed_value_reads_error() {
        let (_lt, db) = create_temp_db!(ConnBuilder::default().with_files_limit(10));
        let map = VersionMap::new(db.clone(), VersionNamespaces::CONFLICT_ZONES, 4);
        put(&db, &map, &key(1), 1);
        db.put(DbKey::new(&[VersionNamespaces::CONFLICT_ZONES.entries], key(1)), [0u8; 7].as_slice()).unwrap();

        let error = map.get(&key(1)).unwrap_err();
        assert!(matches!(error, StoreError::DataInconsistency(ref message) if message.contains("8 big-endian bytes")));
    }

    /// The cache never exceeds its capacity. An entry it dropped is served by
    /// the database and re-enters the cache, and so does an entry read after
    /// the cache is emptied.
    #[test]
    fn cache_then_db_fallback_with_refill() {
        let (_lt, db) = create_temp_db!(ConnBuilder::default().with_files_limit(10));
        let map = VersionMap::new(db.clone(), VersionNamespaces::CONFLICT_ZONES, 2);
        let keys = [key(1), key(2), key(3)];
        for k in &keys {
            put(&db, &map, k, 7);
            map.write_through(k, 7);
        }
        assert_eq!(keys.iter().filter(|k| map.is_cached(k)).count(), 2, "the cache never exceeds its capacity");
        let evicted = keys.iter().find(|k| !map.is_cached(k)).unwrap();
        assert_eq!(map.get(evicted).unwrap(), Some(7), "an evicted entry is served by the database");
        assert!(map.is_cached(evicted), "a read refills the cache");
        assert_eq!(keys.iter().filter(|k| map.is_cached(k)).count(), 2, "a refill never exceeds the capacity");

        map.cache.remove_all();
        assert!(keys.iter().all(|k| !map.is_cached(k)));
        assert_eq!(map.get(&keys[0]).unwrap(), Some(7), "an empty cache changes no answer");
        assert!(map.is_cached(&keys[0]), "a read after the cache is emptied refills it");
    }

    /// A registration commits the entry and its id marker as one batch, and
    /// the cache is filled only by the write-through after the commit.
    #[test]
    fn register_into_commits_entry_and_marker() {
        let (_lt, db) = create_temp_db!(ConnBuilder::default().with_files_limit(10));
        let map = VersionMap::new(db.clone(), VersionNamespaces::CONFLICT_ZONES, 4);
        assert!(!map.is_cached(&key(1)), "nothing is cached before any registration");

        assert_eq!(register(&db, &map, &key(1)), 0);
        assert_eq!(db.get(entry(&key(1))).unwrap().unwrap(), 0u64.to_be_bytes());
        assert!(db.get(marker(0)).unwrap().is_some_and(|value| value.is_empty()), "the id marker exists");
        assert!(map.is_cached(&key(1)), "the write-through after the commit fills the cache");
        assert_eq!(map.get(&key(1)).unwrap(), Some(0));

        assert_eq!(register(&db, &map, &key(2)), 1);
        assert!(db.get(marker(1)).unwrap().is_some(), "the second id is marked too");
        assert_eq!(db.get([VersionNamespaces::CONFLICT_ZONES.counter]).unwrap(), None, "no singleton counter key exists");
    }

    /// `register_into` rides the caller's batch for a given id: the entry and
    /// its marker become durable with that batch's commit, and nothing is
    /// cached by the map.
    #[test]
    fn register_into_rides_the_callers_batch() {
        let (_lt, db) = create_temp_db!(ConnBuilder::default().with_files_limit(10));
        let map = VersionMap::new(db.clone(), VersionNamespaces::CONFLICT_ZONES, 4);
        let id = map.reserve().unwrap();
        let mut batch = WriteBatch::default();
        map.register_into(&mut BatchDbWriter::new(&mut batch), &key(1), id).unwrap();
        assert_eq!(map.get(&key(1)).unwrap(), None, "nothing is visible before the batch commits");
        assert_eq!(db.get(marker(id.get())).unwrap(), None);
        assert!(!map.is_cached(&key(1)), "the map caches nothing on its own");

        commit(&db, batch);
        assert_eq!(map.get(&key(1)).unwrap(), Some(id.get()), "a read serves the committed entry");
        assert!(map.is_cached(&key(1)), "the answering read refills the cache");
        assert!(db.get(marker(id.get())).unwrap().is_some(), "the marker committed with the batch");
    }

    /// A second registration for a key already registered answers the standing id: it reserves nothing, marks nothing, and leaves the entry unmoved, so a registration that raced another's commit cannot move the key to an id whose state is still unpublished.
    #[test]
    fn register_answers_the_first_registration_of_a_key() {
        let (_lt, db) = create_temp_db!(ConnBuilder::default().with_files_limit(10));
        let map = VersionMap::new(db.clone(), VersionNamespaces::CONFLICT_ZONES, 4);
        assert_eq!(register(&db, &map, &key(1)), 0);
        assert_eq!(map.register(&key(1)).unwrap(), 0, "the second registration answers the standing id");
        assert_eq!(map.get(&key(1)).unwrap(), Some(0), "the entry never moves");
        assert!(db.get(marker(0)).unwrap().is_some(), "the first id stays marked");
        assert_eq!(db.get(marker(1)).unwrap(), None, "the second registration marks nothing");
        assert_eq!(register(&db, &map, &key(2)), 1, "ids keep increasing past the first");
    }

    /// Clones are one storage: interleaved registrations through an original
    /// and two clones hand out strictly increasing ids with no duplicates, and
    /// every handed-out id is marked.
    #[test]
    fn clones_share_the_counter() {
        let (_lt, db) = create_temp_db!(ConnBuilder::default().with_files_limit(10));
        let map = VersionMap::new(db.clone(), VersionNamespaces::CONFLICT_ZONES, 4);
        let left = map.clone();
        let right = map.clone();
        // Macro arguments evaluate left to right, so the calls interleave as written.
        let ids = vec![
            register(&db, &map, &key(1)),
            register(&db, &left, &key(2)),
            register(&db, &right, &key(3)),
            register(&db, &left, &key(4)),
            register(&db, &map, &key(5)),
            register(&db, &right, &key(6)),
        ];
        assert_eq!(ids, vec![0, 1, 2, 3, 4, 5], "ids are strictly increasing with no duplicates");
        for &id in &ids {
            assert!(db.get(marker(id)).unwrap().is_some(), "marker of id {id}");
        }
        for (n, &id) in ids.iter().enumerate() {
            assert_eq!(map.get(&key(n as u8 + 1)).unwrap(), Some(id));
        }
    }

    /// A map opened later over the same database resumes from the persisted
    /// markers (the next id is one past the largest marked); an untouched
    /// database counts from zero.
    #[test]
    fn restart_continues_from_persisted_counter() {
        let (_lt, db) = create_temp_db!(ConnBuilder::default().with_files_limit(10));
        {
            let map = VersionMap::new(db.clone(), VersionNamespaces::CONFLICT_ZONES, 4);
            assert_eq!(register(&db, &map, &key(1)), 0, "an empty marker namespace counts from zero");
            assert_eq!(register(&db, &map, &key(2)), 1);
        }
        let reopened = VersionMap::new(db.clone(), VersionNamespaces::CONFLICT_ZONES, 4);
        assert_eq!(register(&db, &reopened, &key(3)), 2, "a fresh map resumes from the largest marked id");
    }

    /// A marker put rides its batch, marks an id no entry names, and moves the
    /// durable image past it; a marker delete rides its batch the same way.
    #[test]
    fn mark_into_commits_with_its_batch() {
        let (_lt, db) = create_temp_db!(ConnBuilder::default().with_files_limit(10));
        let map = VersionMap::new(db.clone(), VersionNamespaces::CONFLICT_ZONES, 4);
        let mut batch = WriteBatch::default();
        let id = map.reserve().unwrap();
        assert_eq!(id.get(), 0);
        map.mark_into(&mut BatchDbWriter::new(&mut batch), id).unwrap();
        assert_eq!(db.get(marker(0)).unwrap(), None, "nothing is durable before the batch commits");

        commit(&db, batch);
        assert!(db.get(marker(0)).unwrap().is_some_and(|value| value.is_empty()), "the marker committed with the batch");
        assert_eq!(map.get(&key(1)).unwrap(), None, "no entry was written");
        assert_eq!(register(&db, &map, &key(1)), 1, "the next registration continues past the marked id");

        // A map opened later resumes past the marked id, until a batch deletes the marker.
        let mut batch = WriteBatch::default();
        map.delete_marker_into(&mut BatchDbWriter::new(&mut batch), 0).unwrap();
        assert!(db.get(marker(0)).unwrap().is_some(), "nothing is deleted before the batch commits");
        commit(&db, batch);
        assert_eq!(db.get(marker(0)).unwrap(), None, "the marker is gone");
        map.delete_marker_into(&mut BatchDbWriter::new(&mut WriteBatch::default()), 9).unwrap();
    }

    /// Eight-byte key `hi << 56 | lo`: keys of different `hi` differ in their
    /// first byte, so a one-byte prefix selects a whole `hi` family.
    fn prefixed(hi: u8, lo: u8) -> Key {
        ((u64::from(hi) << 56) | u64::from(lo)).to_be_bytes()
    }

    /// A committed prune deletes the matching entries and their id markers and
    /// returns exactly those registrations, while every entry and marker
    /// outside the prefix survives; a settled receipt leaves the pruned keys
    /// reading as absent.
    #[test]
    fn prune_prefix_into_deletes_entries_and_markers() {
        let (_lt, db) = create_temp_db!(ConnBuilder::default().with_files_limit(10));
        let map = VersionMap::new(db.clone(), VersionNamespaces::CONFLICT_ZONES, 4);
        assert_eq!(register(&db, &map, &prefixed(0x01, 0x01)), 0);
        assert_eq!(register(&db, &map, &prefixed(0x01, 0x02)), 1);
        assert_eq!(register(&db, &map, &prefixed(0x02, 0x01)), 2);
        assert_eq!(register(&db, &map, &prefixed(0x02, 0x02)), 3);

        let mut batch = WriteBatch::default();
        let staged = map.prune_prefix_into(&mut BatchDbWriter::new(&mut batch), &[0x01]).unwrap();
        db.write(batch).unwrap();

        assert_eq!(
            staged.removed(),
            [(prefixed(0x01, 0x01).to_vec(), 0), (prefixed(0x01, 0x02).to_vec(), 1)].as_slice(),
            "the prune returns exactly the matching registrations"
        );
        map.settle();
        for pruned_key in [&prefixed(0x01, 0x01), &prefixed(0x01, 0x02)] {
            assert_eq!(db.get(entry(pruned_key)).unwrap(), None, "a pruned entry is gone");
            assert_eq!(map.get(pruned_key).unwrap(), None, "a pruned key resolves to nothing");
        }
        for id in [0u64, 1] {
            assert_eq!(db.get(marker(id)).unwrap(), None, "a pruned id marker is gone");
        }
        for survivor in [&prefixed(0x02, 0x01), &prefixed(0x02, 0x02)] {
            assert!(db.get(entry(survivor)).unwrap().is_some(), "an entry outside the prefix survives");
        }
        for id in [2u64, 3] {
            assert!(db.get(marker(id)).unwrap().is_some(), "a marker outside the prefix survives");
        }
    }

    /// A prefix no key starts with prunes nothing: the staged receipt holds no
    /// registrations and every entry and marker is still present after the commit.
    #[test]
    fn prune_prefix_into_empty_prefix_returns_nothing() {
        let (_lt, db) = create_temp_db!(ConnBuilder::default().with_files_limit(10));
        let map = VersionMap::new(db.clone(), VersionNamespaces::CONFLICT_ZONES, 4);
        assert_eq!(register(&db, &map, &prefixed(0x01, 0x01)), 0);
        assert_eq!(register(&db, &map, &prefixed(0x02, 0x01)), 1);

        let mut batch = WriteBatch::default();
        let staged = map.prune_prefix_into(&mut BatchDbWriter::new(&mut batch), &[0x07]).unwrap();
        db.write(batch).unwrap();
        map.settle();

        assert!(staged.removed().is_empty(), "a prefix no key starts with removes nothing");
        for survivor in [&prefixed(0x01, 0x01), &prefixed(0x02, 0x01)] {
            assert!(db.get(entry(survivor)).unwrap().is_some(), "every entry survives");
        }
        for id in [0u64, 1] {
            assert!(db.get(marker(id)).unwrap().is_some(), "every marker survives");
        }
    }

    /// A committed prune survives a restart: a fresh map resolves a survivor,
    /// answers `None` for the pruned key, and resumes one past the largest
    /// surviving marker.
    #[test]
    fn prune_prefix_into_survives_restart() {
        let (_lt, db) = create_temp_db!(ConnBuilder::default().with_files_limit(10));
        {
            let map = VersionMap::new(db.clone(), VersionNamespaces::CONFLICT_ZONES, 4);
            assert_eq!(register(&db, &map, &prefixed(0x01, 0x01)), 0);
            assert_eq!(register(&db, &map, &prefixed(0x02, 0x01)), 1);
            assert_eq!(register(&db, &map, &prefixed(0x02, 0x02)), 2);
            let mut batch = WriteBatch::default();
            let _staged = map.prune_prefix_into(&mut BatchDbWriter::new(&mut batch), &[0x01]).unwrap();
            db.write(batch).unwrap();
            map.settle();
        }

        let reopened = VersionMap::new(db.clone(), VersionNamespaces::CONFLICT_ZONES, 4);
        assert_eq!(reopened.get(&prefixed(0x01, 0x01)).unwrap(), None, "a pruned key resolves to nothing");
        assert_eq!(reopened.get(&prefixed(0x02, 0x01)).unwrap(), Some(1), "a survivor still resolves");
        assert_eq!(register(&db, &reopened, &prefixed(0x03, 0x01)), 3, "the next id is one past the largest surviving marker");
    }

    /// A cleared cache holds nothing and a later read is still answered from
    /// the database.
    #[test]
    fn clear_entry_cache_drops_cached_entries() {
        let (_lt, db) = create_temp_db!(ConnBuilder::default().with_files_limit(10));
        let map = VersionMap::new(db.clone(), VersionNamespaces::CONFLICT_ZONES, 4);
        let keys = [key(0x11), key(0x21)];
        for k in &keys {
            register(&db, &map, k);
            assert!(map.is_cached(k), "a registration fills the cache");
        }

        map.clear_entry_cache();
        assert!(keys.iter().all(|k| !map.is_cached(k)), "a cleared cache holds nothing");
        assert!(map.get(&keys[0]).unwrap().is_some(), "a read after the clear is answered by the database");
        assert!(map.is_cached(&keys[0]), "the answering read refills the cache");
    }
}
