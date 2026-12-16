use crate::{MissingKey, QuHashStore};
use kaspa_quhash::{Cursor, Event, Frame, Hash384, INSPECTIONS_PER_SPEND, QueueReader, SpendDiff, SpendSet};
use std::{collections::HashMap, sync::Arc};

#[cfg(test)]
mod tests;

/// Changes from published virtual to a candidate selected parent. Frame bodies
/// are already stored by block validation. Only the choice of branch changes.
pub struct QueueDiff {
    virtual_next_seq: u64,
    // Ordinals below split_seq still follow virtual. The candidate replaces
    // everything from split_seq onwards with this contiguous suffix.
    split_seq: u64,
    tails: Vec<Hash384>,
    // A false entry masks a spend marker still present in virtual.
    spends: HashMap<Hash384, bool>,
}

impl QueueDiff {
    pub fn new(virtual_next_seq: u64) -> Self {
        Self { virtual_next_seq, split_seq: virtual_next_seq, tails: Vec::new(), spends: HashMap::new() }
    }

    /// Rewind to an earlier cursor, possibly past the current branch point.
    pub fn truncate_active(&mut self, next_seq: u64) {
        debug_assert!(next_seq <= self.split_seq.strict_add(self.tails.len() as u64));
        self.split_seq = self.split_seq.min(next_seq);
        self.tails.truncate(next_seq.strict_sub(self.split_seq) as usize);
    }

    /// Call once per appended frame. A transition can also append no frame.
    pub fn append_frame(&mut self, tail_hash: Hash384) {
        self.tails.push(tail_hash);
    }

    pub fn apply_spends(&mut self, spends: SpendDiff) {
        self.spends.extend(spends.removed.into_iter().map(|x| (x, false)));
        self.spends.extend(spends.added.into_iter().map(|x| (x, true)));
    }

    /// Stage the winning history in the caller's virtual batch.
    pub fn write_batch<S: QuHashStore>(self, store: &S, batch: &mut S::Batch) -> Result<(), S::Error> {
        let mut seq = self.split_seq;
        for tail in self.tails {
            store.set_active_tail(batch, seq, tail)?;
            seq = seq.strict_add(1);
        }
        if seq < self.virtual_next_seq {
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

    /// Fetch the prefix that [`Queue::apply`](kaspa_quhash::Queue::apply) will inspect for this merge set.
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
            *self.diff.tails.get(index).ok_or(MissingKey::ActiveFrame(seq))?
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
