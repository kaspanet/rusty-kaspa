use crate::{MissingKey, QuHashStore};
use kaspa_quhash::{Cursor, Event, Frame, Hash384, INSPECTIONS_PER_SPEND, QueueReader, SpendDiff, SpendSet};
use rocksdb::WriteBatch;
use std::{
    collections::{HashMap, hash_map::Entry},
    sync::Arc,
};

#[cfg(test)]
mod tests;

/// Net changes from the current sink to a candidate selected parent.
/// Both histories share the frames below `split_seq`. Each suffix stores
/// only tail hashes, since block validation already stored the frames.
#[cfg_attr(test, derive(Debug, PartialEq, Eq))]
pub struct QueueDiff {
    split_seq: u64,
    // Sink suffix in detach order. Its last entry is the first frame to restore.
    detached_tails: Vec<Hash384>,
    // Candidate suffix in forward order, starting at split_seq.
    attached_tails: Vec<Hash384>,
    // Only digests whose membership differs from the sink, with their new value.
    spends: HashMap<Hash384, bool>,
}

impl QueueDiff {
    pub fn new(sink_next_seq: u64) -> Self {
        Self { split_seq: sink_next_seq, detached_tails: Vec::new(), attached_tails: Vec::new(), spends: HashMap::new() }
    }

    fn next_seq(&self) -> u64 {
        self.split_seq.strict_add(self.attached_tails.len() as u64)
    }

    // Each SpendDiff describes actual changes, so a second edit restores the sink's value.
    fn set_spent(&mut self, digest: Hash384, spent: bool) {
        match self.spends.entry(digest) {
            Entry::Vacant(entry) => {
                entry.insert(spent);
            }
            Entry::Occupied(entry) => {
                debug_assert_ne!(*entry.get(), spent);
                entry.remove();
            }
        }
    }

    /// Follow one validated child, extending the shared prefix when we rejoin the sink's history.
    pub fn attach(&mut self, child: &Cursor, spends: &SpendDiff) {
        if child.next_seq != self.next_seq() {
            debug_assert_eq!(child.next_seq, self.next_seq().strict_add(1));
            if self.attached_tails.is_empty() && self.detached_tails.last() == Some(&child.tail_hash) {
                self.detached_tails.pop();
                self.split_seq = child.next_seq;
            } else {
                self.attached_tails.push(child.tail_hash);
            }
        }
        for &x in &spends.removed {
            self.set_spent(x, false);
        }
        for &x in &spends.added {
            self.set_spent(x, true);
        }
    }

    /// Rewind one block from child to parent. Read the retained frames before
    /// changing any mappings so a failed read leaves the diff intact.
    pub fn detach<S: QuHashStore>(&mut self, store: &S, parent: &Cursor, child: &Cursor) -> Result<(), S::Error> {
        debug_assert_eq!(child.next_seq, self.next_seq());
        let spends = QueueView::new(store, self).transition_spends(parent, child)?;
        if child.next_seq != parent.next_seq {
            if let Some(tail) = self.attached_tails.pop() {
                debug_assert_eq!(tail, child.tail_hash);
            } else {
                self.detached_tails.push(child.tail_hash);
                self.split_seq = parent.next_seq;
            }
        }
        for x in spends.added {
            self.set_spent(x, false);
        }
        for x in spends.removed {
            self.set_spent(x, true);
        }
        Ok(())
    }

    /// Follow a previously validated child of the current candidate.
    pub fn attach_cached<S: QuHashStore>(&mut self, store: &S, parent: &Cursor, child: &Cursor) -> Result<(), S::Error> {
        debug_assert_eq!(parent.next_seq, self.next_seq());
        let spends = QueueView::new(store, self).transition_spends(parent, child)?;
        self.attach(child, &spends);
        Ok(())
    }

    /// Apply the winning history under the caller's virtual write lock.
    pub fn write_batch<S: QuHashStore>(self, store: &S, batch: &mut WriteBatch) -> Result<(), S::Error> {
        let mut seq = self.split_seq;
        for tail in self.attached_tails {
            store.set_active_tail(batch, seq, tail)?;
            seq = seq.strict_add(1);
        }
        if seq < self.split_seq.strict_add(self.detached_tails.len() as u64) {
            store.truncate_active(batch, seq)?;
        }
        if self.spends.is_empty() {
            return Ok(());
        }
        let mut spends = SpendDiff::default();
        for (digest, spent) in self.spends {
            if spent {
                spends.added.insert(digest);
            } else {
                spends.removed.push(digest);
            }
        }
        store.apply_spends(batch, spends)
    }
}

/// Reads the candidate's queue while the caller holds the virtual read lock.
/// Borrowing the diff keeps prefetched answers local to this version of the view.
pub struct QueueView<'a, S> {
    store: &'a S,
    diff: &'a QueueDiff,
    frames: HashMap<u64, Arc<Frame>>,
    spends: HashMap<Hash384, bool>,
}

