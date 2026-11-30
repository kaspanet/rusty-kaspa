use std::{
    collections::VecDeque,
    ops::Deref,
    sync::{Arc, OnceLock},
};

use dashmap::DashMap;
use parking_lot::RwLock;

use kaspa_consensus_core::{
    BlockHashMap, BlockHashSet, BlueWorkType, HashKTypeMap, HashMapCustomHasher, KType,
    blockhash::{self, BlockHashExtensions, BlockHashes},
};
use kaspa_database::prelude::{StoreError, StoreErrorPredicates};
use kaspa_hashes::Hash;

use crate::{
    model::{
        services::reachability::{MTReachabilityService, ReachabilityService},
        stores::{
            conflict_zone_coloring::{
                ColoringData, ConflictZoneColoringKey, ConflictZoneColoringStore, ConflictZoneColoringStoreReader,
            },
            headers::HeaderStoreReader,
            reachability::ReachabilityStoreReader,
            relations::RelationsStoreReader,
        },
    },
    processes::{
        dagknight::{topology_iterator::TopologyIterator, umc_voting::ColoringReader},
        difficulty::calc_work,
        ghostdag::{
            mergeset::unordered_mergeset_without_selected_parent,
            ordering::SortableBlock,
            protocol::{ColoringOutput, ColoringState},
        },
        reachability::relations::FutureIntersectRelations,
    },
};

/// A view of one link of the SP chain walked by [`ConflictZoneManager::check_blue_candidate`].
///
/// The zone store's value type [`ColoringData`] is DK-zone-scoped (no interop
/// with the ghostdag protocol's `GhostdagData`), so the GD protocol's
/// `ChainBlock` (a reference wrapper over `GhostdagData`) is replaced by this
/// wrapper over `ColoringData`. The first link borrows the in-flight block
/// (no copy); the rest own `Arc`s from the store.
struct ChainBlock<'a> {
    /// `None` when this link is the new (being-colored) block itself.
    hash: Option<Hash>,
    data: ChainBlockData<'a>,
}

/// The payload of a [`ChainBlock`] (mirrors `kaspa_utils::refs::Refs`, of which
/// only the `Ref`/`Arc` variants are needed here).
enum ChainBlockData<'a> {
    Ref(&'a ColoringData),
    Arc(Arc<ColoringData>),
}

impl Deref for ChainBlockData<'_> {
    type Target = ColoringData;

    fn deref(&self) -> &Self::Target {
        match self {
            ChainBlockData::Ref(r) => r,
            ChainBlockData::Arc(a) => a,
        }
    }
}

/// Granular lock key for k-colouring operations.
/// Uniquely identifies a zone's processing context by its conflict genesis,
/// k-value, and search type.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct KColouringLockKey {
    conflict_genesis: Hash,
    k: KType,
    free_search: bool,
}

impl KColouringLockKey {
    pub fn new(conflict_genesis: Hash, k: KType, free_search: bool) -> Self {
        Self { conflict_genesis, k, free_search }
    }

    pub fn conflict_genesis(&self) -> Hash {
        self.conflict_genesis
    }

    pub fn is_free_search(&self) -> bool {
        self.free_search
    }
}

// Global lock map for granular k-colouring synchronization.
static K_COLOURING_LOCKS: OnceLock<DashMap<KColouringLockKey, Arc<RwLock<()>>>> = OnceLock::new();

fn get_k_colouring_locks() -> &'static DashMap<KColouringLockKey, Arc<RwLock<()>>> {
    K_COLOURING_LOCKS.get_or_init(DashMap::new)
}

/// Cleans up unused locks from the global k-colouring lock map.
/// A lock is considered unused if its Arc strong count is 1 (only the map holds a reference).
fn cleanup_k_colouring_locks() {
    if let Some(locks) = K_COLOURING_LOCKS.get() {
        // TODO[DK]: Track average lock map size as part of metrics for later
        locks.retain(|_, v| Arc::strong_count(v) > 1);
    }
}

// START Copied from GD Manager
// NOTE: This is a copy from GD Manager right now, but the idea here is that it will update k_colouring to
// be more in line with what the paper needs
// Renamed from ghostdag_customized to k_colouring
pub struct ConflictZoneManager<
    C: ConflictZoneColoringStore + ConflictZoneColoringStoreReader,
    O: HeaderStoreReader,
    D: RelationsStoreReader,
    R: ReachabilityStoreReader + Clone,
> {
    k: KType,
    root: Hash,
    free_search: bool,
    coloring_store: Arc<C>,
    headers_store: Arc<O>,
    relations_store: FutureIntersectRelations<D, MTReachabilityService<R>>,
    reachability_service: MTReachabilityService<R>,
}

impl<
    C: ConflictZoneColoringStore + ConflictZoneColoringStoreReader,
    O: HeaderStoreReader,
    D: RelationsStoreReader,
    R: ReachabilityStoreReader + Clone,
