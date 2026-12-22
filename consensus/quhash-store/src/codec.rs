//! CachedDbAccess prefixes the block hash, frame key and active ordinal.
//! Big-endian ordinals keep all forks at each position together for range pruning.

use crate::MissingKey;
use kaspa_database::{
    prelude::{DbDecode, DbEncode, DbKey, StoreError, StoreResult},
    registry::DatabaseStorePrefixes,
};
use kaspa_quhash::{Cursor, Event, Frame, Hash384};
use kaspa_utils::mem_size::MemSizeEstimator;
use serde::{Deserialize, Serialize};
use std::{fmt, sync::Arc};
use zerocopy::{FromBytes, Immutable, IntoBytes, KnownLayout, TryFromBytes};

#[cfg(test)]
mod tests;

impl From<MissingKey> for StoreError {
    fn from(missing: MissingKey) -> Self {
        use DatabaseStorePrefixes::*;
        Self::KeyNotFound(match missing {
            MissingKey::Block(hash) => DbKey::new(QuHashBlockQueue.as_ref(), hash),
            MissingKey::Frame(seq, tail) => DbKey::new(QuHashFrameData.as_ref(), FrameKey::new(seq, tail)),
            MissingKey::ActiveFrame(seq) => DbKey::new(QuHashActiveFrame.as_ref(), FrameSeq::from(seq)),
        })
    }
}

/// Key for the active frame index and the leading bytes of every frame key.
#[derive(Clone, Copy, Eq, PartialEq, Hash, IntoBytes, Immutable)]
#[repr(transparent)]
pub struct FrameSeq([u8; 8]);

impl From<u64> for FrameSeq {
    fn from(seq: u64) -> Self {
        Self(seq.to_be_bytes())
    }
}

impl AsRef<[u8]> for FrameSeq {
    fn as_ref(&self) -> &[u8] {
        &self.0
    }
}

impl fmt::Display for FrameSeq {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        u64::from_be_bytes(self.0).fmt(f)
    }
}

#[derive(Clone, Copy, Eq, PartialEq, Hash, IntoBytes, Immutable)]
#[repr(C)]
pub struct FrameKey {
    seq: FrameSeq,
    tail: Hash384,
}

impl FrameKey {
    pub fn new(seq: u64, tail: Hash384) -> Self {
        Self { seq: seq.into(), tail }
    }
}

impl AsRef<[u8]> for FrameKey {
    fn as_ref(&self) -> &[u8] {
        self.as_bytes()
    }
}

impl fmt::Display for FrameKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}:{:02x?}", self.seq, self.tail.as_bytes())
    }
}

#[derive(Clone, Copy, Serialize, Deserialize)]
pub struct StoredCursor(pub Cursor);

impl MemSizeEstimator for StoredCursor {}

#[derive(Clone, Copy, Serialize, Deserialize)]
pub struct StoredTail(pub Hash384);

impl MemSizeEstimator for StoredTail {}

/// The original frame is immutable. Only the cursor records how much of it has been consumed.
#[derive(FromBytes, IntoBytes, Immutable, KnownLayout)]
#[repr(C)]
struct FrameHeader {
    prev_tail: Hash384,
    frame_root: Hash384,
}

#[derive(Clone)]
pub struct StoredFrame(pub Arc<Frame>);

impl MemSizeEstimator for StoredFrame {
    #[allow(clippy::arithmetic_side_effects)]
    fn estimate_mem_units(&self) -> usize {
        // Count prev_tail and frame_root as one event-sized unit each.
        self.0.events().len() + 2
    }
}

impl DbEncode for StoredFrame {
    fn encode(&self) -> StoreResult<Vec<u8>> {
        let frame = &self.0;
        let header = FrameHeader { prev_tail: frame.prev_tail(), frame_root: frame.frame_root() };
        Ok([header.as_bytes(), frame.events().as_bytes()].concat())
    }
}

impl DbDecode for StoredFrame {
    fn decode(bytes: &[u8]) -> StoreResult<Self> {
        let (header, payload) =
            FrameHeader::ref_from_prefix(bytes).map_err(|_| StoreError::DataInconsistency("Invalid QuHash frame header".into()))?;
        // The remaining bytes determine the event count. Validate the tags before treating them as a slice of events.
        let events =
            <[Event]>::try_ref_from_bytes(payload).map_err(|_| StoreError::DataInconsistency("Invalid QuHash frame events".into()))?;
        let frame = Frame::from_storage(header.prev_tail, header.frame_root, events);
        Ok(Self(Arc::new(frame)))
    }
}
