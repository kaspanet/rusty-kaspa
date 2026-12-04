//! Insert-once map from a key to the `u64` version registered under it, with
//! the id counter that hands those versions out.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use rocksdb::WriteBatch;

use crate::prelude::{BatchDbWriter, Cache, CachePolicy, DB, DbKey, DbWriter, StoreError, StoreResult};

/// Database namespaces of a version map: the entries and the id markers.
#[derive(Clone, Copy, Debug)]
pub struct VersionNamespaces {
    /// Key prefix byte of the entries' namespace: `prefix | key` to the version.
    pub entries: u8,
    /// Key prefix byte of the id-marker namespace: `prefix | id (u64 BE)`, one
    /// empty-valued marker per reserved id.
    pub counter: u8,
}

/// Value of the counter image before the first reservation reads the database.
const UNLOADED: u64 = u64::MAX;

/// Insert-once map from a key to the `u64` version registered under it: one
/// entry per key, `prefix | key` to the version as eight big-endian bytes.
///
/// The map owns the id space: a reservation hands out the next id from an
/// in-memory image over the durable id markers (`counter | id`, one empty-valued
/// marker per reserved id) and the insert carrying the id puts its marker into
/// the caller's batch, so a registration commits atomically with the records of
/// the version it names, and is taken into the cache only once that batch
/// committed. Markers are additive (no commit order can remove or lower
/// another batch's marker), so concurrent writers over one database never
/// regress each other's catch-up. An entry never changes afterwards, so a
/// cached entry always equals the stored one, and a version read from the
/// database enters the cache as well. A clone is the same storage as its
/// original: one entries namespace, one cache and one id image.
///
/// Keys that are equal must have equal bytes: the cache identifies a key by
/// `Hash` and `Eq`, the database by its bytes.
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
}