> ConflictZoneManager<C, O, D, R>
{
    pub fn new(
        k: KType,
        root: Hash,
        coloring_store: Arc<C>,
        headers_store: Arc<O>,
        relations_store: FutureIntersectRelations<D, MTReachabilityService<R>>,
        reachability_service: MTReachabilityService<R>,
    ) -> Self {
        Self { k, root, free_search: false, coloring_store, headers_store, reachability_service, relations_store }
    }

    pub fn with_free_search(
        k: KType,
        root: Hash,
        coloring_store: Arc<C>,
        headers_store: Arc<O>,
        relations_store: FutureIntersectRelations<D, MTReachabilityService<R>>,
        reachability_service: MTReachabilityService<R>,
        free_search: bool,
    ) -> Self {
        Self { k, root, free_search, coloring_store, headers_store, reachability_service, relations_store }
    }

    pub fn has(&self, pov_hash: Hash) -> bool {
        let key = self.get_key(pov_hash);

        self.coloring_store.has(key).unwrap()
    }

    /// Commit one block's coloring, allocating the conflict's version id at
    /// this evaluation point. A duplicate — a re-visit or a racer that slipped
    /// between the has-check and the store's edge — keeps the existing entry
    /// and its id, and the loser's reserved id burns; a new key reserves the
    /// next id and registers it with the data in one batch.
    pub fn insert(&self, pov_hash: Hash, coloring: Arc<ColoringData>) -> Result<(), StoreError> {
        let key = self.get_key(pov_hash);

        if self.coloring_store.has(key.clone())? {
            return Ok(());
        }
        let version = self.coloring_store.allocate_version()?;
        match self.coloring_store.insert(key, coloring, version) {
            Ok(()) => Ok(()),
            Err(err) if err.is_already_exists() => Ok(()),
            Err(err) => Err(err),
        }
    }

    fn get_key(&self, pov_hash: Hash) -> ConflictZoneColoringKey {
        ConflictZoneColoringKey::new(self.root, pov_hash, self.k, self.free_search)
    }

    pub fn get_blue_score(&self, pov_hash: Hash) -> Result<u64, StoreError> {
        let key = self.get_key(pov_hash);

        Ok(self.coloring_store.get_data(key)?.blue_score)
    }

    pub fn get_blue_work(&self, pov_hash: Hash) -> Result<BlueWorkType, StoreError> {
        let key = self.get_key(pov_hash);

        Ok(self.coloring_store.get_data(key)?.blue_work)
    }

    pub fn get_selected_parent(&self, pov_hash: Hash) -> Result<Hash, StoreError> {
        let key = self.get_key(pov_hash);

        Ok(self.coloring_store.get_data(key)?.selected_parent)
    }

    pub fn get_blues_anticone_sizes(&self, pov_hash: Hash) -> Result<Arc<BlockHashMap<KType>>, StoreError> {
        let key = self.get_key(pov_hash);

        Ok(self.coloring_store.get_data(key)?.blues_anticone_sizes.clone())
    }

    pub fn get_data(&self, pov_hash: Hash) -> Result<Arc<ColoringData>, StoreError> {
        let key = self.get_key(pov_hash);

        self.coloring_store.get_data(key)
    }

    pub fn k_colouring(&self, parents: &[Hash], k: KType, custom_selected_parent: Option<Hash>) -> ColoringData {
        assert!(!parents.is_empty(), "genesis must be added via a call to init");

        // Run the GHOSTDAG parent selection algorithm
        let selected_parent = custom_selected_parent.unwrap_or(self.find_selected_parent(parents.iter().copied()));
        // Handle the special case of origin children first
        if selected_parent.is_origin() {
            // ORIGIN is always a single parent so both blue score and work should remain zero
            return ColoringData::new_with_selected_parent(selected_parent, 1); // k is only a capacity hint here
        }
        // Initialize new GHOSTDAG block data with the selected parent
        let mut new_block_data = ColoringData::new_with_selected_parent(selected_parent, k);
        // Get the mergeset in consensus-agreed topological order (topological here means forward in time from blocks to children)
        let ordered_mergeset = self.ordered_mergeset_without_selected_parent(selected_parent, parents);

        for blue_candidate in ordered_mergeset.iter().cloned() {
            let coloring = self.check_blue_candidate(&new_block_data, blue_candidate, k);

            if let ColoringOutput::Blue(blue_anticone_size, blues_anticone_sizes) = coloring {
                // No k-cluster violation found, we can now set the candidate block as blue
                new_block_data.add_blue(blue_candidate, blue_anticone_size, &blues_anticone_sizes);
            } else {
                new_block_data.add_red(blue_candidate);
            }
        }

        let blue_score = self.get_blue_score(selected_parent).unwrap() + new_block_data.mergeset_blues.len() as u64;

        let added_blue_work: BlueWorkType =
            new_block_data.mergeset_blues.iter().cloned().map(|hash| calc_work(self.headers_store.get_bits(hash).unwrap())).sum();
        let blue_work: BlueWorkType = self.get_blue_work(selected_parent).unwrap() + added_blue_work;

        new_block_data.finalize_coloring_data(blue_score, blue_work);

        new_block_data
    }

    fn check_blue_candidate_with_chain_block(
        &self,
        new_block_data: &ColoringData,
        chain_block: &ChainBlock,
        blue_candidate: Hash,
        candidate_blues_anticone_sizes: &mut BlockHashMap<KType>,
        candidate_blue_anticone_size: &mut KType,
        k: KType,
    ) -> ColoringState {
        // If blue_candidate is in the future of chain_block, it means
        // that all remaining blues are in the past of chain_block and thus
        // in the past of blue_candidate. In this case we know for sure that
        // the anticone of blue_candidate will not exceed K, and we can mark
        // it as blue.
        //
        // The new block is always in the future of blue_candidate, so there's
        // no point in checking it.

        // We check if chain_block is not the new block by checking if it has a hash.
        if let Some(hash) = chain_block.hash
            && self.reachability_service.is_dag_ancestor_of(hash, blue_candidate)
        {
            return ColoringState::Blue;
        }

        // Iterate over blue peers and check for k-cluster violations
        for &peer in chain_block.data.mergeset_blues.iter() {
            // Skip blocks that are in the past of blue_candidate (since they are not in its anticone)
            if self.reachability_service.is_dag_ancestor_of(peer, blue_candidate) {
                continue;
            }

            // Otherwise, peer must be in the anticone of blue_candidate, so we check for k limits.
            // Note that peer cannot be in the future of blue_candidate because we process the mergeset
            // in past-to-future topological order, so even if chain_block == new_block, an existing blue
            // cannot be in the future of a candidate blue

            let peer_blue_anticone_size = self.blue_anticone_size(peer, new_block_data);
            candidate_blues_anticone_sizes.insert(peer, peer_blue_anticone_size);

            *candidate_blue_anticone_size += 1;
            if *candidate_blue_anticone_size > k {
                // k-cluster violation: The candidate's blue anticone exceeded k
                return ColoringState::Red;
            }

            if peer_blue_anticone_size == k {
                // k-cluster violation: A block in candidate's blue anticone already
                // has k blue blocks in its own anticone
                return ColoringState::Red;
            }

            // This is a sanity check that validates that a blue
            // block's blue anticone is not already larger than K.
            assert!(peer_blue_anticone_size <= k, "found blue anticone larger than K");
            // [Crescendo]: this ^ is a valid assert since we are increasing k. Had we decreased k, this line would
            //              need to be removed and the condition above would need to be changed to >= k
        }

        ColoringState::Pending
    }

    /// Returns the blue anticone size of `block` from the worldview of `context`.
    /// Expects `block` to be in the blue set of `context`
    fn blue_anticone_size(&self, block: Hash, context: &ColoringData) -> KType {
        let mut current_blues_anticone_sizes = HashKTypeMap::clone(&context.blues_anticone_sizes);
        let mut current_selected_parent = context.selected_parent;
        loop {
            if let Some(size) = current_blues_anticone_sizes.get(&block) {
                return *size;
            }

            // if current_selected_parent == self.genesis_hash || current_selected_parent == blockhash::ORIGIN {
            //     panic!("block {block} is not in blue set of the given context");
            // }

            current_blues_anticone_sizes = self.get_blues_anticone_sizes(current_selected_parent).unwrap();
            current_selected_parent = self.get_selected_parent(current_selected_parent).unwrap();
        }
    }

    fn check_blue_candidate(&self, new_block_data: &ColoringData, blue_candidate: Hash, k: KType) -> ColoringOutput {
        // The maximum length of new_block_data.mergeset_blues can be K+1 because
        // it contains the selected parent.
        if new_block_data.mergeset_blues.len() as KType == k + 1 {
            return ColoringOutput::Red;
        }

        let mut candidate_blues_anticone_sizes: BlockHashMap<KType> = BlockHashMap::with_capacity(k as usize);
        // Iterate over all blocks in the blue past of the new block that are not in the past
        // of blue_candidate, and check for each one of them if blue_candidate potentially
        // enlarges their blue anticone to be over K, or that they enlarge the blue anticone
        // of blue_candidate to be over K.
        let mut chain_block = ChainBlock { hash: None, data: ChainBlockData::Ref(new_block_data) };
        let mut candidate_blue_anticone_size: KType = 0;

        loop {
            let state = self.check_blue_candidate_with_chain_block(
                new_block_data,
                &chain_block,
                blue_candidate,
                &mut candidate_blues_anticone_sizes,
                &mut candidate_blue_anticone_size,
                k,
            );

            match state {
                ColoringState::Blue => return ColoringOutput::Blue(candidate_blue_anticone_size, candidate_blues_anticone_sizes),
                ColoringState::Red => return ColoringOutput::Red,
                ColoringState::Pending => (), // continue looping
            }

            chain_block = ChainBlock {
                hash: Some(chain_block.data.selected_parent),
                data: ChainBlockData::Arc(self.get_data(chain_block.data.selected_parent).unwrap()),
            }
        }
    }

    fn sort_blocks(&self, blocks: impl IntoIterator<Item = Hash>) -> Vec<Hash> {
        let mut sorted_blocks: Vec<Hash> = blocks.into_iter().collect();
        sorted_blocks.sort_by_cached_key(|block| SortableBlock {
            hash: *block,
            blue_work: self.headers_store.get_header(*block).unwrap().blue_work,
        });
        sorted_blocks
    }

    pub fn ordered_mergeset_without_selected_parent(&self, selected_parent: Hash, parents: &[Hash]) -> Vec<Hash> {
        self.sort_blocks(self.unordered_mergeset_without_selected_parent(selected_parent, parents))
    }

    pub fn unordered_mergeset_without_selected_parent(&self, selected_parent: Hash, parents: &[Hash]) -> BlockHashSet {
        unordered_mergeset_without_selected_parent(&self.relations_store, &self.reachability_service, selected_parent, parents)
    }

    pub fn is_free_search(&self) -> bool {
        self.free_search
    }

    pub fn find_selected_parent(&self, parents: impl IntoIterator<Item = Hash>) -> Hash {
        let selected_parent = parents
            .into_iter()
            .filter_map(|parent| self.get_blue_work(parent).map(|blue_work| SortableBlock { hash: parent, blue_work }).ok())
            .max()
            .unwrap()
            .hash;

        if !self.free_search {
            assert!(
                self.reachability_service.is_chain_ancestor_of(self.root, selected_parent),
                "conflict genesis {} not a chain ancestor of selected parent {}",
                self.root,
                selected_parent
            );
        };

        selected_parent
    }

    pub fn init_root(&self) {
        if !self.has(self.root) {
            self.insert(
                self.root,
                Arc::new(ColoringData::new(
                    0,
                    Default::default(),
                    blockhash::ORIGIN,
                    BlockHashes::new(Vec::new()),
                    BlockHashes::new(Vec::new()),
                    HashKTypeMap::new(BlockHashMap::new()),
                )),
            )
            .unwrap();
        }
    }

    pub fn find_last_known_tips(&self, tips: &[Hash]) -> (Vec<Hash>, BlockHashSet) {
        let mut visited = BlockHashSet::new();
        let mut queue: VecDeque<Hash> = VecDeque::from_iter(tips.iter().copied());

        let mut roots = vec![];

        while let Some(curr) = queue.pop_front() {
            if !visited.insert(curr) {
                continue;
            }

            if !self.free_search && !self.reachability_service.is_chain_ancestor_of(self.root, curr) {
                continue;
            }

            if self.has(curr) {
                roots.push(curr);
            } else {
                for parent in self.relations_store.get_parents(curr).unwrap().iter() {
                    queue.push_back(*parent);
                }
            }
        }

        (roots, visited)
    }

    // Calculates the rank of the subgroup over the region: <root, tips>
    // root = conflict genesis
    // subgroup = the current subgroup
    // tips = all tips in this conflict. part of which is the subgroup
    //
    // CG-scoped: a single fill colors the whole zone (every chain descendant of the
    // conflict genesis). In committed search each block's next chain ancestor above the
    // root is computed per block and bounds its agreeing-parent set; the child expansion
    // gate is the conflict genesis itself, so both conflict sides are colored.
    //
    // Returns the conflict zone manager which gives access to the coloring data of the conflict zone
    pub fn fill_zone_data(&self, tips: &[Hash]) -> BlockHashSet {
        // Acquire lock for this zone fill
        let locks = get_k_colouring_locks();
        let lock_arc = locks
            .entry(KColouringLockKey::new(self.root, self.k, self.free_search))
            .or_insert_with(|| Arc::new(RwLock::new(())))
            .clone();
        let _guard = lock_arc.write();

        self.init_root();

        let (last_known_tips, visited_subdag) = self.find_last_known_tips(tips);

        TopologyIterator::new(&last_known_tips, tips, &*self.headers_store, &self.relations_store, &self.reachability_service)
            .skip_traversal(|&c: &Hash| {
                if self.free_search {
                    !self.reachability_service.try_is_dag_ancestor_of(self.root, c).unwrap_or(false)
                } else {
                    !self.reachability_service.try_is_chain_ancestor_of(self.root, c).unwrap_or(false)
                }
            })
            .for_each(|current_hash| {
                if self.has(current_hash) {
                    return;
                }

                let parents = &self.relations_store.get_parents(current_hash).unwrap();

                // For free_search, select from all parents; for committed search, only from agreeing parents
                let selected_parent = if self.free_search {
                    self.find_selected_parent(parents.iter().copied())
                } else {
                    // The block's own next chain ancestor above the root bounds its
                    // agreeing-parent set (per-block NCA).
                    let next_chain_ancestor_of_current = self.reachability_service.get_next_chain_ancestor(current_hash, self.root);
                    let agreeing_parents = parents
                        .iter()
                        .copied()
                        .filter(|&p| {
                            next_chain_ancestor_of_current == current_hash
                                || self.reachability_service.is_chain_ancestor_of(next_chain_ancestor_of_current, p)
                        })
                        .collect::<Vec<_>>();

                    self.committed_coloring_sanity_check(current_hash, parents, &agreeing_parents, tips, &last_known_tips);

                    self.find_selected_parent(agreeing_parents.iter().copied())
                };

                let current_gd = self.k_colouring(parents, self.k, Some(selected_parent));

                self.insert(current_hash, Arc::new(current_gd)).unwrap();
            });

        // Opportunistically cleanup unused locks after zone fill
        cleanup_k_colouring_locks();

        visited_subdag
    }
    // END Copied from GD Manager

    /// Diagnostic sanity checks for a block being colored. These do not affect the coloring logic;
    /// they only catch processing errors (e.g. a missing parent's coloring data) early, with a
    /// detailed panic message for diagnosis.
    fn committed_coloring_sanity_check(
        &self,
        current_hash: Hash,
        parents: &[Hash],
        agreeing_parents: &[Hash],
        tips: &[Hash],
        last_known_tips: &[Hash],
    ) {
        assert!(
            !agreeing_parents.is_empty(),
            "Expected at least one agreeing parent | current: {:#?} | parents: {:#?}",
            current_hash,
            parents
        );

        // All agreeing parents on the chain path towards one of the tips must have coloring data;
        // finding one without it means an error in processing and must be diagnosed.
        if let Some(&parent) = agreeing_parents
            .iter()
            .find(|&&parent| !self.has(parent) && tips.iter().any(|&tip| self.reachability_service.is_chain_ancestor_of(parent, tip)))
        {
            last_known_tips.iter().filter(|&&lk_tip| self.reachability_service.is_dag_ancestor_of(parent, lk_tip)).for_each(
                |&lk_tip| {
                    println!(
                        "cg: {} | k: {} | fs: {} | parent {} is in the past of a last known tip {}",
                        self.root, self.k, self.free_search, parent, lk_tip
                    );
                },
            );
            panic!(
                "cg: {} | k: {} | fs: {} | last_known_tips: {:?} | Expected agreeing parent to have coloring data | current: {:#?} | missing_parent: {:#?} | curr_parents: {:#?} | tips: {:?}",
                self.root, self.k, self.free_search, last_known_tips, current_hash, parent, parents, tips
            );
        };

        if !agreeing_parents.iter().any(|&parent| self.has(parent)) {
            panic!(
                "cg: {} | k: {} | fs: {} | last_known_tips: {:?} | no agreeing parent with data | current: {:#?} | agreeing_parents: {:#?} | tips: {:?}",
                self.root, self.k, self.free_search, last_known_tips, current_hash, agreeing_parents, tips
            );
        }
    }
}

