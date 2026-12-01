//! Byte-keyed storage layout of the UMC tree: zerocopy key structs shared by the
//! memory and database levels, so cache ordering equals DB ordering.
//!
//! All multi-byte fields are big-endian, so bytewise order equals numeric order.
//! Versions are stored reversed (`u64::MAX - version`), so a forward scan at one
//! coordinate or k-partition yields its records newest first; the record index
//! ([`RecordIndexKey`]) alone stores its version ascending. `k` is `KType` (`u16`,
//! two bytes). Namespace prefix bytes come from the `DatabaseStorePrefixes` registry.

use zerocopy::byteorder::big_endian::{U16, U64};
use zerocopy::{FromBytes, Immutable, IntoBytes, KnownLayout, Unaligned};

use kaspa_consensus_core::KType;

/// Reversed version index: `u64::MAX - version` in big-endian.
///
/// The latest version sorts first under forward byte iteration, so seeking a
/// coordinate prefix and stepping forward walks its records newest first.
#[derive(FromBytes, IntoBytes, KnownLayout, Immutable, Unaligned, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
#[repr(transparent)]
pub struct RevVersion(U64);

impl RevVersion {
    /// Encode `version` in reversed ordering.
    #[inline]
    pub const fn new(version: u64) -> Self {
        Self(U64::new(u64::MAX - version))
    }

    /// Decode the logical (ascending) version.
    #[inline]
    pub const fn version(&self) -> u64 {
        u64::MAX - self.0.get()
    }
}

/// Node record key: `prefix(1) | k(2 BE) | h(2 BE) | j(8 BE) | rev_version(8 BE)` = 21 bytes.
///
/// All versions of one coordinate sort adjacently, newest first; coordinates sort
/// by k, then level, then position. A range scan from [`NodeKey::seek_latest`] yields
/// the coordinate's records newest first and stops at the first key outside the
/// [`NodeKey::COORDINATE_PREFIX_LEN`] prefix.
#[derive(FromBytes, IntoBytes, KnownLayout, Immutable, Unaligned, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
#[repr(C)]
pub struct NodeKey {
    /// Namespace prefix byte.
    prefix: u8,
    /// K-partition of the tree.
    k: U16,
    /// Level above the leaves.
    h: U16,
    /// Position within the level.
    j: U64,
    /// Reversed version of the record.
    rev_version: RevVersion,
}

impl NodeKey {
    /// Length of the coordinate identity `prefix | k | h | j`; keys sharing these
    /// bytes belong to the same coordinate.
    pub const COORDINATE_PREFIX_LEN: usize = 13;

    /// Exact key of the record at `(k, h, j, version)`.
    #[inline]
    pub const fn new(prefix: u8, k: KType, h: u16, j: u64, version: u64) -> Self {
        Self { prefix, k: U16::new(k), h: U16::new(h), j: U64::new(j), rev_version: RevVersion::new(version) }
    }

    /// Smallest key of coordinate `(k, h, j)`; a range scan from here yields its records newest first.
    #[inline]
    pub const fn seek_latest(prefix: u8, k: KType, h: u16, j: u64) -> Self {
        Self { prefix, k: U16::new(k), h: U16::new(h), j: U64::new(j), rev_version: RevVersion::new(u64::MAX) }
    }

    /// Logical (ascending) version encoded in the key.
    #[inline]
    pub const fn version(&self) -> u64 {
        self.rev_version.version()
    }
}

impl AsRef<[u8]> for NodeKey {
    fn as_ref(&self) -> &[u8] {
        self.as_bytes()
    }
}

/// Version-metadata key: `prefix(1) | k(2 BE) | rev_version(8 BE)` = 11 bytes.
///
/// Newest-first per k; the first key of the `prefix | k` range names the most
/// recently published version of that k.
#[derive(FromBytes, IntoBytes, KnownLayout, Immutable, Unaligned, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
#[repr(C)]
pub struct VersionKey {
    /// Namespace prefix byte.
    prefix: u8,
    /// K-partition of the metadata entry.
    k: U16,
    /// Reversed published version.
    rev_version: RevVersion,
}

impl VersionKey {
    /// Length of the k-partition identity `prefix | k`; keys sharing these bytes
    /// belong to the same k.
    pub const K_PREFIX_LEN: usize = 3;

    /// Exact key of `version`'s metadata within `k`.
    #[inline]
    pub const fn new(prefix: u8, k: KType, version: u64) -> Self {
        Self { prefix, k: U16::new(k), rev_version: RevVersion::new(version) }
    }

