//! Speculative vote states: what the last vote for a conflict-zone subgroup built,
//! so the next vote for that subgroup extends it instead of recomputing.
//!
//! Each zone subgroup has one row naming its latest run's head state, and every
//! speculative state has one existence key under its zone root. The row is
//! advisory: losing it only costs a rebuild. The existence keys are not: the
//! zone prune enumerates them, so a state that was superseded by a newer run
//! leaves with its zone like the current one does.

use std::sync::Arc;

use kaspa_consensus_core::KType;
use kaspa_database::prelude::{DB, DbKey, DbWriter, StoreError, StoreResult};
use kaspa_database::registry::DatabaseStorePrefixes;
use kaspa_hashes::Hash;
use zerocopy::byteorder::big_endian::{U16, U64};
use zerocopy::{FromBytes, Immutable, IntoBytes, KnownLayout, Unaligned};

use super::records::{Score, ScoreWire};
use crate::processes::dagknight::Arrival;

/// Identity of one conflict-zone subgroup: `root_hash | k (u16 BE) | nca_hash`, 66 bytes.
#[derive(FromBytes, IntoBytes, KnownLayout, Immutable, Unaligned, Clone, Copy, PartialEq, Eq, Debug)]
#[repr(C)]
pub struct SpeculativeKey {
    /// Zone root hash.
    root: Hash,
    /// K-partition, big-endian.
    k: U16,
    /// The subgroup's next chain ancestor above the zone root.
    nca: Hash,
}

impl SpeculativeKey {
    /// Key of the subgroup whose next chain ancestor above the zone `root` is `nca`.
    pub fn new(root: Hash, k: KType, nca: Hash) -> Self {
        Self { root, k: U16::new(k), nca }
    }
}

impl AsRef<[u8]> for SpeculativeKey {
    fn as_ref(&self) -> &[u8] {
        self.as_bytes()
    }
}

/// The state a subgroup's last vote published, and the arrival run that built it.
#[derive(Clone, Debug, PartialEq)]
pub struct SpeculativeEntry<S: Score> {
    /// Head of the run: the state the last vote published.
    pub id: u64,
    /// Selected parent the run builds on; another selected parent is another run.
    pub sp: Hash,
    /// The arrivals applied on top of the selected parent's committed state,
    /// in order. A later vote extends this run only if every one of these
    /// arrivals is among its own.
    pub events: Vec<Arrival<Hash, S>>,
}

/// Existence key of one speculative state: `prefix(1) | root_hash | k (u16 BE) | version (u64 BE)`,
/// 43 bytes. Root-major: a zone's speculative states are one prefix scan.
#[derive(FromBytes, IntoBytes, KnownLayout, Immutable, Unaligned, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
#[repr(C)]
struct SpeculativeIndexKey {
    /// Namespace prefix byte.
    prefix: u8,
    /// Zone root hash.
    root: Hash,
    /// K-partition the state published into, big-endian.
    k: U16,
    /// The state's version id, big-endian.
    version: U64,
}

impl SpeculativeIndexKey {
    /// Exact existence key of the state `version` published into `k` of the zone `root`.
    #[inline]
    const fn new(prefix: u8, root: Hash, k: KType, version: u64) -> Self {
        Self { prefix, root, k: U16::new(k), version: U64::new(version) }
    }
}

impl AsRef<[u8]> for SpeculativeIndexKey {
    fn as_ref(&self) -> &[u8] {
        self.as_bytes()
    }
}

/// The subgroup rows and the existence keys of speculative states.
pub(crate) struct SpeculativeStore {
    /// Database holding both namespaces.
    db: Arc<DB>,
    /// Namespace prefix byte of the subgroup rows.
    row_prefix: u8,
    /// Namespace prefix byte of the existence keys.
    index_prefix: u8,
}

impl SpeculativeStore {
    /// Store over `db` in the speculative namespaces.
    pub(crate) fn new(db: Arc<DB>) -> Self {
        Self {
            db,
            row_prefix: DatabaseStorePrefixes::DagKnightUmcSpeculative.into(),
            index_prefix: DatabaseStorePrefixes::DagKnightUmcSpeculativeIndex.into(),
        }
    }

    /// Entry of the subgroup `key` names, or `None` when the subgroup has no speculative state.
    pub(crate) fn get<S: Score + ScoreWire>(&self, key: &SpeculativeKey) -> StoreResult<Option<SpeculativeEntry<S>>> {
        let Some(bytes) = self.db.get(DbKey::new(&[self.row_prefix], key.as_ref())).map_err(StoreError::DbError)? else {
            return Ok(None);
        };
        Ok(Some(decode(&bytes)?))
    }

    /// Put the subgroup row of `key` and the existence key of `entry.id` into
    /// `writer`, replacing the subgroup's previous row; nothing becomes durable
    /// until the batch commits.
    pub(crate) fn write_into<S: Score + ScoreWire>(
        &self,
        writer: &mut impl DbWriter,
        key: &SpeculativeKey,
        entry: &SpeculativeEntry<S>,
    ) -> StoreResult<()> {
        writer.put(DbKey::new(&[self.row_prefix], key.as_ref()), encode(entry)).map_err(StoreError::DbError)?;
        let index = SpeculativeIndexKey::new(self.index_prefix, key.root, key.k.get(), entry.id);
        writer.put(index, [].as_slice()).map_err(StoreError::DbError)
    }