impl<
    C: ConflictZoneColoringStore + ConflictZoneColoringStoreReader,
    O: HeaderStoreReader,
    D: RelationsStoreReader,
    R: ReachabilityStoreReader + Clone,
> ColoringReader for ConflictZoneManager<C, O, D, R>
{
    fn get_coloring_data(&self, hash: Hash) -> Arc<ColoringData> {
        self.get_data(hash).expect("zone coloring data missing for a chain block that was filled")
    }
}

#[cfg(test)]
#[allow(clippy::arc_with_non_send_sync)]
mod tests {
    use super::*;
    use crate::model::stores::{
        conflict_zone_coloring::MemoryConflictZoneColoringStore, headers::MemoryHeaderStore, reachability::MemoryReachabilityStore,
        relations::MemoryRelationsStore,
    };
    use crate::processes::reachability::tests::{DagBlock, DagBuilder};
    use kaspa_consensus_core::blockhash::ORIGIN;
    use kaspa_consensus_core::header::Header;
    use kaspa_math::Uint192;
    use parking_lot::RwLock;
    use std::cell::RefCell;
    use std::collections::{HashMap, HashSet};
    use std::fs::File;
    use std::str::FromStr;

    #[test]
    fn test_k_colouring_lock_key_new() {
        let cg: Hash = 1_u64.into();
        let k = 5;

        let committed = KColouringLockKey::new(cg, k, false);
        assert_eq!(committed.conflict_genesis(), cg);
        assert!(!committed.is_free_search());

        let free = KColouringLockKey::new(cg, k, true);
        assert_eq!(free.conflict_genesis(), cg);
        assert!(free.is_free_search());
    }

