use super::protocol::GhostdagManager;
use crate::model::stores::ghostdag::GhostdagStoreReader;
use crate::model::stores::relations::RelationsStoreReader;
use crate::model::{services::reachability::ReachabilityService, stores::headers::HeaderStoreReader};
use crate::processes::reachability::ReachabilityError;
use CheckedMergesetError::{Reachability, RelatedParents};
use kaspa_consensus_core::{BlockHashSet, HashMapCustomHasher};
use kaspa_hashes::Hash;
use std::collections::VecDeque;

pub fn unordered_mergeset_without_selected_parent<S: RelationsStoreReader + ?Sized, U: ReachabilityService + ?Sized>(
    relations: &S,
    reachability: &U,
    selected_parent: Hash,
    parents: &[Hash],
) -> BlockHashSet {
    let mut queue: VecDeque<_> = parents.iter().copied().filter(|p| p != &selected_parent).collect();
    let mut mergeset: BlockHashSet = queue.iter().copied().collect();
    let mut past = BlockHashSet::new();

    while let Some(current) = queue.pop_front() {
        let current_parents = relations.get_parents(current).unwrap();

        // For each parent of the current block we check whether it is in the past of the selected parent. If not,
        // we add it to the resulting merge-set and queue it for further processing.
        for parent in current_parents.iter() {
            if mergeset.contains(parent) || past.contains(parent) {
                continue;
            }

            if reachability.is_dag_ancestor_of(*parent, selected_parent) {
                past.insert(*parent);
                continue;
            }

            mergeset.insert(*parent);
            queue.push_back(*parent);
        }
    }

    mergeset
}

/// Why a checked merge-set walk rejected a block's declared parents.
#[derive(Debug)]
pub(crate) enum CheckedMergesetError {
    /// Duplicate hashes, or the edge that exposes a relation between declared parents.
    RelatedParents(Hash, Hash),
    /// A reachability query failed. The walk handles untrusted parents, so it reports this rather than panicking.
    Reachability(ReachabilityError),
}

/// Build the ordinary merge set while verifying that the declared parents form an antichain.
/// All reachability queries concern blocks already in the DAG; the new block has no reachability entry yet.
/// A non-selected parent in the selected parent's past is caught at the start. Any other
/// ancestor relation between declared parents is exposed by an edge in the backward walk.
/// Returns duplicate hashes or the edge that exposes a relation between declared parents,
/// or the reachability error that stopped the walk.
fn checked_unordered_mergeset_without_selected_parent<S: RelationsStoreReader + ?Sized, U: ReachabilityService + ?Sized>(
    relations: &S,
    reachability: &U,
    selected_parent: Hash,
    parents: &[Hash],
) -> Result<BlockHashSet, CheckedMergesetError> {
    // Keep the complete declared set, including the selected parent, so the walk can recognize
    // an edge into any declared parent before deduplication.
    let mut declared_parents = BlockHashSet::new();
    for &parent in parents {
        if !declared_parents.insert(parent) {
            return Err(RelatedParents(parent, parent));
        }
    }

    // The walk starts at each non-selected parent, so it cannot discover that a starting
    // parent is itself in the selected parent's past. Reject those relations before seeding the queue.
    for parent in parents.iter().copied().filter(|p| p != &selected_parent) {
        if reachability.try_is_dag_ancestor_of(parent, selected_parent).map_err(Reachability)? {
            return Err(RelatedParents(parent, selected_parent));
        }
    }

    let mut queue: VecDeque<_> = parents.iter().copied().filter(|p| p != &selected_parent).collect();
    let mut mergeset: BlockHashSet = queue.iter().copied().collect();
    let mut past = BlockHashSet::new();

    while let Some(current) = queue.pop_front() {
        let current_parents = relations.get_parents(current).unwrap();

        // For each parent of the current block we check whether it is in the past of the selected parent. If not,
        // we add it to the resulting merge-set and queue it for further processing.
        for parent in current_parents.iter() {
            // An edge into a declared parent proves that it is an ancestor of one of the
            // starting parents.
            if declared_parents.contains(parent) {
                return Err(RelatedParents(*parent, current));
            }
            if mergeset.contains(parent) || past.contains(parent) {
                continue;
            }

            if reachability.try_is_dag_ancestor_of(*parent, selected_parent).map_err(Reachability)? {
                past.insert(*parent);
                continue;
            }

            mergeset.insert(*parent);
            queue.push_back(*parent);
        }
    }

    Ok(mergeset)
}

