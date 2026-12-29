//! Byte-keyed storage layout of the UMC tree: zerocopy key structs shared by the
//! memory and database levels, so cache order equals DB order.
//!
//! All multi-byte fields are big-endian, so bytewise order equals numeric order.
//! Keys are version-major: the records of one version are one key range, and a
//! map keyed by them keeps the lowest versions first. `k` is `KType` (`u16`, two
//! bytes). Namespace prefix bytes come from the `DatabaseStorePrefixes` registry.

use zerocopy::byteorder::big_endian::{U16, U64};
use zerocopy::{FromBytes, Immutable, IntoBytes, KnownLayout, Unaligned};

use kaspa_consensus_core::KType;

/// Node record key: `prefix(1) | version(8 BE) | k(2 BE) | h(2 BE) | j(8 BE)` = 21 bytes.
///
/// Version-major: the records of version `v` are exactly the keys from
/// `NodeKey::new(prefix, v, 0, 0, 0)` up to `NodeKey::new(prefix, v + 1, 0, 0, 0)`,
/// so a version's records leave as one range delete. Within a version, records
/// sort by k, then level, then position.
#[derive(FromBytes, IntoBytes, KnownLayout, Immutable, Unaligned, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
#[repr(C)]
pub struct NodeKey {
    /// Namespace prefix byte.
    prefix: u8,
    /// Version whose publish wrote the record.
    version: U64,
    /// K-partition of the tree.
    k: U16,
    /// Level above the leaves.
    h: U16,
    /// Position within the level.
    j: U64,
}

impl NodeKey {
    /// Exact key of the record `(k, h, j)` of `version`.
    #[inline]
    pub const fn new(prefix: u8, version: u64, k: KType, h: u16, j: u64) -> Self {
        Self { prefix, version: U64::new(version), k: U16::new(k), h: U16::new(h), j: U64::new(j) }
    }

    /// Logical version encoded in the key.
    #[inline]
    pub const fn version(&self) -> u64 {
        self.version.get()
    }
}

impl AsRef<[u8]> for NodeKey {
    fn as_ref(&self) -> &[u8] {
        self.as_bytes()
    }
}

/// Version-metadata key: `prefix(1) | version(8 BE) | k(2 BE)` = 11 bytes.
#[derive(FromBytes, IntoBytes, KnownLayout, Immutable, Unaligned, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
#[repr(C)]
pub struct VersionKey {
    /// Namespace prefix byte.
    prefix: u8,
    /// Version the metadata belongs to.
    version: U64,
    /// K-partition of the published state.
    k: U16,
}

impl VersionKey {
    /// Exact key of `version`'s metadata.
    #[inline]
    pub const fn new(prefix: u8, version: u64, k: KType) -> Self {
        Self { prefix, version: U64::new(version), k: U16::new(k) }
    }

    /// Logical version encoded in the key.
    #[inline]
    pub const fn version(&self) -> u64 {
        self.version.get()
    }
}

impl AsRef<[u8]> for VersionKey {
    fn as_ref(&self) -> &[u8] {
        self.as_bytes()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 21-byte layout: prefix, version, k, h, j. The version is the major
    /// component, so a version's records are one range.
    #[test]
    fn node_key_layout() {
        let key = NodeKey::new(82, 1000, 3, 4, 7);
        let bytes = key.as_bytes();
        assert_eq!(bytes.len(), 21);
        assert_eq!(bytes[0], 82);
        assert_eq!(&bytes[1..9], &1000u64.to_be_bytes());
        assert_eq!(&bytes[9..11], &3u16.to_be_bytes());
        assert_eq!(&bytes[11..13], &4u16.to_be_bytes());
        assert_eq!(&bytes[13..21], &7u64.to_be_bytes());
        assert_eq!(key.version(), 1000);

        // Every record of a version sorts below every record of the next one,
        // whatever their coordinates.
        assert!(NodeKey::new(82, 1000, u16::MAX, u16::MAX, u64::MAX) < NodeKey::new(82, 1001, 0, 0, 0));
        // Within one version, records sort by k, then level, then position.
        assert!(NodeKey::new(82, 1000, 3, 4, 7) < NodeKey::new(82, 1000, 4, 1, 0));
        assert!(NodeKey::new(82, 1000, 3, 4, 7) < NodeKey::new(82, 1000, 3, 5, 1));
        assert!(NodeKey::new(82, 1000, 3, 4, 7) < NodeKey::new(82, 1000, 3, 4, 8));
        // The zero coordinate is a version's first key: the range from it to the
        // next version's first key holds exactly that version's records.
        let first = NodeKey::new(82, 1000, 0, 0, 0);
        let end = NodeKey::new(82, 1001, 0, 0, 0);
        assert!(first <= NodeKey::new(82, 1000, u16::MAX, u16::MAX, u64::MAX));
        assert!(NodeKey::new(82, 1000, u16::MAX, u16::MAX, u64::MAX) < end);
        assert!(NodeKey::new(82, 999, u16::MAX, u16::MAX, u64::MAX) < first);
    }

    /// 11-byte layout: prefix, version, k; versions sort before partitions.
    #[test]
    fn version_key_layout() {
        let key = VersionKey::new(83, 5, 42);
        let bytes = key.as_bytes();
        assert_eq!(bytes.len(), 11);
        assert_eq!(bytes[0], 83);
        assert_eq!(&bytes[1..9], &5u64.to_be_bytes());
        assert_eq!(&bytes[9..11], &42u16.to_be_bytes());
        assert_eq!(key.version(), 5);

        assert!(VersionKey::new(83, 5, u16::MAX) < VersionKey::new(83, 6, 0));
        assert!(VersionKey::new(83, 5, 1) < VersionKey::new(83, 5, 9));
    }
}