    #[test]
    fn test_k_colouring_lock_key_equality() {
        let cg: Hash = 1_u64.into();
        let other_cg: Hash = 2_u64.into();
        let k1 = 5;
        let k2 = 10;

        let key1 = KColouringLockKey::new(cg, k1, false);
        let key2 = KColouringLockKey::new(cg, k1, false);
        assert_eq!(key1, key2);

        // Different CG should yield different keys
        let key3 = KColouringLockKey::new(other_cg, k1, false);
        assert_ne!(key1, key3);

        // Different K should yield different keys
        let key4 = KColouringLockKey::new(cg, k2, false);
        assert_ne!(key1, key4);

        // Free search key should differ from committed key with same CG and K
        let key5 = KColouringLockKey::new(cg, k1, true);
        assert_ne!(key1, key5);
    }

    #[test]
    fn test_get_k_colouring_locks_singleton() {
        let map1 = get_k_colouring_locks();
        let map2 = get_k_colouring_locks();
        assert!(std::ptr::eq(map1, map2), "get_k_colouring_locks should return the same singleton map");
    }

    #[test]
    fn test_cleanup_k_colouring_locks_removes_unused() {
        let map = get_k_colouring_locks();
        let key = KColouringLockKey::new(100_u64.into(), 5, false);
        let lock = Arc::new(RwLock::new(()));
        map.insert(key.clone(), lock.clone());

        assert!(map.contains_key(&key), "Key should exist in map");

        drop(lock); // Now only 1 strong ref remains (the one in the map)
        cleanup_k_colouring_locks();
        assert!(!map.contains_key(&key), "Unused lock should be cleaned up");
    }

    #[test]
    fn test_cleanup_k_colouring_locks_keeps_used() {
        let map = get_k_colouring_locks();
        let key = KColouringLockKey::new(200_u64.into(), 5, false);
        let lock = Arc::new(RwLock::new(()));
        map.insert(key.clone(), lock.clone());

        // Acquire the lock to simulate active usage
        let _guard = lock.read();
        assert!(map.contains_key(&key), "Key should exist in map");

        cleanup_k_colouring_locks();
        // Should still be present because `_guard` holds an active reference
        assert!(map.contains_key(&key), "Active lock should be preserved");

        drop(_guard);
        drop(lock); // Drop our reference so only the map's reference remains
        cleanup_k_colouring_locks();
        assert!(!map.contains_key(&key), "Lock should be cleaned up after all external references are dropped");
    }

