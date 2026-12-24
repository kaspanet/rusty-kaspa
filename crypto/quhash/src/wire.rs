//! Fixed-size fields of the pruning-point stream. Integers have the same
//! little-endian encoding as in the cursor and frame link preimages.

use crate::{Cursor, Frame, Hash384, link_frame};
use kaspa_hashes::Hash;
use zerocopy::{FromBytes, Immutable, IntoBytes, byteorder::little_endian::U64};

mod decoder;
pub use decoder::{FrameDecoder, Position, VerifiedFrame};

pub const METADATA_SIZE: usize = size_of::<Metadata>();
pub const LINK_SIZE: usize = size_of::<Link>();

#[derive(FromBytes, IntoBytes, Immutable)]
#[repr(C)]
struct Metadata {
    head: Hash384,
    tail: Hash384,
    length: U64,
    count: U64,
    skip: U64,
}

pub fn encode_metadata(cursor: &Cursor) -> [u8; METADATA_SIZE] {
    let metadata = Metadata {
        head: cursor.head_hash,
        tail: cursor.tail_hash,
        length: cursor.length.into(),
        count: cursor.frame_count.into(),
        skip: cursor.skip.into(),
    };
    metadata.as_bytes().try_into().unwrap()
}

/// Authenticate the cursor before using any peer-supplied count. Number imported frames from zero.
pub fn open_cursor(bytes: &[u8], commitment: Hash) -> Option<Cursor> {
    let m = Metadata::read_from_bytes(bytes).ok()?;
    let cursor = Cursor {
        head_hash: m.head,
        tail_hash: m.tail,
        length: m.length.get(),
        frame_count: m.count.get(),
        skip: m.skip.get(),
        next_seq: m.count.get(),
    };
    if cursor.commitment() != commitment || cursor.frame_count > cursor.length {
        return None;
    }
    if cursor.frame_count == 0 && (cursor.length != 0 || cursor.skip != 0 || cursor.head_hash != cursor.tail_hash) {
        return None;
    }
    cursor.length.checked_add(cursor.skip)?;
    Some(cursor)
}

#[derive(FromBytes, IntoBytes, Immutable)]
#[repr(C)]
struct Link {
    prev_tail: Hash384,
    count: U64,
    root: Hash384,
}

pub fn encode_link(frame: &Frame) -> [u8; LINK_SIZE] {
    let link = Link { prev_tail: frame.prev_tail(), count: (frame.events().len() as u64).into(), root: frame.frame_root() };
    link.as_bytes().try_into().unwrap()
}

/// Verify a link before reading the event payload.
pub fn open_link(bytes: &[u8], expected_tail: Hash384) -> Option<(Hash384, usize, Hash384)> {
    let link = Link::read_from_bytes(bytes).ok()?;
    let count = usize::try_from(link.count.get()).ok()?;
    if count == 0 || link_frame(&link.prev_tail, count, &link.root) != expected_tail {
        return None;
    }
    Some((link.prev_tail, count, link.root))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Hash384, QueueUpdate};

    #[test]
    fn cursor_and_link_preimages() {
        let update = QueueUpdate::seeded([(Hash::from_bytes([0xab; 32]), Hash384::from_bytes([42; Hash384::SIZE]))]);
        let frame = update.frame.unwrap();
        let mut cursor = update.cursor;
        let commitment = cursor.commitment();
        let metadata = encode_metadata(&cursor);
        let link = encode_link(&frame);
        assert_eq!(metadata.len(), 120);
        assert_eq!(link.len(), 104);
        assert_eq!(open_cursor(&metadata, commitment), Some(cursor));
        cursor.next_seq = 100;
        assert_eq!(encode_metadata(&cursor), metadata);
        assert_eq!(open_link(&link, cursor.tail_hash), Some((cursor.head_hash, 1, frame.frame_root())));
        assert_eq!(frame.event_bytes().len(), 49);
        assert_eq!(frame.event_bytes()[0], 0xab);
        for i in 0..metadata.len() {
            let mut invalid = metadata;
            invalid[i] ^= 1;
            assert!(open_cursor(&invalid, commitment).is_none());
        }
        for i in 0..link.len() {
            let mut invalid = link;
            invalid[i] ^= 1;
            assert!(open_link(&invalid, cursor.tail_hash).is_none());
        }
    }
}
