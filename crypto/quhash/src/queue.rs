use crate::{Cursor, Event, EventKind, Frame, Hash384};
use alloc::{sync::Arc, vec::Vec};
use hashbrown::HashSet;
use kaspa_hashes::Hash;

#[cfg(test)]
mod tests;

/// Maximum number of inherited events inspected for each net spend.
pub const INSPECTIONS_PER_SPEND: u64 = 6;

/// Read the queue and spend set at the selected parent. The caller can prefetch
/// frames and spend markers for the first `6 * spends` active events.
pub trait QueueReader {
    type Error;

    /// Resolve the frame ordinal on the parent's history.
    fn frame(&self, seq: u64) -> Result<Arc<Frame>, Self::Error>;

    /// Whether the selected parent's spend set contains this digest.
    fn is_spent(&self, digest: &Hash384) -> Result<bool, Self::Error>;
}

/// Digests `x` for which both `+x` and `-x` are in the active queue.
/// A digest leaves the set as soon as its creation reaches the head.
pub type SpendSet = HashSet<Hash384>;

/// Net changes to the parent's spend set over one mergeset.
#[derive(Default)]
pub struct SpendDiff {
    pub added: SpendSet,
    pub removed: Vec<Hash384>,
}

impl SpendDiff {
    fn mark(&mut self, digest: Hash384) {
        self.added.insert(digest);
    }

    /// Consume the spend marker, if any, when its creation reaches the head.
    fn consume<R: QueueReader>(&mut self, digest: &Hash384, parent: &R) -> Result<bool, R::Error> {
        // A marker added and consumed in this mergeset needs no persistent edit.
        if self.added.remove(digest) {
            return Ok(true);
        }
        if parent.is_spent(digest)? {
            self.removed.push(*digest);
            return Ok(true);
        }
        Ok(false)
    }
}

/// The result of one mergeset transition.
pub struct QueueUpdate {
    pub cursor: Cursor,
    pub frame: Option<Frame>,
    pub spends: SpendDiff,
}

impl QueueUpdate {
    /// Seed the queue with (outpoint transaction ID, record digest) pairs in the supplied order.
    pub fn seeded(records: impl IntoIterator<Item = (Hash, Hash384)>) -> Self {
        let mut cursor = Cursor::initial();
        let frame = cursor.append_frame(records.into_iter().map(|(tx_id, digest)| Event::create(tx_id, digest)).collect());
        Self { cursor, frame, spends: SpendDiff::default() }
    }
}

/// A single mergeset in progress. The cursor initially covers the entire active
/// queue at the selected parent, across all retained frames. As the head advances,
/// the cursor tracks the unconsumed suffix of this inherited queue. New events
/// and rotations accumulate in the pending tail.
pub struct Queue<'a, R> {
    reader: &'a R,
    cursor: Cursor,
    head: Option<Arc<Frame>>,
    pending_events: Vec<Event>,
    spends: SpendDiff,
}

impl<'a, R: QueueReader> Queue<'a, R> {
    pub fn new(parent: Cursor, reader: &'a R) -> Self {
        Self { reader, cursor: parent, head: None, pending_events: Vec::new(), spends: SpendDiff::default() }
    }

    /// Apply the net UTXO events of one mergeset in consensus order.
    /// Each UTXO is created once and spent at most once. The caller must omit
    /// both events for outputs created and spent within this mergeset, so
    /// each digest occurs at most once in `events`.
    ///
    /// All spends are known before rotation, so a creation spent later in
    /// this mergeset is dropped as soon as it reaches the head.
    /// A failed read discards the whole update.
    pub fn apply(mut self, events: &[Event]) -> Result<QueueUpdate, R::Error> {
        // Mark all spends up front so processing -a does not rotate an inherited +b
        // when -b appears later in the mergeset.
        for &event in events {
            if event.kind() == EventKind::Spend {
                self.spends.mark(event.digest());
            }
        }

        for &event in events {
            self.push(event)?;
        }

        // Scanning the entire inherited queue discards the matching creation for every pending spend.
        // TODO(QuHash): Consider dropping this pass if L <= max(2N, 2B) suffices, where
        // B bounds the full frame size in events, including rotations.
        if self.cursor.length == 0 {
            self.pending_events.retain(|event| event.kind() == EventKind::Create);
        }
        let frame = self.cursor.append_frame(self.pending_events);
        Ok(QueueUpdate { cursor: self.cursor, frame, spends: self.spends })
    }

    fn push(&mut self, event: Event) -> Result<(), R::Error> {
        self.pending_events.push(event);
        if event.kind() == EventKind::Create {
            return Ok(());
        }

        for _ in 0..self.cursor.length.min(INSPECTIONS_PER_SPEND) {
            let event = self.pop_stored()?;
            if event.kind() == EventKind::Create && !self.spends.consume(&event.digest(), self.reader)? {
                self.pending_events.push(event);
            }
        }
        Ok(())
    }

    fn pop_stored(&mut self) -> Result<Event, R::Error> {
        let frame = match &self.head {
            Some(frame) => frame,
            None => self.head.insert(self.reader.frame(self.cursor.first_seq())?),
        };
        let event = frame.events()[self.cursor.skip as usize];
        self.cursor.consume_head(frame, 1);
        if self.cursor.skip == 0 {
            self.head = None;
        }
        Ok(event)
    }
}