    /// Test that `find_last_known_tips` correctly uses chain ancestry (committed)
    /// vs DAG ancestry (free_search) when traversing back from tips.
    ///
    /// DAG structure:
    ///
    ///         A <= B <= D <= F
    ///          \           /
    ///            \       /
    ///        Z <- C <= E <= W
    ///         \    \      /
    ///           \   \   /
    ///            Y <= X
    ///
    /// Selected parents:
    /// - A: ORIGIN, B: A, D: B, Z: ORIGIN
    /// - C: A (agrees with A), E: C
    /// - Y: Z, X: Y (X's chain is X→Y→Z→ORIGIN, NOT through A)
    /// - F: D, W: E
    ///
    /// Parents:
    /// - A:[ORIGIN], B:[A], D:[B], F:[D,E]
    /// - Z:[ORIGIN], C:[A,Z], E:[C], W:[X,E]
    /// - Y:[Z], X:[Y,C]
    ///
    /// Chain ancestry from A: A→B→D, A→C→E
    /// X is NOT a chain descendant of A
    ///
    /// Records filled for: A, B, C, D, E, Y, Z, X
    /// F and W are tips (no records)
    ///
    /// TEST with tips = [F, W]:
    /// - free_search=false: find_last_known_tips returns [D, E]
    ///   (F→D,E; W→X,E but X is skipped: not a chain descendant of root A,
    ///   so the walk never descends through it)
    /// - free_search=true: find_last_known_tips returns [D, E, X]
    ///   (no chain filter: X has data and is a DAG ancestor of W)
    #[test]
    fn test_find_last_known_tips_uses_correct_ancestry_type() {
        let hash_a: Hash = 1_u64.into(); // root
        let hash_b: Hash = 2_u64.into();
        let hash_d: Hash = 3_u64.into();
        let hash_z: Hash = 4_u64.into();
        let hash_c: Hash = 5_u64.into();
        let hash_e: Hash = 6_u64.into();
        let hash_y: Hash = 7_u64.into();
        let hash_x: Hash = 8_u64.into();
        let hash_f: Hash = 9_u64.into();
        let hash_w: Hash = 10_u64.into();

        let dk_map = RefCell::new(HashMap::new());
        let coloring_store = Arc::new(MemoryConflictZoneColoringStore::new(dk_map.clone()));
        let headers_store = Arc::new(MemoryHeaderStore::new());
        let mut reachability = MemoryReachabilityStore::new();
        let mut relations = MemoryRelationsStore::new();

        // Build DAG
        {
            let mut builder = DagBuilder::new(&mut reachability, &mut relations);
            builder.init();
            builder.add_block(DagBlock::new(hash_a, vec![ORIGIN]));
            builder.add_block(DagBlock::new(hash_z, vec![ORIGIN]));
            builder.add_block_with_selected_parent(DagBlock::new(hash_b, vec![hash_a]), hash_a);
            builder.add_block_with_selected_parent(DagBlock::new(hash_c, vec![hash_a, hash_z]), hash_a);
            builder.add_block_with_selected_parent(DagBlock::new(hash_d, vec![hash_b]), hash_b);
            builder.add_block_with_selected_parent(DagBlock::new(hash_e, vec![hash_c]), hash_c);
            builder.add_block_with_selected_parent(DagBlock::new(hash_y, vec![hash_z]), hash_z);
            builder.add_block_with_selected_parent(DagBlock::new(hash_x, vec![hash_y, hash_c]), hash_y);
            builder.add_block_with_selected_parent(DagBlock::new(hash_f, vec![hash_d, hash_e]), hash_d); // Tip
            builder.add_block_with_selected_parent(DagBlock::new(hash_w, vec![hash_x, hash_e]), hash_e); // Tip

            // Insert headers with valid bits
            for (hash, parents) in [
                (hash_a, vec![]),
                (hash_b, vec![hash_a]),
                (hash_d, vec![hash_b]),
                (hash_z, vec![]),
                (hash_c, vec![hash_a, hash_z]),
                (hash_e, vec![hash_c]),
                (hash_y, vec![hash_z]),
                (hash_x, vec![hash_y, hash_c]),
                (hash_f, vec![hash_d, hash_e]),
                (hash_w, vec![hash_x, hash_e]),
            ] {
                let mut header = Header::from_precomputed_hash(hash, parents);
                header.bits = 0x207fffff;
                headers_store.insert(Arc::new(header));
            }
        }

        let reachability_service = MTReachabilityService::new(Arc::new(RwLock::new(reachability)));
        let relations_service = FutureIntersectRelations::new(relations.clone(), reachability_service.clone(), hash_a);

        // Create both managers sharing the same stores
        let manager_committed = ConflictZoneManager::new(
            0,
            hash_a,
            coloring_store.clone(),
            headers_store.clone(),
            relations_service.clone(),
            reachability_service.clone(),
        );

        let manager_free = ConflictZoneManager::with_free_search(
            0,
            hash_a,
            coloring_store.clone(),
            headers_store.clone(),
            relations_service,
            reachability_service,
            true,
        );

        // Initialize root and fill records for all blocks except tips F and W
        manager_committed.init_root();
        manager_free.init_root();

        // Fill records for non-tip blocks
        for (hash, selected_parent) in [
            (hash_b, hash_a),
            (hash_d, hash_b),
            (hash_z, ORIGIN),
            (hash_c, hash_a),
            (hash_e, hash_c),
            (hash_y, hash_z),
            (hash_x, hash_y),
        ] {
            let cd = ColoringData::new_with_selected_parent(selected_parent, 0);
            manager_committed.insert(hash, Arc::new(cd.clone())).unwrap();
            manager_free.insert(hash, Arc::new(cd)).unwrap();
        }

        // A re-visit through the wrapper keeps its id and burns none.
        let probe = coloring_store.allocate_version().unwrap();
        manager_committed.insert(hash_b, Arc::new(ColoringData::new_with_selected_parent(hash_a, 0))).unwrap();
        assert_eq!(coloring_store.allocate_version().unwrap(), probe + 1, "a re-visit burns no id");

        // Tips are F and W (no records yet)
        let tips = vec![hash_f, hash_w];

        // CG-scoped committed LKT: walk from all tips, skipping blocks that are
        // not chain descendants of root A. X is reached from W but skipped (its
        // chain goes through Z, not A), so the walk never descends through it.
        let (roots_committed, _) = manager_committed.find_last_known_tips(&tips);
        assert_eq!(roots_committed.len(), 2, "Committed LKT should find D and E only");
        assert!(roots_committed.contains(&hash_d));
        assert!(roots_committed.contains(&hash_e));
        assert!(!roots_committed.contains(&hash_x));

        // Free search LKT: no chain filter, so X (has data, DAG ancestor of W) is a root too.
        let (roots_free, _) = manager_free.find_last_known_tips(&tips);
        assert_eq!(roots_free.len(), 3, "Free search should find D, E, X");
        assert!(roots_free.contains(&hash_d));
        assert!(roots_free.contains(&hash_e));
        assert!(roots_free.contains(&hash_x));
    }

