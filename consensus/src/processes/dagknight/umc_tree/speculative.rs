//! Sidecar index of each conflict-zone side's latest speculative vote state:
//! what the last vote for the side built, so the next vote for the same side
//! extends it instead of recomputing. The entry is advisory: losing it only
//! costs a rebuild.

use std::sync::Arc;

use kaspa_consensus_core::KType;
use kaspa_database::prelude::{BatchDbWriter, DB, DbKey, DbWriter, StoreError, StoreResult};
use kaspa_hashes::Hash;
use rocksdb::WriteBatch;
use zerocopy::byteorder::big_endian::U16;
use zerocopy::{FromBytes, Immutable, IntoBytes, KnownLayout, Unaligned};

use super::builder::Arrival;
use super::records::{Score, ScoreWire};

/// Identity of one side's speculative state: `root_hash | k (u16 BE) | nca_hash`
/// = 66 bytes.
#[derive(FromBytes, IntoBytes, KnownLayout, Immutable, Unaligned, Clone, Copy, PartialEq, Eq, Debug)]
#[repr(C)]
pub struct SpeculativeKey {
    /// Zone root hash.
    root: [u8; kaspa_hashes::HASH_SIZE],
    /// K-partition, big-endian.
    k: U16,
    /// The side's NCA under the zone root.
    nca: [u8; kaspa_hashes::HASH_SIZE],
}

impl SpeculativeKey {
    /// Key of the side whose NCA under the zone `root` is `nca`.
    pub fn new(root: Hash, k: KType, nca: Hash) -> Self {
        Self { root: root.as_bytes(), k: U16::new(k), nca: nca.as_bytes() }
    }
}

impl AsRef<[u8]> for SpeculativeKey {
    fn as_ref(&self) -> &[u8] {
        self.as_bytes()
    }
}

/// The state a side's last vote published, and the event run that built it.
#[derive(Clone, Debug)]
pub struct SpeculativeEntry<S: Score> {
    /// Head of the run's publish chain: each extension extends the previous
    /// head through `anchor_version`, so the chain below `id` stays GC
    /// reachable by walking metadata alone.
    pub id: u64,
    /// Selected parent the run builds on; a different SP is a different run.
    pub sp: Hash,
    /// The exact arrival run applied on top of the committed resume state, in
    /// order: a later vote extends this entry only when its own event list
    /// starts with precisely this run.
    pub events: Vec<Arrival<Hash, S>>,
}

/// DB-backed store of speculative entries, one row per side.
pub(crate) struct SpeculativeStore {
    /// Database holding the rows.
    db: Arc<DB>,
    /// Row namespace.
    prefix: u8,
}

impl SpeculativeStore {
    /// Store over `db` in the speculative namespace.
    pub(crate) fn new(db: Arc<DB>) -> Self {
        Self { db, prefix: kaspa_database::registry::DatabaseStorePrefixes::DagKnightUmcSpeculative.into() }
    }

    /// Row key: `prefix | SpeculativeKey`.
    fn row_key(&self, key: &SpeculativeKey) -> DbKey {
        DbKey::new(&[self.prefix], key.as_ref())
    }

    /// Entry of `key`, or `None` when the side has no speculative state.
    pub(crate) fn get<S: Score + ScoreWire>(&self, key: &SpeculativeKey) -> StoreResult<Option<SpeculativeEntry<S>>> {
        let Some(bytes) = self.db.get(self.row_key(key)).map_err(StoreError::DbError)? else { return Ok(None) };
        Ok(Some(decode(&bytes)?))
    }

    /// Write `entry` at `key`, replacing any previous row.
    pub(crate) fn put<S: Score + ScoreWire>(&self, key: &SpeculativeKey, entry: &SpeculativeEntry<S>) -> StoreResult<()> {
        let mut batch = WriteBatch::default();
        BatchDbWriter::new(&mut batch).put(self.row_key(key), encode(entry)).map_err(StoreError::DbError)?;
        self.db.write(batch).map_err(StoreError::DbError)
    }

    /// Delete every row rooted at `root` from `batch` and return the removed
    /// entries with their partition; nothing becomes durable until the batch
    /// commits.
    pub(crate) fn delete_rooted_into<S: Score + ScoreWire>(
        &self,
        batch: &mut WriteBatch,
        root: Hash,
    ) -> StoreResult<Vec<(KType, SpeculativeEntry<S>)>> {
        let mut seek = Vec::with_capacity(kaspa_hashes::HASH_SIZE + 1);
        seek.push(self.prefix);
        seek.extend_from_slice(root.as_slice());
        let mut pruned = Vec::new();
        let mut iter = self.db.raw_iterator();
        iter.seek(&seek);
        while iter.valid() {
            let Some(key_bytes) = iter.key() else { break };
            if !key_bytes.starts_with(&seek) {
                break;
            }
            let Some(value_bytes) = iter.value() else { break };
            let k = u16::from_be_bytes([key_bytes[1 + kaspa_hashes::HASH_SIZE], key_bytes[1 + kaspa_hashes::HASH_SIZE + 1]]);
            let entry = decode(value_bytes)?;
            batch.delete(key_bytes);
            pruned.push((k, entry));
            iter.next();
        }
        iter.status().map_err(StoreError::DbError)?;
        drop(iter);
        Ok(pruned)
    }
}

/// Wire: `id (u64 BE) | sp (32) | events_len (u32) | events (block 32 | blue 1
/// | work wire each)`.
fn encode<S: Score + ScoreWire>(entry: &SpeculativeEntry<S>) -> Vec<u8> {
    let work_len = std::mem::size_of::<S::Wire>();
    let mut out = Vec::with_capacity(8 + kaspa_hashes::HASH_SIZE + 8 + (33 + work_len) * entry.events.len());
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