impl<T: GhostdagStoreReader, S: RelationsStoreReader, U: ReachabilityService, V: HeaderStoreReader> GhostdagManager<T, S, U, V> {
    pub fn ordered_mergeset_without_selected_parent(&self, selected_parent: Hash, parents: &[Hash]) -> Vec<Hash> {
        self.sort_blocks(self.unordered_mergeset_without_selected_parent(selected_parent, parents))
    }

    pub fn unordered_mergeset_without_selected_parent(&self, selected_parent: Hash, parents: &[Hash]) -> BlockHashSet {
        unordered_mergeset_without_selected_parent(&self.relations_store, &self.reachability_service, selected_parent, parents)
    }

    pub(crate) fn checked_unordered_mergeset_without_selected_parent(
        &self,
        selected_parent: Hash,
        parents: &[Hash],
    ) -> Result<BlockHashSet, CheckedMergesetError> {
        checked_unordered_mergeset_without_selected_parent(&self.relations_store, &self.reachability_service, selected_parent, parents)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        model::stores::{reachability::MemoryReachabilityStore, relations::MemoryRelationsStore},
        processes::reachability::tests::{DagBlock, DagBuilder},
    };
    use kaspa_consensus_core::blockhash::ORIGIN;

    #[test]
    fn checked_mergeset_detects_related_parents() {
        let mut reachability = MemoryReachabilityStore::new();
        let mut relations = MemoryRelationsStore::new();
        let mut builder = DagBuilder::new(&mut reachability, &mut relations);
        builder.init();
        for (block, parents) in [
            (1, vec![ORIGIN]),
            (2, vec![1.into()]),
            (3, vec![1.into()]),
            (4, vec![2.into()]),
            (5, vec![3.into()]),
            (6, vec![4.into()]),
        ] {
            builder.add_block(DagBlock::new(block.into(), parents));
        }
        for block in 7u64..71 {
            builder.add_block(DagBlock::new(block.into(), vec![1.into()]));
        }

        let checked = |selected: u64, parents: &[u64]| {
            let parents = parents.iter().copied().map(Hash::from).collect::<Vec<_>>();
            checked_unordered_mergeset_without_selected_parent(&relations, &reachability, selected.into(), &parents).map_err(|err| {
                match err {
                    CheckedMergesetError::RelatedParents(a, b) => (a, b),
                    CheckedMergesetError::Reachability(err) => panic!("unexpected reachability error: {err}"),
                }
            })
        };

        assert_eq!(checked(4, &[4, 4]), Err((4.into(), 4.into())));
        assert_eq!(checked(4, &[4, 2]), Err((2.into(), 4.into())));
        assert_eq!(checked(2, &[2, 4]), Err((2.into(), 4.into())));
        // Block 4 witnesses the path from declared parent 6 back to declared parent 2.
        assert_eq!(checked(3, &[3, 6, 2]), Err((2.into(), 4.into())));

        let accepted = checked(4, &[4, 5]).unwrap();
        assert_eq!(accepted, BlockHashSet::from_iter([3.into(), 5.into()]));
        assert_eq!(accepted, unordered_mergeset_without_selected_parent(&relations, &reachability, 4.into(), &[4.into(), 5.into()]));

        let wide_parents = (7u64..71).collect::<Vec<_>>();
        assert_eq!(checked(7, &wide_parents).unwrap().len(), wide_parents.len() - 1);
    }

    #[test]
    fn checked_mergeset_returns_reachability_errors() {
        let mut reachability = MemoryReachabilityStore::new();
        let mut relations = MemoryRelationsStore::new();
        let mut builder = DagBuilder::new(&mut reachability, &mut relations);
        builder.init();
        builder.add_block(DagBlock::new(1.into(), vec![ORIGIN]));

        // Block 2 has no reachability data, so the query fails. The walk must report this instead of panicking.
        let parents = [1.into(), 2.into()];
        let result = checked_unordered_mergeset_without_selected_parent(&relations, &reachability, 1.into(), &parents);
        assert!(matches!(result, Err(CheckedMergesetError::Reachability(_))), "{result:?}");
    }
}