    /// Smallest key of partition `k`; a range scan from here yields its versions newest first.
    #[inline]
    pub const fn seek_latest(prefix: u8, k: KType) -> Self {
        Self { prefix, k: U16::new(k), rev_version: RevVersion::new(u64::MAX) }
    }

    /// Logical (ascending) version encoded in the key.
    #[inline]
    pub const fn version(&self) -> u64 {
        self.rev_version.version()
    }
}

impl AsRef<[u8]> for VersionKey {
    fn as_ref(&self) -> &[u8] {
        self.as_bytes()
    }
}

/// Record-index key: `prefix(1) | version(8 BE) | k(2 BE) | h(2 BE) | j(8 BE)` = 21 bytes.
///
/// Version-major locator of one published record, written by publication beside
/// the record it names. Unlike the record keys, the version is stored ascending:
/// the index is only ever read by exact version prefix, never scanned
/// newest-first, and an ascending version makes one version's range exact.
#[derive(FromBytes, IntoBytes, KnownLayout, Immutable, Unaligned, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
#[repr(C)]
pub struct RecordIndexKey {
    /// Namespace prefix byte.
    prefix: u8,
    /// Ascending version of the published record.
    version: U64,
    /// K-partition of the tree.
    k: U16,
    /// Level above the leaves.
    h: U16,
    /// Position within the level.
    j: U64,
}

impl RecordIndexKey {
    /// Length of the version identity `prefix | version`; keys sharing these
    /// bytes belong to the same published version.
    pub const VERSION_PREFIX_LEN: usize = 9;

    /// Exact key naming the record `(k, h, j)` of `version`.
    #[inline]
    pub const fn new(prefix: u8, version: u64, k: KType, h: u16, j: u64) -> Self {
        Self { prefix, version: U64::new(version), k: U16::new(k), h: U16::new(h), j: U64::new(j) }
    }

    /// Smallest key of `version`; a forward scan from here stops at the first
    /// key outside the [`RecordIndexKey::VERSION_PREFIX_LEN`] prefix.
    #[inline]
    pub const fn seek_version(prefix: u8, version: u64) -> Self {
        Self { prefix, version: U64::new(version), k: U16::new(0), h: U16::new(0), j: U64::new(0) }
    }

    /// K-partition of the indexed record.
    #[inline]
    pub const fn k(&self) -> KType {
        self.k.get()
    }

    /// Level above the leaves of the indexed record.
    #[inline]
    pub const fn h(&self) -> u16 {
        self.h.get()
    }

    /// Position within the level of the indexed record.
    #[inline]
    pub const fn j(&self) -> u64 {
        self.j.get()
    }
}