    /// Test demonstrating the key difference between free_search and committed search.
    ///
    /// DAG structure:
    ///
    ///        A (conflict genesis)
    ///       / \
    ///      B   Z
    ///      |   |
    ///      C   Y
    ///      | \ |
    ///      D   X
    ///
    ///
    /// The tips are [D, X].
    ///
    /// TEST: When computing X's selected_parent during fill_zone_data:
    /// - In free_search=false (committed): selected_parent must be Y
    ///   (X only agrees with Y, not with C - they don't share a chain ancestor above A)
    /// - In free_search=true: selected_parent considers all parents [Y, C]
    ///   and selects based on blue work (or hash as tiebreaker). In this case, C wins
    #[test]
    fn test_free_search_considers_non_agreeing_parents() {
        use crate::processes::reachability::tests::{DagBlock, DagBuilder};

        let hash_a: Hash = 1_u64.into(); // conflict genesis
        let hash_b: Hash = 2_u64.into();
        let hash_c: Hash = 3_u64.into();
        let hash_d: Hash = 4_u64.into();
        let hash_z: Hash = 5_u64.into();
        let hash_y: Hash = 6_u64.into();
        let hash_x: Hash = 7_u64.into();

        let dk_map = RefCell::new(HashMap::new());
        let coloring_store = Arc::new(MemoryConflictZoneColoringStore::new(dk_map));

        let headers_store = Arc::new(MemoryHeaderStore::new());

        let mut reachability = MemoryReachabilityStore::new();
        let mut relations_store = MemoryRelationsStore::new();

        // Build DAG for committed search
        {
            let mut builder = DagBuilder::new(&mut reachability, &mut relations_store);
            builder.init();
            builder.add_block(DagBlock::new(hash_a, vec![ORIGIN]));
            builder.add_block_with_selected_parent(DagBlock::new(hash_b, vec![hash_a]), hash_a);
            builder.add_block_with_selected_parent(DagBlock::new(hash_c, vec![hash_b]), hash_b);
            builder.add_block_with_selected_parent(DagBlock::new(hash_d, vec![hash_c]), hash_c);
            builder.add_block_with_selected_parent(DagBlock::new(hash_z, vec![hash_a]), hash_a);
            builder.add_block_with_selected_parent(DagBlock::new(hash_y, vec![hash_z]), hash_z);
            builder.add_block_with_selected_parent(DagBlock::new(hash_x, vec![hash_y, hash_c]), hash_y);

            let insert_header_with_work =
                |hash: Hash, parents: Vec<Hash>, bits: u32, store: &Arc<MemoryHeaderStore>, blue_work: BlueWorkType| {
                    let mut header = Header::from_precomputed_hash(hash, parents);
                    header.bits = bits;
                    header.blue_work = blue_work;
                    store.insert(Arc::new(header));
                };

            insert_header_with_work(hash_a, vec![], 0x207fffff, &headers_store, 0.into());
            // Note the higher bits here to make this side have higher blue work, but not be the committed side
            insert_header_with_work(hash_b, vec![hash_a], 0x204fffff, &headers_store, 1.into());
            insert_header_with_work(hash_c, vec![hash_b], 0x207fffff, &headers_store, 3.into());
            insert_header_with_work(hash_d, vec![hash_b], 0x207fffff, &headers_store, 4.into());

            insert_header_with_work(hash_z, vec![hash_a], 0x207fffff, &headers_store, 1.into());
            insert_header_with_work(hash_y, vec![hash_z], 0x207fffff, &headers_store, 2.into());
            insert_header_with_work(hash_x, vec![hash_c, hash_y], 0x207fffff, &headers_store, 6.into());
        }

        let reachability_service = MTReachabilityService::new(Arc::new(RwLock::new(reachability)));
        let relations_service = FutureIntersectRelations::new(relations_store.clone(), reachability_service.clone(), hash_a);

        // Create committed manager (free_search = false)
        let manager_committed = ConflictZoneManager::new(
            0,
            hash_a,
            coloring_store.clone(),
            headers_store.clone(),
            relations_service.clone(),
            reachability_service.clone(),
        );

        // Create free search manager (free_search = true)
        let manager_free = ConflictZoneManager::with_free_search(
            0,
            hash_a,
            coloring_store,
            headers_store,
            relations_service,
            reachability_service,
            true,
        );
        assert!(manager_free.is_free_search(), "Manager should have free_search=true");

        // Pre-populate the store with blocks (simulating that they were already processed)
        // For committed search
        manager_committed.init_root();

        // Now fill zone data (single CG-scoped fill over all tips)
        let tips = vec![hash_x, hash_d];
        manager_committed.fill_zone_data(&tips);
        manager_free.fill_zone_data(&tips);

        // Get X's selected parent from both managers
        let committed_sp = manager_committed.get_selected_parent(hash_x).unwrap();
        let free_sp = manager_free.get_selected_parent(hash_x).unwrap();

        assert_eq!(committed_sp, hash_y, "In committed search, X's selected parent must be Y (the only agreeing parent)");

        // In free search, X can select any parent and is expected to select C due to higher blue work (even if not agreeing)
        assert_eq!(
            free_sp, hash_c,
            "In free search, X's selected parent should be C (selected from all parents, wins by higher work)"
        );
    }

    /// (id, parents, blue_work, bits, blue_score, daa_score, selected_parent)
    type JsonTestBlock<SP = Hash> = (Hash, Vec<Hash>, Uint192, u32, u64, u64, SP);

    #[test]
    fn test_czm_lkt_correctness() {
        let mut reachability = MemoryReachabilityStore::new();
        let mut relations = MemoryRelationsStore::new();
        let headers_store = Arc::new(MemoryHeaderStore::new());

        let dk_map = RefCell::new(HashMap::new());
        let coloring_store = Arc::new(MemoryConflictZoneColoringStore::new(dk_map.clone()));

        let mut builder = DagBuilder::new(&mut reachability, &mut relations);
        builder.init();

        let mut add_block = |hash, parents: Vec<Hash>, blue_work, bits, blue_score, daa_score, selected_parent: Hash| -> Hash {
            let mut header = Header::from_precomputed_hash(hash, parents.clone());
            header.bits = bits;
            header.blue_work = blue_work;
            header.blue_score = blue_score;
            header.daa_score = daa_score;
            headers_store.insert(Arc::new(header));

            builder.add_block_with_selected_parent(DagBlock::new(hash, parents.clone()), selected_parent);
            hash
        };

        let json_filename = "test_conflict_lkt.json";
        let file = File::open(json_filename).expect("Unable to open JSON file");
        let json_data: serde_json::Value = serde_json::from_reader(file).expect("Unable to parse JSON");

        let tips: Vec<Hash> =
            json_data["tips"].as_array().unwrap().iter().map(|t| Hash::from_str(t.as_str().unwrap()).unwrap()).collect();

        let blocks = json_data["blocks"].as_array().expect("Blocks is not an array");

        let test_blocks: Vec<JsonTestBlock> = blocks
            .iter()
            .map(|block| {
                let id = Hash::from_str(block["id"].as_str().unwrap()).unwrap();
                let parents: Vec<Hash> = if block["parents"].as_array().map(|a| a.is_empty()).unwrap_or(false) {
                    vec![ORIGIN]
                } else {
                    block["parents"].as_array().unwrap().iter().map(|p| Hash::from_str(p.as_str().unwrap()).unwrap()).collect()
                };
                let blue_work = Uint192::from_u64(block["blue_work"].as_str().unwrap().parse::<u64>().unwrap());
                let bits = u32::from_str_radix(block["bits"].as_str().unwrap(), 16).unwrap();
                let blue_score = u64::from_str(block["blue_score"].as_str().unwrap()).unwrap();
                let daa_score = u64::from_str(block["daa_score"].as_str().unwrap()).unwrap();
                let selected_parent = if block["selected_parent"].is_null() {
                    ORIGIN
                } else {
                    Hash::from_str(block["selected_parent"].as_str().unwrap()).unwrap()
                };
                (id, parents, blue_work, bits, blue_score, daa_score, selected_parent)
            })
            .collect();

        let mut test_blocks = test_blocks;

        test_blocks.sort_by_key(|(_, _, blue_work, _, _, _, _)| *blue_work);

        for (hash, parents, blue_work, bits, blue_score, daa_score, selected_parent) in &test_blocks {
            add_block(*hash, parents.clone(), *blue_work, *bits, *blue_score, *daa_score, *selected_parent);
        }

        let conflict_genesis = Hash::from_str("057554b30009254cc93b2bbadc84d084b148edfe65d58a3b95476062c65b129d").unwrap();

        let reachability_service = MTReachabilityService::new(Arc::new(RwLock::new(reachability)));
        let fir_relations = FutureIntersectRelations::new(relations, reachability_service.clone(), conflict_genesis);

        let czm =
            ConflictZoneManager::new(1, conflict_genesis, coloring_store, headers_store.clone(), fir_relations, reachability_service);

        println!("lkt before fill: {:?}", czm.find_last_known_tips(&tips).0);
        czm.fill_zone_data(&tips);
        println!("lkt after fill: {:?}", czm.find_last_known_tips(&tips).0);
    }

