//! QuHash commits to an ordered sequence of frames, one per nonempty mergeset update.

#![cfg_attr(not(feature = "std"), no_std)]

extern crate alloc;

use alloc::vec::Vec;
use blake2b_simd::{Params, State};
use core::ops::Range;
use kaspa_hashes::{Hash, HasherBase, QuHashRoot};
use zerocopy::{FromBytes, Immutable, IntoBytes, KnownLayout, Unaligned};

mod queue;
pub mod wire;
pub use queue::{INSPECTIONS_PER_SPEND, Queue, QueueReader, QueueUpdate, SpendDiff, SpendSet};

#[cfg(test)]
mod tests;

pub const PAGE_SIZE: usize = 64;
pub const BUCKET_COUNT: usize = 128;

/// The initial queue commitment. Draining a queue later preserves its chain endpoint.
pub const EMPTY_QUHASH: Hash = Hash::from_bytes([
    0x05, 0x01, 0xb8, 0xc5, 0x15, 0x61, 0x1c, 0xd1, 0x23, 0xba, 0x16, 0xb2, 0x58, 0x72, 0x25, 0x0c, 0x2c, 0x5d, 0x72, 0x59, 0xb6,
    0x4f, 0x7f, 0xbd, 0x4c, 0x66, 0x9f, 0xff, 0xce, 0x5e, 0xd1, 0x33,
]);

/// Internal QuHash digest. Only the block header commitment uses a 32-byte hash.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, FromBytes, IntoBytes, Immutable, KnownLayout, Unaligned)]
#[repr(transparent)]
pub struct Hash384(
    #[cfg_attr(feature = "serde", serde(with = "serde_with::As::<[serde_with::Same; Hash384::SIZE]>"))] [u8; Hash384::SIZE],
);

impl Hash384 {
    pub const SIZE: usize = 48;

    pub const fn from_bytes(bytes: [u8; Self::SIZE]) -> Self {
        Self(bytes)
    }

    pub const fn as_bytes(&self) -> &[u8; Self::SIZE] {
        &self.0
    }
}

// BLAKE2b zero-pads the personalization field to 16 bytes.
const RECORD: &[u8] = b"QuHashRecord";
const PAGE: &[u8] = b"QuHashPage";
const NODE: &[u8] = b"QuHashNode";
const LINK_FRAME: &[u8] = b"QuHashLinkFrame";
const INIT: &[u8] = b"QuHashInit";

// TODO(QuHash): Consider extending blake2b_hasher! to generate a distinct 48-byte hasher type per domain.
// TODO(QuHash): Revisit personal vs key before activation. Personalization avoids compressing an extra key block
// per hash. Keyed hashing follows kaspa-hashes conventions and may make these hashes easier to reproduce
// in other environments, such as ZK guest programs or the script engine if OpBlake2bWithKey gains 48-byte output support.
fn hasher(domain: &[u8]) -> State {
    Params::new().hash_length(Hash384::SIZE).personal(domain).to_state()
}

fn finalize(state: &State) -> Hash384 {
    Hash384(state.finalize().as_bytes().try_into().unwrap())
}

// Match consensus-core's HasherExtensions without depending on consensus-core.
const _: () = assert!(usize::BITS <= u64::BITS);

trait HasherExtensions {
    fn write_len(&mut self, len: usize) -> &mut Self {
        self.write_u64(len as u64)
    }

    fn write_u64(&mut self, value: u64) -> &mut Self;
}

impl HasherExtensions for State {
    fn write_u64(&mut self, value: u64) -> &mut Self {
        self.update(&value.to_le_bytes())
    }
}

impl HasherExtensions for QuHashRoot {
    fn write_u64(&mut self, value: u64) -> &mut Self {
        self.update(value.to_le_bytes())
    }
}

/// Streams the outpoint and UTXO entry through the consensus record writer.
pub struct RecordHasher(State);

impl RecordHasher {
    pub fn new() -> Self {
        Self(hasher(RECORD))
    }

    pub fn finalize(self) -> Hash384 {
        finalize(&self.0)
    }
}

impl Default for RecordHasher {
    fn default() -> Self {
        Self::new()
    }
}