impl AsRef<[u8]> for RecordIndexKey {
    fn as_ref(&self) -> &[u8] {
        self.as_bytes()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 21-byte layout: prefix, k, h, j, reversed version; newest-first and coordinate-major ordering.
    #[test]
    fn node_key_layout() {
        let key = NodeKey::new(82, 3, 4, 7, 1000);
        let bytes = key.as_bytes();
        assert_eq!(bytes.len(), 21);
        assert_eq!(bytes[0], 82);
        assert_eq!(&bytes[1..3], &3u16.to_be_bytes());
        assert_eq!(&bytes[3..5], &4u16.to_be_bytes());
        assert_eq!(&bytes[5..13], &7u64.to_be_bytes());
        assert_eq!(&bytes[13..21], &(u64::MAX - 1000).to_be_bytes());

        // Later versions sort first at the same coordinate.
        assert!(NodeKey::new(82, 3, 4, 7, 1001) < NodeKey::new(82, 3, 4, 7, 1000));
        // Coordinates sort by k, then level, then position.
        assert!(NodeKey::new(82, 3, 4, 7, 0) < NodeKey::new(82, 4, 1, 0, 0));
        assert!(NodeKey::new(82, 3, 4, 7, 0) < NodeKey::new(82, 3, 5, 1, 0));
        assert!(NodeKey::new(82, 3, 4, 7, 0) < NodeKey::new(82, 3, 4, 8, 0));
        // Seek lands at the newest possible version of the coordinate.
        assert!(NodeKey::seek_latest(82, 3, 4, 7) <= NodeKey::new(82, 3, 4, 7, u64::MAX));
        // The first 13 bytes identify the coordinate across versions.
        let a = NodeKey::new(82, 3, 4, 7, 1);
        let b = NodeKey::new(82, 3, 4, 7, 9);
        assert_eq!(&a.as_bytes()[..NodeKey::COORDINATE_PREFIX_LEN], &b.as_bytes()[..NodeKey::COORDINATE_PREFIX_LEN]);
        let c = NodeKey::new(82, 3, 4, 8, 1);
        assert_ne!(&a.as_bytes()[..NodeKey::COORDINATE_PREFIX_LEN], &c.as_bytes()[..NodeKey::COORDINATE_PREFIX_LEN]);
    }

    /// 11-byte layout: prefix, k, reversed version; newest-first per k, k-major across partitions.
    #[test]
    fn version_key_layout() {
        let key = VersionKey::new(83, 5, 42);
        let bytes = key.as_bytes();
        assert_eq!(bytes.len(), 11);
        assert_eq!(bytes[0], 83);
        assert_eq!(&bytes[1..3], &5u16.to_be_bytes());
        assert_eq!(&bytes[3..11], &(u64::MAX - 42).to_be_bytes());

        // Later versions sort first within one k.
        assert!(VersionKey::new(83, 5, 43) < VersionKey::new(83, 5, 42));
        // Partitions sort by k.
        assert!(VersionKey::new(83, 5, 0) < VersionKey::new(83, 6, 0));
        // The first 3 bytes identify the k partition across versions.
        let a = VersionKey::new(83, 5, 1);
        let b = VersionKey::new(83, 5, 9);
        assert_eq!(&a.as_bytes()[..VersionKey::K_PREFIX_LEN], &b.as_bytes()[..VersionKey::K_PREFIX_LEN]);
    }

    /// 21-byte layout: prefix, ascending version, k, h, j; version-major ordering
    /// with one version's records ascending by k, then level, then position.
    #[test]
    fn record_index_key_layout() {
        let key = RecordIndexKey::new(84, 1000, 3, 4, 7);
        let bytes = key.as_bytes();
        assert_eq!(bytes.len(), 21);
        assert_eq!(bytes[0], 84);
        assert_eq!(&bytes[1..9], &1000u64.to_be_bytes(), "the version is stored ascending");
        assert_eq!(&bytes[9..11], &3u16.to_be_bytes());
        assert_eq!(&bytes[11..13], &4u16.to_be_bytes());
        assert_eq!(&bytes[13..21], &7u64.to_be_bytes());
        // The k/h/j suffix carries the same coordinate suffix as the node-record key.
        let node = NodeKey::new(82, 3, 4, 7, 1000);
        assert_eq!(&bytes[9..21], &node.as_bytes()[1..13]);

        // The version is the major component: all keys of one version sort
        // between the keys of the neighboring versions.
        assert!(RecordIndexKey::new(84, 5, u16::MAX, u16::MAX, u64::MAX) < RecordIndexKey::new(84, 6, 0, 0, 0));
        assert!(RecordIndexKey::new(84, 6, u16::MAX, u16::MAX, u64::MAX) < RecordIndexKey::new(84, 7, 0, 0, 0));
        // Within one version, keys sort by k, then level, then position.
        assert!(RecordIndexKey::new(84, 1000, 3, 4, 7) < RecordIndexKey::new(84, 1000, 4, 1, 0));
        assert!(RecordIndexKey::new(84, 1000, 3, 4, 7) < RecordIndexKey::new(84, 1000, 3, 5, 1));
        assert!(RecordIndexKey::new(84, 1000, 3, 4, 7) < RecordIndexKey::new(84, 1000, 3, 4, 8));
        // Seek lands at or before every key of the version.
        let seek = RecordIndexKey::seek_version(84, 1000);
        assert!(seek <= RecordIndexKey::new(84, 1000, 0, 0, 0));
        assert!(seek <= RecordIndexKey::new(84, 1000, u16::MAX, u16::MAX, u64::MAX));
        // The first 9 bytes identify the version across its records.
        let a = RecordIndexKey::new(84, 1000, 1, 2, 3);
        let b = RecordIndexKey::new(84, 1000, 4, 5, 6);
        assert_eq!(&a.as_bytes()[..RecordIndexKey::VERSION_PREFIX_LEN], &b.as_bytes()[..RecordIndexKey::VERSION_PREFIX_LEN]);
        assert_eq!(&seek.as_bytes()[..RecordIndexKey::VERSION_PREFIX_LEN], &a.as_bytes()[..RecordIndexKey::VERSION_PREFIX_LEN]);
        let c = RecordIndexKey::new(84, 1001, 1, 2, 3);
        assert_ne!(&a.as_bytes()[..RecordIndexKey::VERSION_PREFIX_LEN], &c.as_bytes()[..RecordIndexKey::VERSION_PREFIX_LEN]);
    }
}
