//! Authenticate a contiguous suffix of the queue, starting at the committed tail.
//! Only the position between complete frames survives a peer change or restart.

use super::{LINK_SIZE, open_link};
use crate::{Cursor, Event, Frame, Hash384, frame_root};
use alloc::vec::Vec;
use zerocopy::FromBytes;

#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Position {
    pub cursor: Cursor,
    pub verified_frames: u64,
    pub expected_tail: Hash384,
    pub remaining_events: u64,
}

impl Position {
    /// Start at an authenticated cursor, rebased to the receiver's local ordinals.
    pub fn new(cursor: Cursor) -> Self {
        Self { cursor, verified_frames: 0, expected_tail: cursor.tail_hash, remaining_events: cursor.length.strict_add(cursor.skip) }
    }

    pub fn complete(&self) -> bool {
        self.verified_frames == self.cursor.frame_count
    }

    pub fn remaining_bytes(&self) -> Option<u64> {
        let links = self.cursor.frame_count.checked_sub(self.verified_frames)?.checked_mul(LINK_SIZE as u64)?;
        links.checked_add(self.remaining_events.checked_mul(size_of::<Event>() as u64)?)
    }
}

pub struct VerifiedFrame {
    pub seq: u64,
    pub tail: Hash384,
    pub frame: Frame,
    /// Only the oldest frame can have a consumed prefix.
    pub skip: usize,
}

struct PendingLink {
    prev_tail: Hash384,
    root: Hash384,
    payload_size: usize,
    skip: usize,
}

/// Reassemble arbitrary byte chunks. The scratch space grows only with bytes
/// received, and a link must authenticate before we buffer its payload.
#[derive(Default)]
pub struct FrameDecoder {
    bytes: Vec<u8>,
    pending: Option<PendingLink>,
}

impl FrameDecoder {
    fn fill(&mut self, input: &mut &[u8], size: usize) -> bool {
        let (part, rest) = input.split_at(input.len().min(size.strict_sub(self.bytes.len())));
        *input = rest;
        self.bytes.extend_from_slice(part);
        self.bytes.len() == size
    }

    /// Consume at most one frame. On a partial read, the position is unchanged.
    /// After an error, discard this decoder and resume at the saved position.
    pub fn read(&mut self, input: &mut &[u8], pos: &mut Position, max_events: u64) -> Result<Option<VerifiedFrame>, &'static str> {
        if pos.complete() {
            return Err("surplus frame data");
        }
        if self.pending.is_none() {
            if !self.fill(input, LINK_SIZE) {
                return Ok(None);
            }
            let (prev_tail, count, root) = open_link(&self.bytes, pos.expected_tail).ok_or("invalid frame link")?;
            let n = count as u64;
            if n > max_events {
                return Err("frame exceeds the event limit");
            }
            let older = pos.cursor.frame_count.strict_sub(pos.verified_frames).strict_sub(1);
            let skip = if older == 0 {
                if n != pos.remaining_events || n <= pos.cursor.skip || prev_tail != pos.cursor.head_hash {
                    return Err("oldest frame disagrees with the cursor");
                }
                pos.cursor.skip as usize
            } else {
                // Every older frame has at least one active event, in addition to the skipped prefix.
                if pos.remaining_events.checked_sub(n).is_none_or(|left| left < older.strict_add(pos.cursor.skip)) {
                    return Err("too few events for the remaining frames");
                }
                0
            };
            self.pending = Some(PendingLink {
                prev_tail,
                root,
                payload_size: count.checked_mul(size_of::<Event>()).ok_or("frame size overflow")?,
                skip,
            });
            self.bytes.clear();
        }

        if !self.fill(input, self.pending.as_ref().unwrap().payload_size) {
            return Ok(None);
        }
        let link = self.pending.take().unwrap();
        let events = <[Event]>::ref_from_bytes(&self.bytes).unwrap();
        if frame_root(events) != Some(link.root) {
            return Err("frame root mismatch");
        }
        let frame = Frame::from_storage(link.prev_tail, link.root, events);
        let tail = pos.expected_tail;
        pos.expected_tail = link.prev_tail;
        pos.remaining_events = pos.remaining_events.strict_sub(events.len() as u64);
        pos.verified_frames = pos.verified_frames.strict_add(1);
        let seq = pos.cursor.next_seq.strict_sub(pos.verified_frames);
        self.bytes.clear();
        Ok(Some(VerifiedFrame { seq, tail, frame, skip: link.skip }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wire::encode_link;
    use kaspa_hashes::Hash;

    fn sample() -> (Position, Vec<u8>) {
        let create = Event::create(Hash::default(), Hash384::from_bytes([1; Hash384::SIZE]));
        let mut cursor = Cursor::initial();
        cursor.next_seq = 73;
        let old = cursor.append_frame(alloc::vec![create, create]).unwrap();
        let new = cursor.append_frame(alloc::vec![create]).unwrap();
        cursor.skip = 1;
        cursor.length = 2;
        let mut bytes = Vec::new();
        for frame in [new, old] {
            bytes.extend(encode_link(&frame));
            bytes.extend(frame.event_bytes());
        }
        (Position::new(cursor), bytes)
    }

    #[test]
    fn every_split_and_restart() {
        let (initial, bytes) = sample();
        for split in 0..=bytes.len() {
            let mut pos = initial;
            let mut decoder = FrameDecoder::default();
            for mut input in [&bytes[..split], &bytes[split..]] {
                while !input.is_empty() {
                    if let Some(frame) = decoder.read(&mut input, &mut pos, 2).unwrap() {
                        assert_eq!((frame.seq, frame.skip), if pos.verified_frames == 1 { (74, 0) } else { (73, 1) });
                        decoder = FrameDecoder::default();
                    }
                }
            }
            assert!(pos.complete());
            assert_eq!(pos.expected_tail, initial.cursor.head_hash);
            assert_eq!(pos.remaining_bytes(), Some(0));
            assert!(decoder.read(&mut &bytes[..1], &mut pos, 2).is_err());
        }
    }

    #[test]
    fn bad_event_in_skipped_prefix_does_not_advance() {
        let (mut pos, mut bytes) = sample();
        let mut input = bytes.as_slice();
        let mut decoder = FrameDecoder::default();
        decoder.read(&mut input, &mut pos, 2).unwrap().unwrap();
        let saved = pos;
        let offset = bytes.len().strict_sub(input.len());
        assert_eq!(pos.remaining_bytes(), Some(input.len() as u64));
        bytes[offset.strict_add(LINK_SIZE)] ^= 1;
        assert!(decoder.read(&mut &bytes[offset..], &mut pos, 2).is_err());
        assert_eq!(pos, saved);
        assert!(FrameDecoder::default().read(&mut &bytes[offset..], &mut pos, 1).is_err());
        assert_eq!(pos, saved);
    }
}