    #[test]
    fn test_czm_lkt_correctness_2() {
        let mut reachability = MemoryReachabilityStore::new();
        let mut relations = MemoryRelationsStore::new();
        let headers_store = Arc::new(MemoryHeaderStore::new());

        let dk_map = RefCell::new(HashMap::new());
        let coloring_store = Arc::new(MemoryConflictZoneColoringStore::new(dk_map.clone()));

        let json_filename = "test_captured_k5.json";
        let file = File::open(json_filename).expect("Unable to open JSON file");
        let json_data: serde_json::Value = serde_json::from_reader(file).expect("Unable to parse JSON");

        let tips: Vec<Hash> =
            json_data["tips"].as_array().unwrap().iter().map(|t| Hash::from_str(t.as_str().unwrap()).unwrap()).collect();
        let conflict_genesis = Hash::from_str(json_data["conflict_genesis"].as_str().unwrap()).unwrap();

        // (id, parents, blue_work, bits, blue_score, daa_score, selected_parent)
        let mut test_blocks: Vec<JsonTestBlock<Option<Hash>>> = json_data["blocks"]
            .as_array()
            .unwrap()
            .iter()
            .map(|block| {
                let id = Hash::from_str(block["id"].as_str().unwrap()).unwrap();
                let parents: Vec<Hash> =
                    block["parents"].as_array().unwrap().iter().map(|p| Hash::from_str(p.as_str().unwrap()).unwrap()).collect();
                let blue_work = Uint192::from_u64(block["blue_work"].as_str().unwrap().parse::<u64>().unwrap());
                // bits may be "0x"-prefixed (captured zones) or bare hex
                let bits = u32::from_str_radix(block["bits"].as_str().unwrap().trim_start_matches("0x"), 16).unwrap();
                let blue_score = u64::from_str(block["blue_score"].as_str().unwrap()).unwrap();
                let daa_score = u64::from_str(block["daa_score"].as_str().unwrap()).unwrap();
                let selected_parent = block["selected_parent"].as_str().map(|s| Hash::from_str(s).unwrap());
                (id, parents, blue_work, bits, blue_score, daa_score, selected_parent)
            })
            .collect();

        // Stand-in blocks for selected parents that are referenced but not in the file
        let known: HashSet<Hash> = test_blocks.iter().map(|(id, ..)| *id).collect();
        let mut external_sps: Vec<Hash> = vec![];
        for sp in test_blocks.iter().filter_map(|(_, _, _, _, _, _, sp)| *sp) {
            if !known.contains(&sp) && !external_sps.contains(&sp) {
                external_sps.push(sp);
            }
        }
        for sp in external_sps {
            // copy the header fields of the first block that references this SP
            let (bw, bits, blue_score, daa_score) = test_blocks
                .iter()
                .find(|(_, _, _, _, _, _, sp_ref)| sp_ref.as_ref() == Some(&sp))
                .map(|(_, _, bw, bits, bs, ds, _)| (*bw, *bits, *bs, *ds))
                .expect("stand-in should have a referrer");
            test_blocks.push((sp, vec![], bw, bits, blue_score, daa_score, None));
        }

        test_blocks.sort_by_key(|(_, _, blue_work, _, _, _, _)| *blue_work);

        let mut builder = DagBuilder::new(&mut reachability, &mut relations);
        builder.init();

        // Insert in topological order (a block only once all its parents are in)
        let mut remaining = test_blocks;
        let mut added: HashSet<Hash> = HashSet::new();
        while let Some(pos) = remaining.iter().position(|(_, parents, ..)| parents.iter().all(|p| p.is_origin() || added.contains(p)))
        {
            let (hash, mut parents, blue_work, bits, blue_score, daa_score, selected_parent) = remaining.remove(pos);
            if parents.is_empty() {
                parents.push(ORIGIN);
            }
            let chain_parent = match selected_parent {
                Some(sp) if parents.contains(&sp) => sp,
                Some(sp) => {
                    // SP filtered out of the zone's parent list: restore it
                    parents.push(sp);
                    sp
                }
                None if parents.len() == 1 => parents[0],
                None => parents.iter().max_by_key(|p| headers_store.get_header(**p).unwrap().blue_work).copied().unwrap(),
            };

            let mut header = Header::from_precomputed_hash(hash, parents.clone());
            header.bits = bits;
            header.blue_work = blue_work;
            header.blue_score = blue_score;
            header.daa_score = daa_score;
            headers_store.insert(Arc::new(header));

            builder.add_block_with_selected_parent(DagBlock::new(hash, parents), chain_parent);
            added.insert(hash);
        }
        assert!(remaining.is_empty(), "DAG is not acyclic: {remaining:?}");

        let reachability_service = MTReachabilityService::new(Arc::new(RwLock::new(reachability)));
        let fir_relations = FutureIntersectRelations::new(relations, reachability_service.clone(), conflict_genesis);

        let czm =
            ConflictZoneManager::new(5, conflict_genesis, coloring_store, headers_store.clone(), fir_relations, reachability_service);

        // The captured last-known tips; their LCA is the conflict genesis
        let lkt_tips: Vec<Hash> = [
            "7060636f8d0df73776bcb313bf1d82eaacb3e73019f992b160a8c399f8fc0668",
            "8e742298cd2c0b52fe3d15500ed22bb751fdbfbc3877004f63f5bb88b44d2f53",
            "ecff100eb4017c319a57536cdec0297cc4fcf0b62629cd704506eec7cdfbaf4f",
            "11b3b68baddf89943c302fed1d1a9cb6ab0a2ae6d977f68a67f74aee62caca34",
            "91015a3c99995f8eb65622833aba4ca8842604c28b5b5b1e714c03266f965020",
            "e834b5f79d3f9e626fb1c3dd773a7f2cf5a25268b5dfde61b6effcd9913e41f5",
            "320c2bd043a480994503b9d35abb85654e788a261d2f2c37dbb0184910f301fe",
            "57a75061912b083b0950b91fd517edd331b39148796254cfdfa1d76bcc6c5094",
        ]
        .iter()
        .map(|s| Hash::from_str(s).unwrap())
        .collect();

        let (lkt, zone) = lkt_snapshot(&czm, &lkt_tips, &tips);
        println!("lkt base: lkt={:?} zone={:?}", lkt, zone);

        // A single CG-scoped fill over all zone tips
        czm.fill_zone_data(&tips);
        let (lkt, zone) = lkt_snapshot(&czm, &lkt_tips, &tips);
        println!("lkt after all-tips fill: lkt={:?} zone={:?}", lkt, zone);
    }

