//! QuHash commits to an ordered sequence of frames, one per nonempty merge-set update.

#![cfg_attr(not(feature = "std"), no_std)]

use blake2b_simd::{Params, State};
use kaspa_hashes::{Hash, HasherBase, QuHashRoot};

#[cfg(test)]
mod tests;

pub const PAGE_SIZE: usize = 64;

/// The initial queue commitment. Draining a queue later preserves its chain endpoint.
pub const EMPTY_QUHASH: Hash = Hash::from_bytes([
    0x05, 0x01, 0xb8, 0xc5, 0x15, 0x61, 0x1c, 0xd1, 0x23, 0xba, 0x16, 0xb2, 0x58, 0x72, 0x25, 0x0c, 0x2c, 0x5d, 0x72, 0x59, 0xb6,
    0x4f, 0x7f, 0xbd, 0x4c, 0x66, 0x9f, 0xff, 0xce, 0x5e, 0xd1, 0x33,
]);

/// Internal QuHash digest. Only the block header commitment uses a 32-byte hash.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(transparent)]
pub struct Hash384([u8; 48]);

impl Hash384 {
    pub const fn from_bytes(bytes: [u8; 48]) -> Self {
        Self(bytes)
    }

    pub const fn as_bytes(&self) -> &[u8; 48] {
        &self.0
    }
}

// BLAKE2b zero-pads the personalization field to 16 bytes.
const RECORD: &[u8] = b"QuHashRecord";
const PAGE: &[u8] = b"QuHashPage";
const NODE: &[u8] = b"QuHashNode";
const LINK_FRAME: &[u8] = b"QuHashLinkFrame";
const INIT: &[u8] = b"QuHashInit";

// TODO: Consider extending blake2b_hasher! to generate a distinct 48-byte hasher type per domain.
// TODO: Revisit personal vs key before activation. Personalization avoids compressing an extra key block
// per hash. Keyed hashing follows kaspa-hashes conventions and may make these hashes easier to reproduce
// in other environments, such as ZK guest programs or the script engine if OpBlake2bWithKey gains 48-byte output support.
fn hasher(domain: &[u8]) -> State {
    Params::new().hash_length(48).personal(domain).to_state()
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
pub enum Event {
    Create(Hash384),
    Spend(Hash384),
}

fn page_hash(events: &[Event]) -> Hash384 {
    let mut state = hasher(PAGE);
    state.write_len(events.len());
    for event in events {
        let (sign, digest) = match event {
            Event::Create(digest) => (1, digest),
            Event::Spend(digest) => (0, digest),
        };
        state.update(&[sign]).update(digest.as_bytes());
    }
    finalize(&state)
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

/// Identifies the active queue within the chain of frames. `head_hash` is the
/// chain hash immediately before the oldest retained frame. `tail_hash` is the
/// link hash of the newest retained frame. `skip` locates the first active event.
/// When the queue is empty, the two hashes coincide.
///
/// The following invariant holds over the retained frames.
///
/// `length + skip = sum(frame.events.len())`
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
