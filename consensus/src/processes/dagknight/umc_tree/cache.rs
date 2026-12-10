//! The bounded cache the UMC tree facade keeps in front of the database.

use std::collections::BTreeMap;

/// A map keyed by the exact storage key with a bounded number of entries.
///
/// Keys must sort by version first, as the node-record and metadata keys do, so
/// the first entry is always the coldest: past capacity the lowest versions
/// leave, whatever k or coordinate they belong to, and an entry older than
/// everything retained is not kept at all.
pub(crate) struct BoundedCache<K: Ord + Copy, V> {
    /// Retained entries in storage-key order.
    entries: BTreeMap<K, V>,
    /// Maximum number of retained entries.
    capacity: usize,
}

impl<K: Ord + Copy, V> BoundedCache<K, V> {
    /// Cache holding at most `capacity` entries; asserts `capacity > 0`.
    pub(crate) fn new(capacity: usize) -> Self {
        assert!(capacity > 0);
        Self { entries: BTreeMap::new(), capacity }
    }

    /// Number of retained entries.
    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.entries.len()
    }

    /// Entry at the exact `key`, or `None` on a miss.
    pub(crate) fn get(&self, key: &K) -> Option<&V> {
        self.entries.get(key)
    }

    /// Insert the entry, then drop the coldest ones while past capacity.
    pub(crate) fn insert(&mut self, key: K, value: V) {
        self.entries.insert(key, value);
        while self.entries.len() > self.capacity {
            self.entries.pop_first();
        }
    }

    /// Drop every entry whose key satisfies `is_dead`, returning the count.
    #[cfg(test)]
    pub(crate) fn remove_versions(&mut self, is_dead: impl Fn(&K) -> bool) -> usize {
        let dead: Vec<K> = self.entries.iter().filter(|(key, _)| is_dead(key)).map(|(key, _)| *key).collect();
        let count = dead.len();
        for key in dead {
            self.entries.remove(&key);
        }
        count
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use kaspa_database::registry::DatabaseStorePrefixes;

    use super::super::keys::NodeKey;

    /// Versions a cache holds entries for, lowest first.
    fn retained<V>(cache: &BoundedCache<NodeKey, V>) -> Vec<u64> {
        cache.entries.keys().map(|key| key.version()).collect()
    }

    /// Capacity drops the lowest version first, whatever k or coordinate it
    /// belongs to.
    #[test]
    fn capacity_drops_the_lowest_version_first() {
        let prefix: u8 = DatabaseStorePrefixes::DagKnightUmcNodes.into();
        let mut cache = BoundedCache::<NodeKey, u64>::new(3);
        for version in 0..3u64 {
            cache.insert(NodeKey::new(prefix, version, 0, 0, version), version);
        }
        assert_eq!(cache.len(), 3);
        // Version 3 drops version 0, the lowest.
        cache.insert(NodeKey::new(prefix, 3, 0, 0, 0), 3);
        assert_eq!(cache.len(), 3);
        assert_eq!(cache.get(&NodeKey::new(prefix, 0, 0, 0, 0)), None, "the lowest version left");
        // A k 1 record of version 4 drops version 1, the next lowest, not a k 0 record.
        cache.insert(NodeKey::new(prefix, 4, 1, 0, 0), 4);
        assert_eq!(cache.len(), 3);
        assert_eq!(retained(&cache), vec![2, 3, 4]);
        assert_eq!(cache.get(&NodeKey::new(prefix, 4, 1, 0, 0)), Some(&4), "the k 1 record is retained");
    }

    /// An entry older than everything retained is dropped at once: the cache
    /// keeps the newest versions it can hold.
    #[test]
    fn insert_below_the_retained_versions_is_dropped() {
        let prefix: u8 = DatabaseStorePrefixes::DagKnightUmcNodes.into();
        let mut cache = BoundedCache::<NodeKey, u64>::new(2);
        cache.insert(NodeKey::new(prefix, 5, 0, 0, 0), 5);
        cache.insert(NodeKey::new(prefix, 7, 0, 0, 0), 7);
        cache.insert(NodeKey::new(prefix, 3, 0, 0, 0), 3);
        assert_eq!(cache.len(), 2);
        assert_eq!(cache.get(&NodeKey::new(prefix, 3, 0, 0, 0)), None);
        assert_eq!(retained(&cache), vec![5, 7]);
    }

    /// `remove_versions` drops exactly the entries whose version satisfies the
    /// predicate and reports their count.
    #[test]
    fn remove_versions_removes_exactly_the_dead() {
        let prefix: u8 = DatabaseStorePrefixes::DagKnightUmcNodes.into();
        let mut cache = BoundedCache::<NodeKey, u64>::new(100);
        for version in 1..=5u64 {
            cache.insert(NodeKey::new(prefix, version, version as u16, 0, version), version);
        }
        assert_eq!(cache.remove_versions(|key| key.version() < 3), 2);
        assert_eq!(cache.len(), 3);
        assert_eq!(retained(&cache), vec![3, 4, 5]);
        assert_eq!(cache.remove_versions(|_| true), 3);
        assert_eq!(cache.len(), 0);
    }
}