    /// Inserts headers with the standard test bits for a list of (hash, parents) blocks.
    fn insert_test_headers(headers_store: &Arc<MemoryHeaderStore>, blocks: &[(Hash, Vec<Hash>)]) {
        for (hash, parents) in blocks {
            let mut header = Header::from_precomputed_hash(*hash, parents.clone());
            header.bits = 0x207fffff;
            headers_store.insert(Arc::new(header));
        }
    }

    /// A single CG-scoped committed fill colors the ENTIRE zone: every block that is a
    /// chain descendant of the conflict genesis (both conflict sides), not just the
    /// region of one subgroup's NCA. Cross-reference shape: side B (b -> b1) and side A
    /// (a -> a1 -> a2) with a1 cross-referencing b1.
    #[test]
    fn test_cg_scoped_fill_colors_whole_zone() {
        let r: Hash = 1_u64.into();
        let b: Hash = 2_u64.into();
        let b1: Hash = 3_u64.into();
        let a: Hash = 4_u64.into();
        let a1: Hash = 5_u64.into();
        let a2: Hash = 6_u64.into();

        let dk_map = RefCell::new(HashMap::new());
        let coloring_store = Arc::new(MemoryConflictZoneColoringStore::new(dk_map));
        let headers_store = Arc::new(MemoryHeaderStore::new());
        let mut reachability = MemoryReachabilityStore::new();
        let mut relations = MemoryRelationsStore::new();

        {
            let mut builder = DagBuilder::new(&mut reachability, &mut relations);
            builder.init();
            builder.add_block(DagBlock::new(r, vec![ORIGIN]));
            builder.add_block_with_selected_parent(DagBlock::new(b, vec![r]), r);
            builder.add_block_with_selected_parent(DagBlock::new(a, vec![r]), r);
            builder.add_block_with_selected_parent(DagBlock::new(b1, vec![b]), b);
            builder.add_block_with_selected_parent(DagBlock::new(a1, vec![a, b1]), a);
            builder.add_block_with_selected_parent(DagBlock::new(a2, vec![a1]), a1);
        }
        insert_test_headers(
            &headers_store,
            &[(r, vec![ORIGIN]), (b, vec![r]), (b1, vec![b]), (a, vec![r]), (a1, vec![a, b1]), (a2, vec![a1])],
        );

        let reachability_service = MTReachabilityService::new(Arc::new(RwLock::new(reachability)));
        let relations_service = FutureIntersectRelations::new(relations, reachability_service.clone(), r);

        let czm = ConflictZoneManager::new(0, r, coloring_store, headers_store, relations_service, reachability_service);

        // One fill over all tips colors both sides (an NCA-scoped fill would have left
        // the other side's blocks uncolored).
        czm.fill_zone_data(&[b1, a2]);

        for block in [r, b, b1, a, a1, a2] {
            assert!(czm.has(block), "block {block:?} must be colored by the whole-zone fill");
        }
        // SP selection is per-block NCA: the cross-referencing a1 still picks a (not b1).
        assert_eq!(czm.get_selected_parent(b1).unwrap(), b);
        assert_eq!(czm.get_selected_parent(a1).unwrap(), a);
        assert_eq!(czm.get_selected_parent(a2).unwrap(), a1);
    }

    fn lkt_snapshot<
        C: ConflictZoneColoringStore + ConflictZoneColoringStoreReader,
        O: HeaderStoreReader,
        D: RelationsStoreReader,
        R: ReachabilityStoreReader + Clone,
    >(
        czm: &ConflictZoneManager<C, O, D, R>,
        lkt_tips: &[Hash],
        zone_tips: &[Hash],
    ) -> (Vec<Hash>, Vec<Hash>) {
        (czm.find_last_known_tips(lkt_tips).0, czm.find_last_known_tips(zone_tips).0)
    }

    /// Store stub that loses a race at the store edge: `has` answers false (so
    /// the wrapper allocates) while `insert` rejects with `KeyAlreadyExists`,
    /// the state a concurrent writer of the same key would leave behind.
    struct RacingColoringStore;

    impl ConflictZoneColoringStoreReader for RacingColoringStore {
        fn get_selected_parent(&self, _key: ConflictZoneColoringKey) -> Result<Hash, StoreError> {
            unimplemented!()
        }

        fn get_data(&self, _key: ConflictZoneColoringKey) -> Result<Arc<ColoringData>, StoreError> {
            unimplemented!()
        }

        fn has(&self, _key: ConflictZoneColoringKey) -> Result<bool, StoreError> {
            Ok(false)
        }
    }

    impl ConflictZoneColoringStore for RacingColoringStore {
        fn allocate_version(&self) -> Result<u64, StoreError> {
            Ok(7)
        }

        fn insert(&self, _key: ConflictZoneColoringKey, _data: Arc<ColoringData>, _version: u64) -> Result<(), StoreError> {
            Err(StoreError::KeyAlreadyExists("raced".to_string()))
        }

        fn delete(&self, _key: ConflictZoneColoringKey) -> Result<(), StoreError> {
            unimplemented!()
        }

        fn delete_rooted_range(&self, _batch: &mut rocksdb::WriteBatch, _hash: Hash) -> Result<u32, StoreError> {
            unimplemented!()
        }
    }

    /// A duplicate that slips between the wrapper's has-check and the store's
    /// edge is a success, not an error: the racer's entry and its id stand,
    /// the loser's reserved id burns, and the caller keeps filling.
    #[test]
    fn test_racy_duplicate_insert_maps_to_ok() {
        let hash_a: Hash = 1_u64.into();
        let reachability = MemoryReachabilityStore::new();
        let relations = MemoryRelationsStore::new();
        let reachability_service = MTReachabilityService::new(Arc::new(parking_lot::RwLock::new(reachability)));
        let relations_service = FutureIntersectRelations::new(relations, reachability_service.clone(), hash_a);
        let manager = ConflictZoneManager::new(
            0,
            hash_a,
            Arc::new(RacingColoringStore),
            Arc::new(MemoryHeaderStore::new()),
            relations_service,
            reachability_service,
        );

        let data = Arc::new(ColoringData::new_with_selected_parent(hash_a, 0));
        manager.insert(2_u64.into(), data).expect("a racy duplicate keeps the winner's entry and reports success");
    }
}