impl<K> VersionMap<K>
where
    K: Clone + std::hash::Hash + Eq + Send + Sync + AsRef<[u8]>,
{
    /// Map over `db` under `namespaces`, caching at most `cache_capacity` entries.
    pub fn new(db: Arc<DB>, namespaces: VersionNamespaces, cache_capacity: usize) -> Self {
        Self { db, namespaces, cache: Cache::new(CachePolicy::Count(cache_capacity)), counter: Arc::new(AtomicU64::new(UNLOADED)) }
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

    /// Put the registration of `key` at `version` into `writer`. Nothing is
    /// visible until those writes commit. The entry is written as given: the
    /// caller rejects a key that is already registered before calling this,
    /// because an overwritten entry would leave every cache still holding the
    /// old version.
    pub fn put(&self, writer: &mut impl DbWriter, key: &K, version: u64) -> StoreResult<()> {
        writer.put(DbKey::new(&[self.namespaces.entries], key.as_ref()), version.to_be_bytes()).map_err(StoreError::DbError)
    }

    /// Take the registration of `key` at `version` into the cache. Call it only
    /// after the batch that put the entry committed: a cached registration that
    /// was never committed would resolve a version that does not exist.
    pub fn write_through(&self, key: &K, version: u64) {
        self.cache.insert(key.clone(), version);
    }

    /// Put the registration of `key` at the caller-supplied `version` and its
    /// id marker into `writer`. Nothing is visible until that batch commits,
    /// and the entry cache is not touched here. The marker rides the same
    /// batch as the entry, so a crash cannot strand an entry without its
    /// marker, and markers being additive, no commit order regresses the
    /// markers a later map instance catches up from.
    pub fn register_into(&self, writer: &mut impl DbWriter, key: &K, version: u64) -> StoreResult<()> {
        self.put(writer, key, version)?;
        self.put_marker(writer, version)?;
        Ok(())
    }

    /// Reserve the next id for `key` in a batch of its own, commit it, and
    /// take the entry into the cache.
    pub fn register(&self, key: &K) -> StoreResult<u64> {
        let version = self.reserve()?;
        let mut batch = WriteBatch::default();
        self.register_into(&mut BatchDbWriter::new(&mut batch), key, version)?;
        self.db.write(batch).map_err(StoreError::DbError)?;
        self.write_through(key, version);
        Ok(version)
    }

    /// Reserve the next id and put its marker into `writer`, without an entry:
    /// the caller publishes an unanchored state at the returned id.
    pub fn allocate_into(&self, writer: &mut impl DbWriter) -> StoreResult<u64> {
        let id = self.reserve()?;
        self.put_marker(writer, id)?;
        Ok(id)
    }

    /// Reserve the next id and commit its marker in a batch of its own,
    /// without an entry; returns the id.
    pub fn allocate(&self) -> StoreResult<u64> {
        let mut batch = WriteBatch::default();
        let id = self.allocate_into(&mut BatchDbWriter::new(&mut batch))?;
        self.db.write(batch).map_err(StoreError::DbError)?;
        Ok(id)
    }

    /// Delete every entry whose key starts with `key_prefix`, and the id marker
    /// of each version it held, from `writer`; returns the removed raw entry
    /// keys (namespace byte stripped) and their versions. Nothing becomes
    /// visible until the caller's batch commits; the entry cache is not
    /// touched here.
    pub fn prune_prefix_into(&self, writer: &mut impl DbWriter, key_prefix: &[u8]) -> StoreResult<Vec<(Vec<u8>, u64)>> {
        let mut seek = Vec::with_capacity(1 + key_prefix.len());
        seek.push(self.namespaces.entries);
        seek.extend_from_slice(key_prefix);
        let mut pruned = Vec::new();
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
            pruned.push((key_bytes[1..].to_vec(), version));
            iter.next();
        }
        iter.status().map_err(StoreError::DbError)?;
        drop(iter);
        Ok(pruned)
    }

    /// Drop every cached entry. Call it only after the batch that deleted the
    /// entries committed: a cache cleared before the commit can be refilled
    /// with rows the database still serves.
    pub fn clear_entry_cache(&self) {
        self.cache.remove_all();
    }

    /// Reserve the next id: install the image from the durable markers on
    /// first use (the largest marked id plus one; an empty namespace counts
    /// from zero) and hand ids out one at a time from the shared in-memory
    /// image. A reserved id whose insert never commits has neither marker nor
    /// entry, so its later re-issue is safe; uniqueness comes from the atomic
    /// increment alone.
    pub fn reserve(&self) -> StoreResult<u64> {
        if self.counter.load(Ordering::Relaxed) == UNLOADED {
            let next = self.last_marked_id()?.map_or(0, |id| id + 1);
            debug_assert!(next != UNLOADED, "the id space is exhausted");
            let _ = self.counter.compare_exchange(UNLOADED, next, Ordering::Acquire, Ordering::Relaxed);
        }
        Ok(self.counter.fetch_add(1, Ordering::Relaxed))
    }

    /// Put the id marker `counter | version` with an empty value into `writer`.
    fn put_marker(&self, writer: &mut impl DbWriter, version: u64) -> StoreResult<()> {
        writer.put(self.marker_key(version), [0u8; 0]).map_err(StoreError::DbError)
    }

    /// Delete the id marker of `version` into `writer`, for ids whose states a
    /// reclaim removed; an already-absent marker is a no-op.
    pub fn delete_marker_into(&self, writer: &mut impl DbWriter, version: u64) -> StoreResult<()> {
        writer.delete(self.marker_key(version)).map_err(StoreError::DbError)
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

    /// Namespaces of the map under test, mirroring the production pair.
    fn namespaces() -> VersionNamespaces {
        VersionNamespaces {
            entries: DatabaseStorePrefixes::DagKnightConflictZoneVersions.into(),
            counter: DatabaseStorePrefixes::DagKnightConflictZoneCounter.into(),
        }
    }

    /// Eight-byte key of `n`.
    fn key(n: u8) -> Key {
        (n as u64).to_be_bytes()
    }

    /// Register `key` at `version` through `map` in a batch of its own.
    fn commit(db: &DB, map: &VersionMap<Key>, key: &Key, version: u64) {
        let mut batch = WriteBatch::default();
        map.put(&mut BatchDbWriter::new(&mut batch), key, version).unwrap();
        db.write(batch).unwrap();
    }

    /// An entry is `prefix | key` to the version as eight big-endian bytes; a
    /// map opened later over the same database, with or without a cache, reads
    /// it, and an unknown key reads as absent.
    #[test]
    fn put_layout_and_restart() {
        let (_lt, db) = create_temp_db!(ConnBuilder::default().with_files_limit(10));
        let namespaces = namespaces();
        let map = VersionMap::new(db.clone(), namespaces, 4);
        let version = 0x0102_0304_0506_0708;
        commit(&db, &map, &key(1), version);

        let mut raw = vec![namespaces.entries];
        raw.extend_from_slice(&key(1));
        assert_eq!(db.get(raw).unwrap().unwrap(), version.to_be_bytes());
        assert_eq!(map.get(&key(1)).unwrap(), Some(version));
        assert_eq!(map.get(&key(2)).unwrap(), None);
        assert_eq!(VersionMap::<Key>::new(db, namespaces, 0).get(&key(1)).unwrap(), Some(version));
    }

    /// A stored value that is not eight bytes is a data inconsistency, never a missing key.
    #[test]
    fn malformed_value_reads_error() {
        let (_lt, db) = create_temp_db!(ConnBuilder::default().with_files_limit(10));
        let namespaces = namespaces();
        let map = VersionMap::new(db.clone(), namespaces, 4);
        commit(&db, &map, &key(1), 1);
        db.put(DbKey::new(&[namespaces.entries], key(1)), [0u8; 7].as_slice()).unwrap();

        let error = map.get(&key(1)).unwrap_err();
        assert!(matches!(error, StoreError::DataInconsistency(ref message) if message.contains("8 big-endian bytes")));
    }

    /// The cache never exceeds its capacity. An entry it dropped is served by
    /// the database and re-enters the cache, and so does an entry read after
    /// the cache is emptied.
    #[test]
    fn cache_then_db_fallback_with_refill() {
        let (_lt, db) = create_temp_db!(ConnBuilder::default().with_files_limit(10));
        let namespaces = namespaces();
        let map = VersionMap::new(db.clone(), namespaces, 2);
        let keys = [key(1), key(2), key(3)];
        for k in &keys {
            commit(&db, &map, k, 7);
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

    /// Raw id-marker key `counter | id (u64 BE)` of a reservation.
    fn marker(namespaces: VersionNamespaces, id: u64) -> Vec<u8> {
        let mut raw = vec![namespaces.counter];
        raw.extend_from_slice(&id.to_be_bytes());
        raw
    }

    /// `register` writes the entry and its id marker as one committed batch:
    /// raw `entries | key` bytes hold the id, the marker key of the id exists
    /// with an empty value, and the entry enters the cache only after the
    /// commit.
    #[test]
    fn register_puts_entry_and_marker() {
        let (_lt, db) = create_temp_db!(ConnBuilder::default().with_files_limit(10));
        let namespaces = namespaces();
        let map = VersionMap::new(db.clone(), namespaces, 4);
        assert!(!map.is_cached(&key(1)), "nothing is cached before any registration");

        assert_eq!(map.register(&key(1)).unwrap(), 0);
        let mut raw = vec![namespaces.entries];
        raw.extend_from_slice(&key(1));
        assert_eq!(db.get(raw).unwrap().unwrap(), 0u64.to_be_bytes());
        assert!(db.get(marker(namespaces, 0)).unwrap().is_some_and(|value| value.is_empty()), "the id marker exists");
        assert!(map.is_cached(&key(1)), "the standalone register fills the cache after the commit");
        assert_eq!(map.get(&key(1)).unwrap(), Some(0));

        assert_eq!(map.register(&key(2)).unwrap(), 1);
        assert!(db.get(marker(namespaces, 1)).unwrap().is_some(), "the second id is marked too");
    }

    /// `register_into` rides the caller's batch for a given version: the entry
    /// and its marker become durable with that batch's commit and nothing is
    /// cached by the map.
    #[test]
    fn register_into_commits_with_callers_batch() {
        let (_lt, db) = create_temp_db!(ConnBuilder::default().with_files_limit(10));
        let namespaces = namespaces();
        let map = VersionMap::new(db.clone(), namespaces, 4);
        let mut batch = WriteBatch::default();
        map.register_into(&mut BatchDbWriter::new(&mut batch), &key(1), 0).unwrap();
        assert_eq!(map.get(&key(1)).unwrap(), None, "nothing is visible before the batch commits");
        assert_eq!(db.get(marker(namespaces, 0)).unwrap(), None);

        db.write(batch).unwrap();
        assert_eq!(map.get(&key(1)).unwrap(), Some(0), "a read serves the committed entry");
        assert!(db.get(marker(namespaces, 0)).unwrap().is_some(), "the marker committed with the batch");
    }

    /// Clones are one storage: interleaved registrations through an original
    /// and two clones hand out strictly increasing ids with no duplicates, and
    /// every handed-out id is marked.
    #[test]
    fn clones_share_the_counter() {
        let (_lt, db) = create_temp_db!(ConnBuilder::default().with_files_limit(10));
        let namespaces = namespaces();
        let map = VersionMap::new(db.clone(), namespaces, 4);
        let left = map.clone();
        let right = map.clone();
        // Macro arguments evaluate left to right, so the calls interleave as written.
        let ids = vec![
            map.register(&key(1)).unwrap(),
            left.register(&key(2)).unwrap(),
            right.register(&key(3)).unwrap(),
            left.register(&key(4)).unwrap(),
            map.register(&key(5)).unwrap(),
            right.register(&key(6)).unwrap(),
        ];
        assert_eq!(ids, vec![0, 1, 2, 3, 4, 5], "ids are strictly increasing with no duplicates");
        for &id in &ids {
            assert!(db.get(marker(namespaces, id)).unwrap().is_some(), "marker of id {id}");
        }
        assert_eq!(db.get([namespaces.counter]).unwrap(), None, "no singleton counter key exists");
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
        let namespaces = namespaces();
        {
            let map = VersionMap::new(db.clone(), namespaces, 4);
            assert_eq!(map.register(&key(1)).unwrap(), 0, "an empty marker namespace counts from zero");
            assert_eq!(map.register(&key(2)).unwrap(), 1);
        }
        let reopened = VersionMap::new(db, namespaces, 4);
        assert_eq!(reopened.register(&key(3)).unwrap(), 2, "a fresh map resumes from the largest marked id");
    }

    /// `allocate_into` reserves an id and marks it without writing an entry;
    /// the next registration hands out the following id.
    #[test]
    fn allocate_into_reserves_without_an_entry() {
        let (_lt, db) = create_temp_db!(ConnBuilder::default().with_files_limit(10));
        let namespaces = namespaces();
        let map = VersionMap::new(db.clone(), namespaces, 4);
        let mut batch = WriteBatch::default();
        assert_eq!(map.allocate_into(&mut BatchDbWriter::new(&mut batch)).unwrap(), 0);
        db.write(batch).unwrap();
        assert!(db.get(marker(namespaces, 0)).unwrap().is_some(), "the allocated id is marked");
        assert_eq!(map.get(&key(1)).unwrap(), None, "no entry was written");
        assert_eq!(map.register(&key(1)).unwrap(), 1, "the next registration continues past the allocation");
    }

    /// Raw entry key `entries | key` of a registration.
    fn entry(namespaces: VersionNamespaces, key: &Key) -> Vec<u8> {
        let mut raw = vec![namespaces.entries];
        raw.extend_from_slice(key);
        raw
    }

    /// Eight-byte key `hi << 56 | lo`: keys of different `hi` differ in their
    /// first byte, so a one-byte prefix selects a whole `hi` family.
    fn prefixed(hi: u8, lo: u8) -> Key {
        ((u64::from(hi) << 56) | u64::from(lo)).to_be_bytes()
    }

    /// A committed prune deletes the matching entries and their id markers and
    /// returns exactly those registrations, while every entry and marker
    /// outside the prefix survives.
    #[test]
    fn prune_prefix_into_deletes_entries_and_markers() {
        let (_lt, db) = create_temp_db!(ConnBuilder::default().with_files_limit(10));
        let namespaces = namespaces();
        let map = VersionMap::new(db.clone(), namespaces, 4);
        assert_eq!(map.register(&prefixed(0x01, 0x01)).unwrap(), 0);
        assert_eq!(map.register(&prefixed(0x01, 0x02)).unwrap(), 1);
        assert_eq!(map.register(&prefixed(0x02, 0x01)).unwrap(), 2);
        assert_eq!(map.register(&prefixed(0x02, 0x02)).unwrap(), 3);

        let mut batch = WriteBatch::default();
        let pruned = map.prune_prefix_into(&mut BatchDbWriter::new(&mut batch), &[0x01]).unwrap();
        db.write(batch).unwrap();

        assert_eq!(
            pruned,
            vec![(prefixed(0x01, 0x01).to_vec(), 0), (prefixed(0x01, 0x02).to_vec(), 1)],
            "the prune returns exactly the matching registrations"
        );
        for pruned_key in [&prefixed(0x01, 0x01), &prefixed(0x01, 0x02)] {
            assert_eq!(db.get(entry(namespaces, pruned_key)).unwrap(), None, "a pruned entry is gone");
        }
        for id in [0u64, 1] {
            assert_eq!(db.get(marker(namespaces, id)).unwrap(), None, "a pruned id marker is gone");
        }
        for survivor in [&prefixed(0x02, 0x01), &prefixed(0x02, 0x02)] {
            assert!(db.get(entry(namespaces, survivor)).unwrap().is_some(), "an entry outside the prefix survives");
        }
        for id in [2u64, 3] {
            assert!(db.get(marker(namespaces, id)).unwrap().is_some(), "a marker outside the prefix survives");
        }
    }

    /// A prefix no key starts with prunes nothing: the returned vec is empty
    /// and every entry and marker is still present after the commit.
    #[test]
    fn prune_prefix_into_empty_prefix_returns_nothing() {
        let (_lt, db) = create_temp_db!(ConnBuilder::default().with_files_limit(10));
        let namespaces = namespaces();
        let map = VersionMap::new(db.clone(), namespaces, 4);
        assert_eq!(map.register(&prefixed(0x01, 0x01)).unwrap(), 0);
        assert_eq!(map.register(&prefixed(0x02, 0x01)).unwrap(), 1);

        let mut batch = WriteBatch::default();
        let pruned = map.prune_prefix_into(&mut BatchDbWriter::new(&mut batch), &[0x07]).unwrap();
        db.write(batch).unwrap();

        assert!(pruned.is_empty(), "a prefix no key starts with removes nothing");
        for survivor in [&prefixed(0x01, 0x01), &prefixed(0x02, 0x01)] {
            assert!(db.get(entry(namespaces, survivor)).unwrap().is_some(), "every entry survives");
        }
        for id in [0u64, 1] {
            assert!(db.get(marker(namespaces, id)).unwrap().is_some(), "every marker survives");
        }
    }

    /// A committed prune survives a restart: a fresh map resolves a survivor,
    /// answers `None` for the pruned key, and resumes one past the largest
    /// surviving marker.
    #[test]
    fn prune_prefix_into_survives_restart() {
        let (_lt, db) = create_temp_db!(ConnBuilder::default().with_files_limit(10));
        let namespaces = namespaces();
        {
            let map = VersionMap::new(db.clone(), namespaces, 4);
            assert_eq!(map.register(&prefixed(0x01, 0x01)).unwrap(), 0);
            assert_eq!(map.register(&prefixed(0x02, 0x01)).unwrap(), 1);
            assert_eq!(map.register(&prefixed(0x02, 0x02)).unwrap(), 2);
            let mut batch = WriteBatch::default();
            map.prune_prefix_into(&mut BatchDbWriter::new(&mut batch), &[0x01]).unwrap();
            db.write(batch).unwrap();
        }

        let reopened = VersionMap::new(db, namespaces, 4);
        assert_eq!(reopened.get(&prefixed(0x01, 0x01)).unwrap(), None, "a pruned key resolves to nothing");
        assert_eq!(reopened.get(&prefixed(0x02, 0x01)).unwrap(), Some(1), "a survivor still resolves");
        assert_eq!(reopened.register(&prefixed(0x03, 0x01)).unwrap(), 3, "the next id is one past the largest surviving marker");
    }

    /// A cleared cache holds nothing and a later read is still answered from
    /// the database.
    #[test]
    fn clear_entry_cache_drops_cached_entries() {
        let (_lt, db) = create_temp_db!(ConnBuilder::default().with_files_limit(10));
        let namespaces = namespaces();
        let map = VersionMap::new(db.clone(), namespaces, 4);
        let keys = [key(0x11), key(0x21)];
        for k in &keys {
            map.register(k).unwrap();
            assert!(map.is_cached(k), "a registration fills the cache");
        }

        map.clear_entry_cache();
        assert!(keys.iter().all(|k| !map.is_cached(k)), "a cleared cache holds nothing");
        assert!(map.get(&keys[0]).unwrap().is_some(), "a read after the clear is answered by the database");
        assert!(map.is_cached(&keys[0]), "the answering read refills the cache");
    }
}