    /// Delete every subgroup row and every existence key of the zone rooted at
    /// `root` into `writer`, and return the zone's speculative states as
    /// `(k, version)`. Nothing becomes durable until the batch commits.
    pub(crate) fn prune_rooted_into(&self, writer: &mut impl DbWriter, root: Hash) -> StoreResult<Vec<(KType, u64)>> {
        self.delete_rooted(writer, self.row_prefix, root)?;
        let mut states = Vec::new();
        for key_bytes in self.delete_rooted(writer, self.index_prefix, root)? {
            let key = SpeculativeIndexKey::ref_from_bytes(&key_bytes)
                .map_err(|e| StoreError::DataInconsistency(format!("speculative state index key: {e}")))?;
            states.push((key.k.get(), key.version.get()));
        }
        Ok(states)
    }

    /// Delete every key of the namespace `prefix` that sits under `root` into
    /// `writer`; returns the deleted keys.
    fn delete_rooted(&self, writer: &mut impl DbWriter, prefix: u8, root: Hash) -> StoreResult<Vec<Vec<u8>>> {
        let mut seek = Vec::with_capacity(1 + kaspa_hashes::HASH_SIZE);
        seek.push(prefix);
        seek.extend_from_slice(root.as_slice());
        let mut keys = Vec::new();
        let mut iter = self.db.raw_iterator();
        iter.seek(&seek);
        while iter.valid() {
            let Some(key_bytes) = iter.key() else { break };
            if !key_bytes.starts_with(&seek) {
                break;
            }
            writer.delete(key_bytes).map_err(StoreError::DbError)?;
            keys.push(key_bytes.to_vec());
            iter.next();
        }
        iter.status().map_err(StoreError::DbError)?;
        Ok(keys)
    }
}

/// Wire: `id (u64 BE) | sp (32) | events_len (u32) | events (block 32 | blue 1
/// | work wire each)`.
fn encode<S: Score + ScoreWire>(entry: &SpeculativeEntry<S>) -> Vec<u8> {
    let work_len = std::mem::size_of::<S::Wire>();
    let mut out = Vec::with_capacity(8 + kaspa_hashes::HASH_SIZE + 4 + (33 + work_len) * entry.events.len());
    out.extend_from_slice(&entry.id.to_be_bytes());
    out.extend_from_slice(entry.sp.as_slice());
    out.extend_from_slice(&(entry.events.len() as u32).to_be_bytes());
    for event in &entry.events {
        out.extend_from_slice(event.block.as_slice());
        out.push(u8::from(event.blue));
        out.extend_from_slice(event.work.to_wire().as_bytes());
    }
    out
}

/// Inverse of `encode`; a malformed row is a `DataInconsistency`.
fn decode<S: Score + ScoreWire>(bytes: &[u8]) -> StoreResult<SpeculativeEntry<S>> {
    let bad = || StoreError::DataInconsistency("malformed speculative entry".to_string());
    let mut cursor = Cursor { bytes, at: 0 };
    let id = cursor.u64().ok_or_else(bad)?;
    let sp = cursor.hash().ok_or_else(bad)?;
    let events_len = cursor.u32().ok_or_else(bad)? as usize;
    // The wire length is untrusted: cap the pre-allocation by what the
    // remaining bytes can hold, so a corrupt row fails as DataInconsistency
    // instead of aborting on a huge allocation.
    let event_bytes = kaspa_hashes::HASH_SIZE + 1 + std::mem::size_of::<S::Wire>();
    let mut events = Vec::with_capacity(events_len.min(bytes.len() / event_bytes));
    for _ in 0..events_len {
        let block = cursor.hash().ok_or_else(bad)?;
        let blue = cursor.take(1).ok_or_else(bad)?[0] == 1;
        let work = S::Wire::read_from_bytes(cursor.take(std::mem::size_of::<S::Wire>()).ok_or_else(bad)?).map_err(|_| bad())?;
        events.push(Arrival { block, blue, work: S::from_wire(&work) });
    }
    Ok(SpeculativeEntry { id, sp, events })
}

/// Read cursor over a wire buffer.
struct Cursor<'a> {
    /// Remaining wire.
    bytes: &'a [u8],
    /// Read offset.
    at: usize,
}

impl Cursor<'_> {
    /// Next `n` bytes, advancing the cursor.
    fn take(&mut self, n: usize) -> Option<&'_ [u8]> {
        let slice = self.bytes.get(self.at..self.at + n)?;
        self.at += n;
        Some(slice)
    }

    /// Next `u32` big-endian.
    fn u32(&mut self) -> Option<u32> {
        Some(u32::from_be_bytes(self.take(4)?.try_into().ok()?))
    }

    /// Next `u64` big-endian.
    fn u64(&mut self) -> Option<u64> {
        Some(u64::from_be_bytes(self.take(8)?.try_into().ok()?))
    }

    /// Next 32-byte hash.
    fn hash(&mut self) -> Option<Hash> {
        Some(Hash::from_bytes(self.take(kaspa_hashes::HASH_SIZE)?.try_into().ok()?))
    }
}