impl<'a, S: QuHashStore> QueueView<'a, S> {
    pub fn new(store: &'a S, diff: &'a QueueDiff) -> Self {
        Self { store, diff, frames: HashMap::new(), spends: HashMap::new() }
    }

    /// Recover the forward spend diff from parent = C S and child = S A.
    /// Only the consumed prefix C and the appended frame A need to be read.
    fn transition_spends(&self, parent: &Cursor, child: &Cursor) -> Result<SpendDiff, S::Error> {
        // A cached child may belong to a different branch at this ordinal.
        let frame = if child.next_seq != parent.next_seq {
            debug_assert_eq!(child.next_seq, parent.next_seq.strict_add(1));
            Some(self.store.frame(parent.next_seq, child.tail_hash)?)
        } else {
            None
        };
        let appended = frame.as_deref().map_or(&[][..], Frame::events);
        let retained = child.length.strict_sub(appended.len() as u64);
        let mut remaining = parent.length.strict_sub(retained);
        let mut spends = SpendDiff::default();
        if remaining == 0 {
            return Ok(spends);
        }

        let mut creations = SpendSet::new();
        let mut skip = parent.skip as usize;
        for seq in parent.first_seq()..parent.next_seq {
            let frame = self.frame(seq)?;
            let active = &frame.events()[skip..];
            let count = remaining.min(active.len() as u64);
            for &event in &active[..count as usize] {
                match event {
                    Event::Create(x) => {
                        creations.insert(x);
                    }
                    // When S is empty, apply drops all new spends. The only
                    // edits are the old markers, exactly the pairs in C.
                    Event::Spend(x) if retained == 0 && creations.contains(&x) => spends.removed.push(x),
                    Event::Spend(_) => {}
                }
            }
            remaining = remaining.strict_sub(count);
            if remaining == 0 {
                break;
            }
            skip = 0;
        }
        debug_assert_eq!(remaining, 0);
        if retained == 0 {
            return Ok(spends);
        }

        // A consumed creation either rotated (+x in A), was spent in this
        // transition (-x in A), or had a marker in the parent (neither).
        for &event in appended {
            match event {
                Event::Create(x) => {
                    creations.remove(&x);
                }
                Event::Spend(x) => {
                    if !creations.remove(&x) {
                        spends.added.insert(x);
                    }
                }
            }
        }
        spends.removed.extend(creations);
        Ok(spends)
    }

    /// Fetch the prefix that [`Queue::apply`](kaspa_quhash::Queue::apply) will inspect for this mergeset.
    /// New spends are already marked by the queue before its first inspection.
    pub fn prefetch(mut self, parent: &Cursor, events: &[Event]) -> Result<Self, S::Error> {
        let mut new_spends = SpendSet::new();
        for &event in events {
            if let Event::Spend(digest) = event {
                new_spends.insert(digest);
            }
        }
        let mut remaining = parent.length.min(INSPECTIONS_PER_SPEND.saturating_mul(new_spends.len() as u64));
        let mut skip = parent.skip as usize;
        let mut unresolved = Vec::new();
        for seq in parent.first_seq()..parent.next_seq {
            if remaining == 0 {
                break;
            }
            let frame = self.frame(seq)?;
            let active = &frame.events()[skip..];
            let count = remaining.min(active.len() as u64);
            for event in &active[..count as usize] {
                if let Event::Create(digest) = event
                    && !new_spends.contains(digest)
                    && !self.diff.spends.contains_key(digest)
                {
                    unresolved.push(*digest);
                }
            }
            self.frames.insert(seq, frame);
            remaining = remaining.strict_sub(count);
            skip = 0;
        }
        if !unresolved.is_empty() {
            let answers = self.store.is_spent_batch(&unresolved)?;
            self.spends.extend(unresolved.into_iter().zip(answers));
        }
        Ok(self)
    }
}

impl<S: QuHashStore> QueueReader for QueueView<'_, S> {
    type Error = S::Error;

    fn frame(&self, seq: u64) -> Result<Arc<Frame>, S::Error> {
        if let Some(frame) = self.frames.get(&seq) {
            return Ok(frame.clone());
        }
        let tail = if seq < self.diff.split_seq {
            self.store.active_tail(seq)?
        } else {
            let index = seq.strict_sub(self.diff.split_seq) as usize;
            *self.diff.attached_tails.get(index).ok_or(MissingKey::ActiveFrame(seq))?
        };
        self.store.frame(seq, tail)
    }

    fn is_spent(&self, digest: &Hash384) -> Result<bool, S::Error> {
        if let Some(&spent) = self.diff.spends.get(digest).or_else(|| self.spends.get(digest)) {
            return Ok(spent);
        }
        self.store.is_spent(digest)
    }
}
