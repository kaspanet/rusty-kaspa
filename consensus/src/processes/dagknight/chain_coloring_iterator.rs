use std::collections::BinaryHeap;

use kaspa_hashes::Hash;

use crate::{
    model::stores::{
        conflict_zone_coloring::{ColoringData, ColoringKind},
        headers::HeaderStoreReader,
    },
    processes::{dagknight::umc_voting::ColoringReader, ghostdag::ordering::SortableBlock},
};

/// Lazy future-to-past iterator over the blue set of a colouring: the mergeset blues
/// of `coloring` itself and of every chain block along its selected-parent chain down
/// to `root`, the chain blocks, and `root` (yielded last).
///
/// Blocks are yielded by descending `SortableBlock` key (blue work, then hash), the
/// same order as sorting the collected set: blue work strictly increases along parent
/// edges, so every record sorts above its own mergeset blues. A chain record is read
/// only once its chain block is pulled, never ahead. The heap holds at most 2k+1
/// blocks at width k: expanding one record pushes at most k+1 mergeset blues, and at
/// most k blues of later chain records are still buffered, being concurrent with the
/// popped chain block. The stream's length equals the colouring's `blue_score`: each
/// chain record's score is its parent's score plus its mergeset-blues count, which
/// counts exactly the blocks streamed.
pub struct ChainColoringIterator<'a, R: ColoringReader, H: HeaderStoreReader> {
    root: Hash,
    chain_hash: Hash,
    chain_kind: ColoringKind,
    heap: BinaryHeap<SortableBlock>,
    coloring_reader: &'a R,
    headers_store: &'a H,
}

impl<'a, R: ColoringReader, H: HeaderStoreReader> ChainColoringIterator<'a, R, H> {
    /// Iterates the blue set of `coloring` future-to-past. `coloring.selected_anchor`
    /// must start a selected-anchor chain that reaches `root`.
    pub fn new(coloring: &ColoringData, root: Hash, coloring_reader: &'a R, headers_store: &'a H) -> Self {
        let mut it = Self {
            root,
            chain_hash: coloring.selected_anchor,
            chain_kind: coloring.anchor_kind,
            heap: BinaryHeap::with_capacity(coloring.blues.len() + 1),
            coloring_reader,
            headers_store,
        };
        for &blue in coloring.blues.iter() {
            it.heap.push(it.sortable_block(blue));
        }
        it
    }

    /// Returns the block's [`SortableBlock`] key, ordering blocks by blue work and then hash.
    fn sortable_block(&self, block: Hash) -> SortableBlock {
        SortableBlock::new(block, self.headers_store.get_header(block).unwrap().blue_work)
    }
}

impl<'a, R: ColoringReader, H: HeaderStoreReader> Iterator for ChainColoringIterator<'a, R, H> {
    type Item = Hash;

    fn next(&mut self) -> Option<Hash> {
        let record = self.heap.pop()?;
        let block = record.hash;
        if block == self.chain_hash && block != self.root {
            let data = self.coloring_reader.get_coloring_data(block, self.chain_kind);
            self.chain_hash = data.selected_anchor;
            self.chain_kind = data.anchor_kind;
            for &blue in data.blues.iter() {
                let blue = self.sortable_block(blue);
                debug_assert!(blue < record, "mergeset blues sort below their record");
                self.heap.push(blue);
            }
        }
        Some(block)
    }
}