impl HasherBase for RecordHasher {
    fn update<A: AsRef<[u8]>>(&mut self, data: A) -> &mut Self {
        self.0.update(data.as_ref());
        self
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum EventKind {
    Create = 1,
    Spend = 0,
}

/// The high seven bits of either the first transaction ID byte or the event tag.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Bucket(u8);

impl Bucket {
    pub const fn from_byte(byte: u8) -> Self {
        Self(byte >> 1)
    }

    pub const fn index(self) -> usize {
        self.0 as usize
    }

    pub const fn tag(self, kind: EventKind) -> u8 {
        (self.0 << 1) | kind as u8
    }
}

/// Counts creations still awaiting a matching UTXO in each outpoint bucket.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize), serde(transparent))]
#[derive(Clone)]
pub struct BucketHistogram(Vec<u64>);

impl Default for BucketHistogram {
    fn default() -> Self {
        Self(alloc::vec![0; BUCKET_COUNT])
    }
}

impl BucketHistogram {
    pub fn increment(&mut self, bucket: Bucket) {
        let count = &mut self.0[bucket.index()];
        *count = count.strict_add(1);
    }

    /// Returns false and leaves the histogram unchanged if the bucket is empty.
    #[must_use]
    pub fn try_decrement(&mut self, bucket: Bucket) -> bool {
        let count = &mut self.0[bucket.index()];
        let Some(next) = count.checked_sub(1) else { return false };
        *count = next;
        true
    }

    pub fn first_nonempty_bucket(&self) -> Option<usize> {
        self.0.iter().position(|&n| n != 0)
    }

    pub fn is_range_empty(&self, range: Range<usize>) -> bool {
        self.0[range].iter().all(|&n| n == 0)
    }

    pub fn is_empty(&self) -> bool {
        self.is_range_empty(0..BUCKET_COUNT)
    }
}

/// The tag holds the first seven bits of the outpoint's transaction ID in UTXO key order
/// and the event kind in the low bit. Each page hashes the tag and digest verbatim.
/// A syncing node can thus count live outputs in each of 128 lexicographic ranges
/// before receiving the UTXO set and check for omissions as each range completes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, FromBytes, IntoBytes, Immutable, KnownLayout, Unaligned)]
#[repr(C)]
pub struct Event {
    tag: u8,
    digest: Hash384,
}

impl Event {
    const fn new(kind: EventKind, outpoint_tx_id: Hash, digest: Hash384) -> Self {
        Self { tag: Bucket::from_byte(outpoint_tx_id.as_bytes()[0]).tag(kind), digest }
    }

    pub const fn create(outpoint_tx_id: Hash, digest: Hash384) -> Self {
        Self::new(EventKind::Create, outpoint_tx_id, digest)
    }

    /// Use the transaction ID of the spent outpoint, just as for its creation.
    pub const fn spend(outpoint_tx_id: Hash, digest: Hash384) -> Self {
        Self::new(EventKind::Spend, outpoint_tx_id, digest)
    }

    pub const fn kind(&self) -> EventKind {
        if self.tag & 1 == 0 { EventKind::Spend } else { EventKind::Create }
    }

    pub const fn bucket(&self) -> Bucket {
        Bucket::from_byte(self.tag)
    }

    pub const fn digest(&self) -> Hash384 {
        self.digest
    }
}

fn page_hash(events: &[Event]) -> Hash384 {
    finalize(hasher(PAGE).write_len(events.len()).update(events.as_bytes()))
}

fn page_tree(events: &[Event]) -> Hash384 {
    if events.len() <= PAGE_SIZE {
        return page_hash(events);
    }

    /*
        Each leaf hashes one page. At each level, hash adjacent pairs from left
        to right and carry the last hash up unchanged if it has no partner.
        With five page hashes, E moves up twice before it is paired.

            A   B   C   D   E
             \ /     \ /    |
              H       H     |
               \     /      |
                  H         |
                   \       /
                       H

        Build the same tree from the root down. Split off the largest complete
        left subtree (A through D above) and reduce the two sides independently.
        This avoids allocating intermediate levels.
    */

    // We split by event count. The largest power of two below events.len() is
    // at least PAGE_SIZE here. If PAGE_SIZE is also a power of two, the split
    // always falls on a page boundary.
    const _: () = assert!(PAGE_SIZE.is_power_of_two());
    let (left, right) = events.split_at(events.len().next_power_of_two() / 2);
    #[cfg(feature = "parallel")]
    let (left, right) = rayon::join(|| page_tree(left), || page_tree(right));
    #[cfg(not(feature = "parallel"))]
    let (left, right) = (page_tree(left), page_tree(right));
    finalize(hasher(NODE).update(left.as_bytes()).update(right.as_bytes()))
}

/// The frame root is the Merkle root of its pages, starting at index zero of the
/// original frame. An empty batch appends no frame.
pub fn frame_root(events: &[Event]) -> Option<Hash384> {
    (!events.is_empty()).then(|| page_tree(events))
}

/// Advance either endpoint over one complete frame.
/// The link binds the full event count alongside the frame root so a verifier
/// can check both against a known link hash without reading the events.
pub fn link_frame(before: &Hash384, event_count: usize, frame_root: &Hash384) -> Hash384 {
    let mut state = hasher(LINK_FRAME);
    state.update(before.as_bytes()).write_len(event_count).update(frame_root.as_bytes());
    finalize(&state)
}

/// A sealed nonempty batch of events and its cached root.
pub struct Frame {
    prev_tail: Hash384,
    frame_root: Hash384,
    events: Vec<Event>,
}

impl Frame {
    /// Restore a nonempty local frame using its cached root. Untrusted snapshots
    /// must first verify the root against the events.
    pub fn from_storage(prev_tail: Hash384, frame_root: Hash384, events: &[Event]) -> Self {
        Self { prev_tail, frame_root, events: events.to_vec() }
    }

    pub fn prev_tail(&self) -> Hash384 {
        self.prev_tail
    }

    pub fn frame_root(&self) -> Hash384 {
        self.frame_root
    }

    /// FIFO bytes covered by the page hashes, including the consumed prefix.
    pub fn event_bytes(&self) -> &[u8] {
        self.events.as_slice().as_bytes()
    }

    pub fn events(&self) -> &[Event] {
        &self.events
    }
}

/// Identifies the active queue within the chain of frames. `head_hash` is the
/// chain hash immediately before the oldest retained frame. `tail_hash` is the
/// link hash of the newest retained frame. `skip` locates the first active event.
/// When the queue is empty, the two hashes coincide.
///
/// The following invariant holds over the retained frames.
///
/// `length + skip = sum(frame.events.len())`
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Cursor {
    pub head_hash: Hash384,
    pub tail_hash: Hash384,
    /// Number of active events, excluding the consumed prefix of the first frame.
    pub length: u64,
    /// Includes a partially consumed head frame.
    pub frame_count: u64,
    /// Index of the first active event in the oldest retained frame. The preceding
    /// events remain in the frame for hashing. Zero when the queue is empty.
    pub skip: u64,
    /// Local storage ordinal, excluded from the commitment.
    pub next_seq: u64,
}

impl Cursor {
    pub fn initial() -> Self {
        let endpoint = finalize(&hasher(INIT));
        Self { head_hash: endpoint, tail_hash: endpoint, length: 0, frame_count: 0, skip: 0, next_seq: 0 }
    }

    /// Ordinal of the oldest retained frame, or `next_seq` if the queue is empty.
    pub fn first_seq(&self) -> u64 {
        self.next_seq.strict_sub(self.frame_count)
    }

    /// Seals and appends a frame. An empty batch leaves the cursor unchanged.
    fn append_frame(&mut self, events: Vec<Event>) -> Option<Frame> {
        let frame_root = frame_root(&events)?;
        let prev_tail = self.tail_hash;
        self.tail_hash = link_frame(&prev_tail, events.len(), &frame_root);
        self.length = self.length.strict_add(events.len() as u64);
        self.frame_count = self.frame_count.strict_add(1);
        self.next_seq = self.next_seq.strict_add(1);
        Some(Frame { prev_tail, frame_root, events })
    }

    /// Consumes `count` active events from the head. The caller must supply the
    /// oldest retained frame and a positive count within its active suffix.
    fn consume_head(&mut self, frame: &Frame, count: usize) {
        let end = self.skip.strict_add(count as u64);
        assert!(self.frame_count > 0 && count > 0 && end <= frame.events.len() as u64);
        debug_assert_eq!(self.head_hash, frame.prev_tail);

        self.length = self.length.strict_sub(count as u64);
        self.skip = end;
        if self.skip == frame.events.len() as u64 {
            self.head_hash = link_frame(&self.head_hash, frame.events.len(), &frame.frame_root);
            self.frame_count = self.frame_count.strict_sub(1);
            self.skip = 0;
        }
    }

    pub fn commitment(&self) -> Hash {
        let mut hasher = QuHashRoot::new();
        hasher
            .update(self.head_hash.as_bytes())
            .update(self.tail_hash.as_bytes())
            .write_u64(self.length)
            .write_u64(self.frame_count)
            .write_u64(self.skip);
        hasher.finalize()
    }
}
