use std::{
    collections::{BinaryHeap, VecDeque},
    sync::{Arc, OnceLock},
};

use dashmap::DashMap;
use parking_lot::RwLock;

use kaspa_consensus_core::{
    BlockHashSet, BlueWorkType, HashMapCustomHasher, KType,
    blockhash::{self, BlockHashes},
};
use kaspa_database::prelude::{BatchDbWriter, StoreError};
use kaspa_hashes::Hash;
use num_traits::Zero;
use rocksdb::WriteBatch;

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
        dagknight::{
            AncestryProbe, AppendableSegmentTreeApi, Arrival, OpenTree, TreeBuilder,
            topology_iterator::TopologyIterator,
            umc_tree::{PublishedVersion, UmcTreeStore, UmcTreeStores},
            umc_voting::{ColoringReader, ForeignRedsSubgroup, SignedWork, foreign_reds, merged_blues},
        },
        difficulty::calc_work,
        ghostdag::ordering::SortableBlock,
        reachability::relations::FutureIntersectRelations,
    },
};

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
pub struct ConflictZoneManager<
    C: ConflictZoneColoringStore + ConflictZoneColoringStoreReader,
    O: HeaderStoreReader,
    D: RelationsStoreReader + Clone,
    R: ReachabilityStoreReader + Clone,
    U: UmcTreeStore<Hash, SignedWork> + Send + Sync = UmcTreeStores<Hash, SignedWork>,
> {
    k: KType,
    root: Hash,
    free_search: bool,
    coloring_store: Arc<C>,
    headers_store: Arc<O>,
    relations_store: FutureIntersectRelations<D, MTReachabilityService<R>>,
    reachability_service: MTReachabilityService<R>,
    /// UMC tree store every committed coloring's state publishes through. Free
    /// search registers colorings only and holds none.
    tree_store: Option<Arc<U>>,
}

impl<
    C: ConflictZoneColoringStore + ConflictZoneColoringStoreReader,
    O: HeaderStoreReader,
    D: RelationsStoreReader + Clone,
    R: ReachabilityStoreReader + Clone,
    U: UmcTreeStore<Hash, SignedWork> + Send + Sync,
> ConflictZoneManager<C, O, D, R, U>
{
    pub fn new(
        k: KType,
        root: Hash,
        coloring_store: Arc<C>,
        headers_store: Arc<O>,
        relations_store: FutureIntersectRelations<D, MTReachabilityService<R>>,
        reachability_service: MTReachabilityService<R>,
        tree_store: Arc<U>,
    ) -> Self {
        Self {
            k,
            root,
            free_search: false,
            coloring_store,
            headers_store,
            reachability_service,
            relations_store,
            tree_store: Some(tree_store),
        }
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
        Self { k, root, free_search, coloring_store, headers_store, reachability_service, relations_store, tree_store: None }
    }

    pub fn has(&self, pov_hash: Hash) -> bool {
        let key = self.get_key(pov_hash);

        self.coloring_store.has(key).unwrap()
    }

    /// Commit the coloring of an uncolored block, allocating the conflict's
    /// version id at this evaluation point. The store refuses a key that already has data.
    ///
    /// A committed manager publishes the block's UMC state under the same id
    /// in the same batch, so a colored block always has its state.
    /// A failed commit propagates: the coloring read cache takes the entry when it is staged.
    pub fn insert(&self, pov_hash: Hash, coloring: Arc<ColoringData>) -> Result<(), StoreError> {
        let key = self.get_key(pov_hash);
        let version = self.coloring_store.allocate_version()?;
        match &self.tree_store {
            Some(tree) => {
                let state = self.state_of(pov_hash, &coloring, version.get(), tree.as_ref());
                let mut batch = WriteBatch::default();
                self.coloring_store.insert_into(&mut BatchDbWriter::new(&mut batch), key, coloring, version)?;
                tree.publish_and_commit(self.k, state, batch)?;
                Ok(())
            }
            None => self.coloring_store.insert(key, coloring, version),
        }
    }

    /// The UMC state of a freshly colored block, to publish at `version`: the
    /// selected parent's published state extended by the coloring's merged
    /// blues, the block itself, and the reds of the other subgroups.
    ///
    /// The root's selected parent (ORIGIN) is never registered, so the root's
    /// state starts from scratch. The fill colors bottom-up, so every other
    /// selected parent is colored, and its state published, before its
    /// dependents.
    fn state_of(&self, pov_hash: Hash, coloring: &ColoringData, version: u64, tree: &U) -> PublishedVersion<Hash, SignedWork> {
        let extends = tree.resolve_anchor(&self.get_key(coloring.selected_anchor)).expect("anchor resolution failed");
        let is_ancestor = |probe: AncestryProbe<'_, Hash>| self.reachability_service.is_dag_ancestor_of(*probe.leaf, *probe.block);
        let mut builder = TreeBuilder::begin(tree, self.k, OpenTree { extends, publishes_at: version }, is_ancestor);
        builder.apply_delta(self.state_arrivals(pov_hash, coloring), SignedWork::zero());
        builder.finish()
    }

    /// The arrivals that turn the selected parent's state into `pov_hash`'s:
    /// the coloring's merged blues beyond the selected parent, the block
    /// itself, and the reds of the subgroups the block does not belong to.
    fn state_arrivals(&self, pov_hash: Hash, coloring: &ColoringData) -> Vec<Arrival<Hash, SignedWork>> {
        let work = |hash: Hash| SignedWork::from(calc_work(self.headers_store.get_bits(hash).expect("zone block header missing")));
        let mut arrivals: Vec<Arrival<Hash, SignedWork>> = merged_blues(coloring, &work).collect();
        arrivals.push(Arrival { block: pov_hash, blue: true, work: work(pov_hash) });
        arrivals.extend(foreign_reds(
            coloring,
            ForeignRedsSubgroup { subgroup_block: pov_hash, conflict_genesis: self.root },
            &self.reachability_service,
            &work,
        ));
        arrivals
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

        Ok(self.coloring_store.get_data(key)?.selected_anchor)
    }

    pub fn get_data(&self, pov_hash: Hash) -> Result<Arc<ColoringData>, StoreError> {
        let key = self.get_key(pov_hash);

        self.coloring_store.get_data(key)
    }

    // ========================================================================
    // Diamond checkpoint-search coloring engine
    //
    // The work-weighted anchor search: a heap search over the frontier
    // expanding via parents, forming the open diamond + a bounded packet
    // (top `q` by topology key), and scoring `W(a) + Σ w(P)`. Two work-based
    // cutoffs prune the search with the guaranteed historical bound
    // `Δ = (k+1)·max_past_work`.
    // ========================================================================

    /// w(x) = individual PoW from the header bits.
    fn block_work(&self, x: Hash) -> BlueWorkType {
        calc_work(self.headers_store.get_bits(x).unwrap())
    }

    /// Agreement predicate (committed mode): `a` agrees with the NCA iff one is a chain
    /// ancestor of the other. Free mode, or `nca=None` (no NCA given): everything agrees.
    ///
    /// As a convenction, if `a` is the root/conflict genesis then we treat it as agreeing
    /// because indeed for this conflict zone it will agree with any NCA.
    fn agrees(&self, a: Hash, nca: Option<Hash>) -> bool {
        self.free_search
            || a == self.root
            || nca.is_none() // TODO[DK]: revisit need for this
            || nca.is_some_and(|n| self.reachability_service.is_chain_ancestor_of(n, a))
    }

    /// Reads a parent's coloring data with committed-mode fault semantics. A chain descendant of
    /// the root must carry a record: the committed fill colors exactly the root's chain
    /// descendant. So a missing one is a coloring fault: Halt rather than proceed with
    /// potentially faulty coloring.
    fn get_data_checked(&self, p: Hash) -> Option<Arc<ColoringData>> {
        match self.get_data(p) {
            Ok(d) => Some(d),
            Err(e) => {
                assert!(
                    !self.reachability_service.is_chain_ancestor_of(self.root, p),
                    "coloring fault: parent {p:?} is a chain descendant of the root but carries no coloring data ({e})"
                );
                None
            }
        }
    }

    /// The first `q` yields of the open diamond of `anchor` relative to the zone endpoint (or
    /// the whole zone below `tips` for a virtual endpoint), in descending topology order per the
    /// `SortableBlock` rule (ties by larger hash first). The open diamond is
    /// `Future(anchor) ∩ Past(endpoint)`; the endpoint's parents, or the tips for a virtual
    /// endpoint, lie inside `Past(endpoint)`, so they belong to the open diamond. Only the anchor
    /// itself is excluded.
    fn take_packet(&self, anchor: Hash, tips: &[Hash], q: usize) -> Vec<Hash> {
        let from = [anchor];
        let to = tips;

        // The diamond is Future(anchor) ∩ Past(B). What we have available is tips, which are parents of B.
        // The diamond is then Future(anchor) ∩ (Past(tips) u {tips})
        let base = TopologyIterator::new(&from, to, &*self.headers_store, &self.relations_store, &self.reachability_service).reverse();

        let packet: Vec<Hash> = base.filter(|x| *x != anchor).take(q).collect();
        assert!(packet.len() <= q, "take_packet must not exceed the requested packet size");
        packet
    }

    /// Runs the diamond anchor search as a two-level heap: an outer `max_heap` over
    /// candidate anchors keyed by the weight `W_k(a)` — the anchor's stored inclusive
    /// `ColoringData.blue_work`, ties by larger hash first (`SortableBlock`) — and an inner
    /// `SortableBlock` max-heap per anchor that emits the open-diamond packet in descending
    /// topology order. Two work-based cutoffs prune the search: a global break on the outer heap's
    /// peak, and a per-anchor expansion gate bounding `a`'s proper ancestors by `W_k(a) − w(a)`.
    /// The past-work bound from `past_work_bound` (the recorded parents' stored historical max
    /// work, plus the backfilled pasts of parents without data) caps every packet's work, so no
    /// full-past scan is needed up front. The heap starts with the frontier blocks carrying
    /// coloring data and expands each of them; only agreeing blocks are evaluated as anchors
    /// (diamond blocks need not agree), so an agreeing anchor behind a non-agreeing intermediary
    /// is still reached. Returns the winning anchor, its packet, and the bound, which the caller
    /// folds with the endpoint's own work into the record's historical max work.
    fn run_anchor_search(&self, q: usize, parents: &[Hash], nca: Option<Hash>) -> (Hash, Vec<Hash>, BlueWorkType) {
        // A single parent means we can just inherit from that
        if let [single] = parents {
            return (*single, vec![], self.past_work_bound(parents));
        }

        // Free search: use parents directly
        // Committed search: from the direct parents
        // - for agreeing parents, keep them
        // - for non-agreeing parents, walk back BFS until you find the first agreeing ancestor and keep those
        let frontier: Vec<Hash> = match nca {
            None => parents.to_vec(),
            Some(nca) => self.committed_frontier(parents, nca),
        };

        // The past-work bound: the max individual work over the target's past.
        let max_past_work = self.past_work_bound(parents);
        // How far in terms of work value we're allowed to look back for an anchor
        let gap_bound = Self::gap_bound(q, max_past_work);

        // This will immediately be replaced by the first candidate anchor
        let mut best_anchor = blockhash::ORIGIN;
        let mut best_packet = Vec::new();
        let mut best_value = BlueWorkType::ZERO;

        // Outer heap over the frontier blocks that carry coloring data, in SortableBlock order.
        // It's important that the reverse traversal here is based on the blue_work from the ColoringData
        // record, and not from the header since we're optimizing blue work along the coloring as well.
        let mut heap: BinaryHeap<SortableBlock> = BinaryHeap::new();
        let mut seen: BlockHashSet = BlockHashSet::new();
        for &tip in frontier.iter() {
            if let Some(d) = self.get_data_checked(tip)
                && seen.insert(tip)
            {
                heap.push(SortableBlock { hash: tip, blue_work: d.blue_work });
            }
        }

        while let Some(SortableBlock { hash: candidate_anchor, blue_work: peak_work }) = heap.pop() {
            // Global cutoff: even the best remaining candidate cannot beat the incumbent.
            if peak_work + gap_bound <= best_value {
                break;
            }
            // Only agreeing blocks are anchor candidates; non-agreeing blocks are
            // traversal-only (free mode / nca=None: everything agrees).
            if self.agrees(candidate_anchor, nca) {
                let candidate_blue_work = self.get_blue_work(candidate_anchor).unwrap();
                // Evaluate the candidate anchor: form the packet from its open diamond,
                // score W_k(candidate) + packet_work.
                // TODO[DK]: Revisit to optimize for later
                let packet = self.take_packet(candidate_anchor, parents, q);
                let packet_work: BlueWorkType = packet.iter().copied().map(|x| self.block_work(x)).sum();
                let value = candidate_blue_work + packet_work;
                if value > best_value {
                    best_anchor = candidate_anchor;
                    best_packet = packet;
                    best_value = value;
                }

                // Expansion gate: expanding `a` can only surface a's ancestors, whose best
                // possible score is bounded by `W_k(a) − w(a) + Δ` (a's strict past work plus
                // the packet bound). When that cannot beat the incumbent, skip `a`'s parent
                // walk; a full q-block packet does not end the search by itself.
                if candidate_blue_work - self.block_work(candidate_anchor) + gap_bound <= best_value {
                    continue;
                }
            }
            // Enqueue the block's parents. An agreeing parent is a candidate anchor. A
            // non-agreeing parent is traversal-only: walk it back to the first agreeing ancestor
            // of each branch, the same walk `committed_frontier` runs for the seeds, so an
            // agreeing anchor below a non-agreeing intermediary is still reached. Free search
            // agrees on everything, so the walk is a no-op there. A chain descendant of the root
            // keys on its stored W_k: a missing record is a coloring fault and `get_data_checked`
            // halts. A dataless side branch carries no W_k and is skipped.
            for &p in self.relations_store.get_parents(candidate_anchor).unwrap().iter() {
                let collected: Vec<Hash> = match nca {
                    None => vec![p],
                    Some(nca) if self.agrees(p, Some(nca)) => vec![p],
                    Some(nca) => self.committed_frontier(std::slice::from_ref(&p), nca),
                };
                for c in collected {
                    if let Some(d) = self.get_data_checked(c)
                        && seen.insert(c)
                    {
                        heap.push(SortableBlock { hash: c, blue_work: d.blue_work });
                    }
                }
            }
        }

        assert_ne!(best_anchor, blockhash::ORIGIN, "run_anchor_search must find a valid anchor");

        (best_anchor, best_packet, max_past_work)
    }

    /// Committed-mode frontier: the candidate seed set for the anchor search. Walks backward from
    /// the target's parents and collects the *stopping points* — on each branch the walk stops at
    /// the first block that agrees with the NCA, so a branch is never expanded past an agreeing
    /// block. A block that does not agree is traversal-only: its parents are walked but it is not
    /// collected, and a recordless block on the only path is walked through rather than dropped.
    fn committed_frontier(&self, parents: &[Hash], nca: Hash) -> Vec<Hash> {
        let mut frontier: Vec<Hash> = Vec::new();
        let mut seen: BlockHashSet = BlockHashSet::new();
        let mut stack: Vec<Hash> = parents.to_vec();
        // TODO[DK]: Consider bounding the walk
        while let Some(b) = stack.pop() {
            if !seen.insert(b) {
                continue;
            }
            if self.agrees(b, Some(nca)) {
                // Stopping point: the latest agreeing ancestor on this branch. Do not expand it.
                frontier.push(b);
            } else {
                // Traversal-only: walk back through it. A recordless block is walked, not collected.
                stack.extend(self.relations_store.get_parents(b).unwrap().iter());
            }
        }
        frontier
    }

    /// The past-work bound: the max individual work over the target's entire past. A
    /// parent that carries coloring data contributes its stored `historical_max_work` directly
    /// ("known"); a parent whose coloring was never calculated ("unknown") is backfilled instead of
    /// dropped, so the bound reflects the whole past, not just the recorded parents.
    fn past_work_bound(&self, parents: &[Hash]) -> BlueWorkType {
        let mut max_past_work = BlueWorkType::ZERO;
        let mut known: Vec<Hash> = Vec::new();
        let mut unknown: Vec<Hash> = Vec::new();
        for &p in parents {
            match self.get_data(p) {
                Ok(d) => {
                    known.push(p);
                    max_past_work = max_past_work.max(d.historical_max_work);
                }
                Err(_) => unknown.push(p),
            }
        }
        if unknown.is_empty() {
            return max_past_work;
        }
        max_past_work.max(self.unknown_past_work(&unknown, &known))
    }

    /// The max individual work over the part of the unknown set's past that lies outside the known
    /// parents' past. Walks backward from the unknown set towards the root and skips any block that
    /// is a DAG ancestor of a recorded parent: such a block's work is already bounded by that
    /// parent's stored historical max work, and every ancestor of it is too, so the branch is not
    /// expanded. The remaining blocks are unknown territory; their work is captured on demand. A
    /// seen set keeps a branch shared by two unknown parents from being walked twice.
    fn unknown_past_work(&self, unknown: &[Hash], known: &[Hash]) -> BlueWorkType {
        let mut max_work = BlueWorkType::ZERO;
        let mut seen: BlockHashSet = BlockHashSet::new();
        let mut stack: Vec<Hash> = unknown.to_vec();
        while let Some(x) = stack.pop() {
            if !seen.insert(x) {
                continue;
            }
            if self.reachability_service.is_dag_ancestor_of_any(x, &mut known.iter().copied()) {
                continue;
            }
            max_work = max_work.max(self.block_work(x));
            stack.extend(self.relations_store.get_parents(x).unwrap().iter());
        }
        max_work
    }

    /// The guaranteed search-cutoff bound `Δ = q · max_past_work`, where `max_past_work` is the
    /// max individual work in the target's past. Every packet block lies in that past, so
    /// `q · max_past_work` bounds every packet's work exactly; no ρ slack or envelope check is
    /// required.
    fn gap_bound(q: usize, max_past_work: BlueWorkType) -> BlueWorkType {
        max_past_work * q as u64
    }

    /// The diamond coloring's selected-anchor logic, fused with the record construction: runs
    /// the anchor search over the target's parents and colors the target with the winning
    /// anchor. In committed mode only anchors agreeing with `nca` are evaluated, but
    /// every parent is walked. `current_hash` is the block being colored; `None` for a virtual
    /// endpoint.
    pub fn find_selected_anchor(&self, parents: &[Hash], k: KType, nca: Option<Hash>, current_hash: Option<Hash>) -> ColoringData {
        assert!(!parents.is_empty(), "genesis must be added via a call to init");

        let q = (k + 1) as usize;

        // The search is fully lazy (two-level heap); it needs no up-front past materialization.
        // Free search (nca=None) considers every ancestor; committed search evaluates only
        // agreeing anchors while walking every parent. Both run the same full anchor search:
        // the free recurrence maximizes over all ancestor anchors, not just the max-work parent
        // (the one-parent shortcut is handled inside `run_anchor_search`). The search returns
        // its past-work bound alongside the anchor and packet; the record folds the endpoint's
        // own work into it for the stored historical max work.
        let (anchor, packet, past_historical_max_work) = self.run_anchor_search(q, parents, nca);
        self.diamond_coloring(parents, anchor, packet, current_hash, past_historical_max_work)
    }

    /// Applies the diamond coloring logic, producing a [`ColoringData`] record for the target.
    ///
    /// The anchor, its packet and the past-work bound are fixed by the caller
    /// ([`Self::find_selected_anchor`]); this partitions the target's past into blues/reds and
    /// stores the endpoint's historical max work. `current_hash` is the block being colored,
    /// `None` for a virtual endpoint.
    fn diamond_coloring(
        &self,
        parents: &[Hash],
        anchor: Hash,
        packet: Vec<Hash>,
        current_hash: Option<Hash>,
        past_historical_max_work: BlueWorkType,
    ) -> ColoringData {
        assert!(!parents.is_empty(), "genesis must be added via a call to init");

        // The target's past, in ascending topological order (preserves reds order). Bounded at
        // `self.root`: the pre-zone part cancels in the reds subtraction below.
        let from = [self.root];
        let to = parents;

        // Past(B) \ Past(anchor) \ {anchor}. Traversed in reverse (parent-seeded) so that
        // the anticone of anchor is included in the traversal
        let mergeset: Vec<Hash> =
            TopologyIterator::new(&from, to, &*self.headers_store, &self.relations_store, &self.reachability_service)
                .reverse()
                .skip_traversal(|&hash| self.reachability_service.is_dag_ancestor_of(hash, anchor))
                .collect();
        // Preserve consensus order of blues and reds. Packet and mergeset are assumed to beconstructed using reverse topological iteration.
        let blues = BlockHashes::new(std::iter::once(anchor).chain(packet.iter().rev().copied()).collect());

        let reds: Vec<Hash> = mergeset.iter().rev().copied().filter(|x| !blues.contains(x)).collect();

        let anchor_cd = self.get_data(anchor).unwrap();
        // Inclusive record semantics (reference `score`): the record covers the whole blue set.
        // The anchor's record is already inclusive, so add the packet's work and the endpoint's
        // own contribution — a real block adds itself (+1 score, +w(x) work); a virtual endpoint
        // contributes nothing beyond the anchor's set and the packet.
        let packet_work: BlueWorkType = packet.iter().copied().map(|x| self.block_work(x)).sum();
        let (own_score, own_work) = match current_hash {
            // For regular merging blocks
            Some(x) => (1_u64, self.block_work(x)),
            // For virtual
            None => (0_u64, BlueWorkType::ZERO),
        };
        let blue_score = anchor_cd.blue_score + packet.len() as u64 + own_score;
        let blue_work = anchor_cd.blue_work + packet_work + own_work;

        let historical_max_work = own_work.max(past_historical_max_work);

        ColoringData::new(blue_score, blue_work, anchor, BlockHashes::new(blues.to_vec()), BlockHashes::new(reds), historical_max_work)
    }

    pub fn is_free_search(&self) -> bool {
        self.free_search
    }

    pub fn init_root(&self) {
        if !self.has(self.root) {
            let cg_work = self.block_work(self.root);
            self.insert(
                self.root,
                Arc::new(ColoringData::new(
                    1,       // blue_score: |{root}| = 1 (the reference root record)
                    cg_work, // blue_work: W(root) = w(root), inclusive record semantics
                    blockhash::ORIGIN,
                    BlockHashes::new(vec![self.root]),
                    BlockHashes::new(Vec::new()),
                    cg_work, // Historical max work: the max work of any single block in the inclusive past of the current block. Set using max(own_work, max_past_work)
                )),
            )
            .unwrap();
        }
    }

    /// Walks backward from `tips` and collects the zone boundaries. An in-zone recorded block
    /// (a chain descendant of the root in committed mode, any recorded block in free mode) is a
    /// boundary: it is collected and the branch stops there. Every other block, recorded or not,
    /// in-zone or not, is walked through, so a boundary below an out-of-zone or recordless
    /// intermediary is still reached. The walk also returns every block it visited.
    pub fn find_last_known_tips(&self, tips: &[Hash]) -> (Vec<Hash>, BlockHashSet) {
        let mut visited = BlockHashSet::new();
        let mut queue: VecDeque<Hash> = VecDeque::from_iter(tips.iter().copied());

        let mut frontier = vec![];

        while let Some(curr) = queue.pop_front() {
            if !visited.insert(curr) {
                continue;
            }

            // We only care about blocks in the future of root
            if !self.reachability_service.is_dag_ancestor_of(self.root, curr) {
                continue;
            }

            // Stop and collect only at recorded blocks in the fill's scope
            // - free search accepts any block
            // - committed search will pass through non-chain descenendants of root
            let in_scope = self.free_search || self.reachability_service.is_chain_ancestor_of(self.root, curr);

            if self.has(curr) && in_scope {
                frontier.push(curr);
            } else {
                queue.extend(self.relations_store.get_parents(curr).unwrap().iter());
            }
        }

        (frontier, visited)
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
                let is_ancestor = if self.free_search {
                    self.reachability_service.try_is_dag_ancestor_of(self.root, c).unwrap_or(false)
                } else {
                    self.reachability_service.try_is_chain_ancestor_of(self.root, c).unwrap_or(false)
                };
                !is_ancestor
            })
            .for_each(|current_hash| {
                if self.has(current_hash) {
                    return;
                }

                let parents = &self.relations_store.get_parents(current_hash).unwrap();

                // The block's own next chain ancestor above the root bounds its
                // agreeing-anchor set (per-block NCA) in committed mode. Free mode
                // applies no filter — the engine considers every ancestor.
                let nca = if self.free_search {
                    None
                } else {
                    let next_chain_ancestor_of_current = self.reachability_service.get_next_chain_ancestor(current_hash, self.root);
                    Some(next_chain_ancestor_of_current)
                };

                self.sanity_check(current_hash, parents, nca, tips, &last_known_tips);

                let current_gd = self.find_selected_anchor(parents, self.k, nca, Some(current_hash));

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
    fn sanity_check(&self, current_hash: Hash, parents: &[Hash], nca: Option<Hash>, tips: &[Hash], last_known_tips: &[Hash]) {
        let candidates = parents.iter().copied().filter(|&a| self.agrees(a, nca)).collect::<Vec<_>>();
        assert!(
            !candidates.is_empty(),
            "Expected at least one agreeing anchor candidate | current: {:#?} | parents: {:#?}",
            current_hash,
            parents
        );

        // All anchor candidates on the chain path towards one of the tips must have coloring data;
        // finding one without it means an error in processing and must be diagnosed.
        if let Some(&parent) = candidates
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
                "cg: {} | k: {} | fs: {} | last_known_tips: {:?} | Expected agreeing anchor candidate to have coloring data | current: {:#?} | missing_parent: {:#?} | curr_parents: {:#?} | tips: {:?}",
                self.root, self.k, self.free_search, last_known_tips, current_hash, parent, parents, tips
            );
        };

        if !candidates.iter().any(|&parent| self.has(parent)) {
            panic!(
                "cg: {} | k: {} | fs: {} | last_known_tips: {:?} | no agreeing anchor candidate with data | current: {:#?} | candidates: {:#?} | tips: {:?}",
                self.root, self.k, self.free_search, last_known_tips, current_hash, candidates, tips
            );
        }
    }
}

impl<
    C: ConflictZoneColoringStore + ConflictZoneColoringStoreReader,
    O: HeaderStoreReader,
    D: RelationsStoreReader + Clone,
    R: ReachabilityStoreReader + Clone,
    U: UmcTreeStore<Hash, SignedWork> + Send + Sync,
> ColoringReader for ConflictZoneManager<C, O, D, R, U>
{
    fn get_coloring_data(&self, hash: Hash) -> Arc<ColoringData> {
        self.get_data(hash).expect("zone coloring data missing for a chain block that was filled")
    }
}

#[cfg(test)]
#[allow(clippy::arc_with_non_send_sync)]
mod tests {
    use super::*;
    use crate::model::stores::conflict_zone_coloring::DbConflictZoneColoringStore;
    use crate::model::stores::{
        conflict_zone_coloring::MemoryConflictZoneColoringStore, headers::MemoryHeaderStore, reachability::MemoryReachabilityStore,
        relations::MemoryRelationsStore,
    };
    use crate::processes::dagknight::stores::DagKnightStores;
    use crate::processes::dagknight::umc_tree::test_support::test_facade_with_coloring;
    use crate::processes::dagknight::umc_tree::{
        LeafScore, MemoryUmcTreeStore, NodeRecord, NodeRef, SpeculativeKey, UmcTreeStore, UmcTreeStoreReader, UmcTreeStores,
        VersionMetadata,
    };
    use crate::processes::dagknight::umc_tree_voter::{TreeUmcVoter, umc_deficit_work};
    use crate::processes::dagknight::umc_voting::{SignedWork, UmcVoter, UmcVotingContext, test_fixtures::make_cd};
    use crate::processes::reachability::tests::{DagBlock, DagBuilder};
    use itertools::Itertools;
    use kaspa_consensus_core::blockhash::{BlockHashExtensions, ORIGIN};
    use kaspa_consensus_core::header::Header;
    use kaspa_database::prelude::{CachePolicy, DB, StoreResult};
    use kaspa_database::utils::DbLifetime;
    use kaspa_math::Uint192;
    use num_traits::Zero;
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
    ///          \\          /
    ///            \\      /
    ///        Z <- C <= E <= W
    ///         \    \\      /
    ///          \    G    /
    ///           \    \  /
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
    /// - G:[C]
    /// - Y:[Z], X:[Y,G]
    ///
    /// Chain ancestry from A: A→B→D, A→C→E, A→C→G
    /// X is NOT a chain descendant of A (its chain is X→Y→Z→ORIGIN)
    /// Y is NOT a DAG descendant of A (its only parents lead to ORIGIN)
    ///
    /// Records filled for: A, B, C, D, E, G, Y, Z, X
    /// F and W are tips (no records)
    ///
    /// TEST with tips = [F, W]:
    /// - free_search=false: find_last_known_tips returns [D, E, G]
    ///   (F→D,E; W→X,E. X is a recorded diamond: out of zone, so it is walked
    ///   through, not collected. G is recorded and in zone (A→C→G), and X is
    ///   the only connector to it, so G is collected as the boundary of that
    ///   branch. Y is pruned: not a DAG descendant of A.)
    /// - free_search=true: find_last_known_tips returns [D, E, X]
    ///   (no chain scoping: X has data and is a DAG ancestor of W, so X is
    ///   collected and stops the branch before G)
    #[test]
    fn test_find_last_known_tips_uses_correct_ancestry_type() {
        let hash_a: Hash = 1_u64.into(); // root
        let hash_b: Hash = 2_u64.into();
        let hash_d: Hash = 3_u64.into();
        let hash_z: Hash = 4_u64.into();
        let hash_c: Hash = 5_u64.into();
        let hash_e: Hash = 6_u64.into();
        let hash_g: Hash = 7_u64.into();
        let hash_y: Hash = 8_u64.into();
        let hash_x: Hash = 9_u64.into();
        let hash_f: Hash = 10_u64.into();
        let hash_w: Hash = 11_u64.into();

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
            builder.add_block_with_selected_parent(DagBlock::new(hash_g, vec![hash_c]), hash_c);
            builder.add_block_with_selected_parent(DagBlock::new(hash_x, vec![hash_y, hash_g]), hash_y);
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
                (hash_x, vec![hash_y, hash_g]),
                (hash_g, vec![hash_c]),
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
        let tree_store = bare_tree();
        let manager_committed = ConflictZoneManager::new(
            0,
            hash_a,
            coloring_store.clone(),
            headers_store.clone(),
            relations_service.clone(),
            reachability_service.clone(),
            tree_store.clone(),
        );

        let manager_free: ConflictZoneManager<_, _, _, _> = ConflictZoneManager::with_free_search(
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
            (hash_g, hash_c),
            (hash_e, hash_c),
            (hash_y, hash_z),
            (hash_x, hash_y),
        ] {
            let cd = ColoringData::new_with_selected_anchor(selected_parent, 0);
            manager_committed.insert(hash, Arc::new(cd.clone())).unwrap();
            manager_free.insert(hash, Arc::new(cd)).unwrap();
        }

        // Tips are F and W (no records yet)
        let tips = vec![hash_f, hash_w];

        // CG-scoped committed LKT: the walk prunes non-descendants of A, collects recorded
        // chain descendants, and walks through everything else. X is reached from W: recorded
        // but its chain goes through Z, not A, so it is out of zone and walked through. G,
        // recorded and in zone (A→C→G), lies below X, the only connector to it, and is
        // collected as the boundary of that branch.
        let (roots_committed, _) = manager_committed.find_last_known_tips(&tips);
        assert_eq!(roots_committed.len(), 3, "Committed LKT should find D, E and G");
        assert!(roots_committed.contains(&hash_d));
        assert!(roots_committed.contains(&hash_e));
        assert!(roots_committed.contains(&hash_g));
        assert!(!roots_committed.contains(&hash_x));

        // Free search LKT: no chain scoping, so X (recorded, DAG ancestor of W) is collected
        // and stops the branch before G.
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
        let tree_store = bare_tree();
        let manager_committed = ConflictZoneManager::new(
            0,
            hash_a,
            coloring_store.clone(),
            headers_store.clone(),
            relations_service.clone(),
            reachability_service.clone(),
            tree_store.clone(),
        );

        // Create free search manager (free_search = true)
        let manager_free: ConflictZoneManager<_, _, _, _> = ConflictZoneManager::with_free_search(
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

        // Get X's anchor from both managers (the diamond coloring stores the anchor in
        // `selected_parent`; `get_selected_parent` returns it).
        let committed_anchor = manager_committed.get_selected_parent(hash_x).unwrap();
        let free_anchor = manager_free.get_selected_parent(hash_x).unwrap();

        // In committed search, X's NCA is Y, so only Y agrees — the diamond search anchors X at Y.
        assert_eq!(
            committed_anchor, hash_y,
            "In committed search, X's anchor must be Y (the only maximal parent agreeing with X's NCA)"
        );

        // In free search every maximal parent agrees; the diamond search scores C's open diamond
        // to X higher than Y's, so X anchors at C (even though C is not on X's committed chain).
        assert_eq!(
            free_anchor, hash_c,
            "In free search, X's anchor should be C (the diamond search finds C's open diamond to X scores higher than Y's)"
        );
    }

    /// Demonstrate how even when there is a single agreeing maximal parent, it's possible
    /// to choose an ancestor of that single agreeing maximal parent that scores higher
    /// than the agreeing parent itself.
    ///
    /// Topology (selected parents on the chain edges):
    ///
    /// ```text
    ///        g            <- conflict genesis (root)
    ///       / \
    ///      a   y
    ///     / \ /
    ///    b   z            <- z's parents are [a, y], selected parent y
    ///     \ /
    ///      c              <- c's parents are [b, z], selected parent b
    /// ```
    ///
    /// Chain: c -> b -> a -> g and z -> y -> g. C's NCA is therefore a, so only b agrees:
    /// `maximal == [b]` (len 1, shortcut fires) while `parents == [b, z]` (len 2).
    #[test]
    fn test_find_better_ancestor_when_one_agreeing_parent() {
        let g: Hash = 1_u64.into(); // conflict genesis
        let a: Hash = 2_u64.into();
        let y: Hash = 3_u64.into();
        let b: Hash = 4_u64.into();
        let z: Hash = 5_u64.into();
        let c: Hash = 6_u64.into();

        let mut reachability = MemoryReachabilityStore::new();
        let mut relations_store = MemoryRelationsStore::new();
        {
            let mut builder = DagBuilder::new(&mut reachability, &mut relations_store);
            builder.init();
            builder.add_block(DagBlock::new(g, vec![ORIGIN]));
            builder.add_block_with_selected_parent(DagBlock::new(a, vec![g]), g);
            builder.add_block_with_selected_parent(DagBlock::new(y, vec![g]), g);
            builder.add_block_with_selected_parent(DagBlock::new(b, vec![a]), a);
            builder.add_block_with_selected_parent(DagBlock::new(z, vec![a, y]), y);
            builder.add_block_with_selected_parent(DagBlock::new(c, vec![b, z]), b);
        }

        let headers_store = Arc::new(MemoryHeaderStore::new());
        {
            // Equal individual work for every block (same bits) so the comparison isolates the
            // packet effect: A's open diamond {B, Z} adds two blocks of work that B's empty
            // packet cannot match.
            let set_header = |hash: Hash, parents: Vec<Hash>| {
                let mut header = Header::from_precomputed_hash(hash, parents);
                header.bits = 0x207fffff;
                headers_store.insert(Arc::new(header));
            };
            set_header(g, vec![]);
            set_header(a, vec![g]);
            set_header(y, vec![g]);
            set_header(b, vec![a]);
            set_header(z, vec![a, y]);
            set_header(c, vec![b, z]);
        }

        let reachability_service = MTReachabilityService::new(Arc::new(RwLock::new(reachability)));
        let relations_service = FutureIntersectRelations::new(relations_store, reachability_service.clone(), g);

        let dk_map = RefCell::new(HashMap::new());
        let coloring_store = Arc::new(MemoryConflictZoneColoringStore::new(dk_map));

        // Committed manager rooted at the conflict genesis g, k = 1 (so q = k + 1 = 2).
        let manager = ConflictZoneManager::new(
            1,
            g,
            coloring_store,
            headers_store.clone(),
            relations_service.clone(),
            reachability_service.clone(),
            bare_tree(),
        );
        manager.init_root();
        manager.fill_zone_data(&[c]);

        // C's parents are B and Z; C's NCA is A, so only B agrees.
        let parents: Vec<Hash> = manager.relations_store.get_parents(c).unwrap().iter().copied().collect();
        assert_eq!(parents.len(), 2, "C must have two maximal parents");
        let nca = manager.reachability_service.get_next_chain_ancestor(c, manager.root);
        assert_eq!(nca, a, "C's NCA is A, the chain child of the conflict genesis on C's chain");

        // C has two maximal parents, so the shortcut (gated on parents.len() == 1) does not
        // fire. The search runs and anchors C at the deeper ancestor A — the single agreeing
        // parent B is no longer taken on faith — collecting the open diamond {B, Z}.
        let cd = manager.find_selected_anchor(&parents, 1, Some(nca), Some(c));
        assert_eq!(cd.selected_anchor, a, "the search anchors C at the deeper ancestor A, not the single agreeing parent B");
        // Equal individual work, so the tie is broken by the reverse-topological (larger-hash-first)
        // order: Z (5) precedes B (4). The record's blues are the anchor plus the packet reversed.
        assert_eq!(
            cd.blues.iter().copied().collect::<Vec<Hash>>(),
            vec![a, b, z],
            "C's blues are the anchor A plus the open diamond {{Z, B}}, ties broken larger-hash-first"
        );

        // But anchoring at A — reachable through B — collects the open diamond {B, Z} and scores
        // strictly higher. value(a) = W(a) + packet_work(a), scored exactly as the search does.
        let value_of = |anchor: Hash| -> BlueWorkType {
            let packet = manager.take_packet(anchor, &parents, 2);
            let packet_work: BlueWorkType = packet.iter().copied().map(|x| manager.block_work(x)).sum();
            manager.get_data(anchor).unwrap().blue_work + packet_work
        };
        let value_a = value_of(a);
        let value_b = value_of(b);
        assert!(value_a > value_b, "anchoring C at A (value {value_a}) must beat the shortcut's anchor B (value {value_b})");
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

        let tree_store = bare_tree();
        let czm = ConflictZoneManager::new(
            1,
            conflict_genesis,
            coloring_store,
            headers_store.clone(),
            fir_relations,
            reachability_service,
            tree_store,
        );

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

        let tree_store = bare_tree();
        let czm = ConflictZoneManager::new(
            5,
            conflict_genesis,
            coloring_store,
            headers_store.clone(),
            fir_relations,
            reachability_service,
            tree_store,
        );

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

        let tree_store = bare_tree();
        let czm = ConflictZoneManager::new(0, r, coloring_store, headers_store, relations_service, reachability_service, tree_store);

        // One fill over all tips colors both sides (an NCA-scoped fill would have left
        // the other side's blocks uncolored).
        czm.fill_zone_data(&[b1, a2]);

        for block in [r, b, b1, a, a1, a2] {
            assert!(czm.has(block), "block {block:?} must be colored by the whole-zone fill");
        }
        // Anchor selection is per-block NCA: the cross-referencing a1 still anchors at a
        // (not b1), because only a agrees with a1's NCA in committed mode.
        assert_eq!(czm.get_selected_parent(b1).unwrap(), b);
        assert_eq!(czm.get_selected_parent(a1).unwrap(), a);
        assert_eq!(czm.get_selected_parent(a2).unwrap(), a1);
    }

    fn lkt_snapshot<
        C: ConflictZoneColoringStore + ConflictZoneColoringStoreReader,
        O: HeaderStoreReader,
        D: RelationsStoreReader + Clone,
        R: ReachabilityStoreReader + Clone,
        U: UmcTreeStore<Hash, SignedWork> + Send + Sync,
    >(
        czm: &ConflictZoneManager<C, O, D, R, U>,
        lkt_tips: &[Hash],
        zone_tips: &[Hash],
    ) -> (Vec<Hash>, Vec<Hash>) {
        (czm.find_last_known_tips(lkt_tips).0, czm.find_last_known_tips(zone_tips).0)
    }

    /// The DFS anchor search must select an optimal anchor: its value `W(a) + packet_work`
    /// equals the maximum over every candidate in the past (brute force), and its packet matches
    /// the recompute for the chosen anchor. Free mode (`nca = None`) so every candidate agrees.
    #[test]
    fn test_run_anchor_search_matches_bruteforce() {
        use crate::processes::reachability::tests::r#gen::generate_complex_dag;

        const K: KType = 3;
        let (genesis, blocks) = generate_complex_dag(0.4, 10.0, 40);

        let to_hash = |id: u64| Hash::from_u64_word(id);
        let genesis_hash = to_hash(genesis);

        let mut reachability = MemoryReachabilityStore::new();
        let mut relations = MemoryRelationsStore::new();
        {
            let mut builder = DagBuilder::new(&mut reachability, &mut relations);
            builder.init();
            builder.add_block(DagBlock::genesis(genesis_hash));
            for (id, parents) in &blocks {
                let hash = to_hash(*id);
                let parents_h: Vec<Hash> = parents.iter().copied().map(to_hash).collect();
                builder.add_block(DagBlock::new(hash, parents_h));
            }
        }

        let headers_store = Arc::new(MemoryHeaderStore::new());
        {
            let mut genesis_header = Header::from_precomputed_hash(genesis_hash, vec![]);
            genesis_header.bits = 0x207fffff;
            headers_store.insert(Arc::new(genesis_header));
            for (id, parents) in &blocks {
                let hash = to_hash(*id);
                let parents_h: Vec<Hash> = parents.iter().copied().map(to_hash).collect();
                let mut header = Header::from_precomputed_hash(hash, parents_h);
                header.bits = 0x207fffff;
                headers_store.insert(Arc::new(header));
            }
        }

        let reachability_service = MTReachabilityService::new(Arc::new(RwLock::new(reachability)));
        let relations_service = FutureIntersectRelations::new(relations.clone(), reachability_service.clone(), genesis_hash);

        let dk_map = RefCell::new(HashMap::new());
        let coloring_store = Arc::new(MemoryConflictZoneColoringStore::new(dk_map));

        let manager = ConflictZoneManager::new(
            K,
            genesis_hash,
            coloring_store.clone(),
            headers_store.clone(),
            relations_service.clone(),
            reachability_service.clone(),
            bare_tree(),
        );
        manager.init_root();

        let tips: Vec<Hash> = blocks
            .iter()
            .map(|(id, _)| to_hash(*id))
            .filter(|hash| !blocks.iter().any(|(_, parents)| parents.iter().copied().map(to_hash).any(|p| &p == hash)))
            .collect();

        manager.fill_zone_data(&tips);

        // Pick a target block. The search is lazy; the past is materialized here only for the
        // brute-force comparison.
        let target = tips[0];
        let parents: Vec<Hash> = manager.relations_store.get_parents(target).unwrap().iter().copied().collect();
        let q = (K + 1) as usize;
        // The target's past (bounded at the zone root), for the brute-force comparison.
        let from = [manager.root];
        let past: Vec<Hash> =
            TopologyIterator::new(&from, &[target], &*manager.headers_store, &manager.relations_store, &manager.reachability_service)
                .filter(|x| *x != target)
                .collect();

        // Two-heap result (free mode: nca = None, so every candidate agrees).
        let (anchor, packet, _) = manager.run_anchor_search(q, &parents, None);

        // Brute force: the best value over every candidate in the past, on the scale
        // W_k(a) + packet work, where W_k(a) is the anchor's stored inclusive blue_work.
        let mut best_value = BlueWorkType::default();
        for &a in &past {
            let wa = manager.get_data(a).unwrap().blue_work;
            let packet = manager.take_packet(a, &parents, q);
            let packet_work: BlueWorkType = packet.iter().copied().map(|x| manager.block_work(x)).sum();
            best_value = best_value.max(wa + packet_work);
        }

        // The two-heap anchor must achieve the brute-force best value, and its packet must match recompute.
        let anchor_wa = manager.get_data(anchor).unwrap().blue_work;
        let anchor_packet_work: BlueWorkType = packet.iter().copied().map(|x| manager.block_work(x)).sum();
        assert_eq!(anchor_wa + anchor_packet_work, best_value, "two-heap anchor is not optimal");

        let expected_packet = manager.take_packet(anchor, &parents, q);
        assert_eq!(packet, expected_packet, "two-heap packet does not match recompute for the chosen anchor");
    }

    /// For any coloring, where B extends the coloring of A, the extended coloring must satisfy:
    /// - {blues ∩ reds} = ∅
    /// - {blues ∪ reds} = Past(B) \ Past(A) = Past(B) ∩ Antipast(A)
    /// - blues and reds are in consensus order
    ///
    /// This test exercises that required property. Random DAG is intentional to ensure the property
    /// is respected on any topology.
    #[test]
    fn test_coloring_partition_property() {
        use crate::processes::reachability::tests::r#gen::generate_complex_dag;

        const K: KType = 5;
        let (genesis, blocks) = generate_complex_dag(0.4, 10.0, 50);

        let to_hash = |id: u64| Hash::from_u64_word(id);
        let root = to_hash(genesis);

        let all_hashes: Vec<Hash> = std::iter::once(root).chain(blocks.iter().map(|(id, _)| to_hash(*id))).collect();

        let dk_map = RefCell::new(HashMap::new());
        let coloring_store = Arc::new(MemoryConflictZoneColoringStore::new(dk_map));
        let headers_store = Arc::new(MemoryHeaderStore::new());
        let mut reachability = MemoryReachabilityStore::new();
        let mut relations = MemoryRelationsStore::new();

        {
            let mut builder = DagBuilder::new(&mut reachability, &mut relations);
            builder.init();
            builder.add_block(DagBlock::genesis(root));
            for (id, parents) in &blocks {
                let hash = to_hash(*id);
                let parents_h: Vec<Hash> = parents.iter().copied().map(to_hash).collect();
                builder.add_block(DagBlock::new(hash, parents_h));
            }
        }
        {
            let mut root_header = Header::from_precomputed_hash(root, vec![]);
            root_header.bits = 0x207fffff;
            root_header.blue_work = BlueWorkType::from_u64(genesis);
            headers_store.insert(Arc::new(root_header));
            for (id, parents) in &blocks {
                let hash = to_hash(*id);
                let parents_h: Vec<Hash> = parents.iter().copied().map(to_hash).collect();
                let mut header = Header::from_precomputed_hash(hash, parents_h);
                header.bits = 0x207fffff;
                header.blue_work = BlueWorkType::from_u64(*id);
                headers_store.insert(Arc::new(header));
            }
        }

        let reachability_service = MTReachabilityService::new(Arc::new(RwLock::new(reachability)));
        let relations_service = FutureIntersectRelations::new(relations.clone(), reachability_service.clone(), root);

        let manager: ConflictZoneManager<_, _, _, _> = ConflictZoneManager::with_free_search(
            K,
            root,
            coloring_store,
            headers_store,
            relations_service,
            reachability_service.clone(),
            true,
        );

        // Tips = the zone blocks that are no other block's parent.
        let tips: Vec<Hash> = all_hashes
            .iter()
            .copied()
            .filter(|hash| !blocks.iter().any(|(_, parents)| parents.iter().copied().map(to_hash).any(|p| p == *hash)))
            .collect();
        assert!(!tips.is_empty(), "zone must have at least one tip");

        manager.fill_zone_data(&tips);

        // The zone: every block in the future of the root (inclusive).
        let zone: BlockHashSet = all_hashes.iter().copied().filter(|&x| reachability_service.is_dag_ancestor_of(root, x)).collect();
        assert_eq!(zone.len(), all_hashes.len(), "every generated block must lie in the zone");

        // Strict past of x, restricted to the zone.
        let past_of = |x: Hash| -> BlockHashSet {
            zone.iter().copied().filter(|&y| y != x && reachability_service.is_dag_ancestor_of(y, x)).collect()
        };

        for &b in &all_hashes {
            if b == root {
                continue; // The conflict genesis extends no coloring; it is the base case.
            }
            let cd = manager.get_data(b).unwrap_or_else(|e| panic!("block {b:?} must be colored: {e}"));
            let blues: BlockHashSet = cd.blues.iter().copied().collect();
            let reds: BlockHashSet = cd.reds.iter().copied().collect();
            let a = cd.selected_anchor;

            // 1. Disjointness: blues and reds never overlap.
            let overlap = &blues & &reds;
            assert!(overlap.is_empty(), "block {b:?} (anchor {a:?}): blues ∩ reds = {overlap:?}");

            // 2. Coverage: blues ∪ reds == Past(b) \ Past(a)  (= Past(b) ∩ Antipast(a)).
            let expected = &past_of(b) - &past_of(a);
            let actual = &blues | &reds;
            assert_eq!(
                actual,
                expected,
                "block {b:?} (anchor {a:?}): blues ∪ reds ≠ Past(b) \\ Past(a); missing {:?}, extra {:?}",
                &expected - &actual,
                &actual - &expected
            );

            // 3. Consensus Order: blues and reds are in consensus order
            cd.blues.iter().tuple_windows().for_each(|(&i, &j)| {
                assert!(
                    !reachability_service.is_dag_ancestor_of(j, i),
                    "BLUES | {j} is an unexpected ancestor of {i} | not in consensus order"
                );
            });
            cd.reds.iter().tuple_windows().for_each(|(&i, &j)| {
                assert!(
                    !reachability_service.is_dag_ancestor_of(j, i),
                    "REDS | {j} is an unexpected ancestor of {i} | not in consensus order"
                );
            });
        }
    }

    /// The open diamond of `anchor` relative to the target is yielded in descending topology
    /// order, pruning branches outside the anchor's future. Worked example:
    /// 1<-2<-3<-4<-5, 2<-6<-5; anchor 2, target 5.
    #[test]
    fn test_open_diamond_worked_example() {
        let to_hash = |id: u64| Hash::from_u64_word(id);
        let genesis = to_hash(1);
        let b2 = to_hash(2);
        let b3 = to_hash(3);
        let b4 = to_hash(4);
        let b5 = to_hash(5);
        let b6 = to_hash(6);

        let mut reachability = MemoryReachabilityStore::new();
        let mut relations = MemoryRelationsStore::new();
        {
            let mut builder = DagBuilder::new(&mut reachability, &mut relations);
            builder.init();
            builder.add_block(DagBlock::genesis(genesis));
            builder.add_block(DagBlock::new(b2, vec![genesis]));
            builder.add_block(DagBlock::new(b3, vec![b2]));
            builder.add_block(DagBlock::new(b4, vec![b3]));
            builder.add_block(DagBlock::new(b6, vec![b2]));
            builder.add_block(DagBlock::new(b5, vec![b4, b6]));
        }

        // Distinct topology keys so the descending-T order is unambiguous: 1->1, 2->2, 3->3, 4->4, 5->5, 6->6.
        let headers_store = Arc::new(MemoryHeaderStore::new());
        {
            let set_work = |h: Hash, w: u64, parents: Vec<Hash>| {
                let mut header = Header::from_precomputed_hash(h, parents);
                header.blue_work = BlueWorkType::from_u64(w);
                headers_store.insert(Arc::new(header));
            };
            set_work(genesis, 1, vec![]);
            set_work(b2, 2, vec![genesis]);
            set_work(b3, 3, vec![b2]);
            set_work(b4, 4, vec![b3]);
            set_work(b6, 6, vec![b2]);
            set_work(b5, 5, vec![b4, b6]);
        }

        let reachability_service = MTReachabilityService::new(Arc::new(RwLock::new(reachability)));
        let relations_service = FutureIntersectRelations::new(relations, reachability_service.clone(), genesis);

        // Target 5's parents are [4, 6]. The open diamond of anchor 2 relative to target 5 is
        // D(2) = Future(2) ∩ Past(5) = {3, 4, 6}. Descending T: 6 (T=6), 4 (T=4), 3 (T=3).
        let from = [b2];
        let to = [b5];
        let iter = TopologyIterator::new(&from, &to, &*headers_store, &relations_service, &reachability_service)
            .reverse()
            .filter(|x| *x != b2 && *x != b5);
        let result: Vec<Hash> = iter.collect();
        assert_eq!(result, vec![b6, b4, b3]);
    }

    /// The open diamond excludes the anchor itself and prunes any branch that leaves the
    /// anchor's future: a block not a descendant of the anchor is skipped and its parents are not
    /// enqueued, so nothing above it is reached.
    #[test]
    fn test_open_diamond_excludes_anchor_and_prunes() {
        let to_hash = |id: u64| Hash::from_u64_word(id);
        let genesis = to_hash(1);
        let b2 = to_hash(2);
        let b3 = to_hash(3);
        let b4 = to_hash(4);
        let b5 = to_hash(5);
        let b6 = to_hash(6);

        let mut reachability = MemoryReachabilityStore::new();
        let mut relations = MemoryRelationsStore::new();
        {
            let mut builder = DagBuilder::new(&mut reachability, &mut relations);
            builder.init();
            builder.add_block(DagBlock::genesis(genesis));
            builder.add_block(DagBlock::new(b2, vec![genesis]));
            builder.add_block(DagBlock::new(b3, vec![b2]));
            builder.add_block(DagBlock::new(b4, vec![b3]));
            builder.add_block(DagBlock::new(b6, vec![b2]));
            builder.add_block(DagBlock::new(b5, vec![b4, b6]));
        }

        let headers_store = Arc::new(MemoryHeaderStore::new());
        {
            let set_work = |h: Hash, w: u64, parents: Vec<Hash>| {
                let mut header = Header::from_precomputed_hash(h, parents);
                header.blue_work = BlueWorkType::from_u64(w);
                headers_store.insert(Arc::new(header));
            };
            set_work(genesis, 1, vec![]);
            set_work(b2, 2, vec![genesis]);
            set_work(b3, 3, vec![b2]);
            set_work(b4, 4, vec![b3]);
            set_work(b6, 6, vec![b2]);
            set_work(b5, 5, vec![b4, b6]);
        }

        let reachability_service = MTReachabilityService::new(Arc::new(RwLock::new(reachability)));
        let relations_service = FutureIntersectRelations::new(relations, reachability_service.clone(), genesis);

        // Anchor 3: D(3) = Future(3) ∩ Past(5) = {4}. The anchor 3 is excluded, and the side
        // branch 6 (not a descendant of 3) is pruned — its parent 2 is never reached.
        let from = [b3];
        let to = [b5];
        let iter = TopologyIterator::new(&from, &to, &*headers_store, &relations_service, &reachability_service)
            .reverse()
            .filter(|x| *x != b3 && *x != b5);
        let result: Vec<Hash> = iter.collect();
        assert_eq!(result, vec![b4]);
    }

    /// `take_packet` collects the first `q` yields of the open-diamond iterator, so a larger
    /// diamond is truncated to `q` members in descending-T order.
    #[test]
    fn test_take_packet_truncates_to_q() {
        let to_hash = |id: u64| Hash::from_u64_word(id);
        let genesis = to_hash(1);
        let b2 = to_hash(2);
        let b3 = to_hash(3);
        let b4 = to_hash(4);
        let b5 = to_hash(5);
        let b6 = to_hash(6);

        let mut reachability = MemoryReachabilityStore::new();
        let mut relations = MemoryRelationsStore::new();
        {
            let mut builder = DagBuilder::new(&mut reachability, &mut relations);
            builder.init();
            builder.add_block(DagBlock::genesis(genesis));
            builder.add_block(DagBlock::new(b2, vec![genesis]));
            builder.add_block(DagBlock::new(b3, vec![b2]));
            builder.add_block(DagBlock::new(b4, vec![b3]));
            builder.add_block(DagBlock::new(b6, vec![b2]));
            builder.add_block(DagBlock::new(b5, vec![b4, b6]));
        }

        let headers_store = Arc::new(MemoryHeaderStore::new());
        {
            let set_work = |h: Hash, w: u64, parents: Vec<Hash>| {
                let mut header = Header::from_precomputed_hash(h, parents);
                header.blue_work = BlueWorkType::from_u64(w);
                headers_store.insert(Arc::new(header));
            };
            set_work(genesis, 1, vec![]);
            set_work(b2, 2, vec![genesis]);
            set_work(b3, 3, vec![b2]);
            set_work(b4, 4, vec![b3]);
            set_work(b6, 6, vec![b2]);
            set_work(b5, 5, vec![b4, b6]);
        }

        let reachability_service = MTReachabilityService::new(Arc::new(RwLock::new(reachability)));
        let relations_service = FutureIntersectRelations::new(relations, reachability_service.clone(), genesis);
        let manager = ConflictZoneManager::new(
            1,
            genesis,
            Arc::new(MemoryConflictZoneColoringStore::new(RefCell::new(HashMap::new()))),
            headers_store,
            relations_service,
            reachability_service,
            bare_tree(),
        );

        // D(2) = {3, 4, 6}; q = 1 keeps only the top by descending T = {6}.
        // `tips` is the endpoint's parents (b5's parents), matching production: the endpoint
        // itself would leak into the open diamond.
        let tips: Vec<Hash> = vec![b4, b6];
        let packet = manager.take_packet(b2, &tips, 1);
        assert_eq!(packet, vec![b6]);
    }

    /// Reproduction of the "Why cardinality saturation fails with work" counterexample
    /// (reference fixture `weighted_saturation`):
    ///
    /// ~~~text
    /// r(1) → h(3) → u(7), v(7)
    /// r(1) → s(4) → x(10)
    /// r(1) → t(4) → y(10)
    /// u,v,x,y → b(1)
    /// ~~~
    ///
    /// k = 1 (q = 2). The packet queue is ordered by accumulated strict-past chain work
    /// (`header.blue_work`): T(x)=T(y)=5 and T(u)=T(v)=4, so x, y precede u, v. The first
    /// saturated anchor is h (packet {u,v}, candidate work 19);
    /// cardinality saturation must not stop the search — the root wins later with packet
    /// {x,y} and candidate work 22. The guaranteed bound holds with u_b = 10 and Δ = 20.
    ///
    /// Convention: the engine's `ColoringData.blue_work(x)` is the inclusive `W_k(x)` — the
    /// total individual work of x's blue set, endpoint included — matching the reference record's
    /// `score` directly. A search candidate value equals the candidate work at b minus `w(b)` (a
    /// constant offset the search omits); candidates are ranked by the stored `W_k(a)`.
    ///
    /// Packet order within T ties: the reference emits the smaller block ID first (`(x, y)`),
    /// while `SortableBlock` emits the larger hash first (`[y, x]`) — the recorded deviation.
    /// The selected set and its work are identical.
    #[test]
    fn test_weighted_saturation_counterexample() {
        // Compact-bits encodings realizing the exact individual work values.
        // calc_work(bits) = floor(2^256 / (target + 1)); for exponent 32, target =
        // mantissa * 2^232, so work = floor(2^24 / mantissa). Work 1 needs target >= 2^255,
        // unreachable at exponent 32; exponent 33 with mantissa 40000 gives target =
        // 40000 * 2^240.
        const BITS_W1: u32 = (33 << 24) | 40000;
        const BITS_W3: u32 = (32 << 24) | 5000000;
        const BITS_W4: u32 = (32 << 24) | 4000000;
        const BITS_W7: u32 = (32 << 24) | 2300000;
        const BITS_W10: u32 = (32 << 24) | 1600000;
        assert_eq!(calc_work(BITS_W1), BlueWorkType::from_u64(1));
        assert_eq!(calc_work(BITS_W3), BlueWorkType::from_u64(3));
        assert_eq!(calc_work(BITS_W4), BlueWorkType::from_u64(4));
        assert_eq!(calc_work(BITS_W7), BlueWorkType::from_u64(7));
        assert_eq!(calc_work(BITS_W10), BlueWorkType::from_u64(10));

        const K: KType = 1;
        let h_of = |id: u64| Hash::from_u64_word(id);
        let (r, h, u, v, s, x, t, y, b) = (h_of(1), h_of(2), h_of(3), h_of(4), h_of(5), h_of(6), h_of(7), h_of(8), h_of(9));

        // (hash, parents, bits, header blue_work = accumulated strict-past work T).
        // T(r) = 0 (empty strict past); T(h)=T(s)=T(t)=1; T(u)=T(v)=4; T(x)=T(y)=5; T(b)=46.
        let blocks: [(Hash, Vec<Hash>, u32, u64); 9] = [
            (r, vec![], BITS_W1, 0),
            (h, vec![r], BITS_W3, 1),
            (u, vec![h], BITS_W7, 4),
            (v, vec![h], BITS_W7, 4),
            (s, vec![r], BITS_W4, 1),
            (x, vec![s], BITS_W10, 5),
            (t, vec![r], BITS_W4, 1),
            (y, vec![t], BITS_W10, 5),
            (b, vec![u, v, x, y], BITS_W1, 46),
        ];

        let mut reachability = MemoryReachabilityStore::new();
        let mut relations = MemoryRelationsStore::new();
        {
            let mut builder = DagBuilder::new(&mut reachability, &mut relations);
            builder.init();
            builder.add_block(DagBlock::genesis(r));
            builder.add_block(DagBlock::new(h, vec![r]));
            builder.add_block(DagBlock::new(u, vec![h]));
            builder.add_block(DagBlock::new(v, vec![h]));
            builder.add_block(DagBlock::new(s, vec![r]));
            builder.add_block(DagBlock::new(x, vec![s]));
            builder.add_block(DagBlock::new(t, vec![r]));
            builder.add_block(DagBlock::new(y, vec![t]));
            builder.add_block(DagBlock::new(b, vec![u, v, x, y]));
        }

        let headers_store = Arc::new(MemoryHeaderStore::new());
        for (hash, parents, bits, topological_key) in blocks {
            let mut header = Header::from_precomputed_hash(hash, parents);
            header.bits = bits;
            header.blue_work = BlueWorkType::from_u64(topological_key);
            headers_store.insert(Arc::new(header));
        }

        let reachability_service = MTReachabilityService::new(Arc::new(RwLock::new(reachability)));
        let relations_service = FutureIntersectRelations::new(relations, reachability_service.clone(), r);
        let dk_map = RefCell::new(HashMap::new());
        let coloring_store = Arc::new(MemoryConflictZoneColoringStore::new(dk_map));
        let manager: ConflictZoneManager<_, _, _, _> = ConflictZoneManager::with_free_search(
            K,
            r,
            coloring_store,
            headers_store,
            relations_service,
            reachability_service.clone(),
            true,
        );

        manager.fill_zone_data(&[b]);

        // Coloring records. (block, anchor, engine blue_work, blue_score). The blue_work column
        // is the inclusive W and matches the reference fixture's `score` column exactly
        // (1, 4, 11, 11, 5, 15, 5, 15, 22); blue_score is the blue-set cardinality, endpoint
        // included.
        let records: [(Hash, Hash, u64, u64); 9] = [
            (r, ORIGIN, 1, 1),
            (h, r, 4, 2),
            (u, h, 11, 3),
            (v, h, 11, 3),
            (s, r, 5, 2),
            (x, s, 15, 3),
            (t, r, 5, 2),
            (y, t, 15, 3),
            (b, r, 22, 4),
        ];
        for &(hash, anchor, bw, bs) in &records {
            let cd = manager.get_data(hash).unwrap();
            assert_eq!(cd.selected_anchor, anchor, "selected anchor of {hash:?}");
            assert_eq!(cd.blue_work, BlueWorkType::from_u64(bw), "inclusive W_k of {hash:?} (= engine blue_work)");
            assert_eq!(cd.blue_score, bs, "blue-set cardinality of {hash:?}");
        }

        // H(x): max individual work in the inclusive past. The bound inputs at b:
        // u_b = max H(parents) = 10, hence Δ = q * u_b = 20.
        let h_max: [(Hash, u64); 9] = [(r, 1), (h, 3), (u, 7), (v, 7), (s, 4), (x, 10), (t, 4), (y, 10), (b, 10)];
        for &(hash, hm) in &h_max {
            assert_eq!(manager.get_data(hash).unwrap().historical_max_work, BlueWorkType::from_u64(hm), "H of {hash:?}");
        }

        // The expected table, row by row. (anchor, expected packet — ties by larger hash first,
        // engine candidate value = W_k(a) + packet work, candidate work at b = engine
        // value + w(b)).
        let tips: Vec<Hash> = vec![u, v, x, y];
        let wb = BlueWorkType::from_u64(1);
        let table: [(Hash, Vec<Hash>, u64, u64); 8] = [
            (x, vec![], 15, 16),
            (y, vec![], 15, 16),
            (u, vec![], 11, 12),
            (v, vec![], 11, 12),
            (s, vec![x], 15, 16),
            (t, vec![y], 15, 16),
            (h, vec![v, u], 18, 19), // first saturated anchor: q = 2 members
            (r, vec![y, x], 21, 22), // the later root wins
        ];
        for &(anchor, ref expected_packet, engine_value, candidate_at_b) in &table {
            let packet = manager.take_packet(anchor, &tips, 2);
            assert_eq!(packet.as_slice(), expected_packet.as_slice(), "packet of anchor {anchor:?}");
            let packet_work: BlueWorkType = packet.iter().copied().map(|p| manager.block_work(p)).sum();
            let value = manager.get_data(anchor).unwrap().blue_work + packet_work;
            assert_eq!(value, BlueWorkType::from_u64(engine_value), "engine candidate value at {anchor:?}");
            assert_eq!(value + wb, BlueWorkType::from_u64(candidate_at_b), "candidate work at b for anchor {anchor:?}");
            // Every packet obeys the guaranteed bound Δ = 20.
            assert!(packet_work <= BlueWorkType::from_u64(20), "packet work bound violated at {anchor:?}");
        }

        // The search itself (free mode, k = 1): the first saturated anchor h (candidate 19)
        // must not stop it — the root wins with packet {x, y} and candidate work 22.
        let cd = manager.find_selected_anchor(&tips, K, None, None);
        assert_eq!(cd.selected_anchor, r, "the later root must win with work 22, not the saturated anchor h");
        // The record's blues are the anchor plus the packet reversed: the packet {{x, y}} with T
        // ties by larger hash first yields blues [r, x, y].
        assert_eq!(cd.blues.iter().copied().collect::<Vec<Hash>>(), vec![r, x, y], "the search's blues for the target");

        // The packet flows into the coloring: blues = anchor + packet reversed (ascending).
        let cd_b = manager.get_data(b).unwrap();
        assert_eq!(cd_b.blues.iter().copied().collect::<Vec<Hash>>(), vec![r, x, y], "b's blues");
    }

    /// The anchor search must rank candidates by `W_k(a)` — the anchor's inclusive
    /// `ColoringData.blue_work`, i.e. inherited work PLUS the anchor's own individual work
    /// (maximize `W_k(a) + packet work`). Ranking by inherited work alone hides a heavy anchor's
    /// own work and picks a strictly lighter anchor.
    ///
    /// ~~~text
    /// r(1) → h(8)        r(1) → s(4)        h, s → b(11)
    /// ~~~
    ///
    /// k = 0 (q = 1). The optimal anchor for b is h: `W_k(h) = 9` with an empty open
    /// diamond, recorded W(b) = blue_work(b) = 9 + 11 = 20. Ranking by inherited work alone
    /// instead prefers r — packet {s} gives 0 + 4 = 4 > h's inherited 1 — recording
    /// W(b) = 1 + 4 + 11 = 16.
    #[test]
    fn test_anchor_search_ranks_by_inclusive_work() {
        // calc_work(bits): exponent 32 → work = floor(2^24 / mantissa); exponent 33 for work 1.
        // Mantissas avoid exact divisions: the `+1` in floor(2^256/(target+1)) drops exact
        // multiples (e.g. 2^21 would yield 7, not 8).
        const BITS_W1: u32 = (33 << 24) | 40000;
        const BITS_W8: u32 = (32 << 24) | 2097151;
        const BITS_W4: u32 = (32 << 24) | 4194303;
        const BITS_W11: u32 = (32 << 24) | 1525201;
        assert_eq!(calc_work(BITS_W1), BlueWorkType::from_u64(1));
        assert_eq!(calc_work(BITS_W8), BlueWorkType::from_u64(8));
        assert_eq!(calc_work(BITS_W4), BlueWorkType::from_u64(4));
        assert_eq!(calc_work(BITS_W11), BlueWorkType::from_u64(11));

        const K: KType = 0;
        let h_of = |id: u64| Hash::from_u64_word(id);
        let (r, h, s, b) = (h_of(0), h_of(1), h_of(2), h_of(3));

        // (hash, parents, bits, header blue_work = accumulated strict-past work T).
        // T(b) is irrelevant (the target is never a packet member).
        let blocks: [(Hash, Vec<Hash>, u32, u64); 4] =
            [(r, vec![], BITS_W1, 0), (h, vec![r], BITS_W8, 1), (s, vec![r], BITS_W4, 1), (b, vec![h, s], BITS_W11, 13)];

        let mut reachability = MemoryReachabilityStore::new();
        let mut relations = MemoryRelationsStore::new();
        {
            let mut builder = DagBuilder::new(&mut reachability, &mut relations);
            builder.init();
            builder.add_block(DagBlock::genesis(r));
            builder.add_block(DagBlock::new(h, vec![r]));
            builder.add_block(DagBlock::new(s, vec![r]));
            builder.add_block(DagBlock::new(b, vec![h, s]));
        }

        let headers_store = Arc::new(MemoryHeaderStore::new());
        for (hash, parents, bits, topological_key) in blocks {
            let mut header = Header::from_precomputed_hash(hash, parents);
            header.bits = bits;
            header.blue_work = BlueWorkType::from_u64(topological_key);
            headers_store.insert(Arc::new(header));
        }

        let reachability_service = MTReachabilityService::new(Arc::new(RwLock::new(reachability)));
        let relations_service = FutureIntersectRelations::new(relations, reachability_service.clone(), r);
        let dk_map = RefCell::new(HashMap::new());
        let coloring_store = Arc::new(MemoryConflictZoneColoringStore::new(dk_map));
        let manager: ConflictZoneManager<_, _, _, _> = ConflictZoneManager::with_free_search(
            K,
            r,
            coloring_store,
            headers_store,
            relations_service,
            reachability_service.clone(),
            true,
        );

        manager.fill_zone_data(&[b]);

        // The record must carry b's full inclusive work: W(b) = W_k(h) + w(b) = 9 + 11 = 20.
        let cd = manager.get_data(b).unwrap();
        assert_eq!(cd.selected_anchor, h, "anchor h (W_k = 9) must beat r (W_k = 1) despite r's packet {s}");
        assert_eq!(cd.blue_work, BlueWorkType::from_u64(20), "blue_work(b) must be the inclusive W(b) = 20, not 16 via r");
        assert_eq!(cd.blue_score, 3, "blue set {{r, h, b}} has cardinality 3");
        assert_eq!(cd.blues.iter().copied().collect::<Vec<Hash>>(), vec![h], "b's blues = [h] (empty packet)");

        // Direct search check (free mode, k = 0).
        let cd_search = manager.find_selected_anchor(&[h, s], K, None, None);
        assert_eq!(cd_search.selected_anchor, h, "the heavy chain must win");
        assert_eq!(
            cd_search.blues.iter().copied().collect::<Vec<Hash>>(),
            vec![h],
            "h's open diamond to b is empty, so the blues are [h]"
        );
    }

    /// The single-parent shortcut must gate on `parents`, not on the agreeing count.
    /// With one agreeing parent among two maximal parents,
    /// the shortcut would anchor X at N with an empty packet ({c, N, X}); the rule
    /// gives anchor c with packet [y, N] ({c, y, N, X}).
    ///
    /// Topology (chain parents on the selected edges):
    ///
    /// ```text
    /// c ─┬─ N ──┐
    ///    └─ y ──┴─ X      parents [N, y], chain parent N, k = 1
    /// ```
    #[test]
    fn test_shortcut_requires_single_maximal_parent() {
        let c: Hash = 1_u64.into(); // conflict genesis
        let n: Hash = 2_u64.into();
        let y: Hash = 3_u64.into();
        let x: Hash = 4_u64.into();

        let mut reachability = MemoryReachabilityStore::new();
        let mut relations_store = MemoryRelationsStore::new();
        {
            let mut builder = DagBuilder::new(&mut reachability, &mut relations_store);
            builder.init();
            builder.add_block(DagBlock::new(c, vec![ORIGIN]));
            builder.add_block_with_selected_parent(DagBlock::new(n, vec![c]), c);
            builder.add_block_with_selected_parent(DagBlock::new(y, vec![c]), c);
            builder.add_block_with_selected_parent(DagBlock::new(x, vec![n, y]), n);
        }

        let headers_store = Arc::new(MemoryHeaderStore::new());
        {
            // Equal individual work (same bits) so the comparison isolates the packet effect:
            // c's open diamond {y, N} adds two blocks that N's empty packet cannot match.
            let set_header = |hash: Hash, parents: Vec<Hash>| {
                let mut header = Header::from_precomputed_hash(hash, parents);
                header.bits = 0x207fffff;
                headers_store.insert(Arc::new(header));
            };
            set_header(c, vec![]);
            set_header(n, vec![c]);
            set_header(y, vec![c]);
            set_header(x, vec![n, y]);
        }

        let reachability_service = MTReachabilityService::new(Arc::new(RwLock::new(reachability)));
        let relations_service = FutureIntersectRelations::new(relations_store, reachability_service.clone(), c);

        let dk_map = RefCell::new(HashMap::new());
        let coloring_store = Arc::new(MemoryConflictZoneColoringStore::new(dk_map));

        // Committed manager rooted at the conflict genesis c, k = 1 (q = 2).
        let manager = ConflictZoneManager::new(
            1,
            c,
            coloring_store,
            headers_store.clone(),
            relations_service.clone(),
            reachability_service.clone(),
            bare_tree(),
        );
        manager.init_root();
        manager.fill_zone_data(&[x]);

        // X's NCA is N: only N agrees (y's chain is c -> y), but y is still a maximal parent.
        let parents: Vec<Hash> = manager.relations_store.get_parents(x).unwrap().iter().copied().collect();
        let nca = manager.reachability_service.get_next_chain_ancestor(x, manager.root);
        assert_eq!(nca, n, "X's NCA is N");

        // The shortcut (single anchor, empty packet) is only valid for one maximal parent.
        // Here `parents.len() == 2`, so the search must run and anchor X at c.
        let cd = manager.find_selected_anchor(&parents, 1, Some(nca), Some(x));
        assert_eq!(cd.selected_anchor, c, "the search must anchor X at the deeper ancestor c, not the single agreeing parent N");
        // Equal individual work: the tie is broken by the reverse-topological (larger-hash-first)
        // order: y (3) precedes N (2). The record's blues are the anchor plus the packet reversed.
        assert_eq!(
            cd.blues.iter().copied().collect::<Vec<Hash>>(),
            vec![c, n, y],
            "X's blues are the anchor c plus the open diamond {{y, N}}, ties broken larger-hash-first"
        );
    }

    /// The packet-work cutoff bound must cover ALL maximal parents, not just the agreeing
    /// ones: packets are drawn from `parents`, so a non-agreeing parent's H must bound its
    /// packet work too.
    ///
    /// Topology (chain parents on the selected edges):
    ///
    /// ```text
    /// A ─┬─ N ─┬─ Y1 ──┐
    ///    │     └─ Y2 ──┼─ X
    ///    └─ B ──── C ──┘
    /// ```
    ///
    /// X: parents [Y1, Y2, C], chain parent Y1; C: parents [B, N], chain parent B; k = 0.
    /// X's NCA is N, so Y1 and Y2 agree while C does not. C carries the far higher work:
    /// anchoring at N collects the packet [C] and scores W_k(N) + w(C) = 12, strictly above
    /// any agreeing-parent anchor (W_k(Y1) = W_k(Y2) = 3, empty packets). A bound over the
    /// agreeing set only (Δ = q·max H(Y1, Y2) = 1) is too small: the expansion gate fires on
    /// Y1/Y2 before N is ever scored, and the search returns an empty packet; the committed
    /// coloring comes out smaller than the rule gives.
    #[test]
    fn test_cut_bound_covers_non_agreeing_maximal_parent() {
        let a: Hash = 1_u64.into(); // conflict genesis
        let n: Hash = 2_u64.into();
        let b: Hash = 3_u64.into();
        let y1: Hash = 4_u64.into();
        let y2: Hash = 5_u64.into();
        let c: Hash = 6_u64.into();
        let x: Hash = 7_u64.into();

        let mut reachability = MemoryReachabilityStore::new();
        let mut relations_store = MemoryRelationsStore::new();
        {
            let mut builder = DagBuilder::new(&mut reachability, &mut relations_store);
            builder.init();
            builder.add_block(DagBlock::new(a, vec![ORIGIN]));
            builder.add_block_with_selected_parent(DagBlock::new(n, vec![a]), a);
            builder.add_block_with_selected_parent(DagBlock::new(b, vec![a]), a);
            builder.add_block_with_selected_parent(DagBlock::new(y1, vec![n]), n);
            builder.add_block_with_selected_parent(DagBlock::new(y2, vec![n]), n);
            builder.add_block_with_selected_parent(DagBlock::new(c, vec![b, n]), b);
            builder.add_block_with_selected_parent(DagBlock::new(x, vec![y1, y2, c]), y1);
        }

        let headers_store = Arc::new(MemoryHeaderStore::new());
        {
            // Work 1 for every block except C, which carries the far higher work.
            const BITS_W1: u32 = (33 << 24) | 40000; // calc_work == 1
            const BITS_W10: u32 = (32 << 24) | 1600000; // calc_work == 10
            let set_header = |hash: Hash, parents: Vec<Hash>, bits: u32| {
                let mut header = Header::from_precomputed_hash(hash, parents);
                header.bits = bits;
                headers_store.insert(Arc::new(header));
            };
            set_header(a, vec![], BITS_W1);
            set_header(n, vec![a], BITS_W1);
            set_header(b, vec![a], BITS_W1);
            set_header(y1, vec![n], BITS_W1);
            set_header(y2, vec![n], BITS_W1);
            set_header(c, vec![b, n], BITS_W10);
            set_header(x, vec![y1, y2, c], BITS_W1);
        }

        let reachability_service = MTReachabilityService::new(Arc::new(RwLock::new(reachability)));
        let relations_service = FutureIntersectRelations::new(relations_store, reachability_service.clone(), a);

        let dk_map = RefCell::new(HashMap::new());
        let coloring_store = Arc::new(MemoryConflictZoneColoringStore::new(dk_map));

        // Committed manager rooted at the conflict genesis A, k = 0 (q = 1).
        let manager = ConflictZoneManager::new(
            0,
            a,
            coloring_store,
            headers_store.clone(),
            relations_service.clone(),
            reachability_service.clone(),
            bare_tree(),
        );
        manager.init_root();
        manager.fill_zone_data(&[x]);

        // X's NCA is N (the chain child of the conflict genesis on X's chain): Y1 and Y2
        // agree with it, C does not.
        let parents: Vec<Hash> = manager.relations_store.get_parents(x).unwrap().iter().copied().collect();
        let nca = manager.reachability_service.get_next_chain_ancestor(x, manager.root);
        assert_eq!(nca, n, "X's NCA is N");

        // The rule's optimum: anchor N with packet [C]. C lies in N's open diamond even
        // though C does not agree with X's NCA (diamond blocks need not agree).
        let cd = manager.find_selected_anchor(&parents, 0, Some(nca), Some(x));
        assert_eq!(
            cd.selected_anchor, n,
            "the search must anchor X at N: value(N) = W_k(N) + w(C) = 12 beats every agreeing-parent anchor"
        );
        assert_eq!(
            cd.blues.iter().copied().collect::<Vec<Hash>>(),
            vec![n, c],
            "N's open diamond to X yields C as its top-1 packet: blues [n, c]"
        );
    }

    /// The anchor walk must pass through non-agreeing intermediates. An agreeing anchor
    /// reachable only through a non-agreeing block is still a valid anchor; only *anchors*
    /// are restricted by agreement, while diamond blocks need not agree.
    ///
    /// Topology (chain parents on the selected edges):
    ///
    /// ```text
    /// c ─┬─ n ─┬─ Y ──────────┐
    ///    │     └─ H ──┐       ├─ X
    ///    └─ z ──────── m ─────┘
    /// ```
    ///
    /// X: parents [Y, m], chain parent Y; m: parents [H, z], chain parent z; k = 0.
    /// X's NCA is n, so Y agrees while m does not. H agrees with n but is a parent only of
    /// the non-agreeing m, so a walk that pushes only agreeing parents never considers it.
    /// Anchoring at H collects the packet [m] and scores W_k(H) + w(m) = 13, strictly above
    /// the best agreeing-parent anchor Y (W_k(Y) = 3, empty packet).
    #[test]
    fn test_anchor_walk_passes_through_non_agreeing_parent() {
        let r: Hash = 1_u64.into(); // conflict genesis
        let n: Hash = 2_u64.into();
        let z: Hash = 3_u64.into();
        let y: Hash = 4_u64.into();
        let h: Hash = 5_u64.into();
        let m: Hash = 6_u64.into();
        let x: Hash = 7_u64.into();

        let mut reachability = MemoryReachabilityStore::new();
        let mut relations_store = MemoryRelationsStore::new();
        {
            let mut builder = DagBuilder::new(&mut reachability, &mut relations_store);
            builder.init();
            builder.add_block(DagBlock::new(r, vec![ORIGIN]));
            builder.add_block_with_selected_parent(DagBlock::new(n, vec![r]), r);
            builder.add_block_with_selected_parent(DagBlock::new(z, vec![r]), r);
            builder.add_block_with_selected_parent(DagBlock::new(y, vec![n]), n);
            builder.add_block_with_selected_parent(DagBlock::new(h, vec![n]), n);
            builder.add_block_with_selected_parent(DagBlock::new(m, vec![h, z]), z);
            builder.add_block_with_selected_parent(DagBlock::new(x, vec![y, m]), y);
        }

        let headers_store = Arc::new(MemoryHeaderStore::new());
        {
            // Work 1 for every block except m, which carries the far higher work, so the
            // H-anchored optimum is unambiguous.
            const BITS_W1: u32 = (33 << 24) | 40000; // calc_work == 1
            const BITS_W10: u32 = (32 << 24) | 1600000; // calc_work == 10
            let set_header = |hash: Hash, parents: Vec<Hash>, bits: u32| {
                let mut header = Header::from_precomputed_hash(hash, parents);
                header.bits = bits;
                headers_store.insert(Arc::new(header));
            };
            set_header(r, vec![], BITS_W1);
            set_header(n, vec![r], BITS_W1);
            set_header(z, vec![r], BITS_W1);
            set_header(y, vec![n], BITS_W1);
            set_header(h, vec![n], BITS_W1);
            set_header(m, vec![h, z], BITS_W10);
            set_header(x, vec![y, m], BITS_W1);
        }

        let reachability_service = MTReachabilityService::new(Arc::new(RwLock::new(reachability)));
        let relations_service = FutureIntersectRelations::new(relations_store, reachability_service.clone(), r);

        let dk_map = RefCell::new(HashMap::new());
        let coloring_store = Arc::new(MemoryConflictZoneColoringStore::new(dk_map));

        // Committed manager rooted at the conflict genesis, k = 0 (q = 1).
        let manager = ConflictZoneManager::new(
            0,
            r,
            coloring_store,
            headers_store.clone(),
            relations_service.clone(),
            reachability_service.clone(),
            bare_tree(),
        );
        manager.init_root();
        manager.fill_zone_data(&[x]);

        // X's NCA is n: Y agrees with it, m does not.
        let parents: Vec<Hash> = manager.relations_store.get_parents(x).unwrap().iter().copied().collect();
        let nca = manager.reachability_service.get_next_chain_ancestor(x, manager.root);
        assert_eq!(nca, n, "X's NCA is n");

        // The rule's optimum: anchor H with packet [m]. H agrees with X's NCA, and m is an
        // open-diamond block that need not agree.
        let cd = manager.find_selected_anchor(&parents, 0, Some(nca), Some(x));
        assert_eq!(
            cd.selected_anchor, h,
            "the search must anchor X at H: value(H) = W_k(H) + w(m) = 13 beats the agreeing-parent anchors"
        );
        assert_eq!(
            cd.blues.iter().copied().collect::<Vec<Hash>>(),
            vec![h, m],
            "H's open diamond to X yields m as its top-1 packet: blues [h, m]"
        );
    }

    // States at coloring time: the insert wrapper publishes each colored
    // block's UMC state under the id the coloring registration allocated, and
    // init_root publishes the genesis state the same way. The tests observe
    // the published states through the tree facade only; every expectation is
    // recomputed from the fixture DAG and the colorings, never from the
    // state-building path.

    /// A committed manager's tree store over nothing in particular, for tests
    /// that color blocks but never look at a UMC state.
    fn bare_tree() -> Arc<MemoryUmcTreeStore<Hash, SignedWork>> {
        Arc::new(MemoryUmcTreeStore::<Hash, SignedWork>::new())
    }

    /// The shared-id-image store rig for the state-building tests: one
    /// temporary database carries the conflict-zone coloring store and the UMC
    /// tree facade over one cloned version map, so a coloring insert's
    /// registration is the id the tree resolves and publishes at.
    struct ZoneStores {
        /// Shared database handle, for checks that read around the stores' caches.
        db: Arc<DB>,
        /// The conflict-zone coloring store over the rig's database.
        coloring_store: Arc<DbConflictZoneColoringStore>,
        /// The UMC tree facade over the rig's database.
        tree_store: Arc<UmcTreeStores<Hash, SignedWork>>,
        /// Keeps the database alive; declared last so it drops after the stores
        /// that hold database references.
        _lt: DbLifetime,
    }

    /// The committed manager under test: DB coloring store and tree facade over
    /// the rig, memory stores for the DAG sides.
    type ZoneManager =
        ConflictZoneManager<DbConflictZoneColoringStore, MemoryHeaderStore, MemoryRelationsStore, MemoryReachabilityStore>;

    /// The shared-id-image rig: the coloring store and the tree facade over one temporary database.
    fn zone_stores() -> ZoneStores {
        let (_lt, tree_store, coloring_store, db) = test_facade_with_coloring();
        ZoneStores { db, coloring_store, tree_store, _lt }
    }

    /// The committed manager under test, over the rig's stores.
    fn zone_manager(
        stores: &ZoneStores,
        k: KType,
        root: Hash,
        headers: &Arc<MemoryHeaderStore>,
        relations_service: FutureIntersectRelations<MemoryRelationsStore, MTReachabilityService<MemoryReachabilityStore>>,
        reachability_service: MTReachabilityService<MemoryReachabilityStore>,
    ) -> ZoneManager {
        ConflictZoneManager::new(
            k,
            root,
            stores.coloring_store.clone(),
            headers.clone(),
            relations_service,
            reachability_service,
            stores.tree_store.clone(),
        )
    }

    /// Inserts headers carrying the same bits for every block, so `calc_work`
    /// of the bits is one uniform per-block work, with explicit blue work for
    /// topological and selected-parent ordering.
    fn insert_weighted_headers(headers: &Arc<MemoryHeaderStore>, blocks: &[(Hash, Vec<Hash>, u64)]) {
        for (hash, parents, blue_work) in blocks {
            let mut header = Header::from_precomputed_hash(*hash, parents.clone());
            header.bits = 0x207fffff;
            header.blue_work = BlueWorkType::from_u64(*blue_work);
            headers.insert(Arc::new(header));
        }
    }

    /// The oracle-test zone: two chains off the genesis, merged by the tip.
    struct MergeZone {
        g: Hash,
        a: Hash,
        z: Hash,
        a1: Hash,
        z1: Hash,
        m: Hash,
    }

    /// Builds the merge zone:
    ///
    ///         g
    ///        / \
    ///        a   z
    ///        |   |
    ///        a1  z1
    ///         \ /
    ///          m
    fn build_merge_zone(
        reachability: &mut MemoryReachabilityStore,
        relations: &mut MemoryRelationsStore,
        headers: &Arc<MemoryHeaderStore>,
    ) -> MergeZone {
        let zone =
            MergeZone { g: 1_u64.into(), a: 2_u64.into(), z: 3_u64.into(), a1: 4_u64.into(), z1: 5_u64.into(), m: 6_u64.into() };
        {
            let mut builder = DagBuilder::new(reachability, relations);
            builder.init();
            builder.add_block(DagBlock::new(zone.g, vec![ORIGIN]));
            builder.add_block_with_selected_parent(DagBlock::new(zone.a, vec![zone.g]), zone.g);
            builder.add_block_with_selected_parent(DagBlock::new(zone.z, vec![zone.g]), zone.g);
            builder.add_block_with_selected_parent(DagBlock::new(zone.a1, vec![zone.a]), zone.a);
            builder.add_block_with_selected_parent(DagBlock::new(zone.z1, vec![zone.z]), zone.z);
            builder.add_block_with_selected_parent(DagBlock::new(zone.m, vec![zone.a1, zone.z1]), zone.z1);
        }
        insert_weighted_headers(
            headers,
            &[
                (zone.g, vec![], 0),
                (zone.a, vec![zone.g], 1),
                (zone.z, vec![zone.g], 2),
                (zone.a1, vec![zone.a], 3),
                (zone.z1, vec![zone.z], 4),
                (zone.m, vec![zone.a1, zone.z1], 8),
            ],
        );
        zone
    }

    /// The zone and the block whose state the oracle recomputes.
    struct OracleInput {
        /// The conflict genesis the zone roots at.
        root: Hash,
        /// The block whose published state the oracle recomputes.
        x: Hash,
    }

    /// The state the insert wrapper must publish for `x`, recomputed from the
    /// fixture DAG and the manager's colorings without touching the
    /// state-building path. The leaves are, in arrival order, the merged blues
    /// and the block of each coloring on `x`'s selected-parent chain from the
    /// root, starting from the genesis leaf. A leaf's score is the work of its
    /// blue strict descendants in the state's blue set minus the work of the
    /// voted reds (each coloring's reds that are not chain descendants of the
    /// block's own next chain ancestor above the root) that are its strict
    /// descendants. Every fixture block carries the same header bits, so every
    /// block's work is `unit_work`.
    fn oracle_state(
        manager: &ZoneManager,
        reachability: &MTReachabilityService<MemoryReachabilityStore>,
        zone: OracleInput,
        unit_work: SignedWork,
    ) -> Vec<LeafScore<Hash, SignedWork>> {
        let OracleInput { root, x } = zone;
        // The selected-parent chain from the root down to x: the order the
        // fill builds the states in.
        let mut chain = vec![x];
        let mut current = x;
        while current != root {
            current = manager.get_selected_parent(current).unwrap();
            chain.push(current);
        }
        chain.reverse();

        let mut leaves: Vec<Hash> = Vec::new();
        let mut blue_set: BlockHashSet = BlockHashSet::new();
        let mut voted_reds: Vec<Hash> = Vec::new();
        for &block in &chain {
            let cd = manager.get_data(block).unwrap();
            if block == root {
                // The genesis state starts from scratch: its single leaf is
                // the root itself.
                leaves.push(root);
                blue_set.insert(root);
                continue;
            }
            for &blue in cd.blues.iter().skip(1) {
                leaves.push(blue);
                blue_set.insert(blue);
            }
            leaves.push(block);
            blue_set.insert(block);
            // Reds of the block's own subgroup are its grays and never vote.
            let subgroup_nca = reachability.get_next_chain_ancestor(block, root);
            let is_gray = |hash: Hash| reachability.is_chain_ancestor_of(subgroup_nca, hash);
            for &red in cd.reds.iter() {
                if !is_gray(red) {
                    voted_reds.push(red);
                }
            }
        }

        let mut scores = Vec::with_capacity(leaves.len());
        for &leaf in &leaves {
            let mut score = SignedWork::zero();
            for &blue in &blue_set {
                if blue != leaf && reachability.is_dag_ancestor_of(leaf, blue) {
                    score += unit_work;
                }
            }
            for &red in &voted_reds {
                if red != leaf && reachability.is_dag_ancestor_of(leaf, red) {
                    score = score - unit_work;
                }
            }
            scores.push(LeafScore { value: leaf, score });
        }
        scores
    }

    /// Every listed block's id resolves to a published state whose leaves and
    /// scores equal the recomputed oracle.
    fn assert_states_match_oracle(
        manager: &ZoneManager,
        reachability: &MTReachabilityService<MemoryReachabilityStore>,
        tree: &UmcTreeStores<Hash, SignedWork>,
        root: Hash,
        k: KType,
        blocks: &[Hash],
        unit_work: SignedWork,
    ) {
        for &block in blocks {
            let key = ConflictZoneColoringKey::new(root, block, k, false);
            let version = tree.resolve_anchor(&key).unwrap().unwrap_or_else(|| panic!("block {block:?}'s coloring registered no id"));
            assert!(tree.metadata(k, version).unwrap().is_some(), "block {block:?} published its state");
            let expected = oracle_state(manager, reachability, OracleInput { root, x: block }, unit_work);
            assert_eq!(tree.scores(k, version).unwrap(), expected, "state of block {block:?} at k {k}");
        }
    }

    /// Every colored block's id resolves and its published leaf scores equal
    /// the descendant-work oracle across k in {0, 1, 3}. Kills the index-0
    /// skip (a duplicated or dropped selected parent shifts the leaf list) and
    /// any off-by-one in the merged blue set.
    ///
    /// At k = 0 and k = 1 both a and a1 land red in m's coloring and both vote
    /// on the genesis leaf; at k = 3 they both merge blue, so m's state
    /// carries six leaves with z's branch incomparable to a's and the blue
    /// arrivals run through the hole-corrected path.
    #[test]
    fn test_state_builds_match_descendant_work_oracle_across_k() {
        for k in [0u16, 1, 3] {
            let stores = zone_stores();
            let mut reachability = MemoryReachabilityStore::new();
            let mut relations = MemoryRelationsStore::new();
            let headers = Arc::new(MemoryHeaderStore::new());
            let zone = build_merge_zone(&mut reachability, &mut relations, &headers);
            let blocks = vec![zone.g, zone.a, zone.z, zone.a1, zone.z1, zone.m];
            let reachability_service = MTReachabilityService::new(Arc::new(RwLock::new(reachability)));
            let relations_service = FutureIntersectRelations::new(relations, reachability_service.clone(), zone.g);
            let manager = zone_manager(&stores, k, zone.g, &headers, relations_service, reachability_service.clone());

            manager.fill_zone_data(&[zone.m]);

            let unit_work = SignedWork::from(calc_work(0x207fffff));
            let tree = &stores.tree_store;
            assert_states_match_oracle(&manager, &reachability_service, tree, zone.g, k, &blocks, unit_work);
        }
    }

    /// The reclassification zone: a packet block the chain classifies twice,
    /// first blue, then red.
    struct ReclassZone {
        g: Hash,
        r: Hash,
        a: Hash,
        b: Hash,
    }

    /// Builds the reclassification zone:
    ///
    ///         g
    ///        / \
    ///       r   a    (a's parents are g and r; selected parent g)
    ///           |
    ///           b    (b's selected parent is a)
    ///
    /// r carries no coloring of its own: the chain blocks classify it.
    fn build_reclass_zone(
        reachability: &mut MemoryReachabilityStore,
        relations: &mut MemoryRelationsStore,
        headers: &Arc<MemoryHeaderStore>,
    ) -> ReclassZone {
        let zone = ReclassZone { g: 1_u64.into(), r: 2_u64.into(), a: 3_u64.into(), b: 4_u64.into() };
        {
            let mut builder = DagBuilder::new(reachability, relations);
            builder.init();
            builder.add_block(DagBlock::new(zone.g, vec![ORIGIN]));
            builder.add_block_with_selected_parent(DagBlock::new(zone.r, vec![zone.g]), zone.g);
            builder.add_block_with_selected_parent(DagBlock::new(zone.a, vec![zone.g, zone.r]), zone.g);
            builder.add_block_with_selected_parent(DagBlock::new(zone.b, vec![zone.a]), zone.a);
        }
        insert_weighted_headers(
            headers,
            &[(zone.g, vec![], 0), (zone.r, vec![zone.g], 1), (zone.a, vec![zone.g, zone.r], 2), (zone.b, vec![zone.a], 3)],
        );
        zone
    }

    /// A packet block the chain reclassifies keeps its single leaf: its own red lands on its strict ancestors alone, never on itself, and the leaf keeps the work of its blue future.
    /// The two classifications are the ones a packet competition hands to two points of view over the same candidates; the colorings here feed them to one chain so one state build answers for both.
    /// The oracle must agree with the built states: a red never debits the leaf of its own block.
    #[test]
    fn test_reclassified_packet_block_never_debits_its_own_leaf() {
        let stores = zone_stores();
        let mut reachability = MemoryReachabilityStore::new();
        let mut relations = MemoryRelationsStore::new();
        let headers = Arc::new(MemoryHeaderStore::new());
        let zone = build_reclass_zone(&mut reachability, &mut relations, &headers);
        let reachability_service = MTReachabilityService::new(Arc::new(RwLock::new(reachability)));
        let relations_service = FutureIntersectRelations::new(relations, reachability_service.clone(), zone.g);
        let manager = zone_manager(&stores, 0, zone.g, &headers, relations_service, reachability_service.clone());

        manager.init_root();
        let unit_blue = calc_work(0x207fffff);
        // a's coloring merges r as its packet winner: r leafs blue.
        manager
            .insert(
                zone.a,
                Arc::new(ColoringData::new(
                    3,
                    unit_blue * 3,
                    zone.g,
                    BlockHashes::new(vec![zone.g, zone.r]),
                    BlockHashes::new(Vec::new()),
                    unit_blue,
                )),
            )
            .unwrap();
        // b's coloring drops r from the packet and votes it red: r is no chain
        // descendant of b's own subgroup, so the red is foreign and votes.
        manager
            .insert(
                zone.b,
                Arc::new(ColoringData::new(
                    4,
                    unit_blue * 4,
                    zone.a,
                    BlockHashes::new(vec![zone.a]),
                    BlockHashes::new(vec![zone.r]),
                    unit_blue,
                )),
            )
            .unwrap();

        let unit_work = SignedWork::from(unit_blue);
        let tree = &stores.tree_store;
        let blocks = vec![zone.g, zone.a, zone.b];
        assert_states_match_oracle(&manager, &reachability_service, tree, zone.g, 0, &blocks, unit_work);

        // Hand-derived state of b: the reclassified leaf keeps the work of its blue future (+1 from a, +1 from b) and pays no red of its own, while its red debits g alone; a keeps b's blue work only.
        let key = ConflictZoneColoringKey::new(zone.g, zone.b, 0, false);
        let version = tree.resolve_anchor(&key).unwrap().unwrap();
        assert_eq!(
            tree.scores(0, version).unwrap(),
            vec![
                LeafScore { value: zone.g, score: SignedWork::from(unit_blue * 2) },
                LeafScore { value: zone.r, score: SignedWork::from(unit_blue * 2) },
                LeafScore { value: zone.a, score: unit_work },
                LeafScore { value: zone.b, score: SignedWork::zero() },
            ],
            "state(b): the reclassified leaf keeps its blue future and never pays its own red"
        );
    }

    /// The gray-filter zone: the tip merges its own subgroup's branch with the
    /// other subgroup's chain.
    struct GrayZone {
        g: Hash,
        a: Hash,
        z: Hash,
        e2: Hash,
        z1: Hash,
        c1: Hash,
        c3: Hash,
    }

    /// Builds the gray-filter zone (k = 0):
    ///
    ///          g
    ///         / \
    ///         a   z
    ///        / \   \
    ///       c1  e2  z1     (z1's parents are z and a)
    ///        \  |  /
    ///         \ | /
    ///           c3         (c3's parents are c1, e2 and z1)
    fn build_gray_zone(
        reachability: &mut MemoryReachabilityStore,
        relations: &mut MemoryRelationsStore,
        headers: &Arc<MemoryHeaderStore>,
    ) -> GrayZone {
        let zone = GrayZone {
            g: 1_u64.into(),
            a: 2_u64.into(),
            z: 3_u64.into(),
            e2: 4_u64.into(),
            z1: 5_u64.into(),
            c1: 6_u64.into(),
            c3: 7_u64.into(),
        };
        {
            let mut builder = DagBuilder::new(reachability, relations);
            builder.init();
            builder.add_block(DagBlock::new(zone.g, vec![ORIGIN]));
            builder.add_block_with_selected_parent(DagBlock::new(zone.a, vec![zone.g]), zone.g);
            builder.add_block_with_selected_parent(DagBlock::new(zone.z, vec![zone.g]), zone.g);
            builder.add_block_with_selected_parent(DagBlock::new(zone.e2, vec![zone.a]), zone.a);
            builder.add_block_with_selected_parent(DagBlock::new(zone.z1, vec![zone.z, zone.a]), zone.z);
            builder.add_block_with_selected_parent(DagBlock::new(zone.c1, vec![zone.a]), zone.a);
            builder.add_block_with_selected_parent(DagBlock::new(zone.c3, vec![zone.c1, zone.e2, zone.z1]), zone.c1);
        }
        insert_weighted_headers(
            headers,
            &[
                (zone.g, vec![], 0),
                (zone.a, vec![zone.g], 1),
                (zone.e2, vec![zone.a], 2),
                (zone.z, vec![zone.g], 3),
                (zone.z1, vec![zone.z, zone.a], 4),
                (zone.c1, vec![zone.a], 7),
                (zone.c3, vec![zone.c1, zone.e2, zone.z1], 8),
            ],
        );
        zone
    }

    /// The gray filter at fill time: a state build votes only the reds that
    /// are not chain descendants of the block's own next chain ancestor above
    /// the root. X's own-subgroup reds leave every score untouched, other-subgroup
    /// reds count. Kills the gray-filter sense (a flipped filter moves e2's
    /// vote in and z's and z1's out) and the nca source (any other bound
    /// block, the root or the selected parent included, classifies e2 or z1
    /// differently).
    ///
    /// In c3's coloring e2, z and z1 all land red, each incomparable with the
    /// selected parent c1. e2 is a chain descendant of a, c3's own next chain
    /// ancestor above g, so it is gray and must not vote; z and z1 sit on the
    /// other subgroup and must vote, z on the genesis leaf only, z1 on the
    /// genesis leaf and a.
    #[test]
    fn test_gray_filter_excludes_own_subgroup_reds_at_fill() {
        let stores = zone_stores();
        let mut reachability = MemoryReachabilityStore::new();
        let mut relations = MemoryRelationsStore::new();
        let headers = Arc::new(MemoryHeaderStore::new());
        let zone = build_gray_zone(&mut reachability, &mut relations, &headers);
        let blocks = vec![zone.g, zone.a, zone.z, zone.e2, zone.z1, zone.c1, zone.c3];
        let reachability_service = MTReachabilityService::new(Arc::new(RwLock::new(reachability)));
        let relations_service = FutureIntersectRelations::new(relations, reachability_service.clone(), zone.g);
        let manager = zone_manager(&stores, 0, zone.g, &headers, relations_service, reachability_service.clone());

        manager.fill_zone_data(&[zone.c3]);

        let unit_work = SignedWork::from(calc_work(0x207fffff));
        let tree = &stores.tree_store;
        assert_states_match_oracle(&manager, &reachability_service, tree, zone.g, 0, &blocks, unit_work);

        // The own-subgroup red is nowhere in the merged state: not leafed, and
        // its work absent from every score.
        let key = ConflictZoneColoringKey::new(zone.g, zone.c3, 0, false);
        let version = tree.resolve_anchor(&key).unwrap().unwrap();
        let leaves: Vec<Hash> = tree.scores(0, version).unwrap().into_iter().map(|leaf| leaf.value).collect();
        assert_eq!(leaves, vec![zone.g, zone.a, zone.c1, zone.c3], "state(c3)'s leaves are its blue set");
        assert!(!leaves.contains(&zone.e2), "the own-subgroup red is not leafed");
    }

    /// A tree store that refuses every publish.
    struct RefusingTree;

    impl UmcTreeStoreReader<Hash, SignedWork> for RefusingTree {
        fn resolve_anchor(&self, _anchor: &ConflictZoneColoringKey) -> StoreResult<Option<u64>> {
            Ok(None)
        }

        fn get_node(&self, _k: KType, _node: NodeRef) -> StoreResult<Option<NodeRecord<Hash, SignedWork>>> {
            Ok(None)
        }

        fn metadata(&self, _k: KType, _version: u64) -> StoreResult<Option<VersionMetadata>> {
            Ok(None)
        }
    }

    impl UmcTreeStore<Hash, SignedWork> for RefusingTree {
        fn register_version(&self, _key: ConflictZoneColoringKey) -> StoreResult<u64> {
            unimplemented!()
        }

        fn allocate(&self) -> StoreResult<u64> {
            unimplemented!()
        }

        fn publish(&self, _k: KType, _publish: PublishedVersion<Hash, SignedWork>) -> StoreResult<u64> {
            unimplemented!()
        }

        fn publish_and_commit(&self, _k: KType, _publish: PublishedVersion<Hash, SignedWork>, _batch: WriteBatch) -> StoreResult<u64> {
            Err(StoreError::KeyAlreadyExists("refused".to_string()))
        }
    }

    /// A refused state publish commits no coloring either: the two ride one
    /// batch, so nothing of a block whose state cannot publish is durable.
    /// The registering store's read cache already holds the staged coloring; a store over the same database with an empty cache sees neither the coloring nor its registration.
    #[test]
    fn test_a_refused_state_publish_commits_no_coloring() {
        let stores = zone_stores();
        let mut reachability = MemoryReachabilityStore::new();
        let mut relations = MemoryRelationsStore::new();
        let headers = Arc::new(MemoryHeaderStore::new());
        let zone = build_merge_zone(&mut reachability, &mut relations, &headers);
        let reachability_service = MTReachabilityService::new(Arc::new(RwLock::new(reachability)));
        let relations_service = FutureIntersectRelations::new(relations, reachability_service.clone(), zone.g);
        let manager = ConflictZoneManager::new(
            0,
            zone.g,
            stores.coloring_store.clone(),
            headers,
            relations_service,
            reachability_service,
            Arc::new(RefusingTree),
        );

        let root_coloring = Arc::new(ColoringData::new_with_selected_anchor(ORIGIN, 0));
        let error = manager.insert(zone.g, root_coloring.clone()).unwrap_err();
        assert!(matches!(error, StoreError::KeyAlreadyExists(_)));
        let key = ConflictZoneColoringKey::new(zone.g, zone.g, 0, false);
        let fresh =
            DbConflictZoneColoringStore::new(stores.db.clone(), CachePolicy::Count(16), stores.coloring_store.versions().clone());
        assert!(!fresh.has(key.clone()).unwrap(), "the coloring did not commit");
        assert!(fresh.get_data(key.clone()).is_err(), "the coloring does not read back");
        assert_eq!(fresh.versions().get(&key).unwrap(), None, "the registration did not commit");

        // The same insert over a store that publishes lands both.
        let stores = zone_stores();
        let mut reachability = MemoryReachabilityStore::new();
        let mut relations = MemoryRelationsStore::new();
        let headers = Arc::new(MemoryHeaderStore::new());
        let zone = build_merge_zone(&mut reachability, &mut relations, &headers);
        let reachability_service = MTReachabilityService::new(Arc::new(RwLock::new(reachability)));
        let relations_service = FutureIntersectRelations::new(relations, reachability_service.clone(), zone.g);
        let manager = zone_manager(&stores, 0, zone.g, &headers, relations_service, reachability_service);
        manager.insert(zone.g, root_coloring).unwrap();
        assert!(manager.has(zone.g));
        let id = stores.tree_store.resolve_anchor(&key).unwrap().expect("the registration committed with the coloring");
        assert!(stores.tree_store.metadata(0, id).unwrap().is_some(), "the state committed with the coloring");
    }

    /// state(g) is the single genesis leaf with score zero, and an init_root
    /// re-visit burns no id and rebuilds nothing.
    #[test]
    fn test_init_root_state_revisit() {
        let stores = zone_stores();
        let mut reachability = MemoryReachabilityStore::new();
        let mut relations = MemoryRelationsStore::new();
        let headers = Arc::new(MemoryHeaderStore::new());
        let g: Hash = 1_u64.into();
        {
            let mut builder = DagBuilder::new(&mut reachability, &mut relations);
            builder.init();
            builder.add_block(DagBlock::new(g, vec![ORIGIN]));
        }
        insert_weighted_headers(&headers, &[(g, vec![], 0)]);
        let reachability_service = MTReachabilityService::new(Arc::new(RwLock::new(reachability)));
        let relations_service = FutureIntersectRelations::new(relations, reachability_service.clone(), g);
        let manager = zone_manager(&stores, 0, g, &headers, relations_service, reachability_service);

        manager.init_root();

        let key_g = ConflictZoneColoringKey::new(g, g, 0, false);
        let id_g = stores.tree_store.resolve_anchor(&key_g).unwrap().expect("the genesis coloring registered an id");
        {
            let tree = &stores.tree_store;
            assert_eq!(
                tree.scores(0, id_g).unwrap(),
                vec![LeafScore { value: g, score: SignedWork::zero() }],
                "state(g) is the single genesis leaf at score zero"
            );
            assert_eq!(tree.metadata(0, id_g).unwrap().map(|metadata| metadata.blue_count), Some(1), "state(g) carries one leaf");
        }

        // A re-visit burns no id and rebuilds nothing: `init_root` colors the root once.
        let probe = stores.coloring_store.allocate_version().unwrap().get();
        manager.init_root();
        assert_eq!(stores.coloring_store.allocate_version().unwrap().get(), probe + 1, "a re-visit burns no id");
        assert_eq!(stores.tree_store.resolve_anchor(&key_g).unwrap(), Some(id_g), "the genesis registration stands");
    }

    /// The zone for the deepest-chain gray bound: x colors directly above the
    /// genesis, and its merging parents sit outside the fill so they stay
    /// uncolored.
    struct AboveGenesisZone {
        g: Hash,
        w: Hash,
        y: Hash,
        z: Hash,
        x: Hash,
    }

    /// Builds the zone:
    ///
    ///     ORIGIN
    ///     /  \
    ///     g    w
    ///     | \  |
    ///     |  y    (y's parents are w and g; its chain parent is w)
    ///     | /
    ///     x       (x's parents are g and y; its chain parent is g)
    ///
    /// y and w are not chain descendants of g, so the fill never colors them
    /// and the genesis is x's only colored parent; x's chain parent is the
    /// genesis itself.
    fn build_above_genesis_zone(
        reachability: &mut MemoryReachabilityStore,
        relations: &mut MemoryRelationsStore,
        headers: &Arc<MemoryHeaderStore>,
    ) -> AboveGenesisZone {
        let zone = AboveGenesisZone { g: 1_u64.into(), w: 2_u64.into(), y: 3_u64.into(), z: 5_u64.into(), x: 4_u64.into() };
        {
            let mut builder = DagBuilder::new(reachability, relations);
            builder.init();
            builder.add_block(DagBlock::new(zone.g, vec![ORIGIN]));
            builder.add_block(DagBlock::new(zone.w, vec![ORIGIN]));
            builder.add_block_with_selected_parent(DagBlock::new(zone.z, vec![zone.g]), zone.g);
            builder.add_block_with_selected_parent(DagBlock::new(zone.y, vec![zone.w, zone.g]), zone.w);
            builder.add_block_with_selected_parent(DagBlock::new(zone.x, vec![zone.g, zone.y, zone.z]), zone.g);
        }
        insert_weighted_headers(
            headers,
            &[
                (zone.g, vec![], 0),
                (zone.w, vec![], 1),
                (zone.z, vec![zone.g], 1),
                (zone.y, vec![zone.w, zone.g], 2),
                (zone.x, vec![zone.g, zone.y, zone.z], 4),
            ],
        );
        zone
    }

    /// A block whose chain parent is the conflict genesis is its own gray
    /// bound: nothing in its past is a chain descendant of it, so every red of
    /// its coloring votes, and the bound lookup must not be fed the genesis as
    /// the descendant. Kills the nca-source row (block vs selected parent):
    /// sourcing the bound from the selected parent queries the genesis against
    /// itself, which is a bad query, and the build never publishes.
    #[test]
    fn test_gray_bound_of_a_block_directly_above_genesis_is_itself() {
        let stores = zone_stores();
        let mut reachability = MemoryReachabilityStore::new();
        let mut relations = MemoryRelationsStore::new();
        let headers = Arc::new(MemoryHeaderStore::new());
        let zone = build_above_genesis_zone(&mut reachability, &mut relations, &headers);
        let reachability_service = MTReachabilityService::new(Arc::new(RwLock::new(reachability)));
        let relations_service = FutureIntersectRelations::new(relations, reachability_service.clone(), zone.g);
        let manager = zone_manager(&stores, 0, zone.g, &headers, relations_service, reachability_service.clone());

        assert_eq!(
            reachability_service.get_next_chain_ancestor(zone.x, zone.g),
            zone.x,
            "a block directly above the genesis is its own gray bound"
        );

        manager.fill_zone_data(&[zone.x]);

        let coloring = manager.get_data(zone.x).unwrap();
        assert!(!coloring.reds.is_empty(), "the fixture must give x reds for the gray bound to matter");

        let unit_work = SignedWork::from(calc_work(0x207fffff));
        let tree = &stores.tree_store;
        assert_states_match_oracle(&manager, &reachability_service, tree, zone.g, 0, &[zone.g, zone.x], unit_work);
    }

    /// A pruned zone refills fresh: the whole-root prune through the DagKnight
    /// stores empties the zone's registrations and their tree records in one
    /// committed batch, and the forget empties the caches. A virtual view the
    /// zone published stands among them: its content-key registration and its
    /// published state reclaim with the committed registrations. Afterwards the
    /// manager no longer has the block, its re-insert registers a fresh
    /// strictly greater id and publishes a readable state under it, while the
    /// old id reads as never published.
    #[test]
    fn pruned_zone_refills_fresh() {
        let stores = zone_stores();
        let mut reachability = MemoryReachabilityStore::new();
        let mut relations = MemoryRelationsStore::new();
        let headers = Arc::new(MemoryHeaderStore::new());
        let zone = build_merge_zone(&mut reachability, &mut relations, &headers);
        let reachability_service = MTReachabilityService::new(Arc::new(RwLock::new(reachability)));
        let relations_service = FutureIntersectRelations::new(relations, reachability_service.clone(), zone.g);
        let manager = zone_manager(&stores, 0, zone.g, &headers, relations_service, reachability_service.clone());

        manager.fill_zone_data(&[zone.m]);

        let pov = zone.a1;
        let key = ConflictZoneColoringKey::new(zone.g, pov, 0, false);
        let tree = &stores.tree_store;
        let old_id = tree.resolve_anchor(&key).unwrap().expect("the fill registered the pov's id");
        assert!(tree.metadata(0, old_id).unwrap().is_some(), "the fill published the pov's state");

        // A vote over the zone's virtual endpoint, anchored at the pov with the
        // opposite side's tip as its only red: the vote registers the view's
        // content key and publishes the side's speculative state beside the
        // committed registrations.
        let voter = TreeUmcVoter::new(
            headers.clone(),
            reachability_service.clone(),
            stores.tree_store.clone(),
            umc_deficit_work(0, zone.g, &headers),
        );
        let virtual_cd = Arc::new(make_cd(zone.a1, vec![zone.a1], vec![zone.z1], 0));
        let ctx = UmcVotingContext {
            conflict_genesis: zone.g,
            subgroup: &[zone.a1],
            virtual_cd: &virtual_cd,
            k: 0,
            coloring_reader: &manager,
        };
        let work = |hash: Hash| SignedWork::from(calc_work(headers.get_bits(hash).unwrap()));
        let mut events: Vec<Arrival<Hash, SignedWork>> = merged_blues(&virtual_cd, &work).collect();
        events.extend(foreign_reds(
            &virtual_cd,
            ForeignRedsSide { side_block: zone.a1, conflict_genesis: zone.g },
            &reachability_service,
            &work,
        ));
        let content_key = voter.content_key(&ctx, &events);
        voter.vote(&ctx);
        // The vote published its run: the side's entry names the state it answered from.
        let side = SpeculativeKey::new(zone.g, 0, reachability_service.get_next_chain_ancestor(zone.a1, zone.g));
        let answered = tree.speculative_entry(&side).unwrap().expect("the vote wrote the side's entry").id;
        assert_eq!(tree.resolve_anchor(&content_key).unwrap(), Some(answered), "the vote registered the view's content key");
        assert!(tree.metadata(0, answered).unwrap().is_some(), "the vote published the view's state");

        // The pruning processor's rooted prune: one batch, one commit, then the
        // caches are forgotten.
        let dk = DagKnightStores::new(stores.coloring_store.clone(), stores.tree_store.clone());
        let mut batch = rocksdb::WriteBatch::default();
        let pruned = dk.prune_rooted_into(&mut BatchDbWriter::new(&mut batch), zone.g).unwrap();
        assert_eq!(pruned.registrations.len(), 7, "every registration of the zone's root is pruned, the view's content key included");
        assert!(
            pruned.registrations.iter().any(|registration| registration.key == content_key),
            "the view's content key is among the pruned registrations"
        );
        assert_eq!(pruned.speculative.iter().map(|&(_, id)| id).collect::<HashSet<_>>(), HashSet::from([answered]));
        stores.db.write(batch).unwrap();
        dk.forget(&pruned);

        assert!(!manager.has(pov), "the pruned pov is gone");
        assert_eq!(tree.resolve_anchor(&key).unwrap(), None, "the pruned key resolves to nothing");
        assert_eq!(tree.resolve_anchor(&content_key).unwrap(), None, "the view's content key resolves to nothing");
        assert_eq!(tree.speculative_entry(&side).unwrap(), None, "the side row left with the zone");
        assert_eq!(tree.metadata(0, answered).unwrap(), None, "the view's state left with the zone");
        assert!(
            matches!(tree.scores(0, answered).unwrap_err(), StoreError::DataInconsistency(ref message) if message.contains("unknown umc version")),
            "the view's state reads as never published"
        );

        manager.insert(pov, Arc::new(ColoringData::new_with_selected_anchor(zone.a, 0))).unwrap();

        let new_id = tree.resolve_anchor(&key).unwrap().expect("the re-insert registered a fresh id");
        assert!(new_id > old_id, "the fresh id is strictly greater than the pruned one");
        assert!(tree.metadata(0, new_id).unwrap().is_some(), "the re-insert published the pov's state");
        assert!(tree.minimum_score(0, new_id).unwrap().is_some(), "the fresh state answers minimum_score");
        assert_eq!(tree.metadata(0, old_id).unwrap(), None, "the old id resolves to nothing");
        assert!(
            matches!(tree.scores(0, old_id).unwrap_err(), StoreError::DataInconsistency(ref message) if message.contains("unknown umc version")),
            "the old id reads as never published"
        );
    }
}

/// Committed anchor search checked against the written recurrence: a full scan over the
/// agreeing ancestors with a strict first maximum, packets taken with the search's own
/// packet rule. Every manager is wired as production wires it: its relations store is a
/// `FutureIntersectRelations` rooted at the conflict genesis.
///
/// Three of these tests fail on purpose at the head this module was added on. Each pins the
/// recurrence for one known gap of the search and passes once the gap is closed:
/// - the walk is keyed by a bound on the blocks behind a traversed block, not by the
///   traversed block's own record (`test_cutoff_before_hidden_anchor`);
/// - a zone parent without a record still counts toward the cut bound `u`/`H`
///   (`test_bound_drops_recordless_parent`);
/// - the walk opens a block without a record instead of stopping at it
///   (`test_walk_stops_at_recordless_parent`).
#[cfg(test)]
#[allow(clippy::arc_with_non_send_sync)]
mod anchor_search_probes {
    use super::*;
    use crate::model::stores::conflict_zone_coloring::{
        ConflictZoneColoringStore, ConflictZoneColoringStoreReader, DbConflictZoneColoringStore, PrunedRegistration,
    };
    use crate::model::stores::{
        conflict_zone_coloring::MemoryConflictZoneColoringStore, headers::MemoryHeaderStore, reachability::MemoryReachabilityStore,
        relations::MemoryRelationsStore,
    };
    use crate::processes::dagknight::DagknightCounters;
    use crate::processes::dagknight::protocol::DagknightExecutor;
    use crate::processes::dagknight::umc_tree::MemoryUmcTreeStore;
    use crate::processes::dagknight::umc_tree::test_support::test_facade_with_coloring;
    use crate::processes::reachability::tests::{DagBlock, DagBuilder};
    use kaspa_consensus_core::blockhash::ORIGIN;
    use kaspa_consensus_core::header::Header;
    use kaspa_database::prelude::{DbWriter, PruneStaged, ReservedId};
    use kaspa_database::utils::DbLifetime;
    use parking_lot::Mutex;
    use parking_lot::RwLock;
    use std::cell::RefCell;
    use std::collections::HashMap;

    /// (id, parent ids, selected parent id (0 = ORIGIN), bits). Ids are numbered in topological order.
    type Spec = Vec<(u64, Vec<u64>, u64, u32)>;
    /// Header blue work overrides. The default key of a block is its id.
    type TKey = HashMap<u64, u64>;
    const LOW: u32 = 0x207fffff; // work 2
    const HIGH: u32 = 0x1f0fffff; // work 4096

    type Manager =
        ConflictZoneManager<MemoryConflictZoneColoringStore, MemoryHeaderStore, MemoryRelationsStore, MemoryReachabilityStore>;

    fn h(x: u64) -> Hash {
        Hash::from_u64_word(x)
    }

    fn id(x: &Hash) -> u64 {
        x.to_le_u64()[3]
    }

    fn ids(xs: impl IntoIterator<Item = Hash>) -> Vec<u64> {
        xs.into_iter().map(|x| id(&x)).collect()
    }

    fn tkey(t: &TKey, x: u64) -> u64 {
        t.get(&x).copied().unwrap_or(x)
    }

    struct Built {
        headers: Arc<MemoryHeaderStore>,
        relations: MemoryRelationsStore,
        reach: MTReachabilityService<MemoryReachabilityStore>,
        tips: Vec<u64>,
    }

    /// The latest common chain ancestor of `tips`, as `DagknightExecutor::common_chain_ancestor`.
    fn lcca(spec: &Spec, tips: &[u64]) -> u64 {
        let sp = |x: u64| spec[x as usize - 1].2;
        let on_chain = |x: u64, a: u64| {
            let mut cur = a;
            while cur != 0 {
                if cur == x {
                    return true;
                }
                cur = sp(cur);
            }
            false
        };
        let mut cur = sp(tips[0]);
        while cur != 0 {
            if tips[1..].iter().all(|&t| on_chain(cur, t)) {
                return cur;
            }
            cur = sp(cur);
        }
        unreachable!("the genesis is a chain ancestor of every block")
    }

    /// Stores for `spec`. Returns `None` when the DAG has one tip (no conflict) or is not a DAG of
    /// valid blocks (a parent that is an ancestor of another parent; `check_parents_incest` rejects it).
    fn build(spec: &Spec, fixed_root: Option<u64>, t: &TKey) -> Option<(Built, u64)> {
        let headers = Arc::new(MemoryHeaderStore::new());
        let mut reachability = MemoryReachabilityStore::new();
        let mut relations = MemoryRelationsStore::new();
        let tips: Vec<u64> = (2..=spec.len() as u64).filter(|i| !spec.iter().any(|(_, ps, _, _)| ps.contains(i))).collect();
        let root = match fixed_root {
            Some(r) => r,
            None if tips.len() >= 2 => lcca(spec, &tips),
            None => return None,
        };
        let prev = std::panic::take_hook();
        std::panic::set_hook(Box::new(|_| {}));
        let ok = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let mut b = DagBuilder::new(&mut reachability, &mut relations);
            b.init();
            for &(i, ref ps, sp, bits) in spec {
                let parents: Vec<Hash> = ps.iter().copied().map(h).collect();
                let mut header = Header::from_precomputed_hash(h(i), parents.clone());
                header.bits = bits;
                header.blue_work = BlueWorkType::from_u64(tkey(t, i));
                headers.insert(Arc::new(header));
                b.add_block_with_selected_parent(DagBlock::new(h(i), parents), if sp == 0 { ORIGIN } else { h(sp) });
            }
        }));
        std::panic::set_hook(prev);
        ok.ok()?;
        Some((Built { headers, relations, reach: MTReachabilityService::new(Arc::new(RwLock::new(reachability))), tips }, root))
    }

    fn manager(b: &Built, k: u16, free: bool, root: u64) -> Manager {
        ConflictZoneManager::with_free_search(
            k,
            h(root),
            Arc::new(MemoryConflictZoneColoringStore::new(RefCell::new(HashMap::new()))),
            b.headers.clone(),
            FutureIntersectRelations::new(b.relations.clone(), b.reach.clone(), h(root)),
            b.reach.clone(),
            free,
        )
    }

    /// Fills the zone; on panic returns the message with its location.
    fn fill(mgr: &Manager, tips: &[u64]) -> Result<(), String> {
        let prev = std::panic::take_hook();
        let msg = Arc::new(RwLock::new(String::new()));
        let msg_ref = msg.clone();
        std::panic::set_hook(Box::new(move |info| {
            let payload = info.payload();
            let text = payload
                .downcast_ref::<String>()
                .cloned()
                .or_else(|| payload.downcast_ref::<&str>().map(|s| s.to_string()))
                .unwrap_or_default();
            *msg_ref.write() =
                format!("{} ({})", text.lines().next().unwrap_or(""), info.location().map(|l| l.to_string()).unwrap_or_default());
        }));
        let hashes: Vec<Hash> = tips.iter().copied().map(h).collect();
        let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| mgr.fill_zone_data(&hashes))).map(|_| ());
        std::panic::set_hook(prev);
        res.map_err(|_| msg.read().clone())
    }

    /// Full scan over agreeing ancestors, with the search's own `take_packet` and a strict first maximum.
    fn best_agreeing(mgr: &Manager, x: Hash, k: u16, nca: Hash) -> (BlueWorkType, Hash) {
        let tips: Vec<Hash> = mgr.relations_store.get_parents(x).unwrap().iter().copied().collect();
        let score = |a: Hash, packet: &[Hash]| -> BlueWorkType {
            mgr.get_data(a).unwrap().blue_work + packet.iter().copied().map(|b| mgr.block_work(b)).sum::<BlueWorkType>()
        };
        let mut best = BlueWorkType::default();
        let mut best_anchor = ORIGIN;
        for a in TopologyIterator::new(&[mgr.root], &[x], &*mgr.headers_store, &mgr.relations_store, &mgr.reachability_service)
            .filter(|b| *b != x && mgr.agrees(*b, Some(nca)))
        {
            let value = score(a, &mgr.take_packet(a, &tips, (k + 1) as usize));
            if value > best {
                best = value;
                best_anchor = a;
            }
        }
        (best, best_anchor)
    }

    fn search(mgr: &Manager, x: Hash, k: u16, nca: Hash) -> (BlueWorkType, Hash, Vec<u64>) {
        let parents: Vec<Hash> = mgr.relations_store.get_parents(x).unwrap().iter().copied().collect();
        // A virtual endpoint keeps the value on the oracle's scale: the anchor's W_k plus the
        // packet work, without the target's own work.
        let cd = mgr.find_selected_anchor(&parents, k, Some(nca), None);
        // The record's blues are the anchor plus the packet reversed; invert to recover it.
        let packet: Vec<Hash> = cd.blues.iter().copied().skip(1).rev().collect();
        (cd.blue_work, cd.selected_anchor, ids(packet.iter().copied()))
    }

    /// One committed comparison of `target` in a DAG whose conflict genesis is the latest common chain
    /// ancestor of its tips, as `dagknight()` computes it. Prints the search, the stored record and
    /// the full scan, and returns both values.
    fn rooted(name: &str, spec: &Spec, k: u16, target: u64, t: &TKey) -> (BlueWorkType, BlueWorkType) {
        let (b, root) = build(spec, None, t).unwrap();
        let mgr = manager(&b, k, false, root);
        if let Err(msg) = fill(&mgr, &b.tips) {
            println!("{name}: conflict genesis {root}, tips {:?}, k={k}: FILL PANIC {msg}", b.tips);
            return (BlueWorkType::default(), BlueWorkType::from_u64(u64::MAX));
        }
        let x = h(target);
        let nca = mgr.reachability_service.get_next_chain_ancestor(x, mgr.root);
        let (got, anchor, packet) = search(&mgr, x, k, nca);
        let (best, best_anchor) = best_agreeing(&mgr, x, k, nca);
        let cd = mgr.get_data(x).unwrap();
        println!(
            "{name}: conflict genesis {root}, tips {:?}, k={k}, nca {} | search anchor {} packet {:?} value {got} | stored blues {:?} H {} | full scan anchor {} value {best}",
            b.tips,
            id(&nca),
            id(&anchor),
            packet,
            cd.blues.iter().map(id).collect::<Vec<_>>(),
            cd.historical_max_work,
            id(&best_anchor)
        );
        (got, best)
    }

    // A single agreeing parent among the zone parents is enough for the search to run, and it
    // matches the full scan at every width.
    //
    // 1 ─ 2 = c (conflict genesis) ─┬─ 3 = N   agreeing side
    //                                └─ 4 = y   other side
    // 5 = X: parents [N, y], chain parent N. 6 = child of y: second tip.
    //
    // Asserts search value == full-scan value for k = 0..5, asserted at k = 1.
    #[test]
    fn test_search_runs_with_one_agreeing_parent() {
        let spec: Spec = vec![
            (1, vec![], 0, LOW),
            (2, vec![1], 1, LOW),
            (3, vec![2], 2, LOW),
            (4, vec![2], 2, LOW),
            (5, vec![3, 4], 3, LOW),
            (6, vec![4], 4, LOW),
        ];
        for k in [0u16, 1, 2, 5] {
            rooted(&format!("one-agreeing-parent k={k}"), &spec, k, 5, &TKey::new());
        }
        let (got, best) = rooted("one-agreeing-parent assert k=1", &spec, 1, 5, &TKey::new());
        assert_eq!(got, best, "one-agreeing-parent: search value {got}, full scan value {best}");
    }

    // A non-agreeing maximal parent that carries a record contributes its work to the bound:
    // the gate stays open and the heavy other-side block stays reachable.
    //
    // 1  genesis
    // └─ 2 = A  conflict genesis
    //    ├─ 3 = N ──┬─ 5 = Y1 ──┐
    //    │          └─ 6 = Y2 ──┼─ 8 = X   chain parent Y1
    //    └─ 4 = B ──── 7 = C ───┘         work: C 4096, every other block 2
    // 9 = D, child of C: second tip
    //
    // Asserts search value == full-scan value at k = 0.
    #[test]
    fn test_bound_covers_recorded_other_side_parent() {
        let spec: Spec = vec![
            (1, vec![], 0, LOW),
            (2, vec![1], 1, LOW),
            (3, vec![2], 2, LOW),
            (4, vec![2], 2, LOW),
            (5, vec![3], 3, LOW),
            (6, vec![3], 3, LOW),
            (7, vec![4, 3], 4, HIGH),
            (8, vec![5, 6, 7], 5, LOW),
            (9, vec![7], 7, LOW),
        ];
        let (got, best) = rooted("recorded heavy other-side parent, k=0", &spec, 0, 8, &TKey::new());
        assert_eq!(got, best, "recorded heavy other-side parent: search value {got}, full scan value {best}");
    }

    // The committed fill colors only chain descendants of the conflict genesis, so a zone
    // parent without a record contributes nothing to the bound `u`/`H` and the gate can close
    // far above the conflict genesis.
    //
    // 1 ─ c (2) ─┬─ a1 (3) ── N (4) ────────────────────┐
    //            ├─ q (5, work 4096) ──┐                 │
    //            └─ t (9)  second tip  p (7) ────────────┴─ X (8)   parents [N, p], chain parent N
    // 1 ─ r (6) ──────────────────────┘   p: parents [r, q], chain parent r: in the zone, no committed record
    //
    // Asserts search value == full-scan value. FAILS at this head: at k = 1 the gate closes the
    // parents of a1 one step above c (`4 - 2 + 4 <= 6`) and X scores 6 where the full scan gives
    // 4100 (anchor c, packet [p, q]). Passes when a zone parent without a record still counts
    // toward `u` and `H`.
    #[test]
    fn test_bound_drops_recordless_parent() {
        let spec: Spec = vec![
            (1, vec![], 0, LOW),
            (2, vec![1], 1, LOW),
            (3, vec![2], 2, LOW),
            (4, vec![3], 3, LOW),
            (5, vec![2], 2, HIGH),
            (6, vec![1], 1, LOW),
            (7, vec![6, 5], 6, LOW),
            (8, vec![4, 7], 4, LOW),
            (9, vec![2], 2, LOW),
        ];
        for k in [1u16, 0, 2] {
            rooted(&format!("recordless parent, bound k={k}"), &spec, k, 8, &TKey::new());
        }
        let (got, best) = rooted("recordless parent, bound assert k=1", &spec, 1, 8, &TKey::new());
        assert_eq!(got, best, "recordless parent, bound: search value {got}, full scan value {best}");
    }

    // The packet-work bound `u` reflects the target's entire past, not just the recorded parents.
    //
    // Same DAG as `test_bound_drops_recordless_parent`: target X = 8, parents [N = 4, p = 7]. N is
    // recorded with H = 2; p = 7 is recordless and its ancestry carries the heavy q = 5 (work
    // 4096), which lies outside N's past. The bound backfills p instead of dropping it, so u must
    // reach q's work. Dropping recordless p would leave u at H(N) = 2.
    #[test]
    fn test_past_work_bound_backfills_recordless_parent() {
        let spec: Spec = vec![
            (1, vec![], 0, LOW),
            (2, vec![1], 1, LOW),
            (3, vec![2], 2, LOW),
            (4, vec![3], 3, LOW),
            (5, vec![2], 2, HIGH),
            (6, vec![1], 1, LOW),
            (7, vec![6, 5], 6, LOW),
            (8, vec![4, 7], 4, LOW),
            (9, vec![2], 2, LOW),
        ];
        let (b, root) = build(&spec, None, &TKey::new()).unwrap();
        let mgr = manager(&b, 1, false, root);
        fill(&mgr, &b.tips).unwrap();
        let parents: Vec<Hash> = mgr.relations_store.get_parents(h(8)).unwrap().iter().copied().collect();
        let max_past_work = mgr.past_work_bound(&parents);
        // q = 5 is the heaviest block in X's past; it sits below recordless p = 7, outside the
        // recorded parent N = 4's past, so the backfill must account for it.
        assert_eq!(max_past_work, mgr.block_work(h(5)), "the bound must backfill the heavy ancestor below a recordless parent");
    }

    // The anchor walk passes through a non-agreeing parent that carries a record and reaches
    // the agreeing anchor behind it.
    //
    // 1 = c ─┬─ 2 = n ─┬─ 3 = Y                    X's chain parent
    //         │         └─ 4 = H ──┐              agrees with X, lies only below m
    //         └─ 5 = z ──────────── 6 = m         m's chain parent is z: it has a record
    // 7 = X: parents [Y, m], chain parent Y
    // 8 = w, child of z: second tip
    //
    // Asserts search value == full-scan value at k = 0.
    #[test]
    fn test_walk_finds_anchor_behind_recorded_parent() {
        let spec: Spec = vec![
            (1, vec![], 0, LOW),
            (2, vec![1], 1, LOW),
            (3, vec![2], 2, LOW),
            (4, vec![2], 2, LOW),
            (5, vec![1], 1, LOW),
            (6, vec![4, 5], 5, LOW),
            (7, vec![3, 6], 3, LOW),
            (8, vec![5], 5, LOW),
        ];
        for k in [0u16, 1] {
            rooted(&format!("recorded-parent walk k={k}"), &spec, k, 7, &TKey::new());
        }
        let (got, best) = rooted("recorded-parent walk assert k=0", &spec, 0, 7, &TKey::new());
        assert_eq!(got, best, "recorded-parent walk: search value {got}, full scan value {best}");
    }

    // Same shape, but the only path from X to H passes through blocks without a record: the
    // committed fill skips them, the walk stops at them, and the agreeing anchor behind them
    // is never opened.
    //
    // 1 = genesis ─┬─ 2 = c ─┬─ 3 = n ─┬─ 4 = H ──────┐
    //               │         │         └─ 5 = Y ──────────────────┐
    //               │         └─ 9 = T   second tip               │
    //               └─ 6 = u ─────── 7 = s ──────────┤             ├─ 10 = X   parents [Y, s, s2], chain parent Y
    //                           └────── 8 = s2 ──────┘
    //
    // s, s2: parents [u, H], chain parent u. u is outside the zone (a sibling of c), so s and s2 are DAG
    // descendants of c but not chain descendants: they never get a committed record.
    //
    // Header blue work: genesis 0, c 1, n 2, H 3, u 4, s 5, s2 5, T 6, Y 7, X 8.
    //
    // Asserts search value == full-scan value. FAILS at this head: at k = 1 the walk stops at
    // s/s2, X anchors at n with [Y, s] (8) where the full scan anchors at H with [s, s2] (10).
    // Passes when the walk opens blocks without a record instead of skipping them.
    #[test]
    fn test_walk_stops_at_recordless_parent() {
        let spec: Spec = vec![
            (1, vec![], 0, LOW),
            (2, vec![1], 1, LOW),
            (3, vec![2], 2, LOW),
            (4, vec![3], 3, LOW),
            (5, vec![3], 3, LOW),
            (6, vec![1], 1, LOW),
            (7, vec![6, 4], 6, LOW),
            (8, vec![6, 4], 6, LOW),
            (9, vec![2], 2, LOW),
            (10, vec![5, 7, 8], 5, LOW),
        ];
        let t: TKey = [(1, 0), (2, 1), (3, 2), (4, 3), (5, 7), (6, 4), (7, 5), (8, 5), (9, 6), (10, 8)].into_iter().collect();
        for k in [1u16, 0, 2] {
            rooted(&format!("recordless parent, walk k={k}"), &spec, k, 10, &t);
        }
        let (got, best) = rooted("recordless parent, walk assert k=1", &spec, 1, 10, &t);
        assert_eq!(got, best, "recordless parent, walk: search value {got}, full scan value {best}");
    }

    // The global cutoff reads the key of a non-agreeing block, which is that block's own committed
    // work, although the agreeing blocks behind it can have a larger one. Equal work everywhere, k = 0.
    //
    // 1 = genesis ─ 2 = y1 ─ 3 = c ─┬─ 4 = n ─┬─ 5 = h1 ─ 6 = h2 ─ 7 = h3 ───────┐
    //    │                          │         └─ 8 = a1 ─ 14 = a ─────────────┐  │
    //    ├─ 9..13 = e1..e5 ─────────┼─────────────────────────────────────────┼──┤ (parents of a)
    //    └─ 15..18 = x1..x4 ────────┴─ 19 = s1 ─ 20 = z ──────────────────────┼──┤
    //                                            └─ 21 = t   second tip       │  │
    //                                                        22 = b: parents [a, z], chain parent a
    //
    // a: parents [a1, e1..e5], chain parent a1. s1: parents [c, x1..x4], chain parent c.
    // z: parents [s1, h3], chain parent s1. t: parent s1.
    //
    // Committed colorings, in blocks: a 4 (c, n, a1, a), z 3 (c, s1, z), h3 5 (c, n, h1, h2, h3).
    // For b the search pops a, then its expansion gate `4 - 1 + 1 <= 4` stops a's own parents, then
    // z is the peak and `3 + 1 <= 4` ends the search. h3 lies only behind z; as b's anchor it
    // collects the packet [z] and scores 6.
    //
    // Header blue work: genesis 0, y1 1, c 2, n 3, h1 4, h2 5, h3 6, a1 4, e 1 each, a 10, x 1 each,
    // s1 7, z 9, t 8, b 12. It grows along every edge, and each chain parent is the parent with the
    // largest key.
    //
    // Asserts search value == full-scan value. FAILS at this head: at k = 0 the search anchors b at
    // a and scores 8 where the full scan anchors at h3 and scores 12. Passes when the walk is keyed
    // by a bound on the blocks behind a traversed block instead of the block's own record.
    #[test]
    fn test_cutoff_before_hidden_anchor() {
        let spec: Spec = vec![
            (1, vec![], 0, LOW),
            (2, vec![1], 1, LOW),
            (3, vec![2], 2, LOW),
            (4, vec![3], 3, LOW),
            (5, vec![4], 4, LOW),
            (6, vec![5], 5, LOW),
            (7, vec![6], 6, LOW),
            (8, vec![4], 4, LOW),
            (9, vec![1], 1, LOW),
            (10, vec![1], 1, LOW),
            (11, vec![1], 1, LOW),
            (12, vec![1], 1, LOW),
            (13, vec![1], 1, LOW),
            (14, vec![8, 9, 10, 11, 12, 13], 8, LOW),
            (15, vec![1], 1, LOW),
            (16, vec![1], 1, LOW),
            (17, vec![1], 1, LOW),
            (18, vec![1], 1, LOW),
            (19, vec![3, 15, 16, 17, 18], 3, LOW),
            (20, vec![19, 7], 19, LOW),
            (21, vec![19], 19, LOW),
            (22, vec![14, 20], 14, LOW),
        ];
        let t: TKey = [(1, 0), (2, 1), (3, 2), (4, 3), (5, 4), (6, 5), (7, 6), (8, 4), (14, 10), (19, 7), (20, 9), (21, 8), (22, 12)]
            .into_iter()
            .collect();
        for k in [0u16, 1] {
            rooted(&format!("cutoff behind a non-agreeing block k={k}"), &spec, k, 22, &t);
        }
        let (b, root) = build(&spec, None, &t).unwrap();
        let mgr = manager(&b, 0, false, root);
        fill(&mgr, &b.tips).unwrap();
        for x in [4u64, 5, 6, 7, 8, 14, 19, 20, 21, 22] {
            let cd = mgr.get_data(h(x)).unwrap();
            println!(
                "  record {}: anchor {}, blues {:?}, work {}",
                x,
                id(&cd.selected_anchor),
                ids(cd.blues.iter().copied()),
                cd.blue_work
            );
        }
        let (got, best) = rooted("cutoff behind a non-agreeing block, assert k=0", &spec, 0, 22, &t);
        assert_eq!(got, best, "cutoff: search value {got}, full scan value {best}");
    }

    // -----------------------------------------------------------------------
    // Randomized committed-mode differential: the stopping-point anchor search
    // must agree with a full enumeration of agreeing ancestors on every target.
    // The six hand-built probes pin specific structures; this sweep covers the
    // general case (committed W_k is not monotone across NCAs, so a W_k-keyed
    // cutoff is unsound — these DAGs exercise that directly).
    // -----------------------------------------------------------------------

    /// splitmix64 PRNG for reproducible random DAGs.
    struct Rng(u64);
    impl Rng {
        fn next(&mut self) -> u64 {
            self.0 = self.0.wrapping_add(0x9E3779B97F4A7C15);
            let mut z = self.0;
            z = (z ^ (z >> 30)).wrapping_mul(0xBF58476D1CE4E5B9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94D049BB133111EB);
            z ^ (z >> 31)
        }
        fn below(&mut self, n: u64) -> u64 {
            self.next() % n
        }
    }

    /// Tip-based random committed DAG. Parents are drawn from the current tips (pairwise
    /// incomparable, so the DAG is valid); a random parent becomes the selected (chain) parent.
    /// When there are >= 2 tips we never consume all of them, so at least one old tip survives
    /// and the DAG keeps a conflict (>= 2 tips) throughout.
    fn random_spec(rng: &mut Rng, n: u64) -> Spec {
        let mut spec: Spec = vec![(1, vec![], 0, LOW)];
        let mut tips: Vec<u64> = vec![1];
        for i in 2..=n {
            let mut chosen;
            if i <= 3 && tips.len() == 1 {
                // Seed a branch: blocks 2 and 3 both hang off the root, creating two tips.
                chosen = vec![1];
            } else {
                // Keep at least one old tip alive when possible so conflicts persist.
                let keep = if tips.len() >= 2 { tips.len() - 1 } else { 1 };
                let cap = keep.clamp(1, 3);
                let npick = 1 + rng.below(cap as u64);
                let npick = (npick as usize).min(tips.len());
                let mut pool = tips.clone();
                let mut c: Vec<u64> = Vec::new();
                for _ in 0..npick {
                    let idx = (rng.below(pool.len() as u64)) as usize;
                    c.push(pool.remove(idx));
                }
                chosen = c;
            }
            chosen.sort();
            let sp = chosen[(rng.below(chosen.len() as u64)) as usize];
            // Heterogeneous header work so committed W_k is non-monotone across branches.
            let bits = if rng.below(2) == 0 { LOW } else { HIGH };
            spec.push((i, chosen.clone(), sp, bits));
            tips.retain(|t| !chosen.contains(t));
            tips.push(i);
        }
        spec
    }

    #[test]
    fn test_stopping_point_rule_matches_full_scan() {
        let prev = std::panic::take_hook();
        std::panic::set_hook(Box::new(|_| {}));
        let mut rng = Rng(0x5eed_c0ffee);
        let mut dags = 0usize;
        let mut targets = 0usize;
        let mut build_reject = 0usize;
        let mut fill_reject = 0usize;
        let mut skip_origin = 0usize;
        let mut mismatches = 0usize;
        let mut panic_target = 0usize;
        for _ in 0..1200 {
            let n = 8 + rng.below(30);
            let spec = random_spec(&mut rng, n);
            let (built, root) = match build(&spec, None, &TKey::new()) {
                Some(x) => x,
                None => {
                    build_reject += 1;
                    continue;
                }
            };
            let k = (rng.below(6)) as u16;
            let mgr = manager(&built, k, false, root);
            if let Err(msg) = fill(&mgr, &built.tips) {
                fill_reject += 1;
                if fill_reject <= 3 {
                    println!("fill reject (n={n}, root={root}, tips {:?}): {msg}", built.tips);
                }
                continue;
            }
            dags += 1;
            for &(i, _, _, _) in &spec {
                let x = h(i);
                if i == root {
                    continue;
                }
                let nca = mgr.reachability_service.get_next_chain_ancestor(x, mgr.root);
                if nca == ORIGIN {
                    skip_origin += 1;
                    continue;
                }
                let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    let rule = search(&mgr, x, k, nca).0;
                    let (scan, _) = best_agreeing(&mgr, x, k, nca);
                    (rule, scan)
                }));
                match res {
                    Ok((rule, scan)) => {
                        targets += 1;
                        if rule != scan {
                            mismatches += 1;
                            if mismatches <= 5 {
                                println!(
                                    "MISMATCH n={n} k={k} target={i} parents={:?} nca={} rule={rule} scan={scan}",
                                    mgr.relations_store.get_parents(x).unwrap(),
                                    id(&nca)
                                );
                            }
                        }
                    }
                    Err(_) => panic_target += 1,
                }
            }
        }
        std::panic::set_hook(prev);
        println!(
            "committed-search differential: {dags} DAGs, {targets} targets checked, {mismatches} mismatches, {panic_target} panics \
             (build_reject={build_reject}, fill_reject={fill_reject}, skip_origin={skip_origin})"
        );
        assert!(targets > 50, "too few targets checked: {targets}");
        assert_eq!(mismatches, 0, "committed anchor search diverges from the full enumeration of agreeing ancestors");
    }

    // -----------------------------------------------------------------------
    // DAGs as a node meets them
    //
    // Every DAG below is given by parent sets and bits. The node's code then supplies the rest:
    // GHOSTDAG gives the header blue work that `check_blue_work` accepts, `dagknight()` picks the
    // chain parent of every block, one executor keeps one coloring store while the DAG grows, and
    // after every block `dagknight()` also runs over the current tips, as the virtual does. The
    // records that these calls write are compared with the recurrence below, which is the
    // committed rule by full scan.
    // -----------------------------------------------------------------------

    use std::cmp::Ordering;

    use crate::model::stores::ghostdag::{GhostdagStore, MemoryGhostdagStore};
    use crate::model::stores::headers::HeaderStoreReader;
    use crate::processes::ghostdag::protocol::GhostdagManager;

    /// Compact bits for work 256 (exponent 32, mantissa 2^16).
    const MID: u32 = 0x2000ffff;

    /// Compact bits for work 16400 (exponent 32, mantissa 1023).
    const HUGE: u32 = 0x200003ff;

    /// The node's coloring store: the database store that shares its id image
    /// with the executor's UMC tree, plus a log of every committed coloring for
    /// the record checks (the database store has no entry enumeration).
    struct NodeColoringStore {
        store: Arc<DbConflictZoneColoringStore>,
        written: Mutex<Vec<(ConflictZoneColoringKey, Arc<ColoringData>)>>,
    }

    impl NodeColoringStore {
        /// A store over `store` whose committed-coloring log starts empty.
        fn new(store: Arc<DbConflictZoneColoringStore>) -> Self {
            Self { store, written: Mutex::new(Vec::new()) }
        }

        /// Every committed coloring the log holds.
        fn probe_entries(&self) -> Vec<(ConflictZoneColoringKey, Arc<ColoringData>)> {
            self.written.lock().clone()
        }
    }

    impl ConflictZoneColoringStoreReader for NodeColoringStore {
        fn get_selected_parent(&self, key: ConflictZoneColoringKey) -> Result<Hash, StoreError> {
            self.store.get_selected_parent(key)
        }

        fn get_data(&self, key: ConflictZoneColoringKey) -> Result<Arc<ColoringData>, StoreError> {
            self.store.get_data(key)
        }

        fn has(&self, key: ConflictZoneColoringKey) -> Result<bool, StoreError> {
            self.store.has(key)
        }
    }

    impl ConflictZoneColoringStore for NodeColoringStore {
        fn allocate_version(&self) -> Result<ReservedId, StoreError> {
            self.store.allocate_version()
        }

        fn insert_into(
            &self,
            writer: &mut impl DbWriter,
            key: ConflictZoneColoringKey,
            data: Arc<ColoringData>,
            version: ReservedId,
        ) -> Result<(), StoreError> {
            self.store.insert_into(writer, key.clone(), data.clone(), version)?;
            self.written.lock().push((key, data));
            Ok(())
        }

        fn commit(&self, batch: WriteBatch) -> Result<(), StoreError> {
            self.store.commit(batch)
        }

        fn delete(&self, key: ConflictZoneColoringKey) -> Result<(), StoreError> {
            self.written.lock().retain(|(k, _)| *k != key);
            self.store.delete(key)
        }

        fn delete_rooted_range(
            &self,
            writer: &mut impl DbWriter,
            root: Hash,
        ) -> Result<(Vec<PrunedRegistration>, PruneStaged), StoreError> {
            self.written.lock().retain(|(k, _)| k.root_hash != root);
            self.store.delete_rooted_range(writer, root)
        }
    }

    /// The executor of `dagknight()` over the in-memory stores.
    type Executor = DagknightExecutor<NodeColoringStore, MemoryHeaderStore, MemoryRelationsStore, MemoryReachabilityStore>;

    /// One stored record, reduced to what the comparisons read.
    #[derive(Debug, PartialEq, Eq)]
    struct Record {
        /// The colored block.
        block: u64,
        /// The work of its blue set, itself included.
        work: BlueWorkType,
        /// The ids of its blue set.
        blues: Vec<u64>,
    }

    /// The committed rule by full scan over a DAG with the conflict genesis `root`.
    ///
    /// A block that descends from `root` by chain takes, over its agreeing ancestors, the anchor
    /// with the highest `W(anchor) + packet work`. `W` is the work of a record's blue set, itself
    /// included. The packet holds the first `k + 1` blocks of the open diamond in falling header
    /// blue work order, larger id first. The agreeing ancestors of a block are `root` and the
    /// blocks on whose chain its first chain block above `root` lies. A block that descends from
    /// `root` only through another parent gets no record.
    struct Recurrence {
        /// Parent ids per block, indexed by id.
        parents: Vec<Vec<u64>>,
        /// Chain parent id per block, 0 for the genesis.
        chain_parent: Vec<u64>,
        /// Work per block.
        work: Vec<u64>,
        /// Header blue work per block.
        key: Vec<u64>,
        /// `descends[a][b]`: `a` is a DAG ancestor of `b`.
        descends: Vec<Vec<bool>>,
        /// `in_zone[b]`: `b` is `root` or descends from it.
        in_zone: Vec<bool>,
        /// `by_chain[b]`: `b` is `root` or descends from it by chain.
        by_chain: Vec<bool>,
        /// The first chain block above `root` on the chain of each block that descends from `root` by chain.
        nca: Vec<u64>,
        /// The anchor of each record, as an id.
        anchor: Vec<u64>,
        /// The packet of each record, in stored order.
        packet: Vec<Vec<u64>>,
        /// The work of each record's blue set, itself included.
        blue_work: Vec<u64>,
        /// The conflict genesis.
        root: u64,
    }

    impl Recurrence {
        /// The tables of `spec` under the conflict genesis `root`; the records come from [`Self::color`].
        fn new(spec: &Spec, root: u64, t: &TKey) -> Self {
            let n = spec.len();
            let mut parents = vec![vec![]; n + 1];
            let mut chain_parent = vec![0; n + 1];
            let mut work = vec![0; n + 1];
            let mut key = vec![0; n + 1];
            for &(i, ref ps, sp, bits) in spec {
                parents[i as usize] = ps.clone();
                chain_parent[i as usize] = sp;
                work[i as usize] = calc_work(bits).to_string().parse().unwrap();
                key[i as usize] = tkey(t, i);
            }

            // Ancestry, zone membership and chain descent.
            let mut descends = vec![vec![false; n + 1]; n + 1];
            for j in 1..=n {
                for &p in &parents[j] {
                    descends[p as usize][j] = true;
                    for row in &mut descends {
                        if row[p as usize] {
                            row[j] = true;
                        }
                    }
                }
            }
            let r = root as usize;
            let mut in_zone = vec![false; n + 1];
            in_zone[r] = true;
            for j in 1..=n {
                in_zone[j] = in_zone[j] || descends[r][j];
            }
            let by_chain = chain_subtree(spec, root);

            // The first chain block above the root: the last block met before the root on the way down.
            let mut nca = vec![0; n + 1];
            for (j, first) in nca.iter_mut().enumerate().skip(1) {
                let (mut current, mut child) = (j, j);
                while current != r && chain_parent[current] != 0 {
                    child = current;
                    current = chain_parent[current] as usize;
                }
                if current == r {
                    *first = child as u64;
                }
            }

            Recurrence {
                parents,
                chain_parent,
                work,
                key,
                descends,
                in_zone,
                by_chain,
                nca,
                anchor: vec![0; n + 1],
                packet: vec![vec![]; n + 1],
                blue_work: vec![0; n + 1],
                root,
            }
        }

        /// Colors every block at width `k`, in topological order. A block with one zone parent inherits it.
        fn color(&mut self, k: u16) {
            let q = k as usize + 1;
            let r = self.root as usize;
            let n = self.work.len() - 1;
            let chain_parent = &self.chain_parent;
            for j in r..=n {
                if !self.in_zone[j] || !self.by_chain[j] {
                    continue;
                }

                // The root is its own record.
                if j == r {
                    self.blue_work[j] = self.work[j];
                    continue;
                }

                let zone_parents: Vec<usize> = self.parents[j].iter().map(|&p| p as usize).filter(|&p| self.in_zone[p]).collect();
                let maximal: Vec<usize> =
                    zone_parents.iter().copied().filter(|&p| !zone_parents.iter().any(|&x| x != p && self.descends[p][x])).collect();

                // One zone parent: inherit it.
                if let [only] = maximal[..] {
                    self.anchor[j] = only as u64;
                    self.blue_work[j] = self.blue_work[only] + self.work[j];
                    continue;
                }

                // Agreement: the block's first chain block above the root lies on the candidate's chain.
                let nca = self.nca[j] as usize;
                let agrees = |a: usize| {
                    // The root agrees with every block.
                    if a == r {
                        return true;
                    }
                    let mut current = a;
                    while current != r && current != 0 {
                        if current == nca {
                            return true;
                        }
                        current = chain_parent[current] as usize;
                    }
                    false
                };

                // The incumbent: the heaviest agreeing zone parent, larger id first.
                let incumbent = maximal
                    .iter()
                    .copied()
                    .filter(|&a| agrees(a))
                    .max_by(|&x, &y| self.blue_work[x].cmp(&self.blue_work[y]).then_with(|| x.cmp(&y)))
                    .unwrap();
                let mut best = self.blue_work[incumbent] + self.work[j];
                self.anchor[j] = incumbent as u64;

                // Every zone ancestor in falling blue work order; a tie leaves the incumbent.
                let mut candidates: Vec<usize> = (1..j).filter(|&a| self.in_zone[a] && self.descends[a][j]).collect();
                candidates.sort_by(|&x, &y| self.blue_work[y].cmp(&self.blue_work[x]).then_with(|| y.cmp(&x)));
                for a in candidates {
                    if !agrees(a) {
                        continue;
                    }

                    // The open diamond in falling header blue work order, larger id first.
                    let mut diamond: Vec<usize> =
                        (1..j).filter(|&x| self.in_zone[x] && x != a && self.descends[a][x] && self.descends[x][j]).collect();
                    diamond.sort_by(|&x, &y| self.key[y].cmp(&self.key[x]).then_with(|| y.cmp(&x)));
                    let packet: Vec<u64> = diamond.into_iter().take(q).map(|x| x as u64).collect();

                    let value = self.blue_work[a] + packet.iter().map(|&x| self.work[x as usize]).sum::<u64>() + self.work[j];
                    if value > best {
                        best = value;
                        self.anchor[j] = a as u64;
                        self.packet[j] = packet;
                    }
                }
                self.blue_work[j] = best;
            }
        }

        /// The record of `block`: its blue set is the block, the blues of its record and those of every anchor down to the root.
        fn record(&self, block: u64) -> Record {
            let mut blues = vec![];
            let mut current = block as usize;
            loop {
                blues.push(current as u64);
                blues.extend(self.packet[current].iter().copied());
                if current as u64 == self.root {
                    break;
                }
                current = self.anchor[current] as usize;
            }
            blues.sort_unstable();
            Record { block, work: BlueWorkType::from_u64(self.blue_work[block as usize]), blues }
        }
    }

    /// `subtree[b]`: block `b` is `root` or descends from it by chain.
    fn chain_subtree(spec: &Spec, root: u64) -> Vec<bool> {
        let mut subtree = vec![false; spec.len() + 1];
        for (block, inside) in subtree.iter_mut().enumerate().skip(1) {
            // Chain parent ids only decrease, so the walk ends at or below the root.
            let mut current = block;
            while current > root as usize {
                current = spec[current - 1].2 as usize;
            }
            *inside = current == root as usize;
        }
        subtree
    }

    /// Whether `target` is `sources` or descends from one of them.
    fn reachable(spec: &Spec, sources: &[u64], target: u64) -> bool {
        let mut seen = vec![false; spec.len() + 1];
        let mut stack = sources.to_vec();
        while let Some(x) = stack.pop() {
            if x == target {
                return true;
            }
            if seen[x as usize] {
                continue;
            }
            seen[x as usize] = true;
            stack.extend(spec[x as usize - 1].1.iter().copied());
        }
        false
    }

    /// Whether `candidate` is an ancestor or a descendant of one of `chosen`: real blocks list an antichain of parents.
    fn conflicts(spec: &Spec, chosen: &[u64], candidate: u64) -> bool {
        reachable(spec, chosen, candidate) || chosen.iter().any(|&p| reachable(spec, &[candidate], p))
    }

    /// The tips of the DAG made of the blocks `1..=last`.
    fn tip_set(spec: &Spec, last: u64) -> Vec<u64> {
        (1..=last).filter(|&i| !(2..=last).any(|j| spec[j as usize - 1].1.contains(&i))).collect()
    }

    /// A random DAG whose conflict genesis sits on a short chain, with `zone` blocks after it.
    ///
    /// A later block takes its chain parent outside the root's chain subtree one time in five, which
    /// puts it in the zone without a record. Its other parents are an antichain of earlier blocks
    /// drawn from anywhere. Works come from four levels.
    fn random_zone_dag(rng: &mut Rng, zone: u64) -> (Spec, u64) {
        let root = 2 + rng.below(3);
        let mut spec: Spec = vec![(1, vec![], 0, LOW)];
        for i in 2..=root {
            spec.push((i, vec![i - 1], i - 1, LOW));
        }

        for i in root + 1..=root + zone {
            // Chain parent: inside the root's chain subtree, or outside it.
            let outside = rng.below(5) == 0;
            let subtree = chain_subtree(&spec, root);
            let pool: Vec<u64> = (1..i).filter(|&x| subtree[x as usize] != outside).collect();
            let chain_parent = pool[rng.below(pool.len() as u64) as usize];

            // Up to three more parents, none an ancestor or a descendant of another.
            let want = 1 + rng.below(3);
            let mut parents = vec![chain_parent];
            for _ in 0..12 {
                if parents.len() > want as usize {
                    break;
                }
                let candidate = 1 + rng.below(i - 1);
                if conflicts(&spec, &parents, candidate) {
                    continue;
                }
                parents.push(candidate);
            }
            parents.sort();

            let bits = [LOW, LOW, MID, HIGH, HIGH, HUGE][rng.below(6) as usize];
            spec.push((i, parents, chain_parent, bits));
        }
        (spec, root)
    }

    /// Runs `f` and returns the first line of its panic message instead of unwinding.
    fn catch_panic<T>(f: impl FnOnce() -> T) -> Result<T, String> {
        thread_local! {
            static TEXT: RefCell<String> = const { RefCell::new(String::new()) };
        }
        let previous = std::panic::take_hook();
        std::panic::set_hook(Box::new(|info| {
            let payload = info.payload();
            let text = payload
                .downcast_ref::<String>()
                .cloned()
                .or_else(|| payload.downcast_ref::<&str>().map(|s| s.to_string()))
                .unwrap_or_default();
            TEXT.with(|cell| *cell.borrow_mut() = text.lines().next().unwrap_or("").to_string());
        }));
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(f));
        std::panic::set_hook(previous);
        result.map_err(|_| TEXT.with(|cell| cell.borrow().clone()))
    }

    /// What the node wrote, over one DAG or over a sample.
    #[derive(Debug, Default, PartialEq, Eq)]
    struct Written {
        /// Records equal to the recurrence.
        equal: usize,
        /// Records under a root above the genesis.
        above_genesis: usize,
        /// Records with less work than the recurrence.
        below: usize,
        /// Records with more work than the recurrence.
        above: usize,
        /// Records with the work of the recurrence and another blue set.
        sets: usize,
    }

    impl Written {
        /// Whether every record equals the recurrence.
        fn is_clean(&self) -> bool {
            self.below + self.above + self.sets == 0
        }

        fn add(&mut self, other: &Written) {
            self.equal += other.equal;
            self.above_genesis += other.above_genesis;
            self.below += other.below;
            self.above += other.above;
            self.sets += other.sets;
        }
    }

    /// GHOSTDAG over the node's stores, for the header blue work.
    type Topology =
        GhostdagManager<MemoryGhostdagStore, MemoryRelationsStore, MTReachabilityService<MemoryReachabilityStore>, MemoryHeaderStore>;

    /// An executor over stores that grow one block at a time, as a node's do.
    struct Node {
        reachability: Arc<RwLock<MemoryReachabilityStore>>,
        relations: Arc<RwLock<MemoryRelationsStore>>,
        topology_store: Arc<MemoryGhostdagStore>,
        topology: Topology,
        headers: Arc<MemoryHeaderStore>,
        executor: Executor,
        /// Keeps the executor's UMC tree database alive.
        _tree_lifetime: DbLifetime,
    }

    impl Node {
        fn new() -> Self {
            use kaspa_consensus_core::config::params::MAINNET_PARAMS as P;
            let reachability = Arc::new(RwLock::new(MemoryReachabilityStore::new()));
            let relations = Arc::new(RwLock::new(MemoryRelationsStore::new()));
            DagBuilder::new(&mut *reachability.write(), &mut *relations.write()).init();
            let headers = Arc::new(MemoryHeaderStore::new());
            let topology_store = Arc::new(MemoryGhostdagStore::new());
            let topology = GhostdagManager::new(
                h(1),
                P.ghostdag_k(),
                topology_store.clone(),
                relations.read().clone(),
                headers.clone(),
                MTReachabilityService::new(reachability.clone()),
            );
            topology_store.insert(h(1), Arc::new(topology.genesis_ghostdag_data())).unwrap();
            let (tree_lifetime, tree_store, coloring_store, _db) = test_facade_with_coloring();
            let executor = Executor {
                genesis_hash: h(1),
                coloring_store: Arc::new(NodeColoringStore::new(coloring_store)),
                headers_store: headers.clone(),
                reachability_service: MTReachabilityService::new(reachability.clone()),
                relations_store: relations.clone(),
                counters: Arc::new(DagknightCounters::new()),
                umc_tree_store: tree_store,
                no_speculative: false,
            };
            Self { reachability, relations, topology_store, topology, headers, executor, _tree_lifetime: tree_lifetime }
        }

        /// The header blue work of block `i` with `parents`: the blue work of its GHOSTDAG data,
        /// which is what the node checks the header against.
        fn blue_work(&self, i: u64, parents: &[Hash]) -> BlueWorkType {
            let data = self.topology.ghostdag(parents);
            let work = data.blue_work;
            self.topology_store.insert(h(i), Arc::new(data)).unwrap();
            work
        }

        /// The chain parent `dagknight()` selects for a block with `parents`. `Err` is the first
        /// line of the panic: the node halts there.
        fn order(&self, parents: &[Hash]) -> Result<Hash, String> {
            if parents.is_empty() {
                return Ok(ORIGIN);
            }
            catch_panic(|| self.executor.dagknight(parents)).map(|data| data.selected_parent)
        }

        fn add(&self, i: u64, parents: &[Hash], sp: Hash) {
            DagBuilder::new(&mut *self.reachability.write(), &mut *self.relations.write())
                .add_block_with_selected_parent(DagBlock::new(h(i), parents.to_vec()), sp);
        }

        /// The header blue work of every block, as the table the recurrence reads it.
        fn keys(&self, last: u64) -> TKey {
            (1..=last).map(|i| (i, self.headers.get_header(h(i)).unwrap().blue_work.as_u64())).collect()
        }
    }

    /// Builds `blocks` (id, parents, bits) in id order and gives every block the header blue work
    /// and the chain parent that the node's code selects for it. Returns the spec built so far and
    /// the block at which `dagknight()` halted.
    fn order_by_protocol(blocks: &[(u64, Vec<u64>, u32)]) -> (Spec, Option<(u64, String)>, Node) {
        let node = Node::new();
        let mut spec: Spec = Vec::new();
        let mut has_child = vec![false; blocks.len() + 1];
        for &(i, ref parents, bits) in blocks {
            let hashes: Vec<Hash> = parents.iter().copied().map(h).collect();
            let mut header = Header::from_precomputed_hash(h(i), hashes.clone());
            header.bits = bits;
            if !parents.is_empty() {
                header.blue_work = node.blue_work(i, &hashes);
            }
            node.headers.insert(Arc::new(header));
            let sp = match node.order(&hashes) {
                Ok(sp) => sp,
                Err(text) => return (spec, Some((i, text)), node),
            };
            node.add(i, &hashes, sp);
            for &p in parents {
                has_child[p as usize] = true;
            }
            spec.push((i, parents.clone(), if sp == ORIGIN { 0 } else { id(&sp) }, bits));

            // The virtual: the node orders the current tips after every header as well.
            let tips: Vec<Hash> = (1..=i).filter(|&b| !has_child[b as usize]).map(h).collect();
            if let Err(text) = node.order(&tips) {
                return (spec, Some((i, format!("over the tips after it: {text}"))), node);
            }
        }
        (spec, None, node)
    }

    /// The records that the node's own `dagknight()` calls wrote while the DAG grew, each against
    /// the recurrence for its root and its width.
    fn written_by_node(spec: &Spec, node: &Node, label: &str, shown: usize) -> Written {
        let t = node.keys(spec.len() as u64);
        let mut written = Written::default();
        let mut rules: HashMap<(u64, u16), Recurrence> = HashMap::new();
        for (key, data) in node.executor.coloring_store.probe_entries() {
            if key.free_search {
                continue;
            }
            let (root, block, k) = (id(&key.root_hash), id(&key.pov_hash), key.k);
            if root == block {
                continue;
            }
            written.above_genesis += (root != 1) as usize;
            let rule = rules.entry((root, k)).or_insert_with(|| {
                let mut rule = Recurrence::new(spec, root, &t);
                rule.color(k);
                rule
            });
            if !rule.by_chain[block as usize] {
                continue;
            }
            // The block, the blues of its record and those of every anchor down to the root.
            let mut blues = vec![block];
            let mut current = block;
            while current != root {
                let cd = node.executor.coloring_store.get_data(ConflictZoneColoringKey::new(h(root), h(current), k, false)).unwrap();
                blues.extend(ids(cd.blues.iter().copied()));
                current = id(&cd.selected_anchor);
            }
            blues.sort_unstable();
            let actual = Record { block, work: data.blue_work, blues };
            let expected = rule.record(block);
            if actual == expected {
                written.equal += 1;
                continue;
            }
            match actual.work.cmp(&expected.work) {
                Ordering::Less => written.below += 1,
                Ordering::Greater => written.above += 1,
                Ordering::Equal => written.sets += 1,
            }
            if written.below + written.above + written.sets <= shown {
                let (bound, heaviest, heaviest_block) = bound_and_heaviest(node, root, block, k);
                println!(
                    "{label}, node record k={k} root={root} block={block}: bound {bound}, heaviest other block of the zone past \
                     {heaviest_block} with {heaviest} | rule anchor {} packet {:?}\n  stored {actual:?}\n  rule   {expected:?}\n  spec   {spec:?}",
                    rule.anchor[block as usize], rule.packet[block as usize]
                );
            }
        }
        written
    }

    /// For `block` under `root` at width `k`, over the stores as the node holds them: the bound
    /// `u` that the search takes for the block, and the heaviest other block of its zone past
    /// with its work.
    fn bound_and_heaviest(node: &Node, root: u64, block: u64, k: u16) -> (BlueWorkType, BlueWorkType, u64) {
        let reach = node.executor.reachability_service.clone();
        let mgr = ConflictZoneManager::new(
            k,
            h(root),
            node.executor.coloring_store.clone(),
            node.headers.clone(),
            FutureIntersectRelations::new(node.relations.read().clone(), reach.clone(), h(root)),
            reach,
            Arc::new(MemoryUmcTreeStore::<Hash, SignedWork>::new()),
        );
        let parents: Vec<Hash> = mgr.relations_store.get_parents(h(block)).unwrap().iter().copied().collect();
        // The bound covers the packets, which never hold the target itself.
        let (heaviest, heaviest_block) =
            TopologyIterator::new(&[h(root)], &[h(block)], &*node.headers, &mgr.relations_store, &mgr.reachability_service)
                .filter(|y| *y != h(block))
                .map(|y| (mgr.block_work(y), id(&y)))
                .max()
                .unwrap();
        (mgr.past_work_bound(&parents), heaviest, heaviest_block)
    }

    /// The node's records over random DAGs. Returns what the node wrote, the DAGs on which
    /// `dagknight()` halted and the zone blocks that end outside the root's chain.
    fn node_on_random_dags(label: &str, dags: usize, seed: u64, uniform: bool, shown: usize) -> (Written, usize, usize) {
        let mut rng = Rng(seed);
        let mut written = Written::default();
        let (mut halts, mut recordless) = (0usize, 0usize);
        for _ in 0..dags {
            let zone = 4 + rng.below(13);
            let (drawn, _) = random_zone_dag(&mut rng, zone);
            let blocks: Vec<(u64, Vec<u64>, u32)> =
                drawn.iter().map(|&(i, ref ps, _, bits)| (i, ps.clone(), if uniform { LOW } else { bits })).collect();
            let (spec, halt, node) = order_by_protocol(&blocks);
            if let Some((i, text)) = halt {
                halts += 1;
                if halts <= shown {
                    println!("HALT dagknight() at block {i} of the DAG {drawn:?} :: {text}");
                }
            }
            let last = spec.len() as u64;
            let tips = tip_set(&spec, last);
            if tips.len() >= 2 {
                let root = lcca(&spec, &tips);
                let subtree = chain_subtree(&spec, root);
                recordless += (root + 1..=last).filter(|&b| !subtree[b as usize] && reachable(&spec, &[b], root)).count();
            }
            written.add(&written_by_node(&spec, &node, label, shown));
        }
        println!(
            "{label}: {dags} DAGs | records the node wrote {written:?} | dagknight() halts on {halts} DAGs | zone blocks outside \
             the root's chain: {recordless}"
        );
        (written, halts, recordless)
    }

    /// Builds the DAG `parents` through the node and prints the chain parent of every block, the
    /// halt if there is one, and what the node wrote against the rule.
    fn node_on_dag(name: &str, parents: &[Vec<u64>], bits: &[u32], shown: usize) -> (Spec, Option<(u64, String)>, Written) {
        let (spec, halt, node) = order_by_protocol(&blocks_of(parents, bits));
        let chosen: Vec<String> = spec.iter().skip(1).map(|&(i, _, sp, _)| format!("{i}:{sp}")).collect();
        println!("{name}: chain parent per block [{}]", chosen.join(" "));
        if let Some((i, text)) = &halt {
            println!("{name}: dagknight() halts at block {i} :: {text}");
        }
        if let Some((built, root)) = build(&spec, None, &node.keys(spec.len() as u64)) {
            // `check_parents_incest` rejects a header whose parents are not an antichain.
            for &(i, ref ps, _, _) in &spec {
                for &p in ps {
                    for &q in ps {
                        assert!(
                            p == q || !built.reach.is_dag_ancestor_of(h(p), h(q)),
                            "{name}: block {i} has a parent set that the node rejects"
                        );
                    }
                }
            }
            let tips = tip_set(&spec, spec.len() as u64);
            let subtree = chain_subtree(&spec, root);
            let recordless = (root + 1..=spec.len() as u64).filter(|&b| !subtree[b as usize] && reachable(&spec, &[b], root)).count();
            println!("{name}: conflict genesis {root}, tips {tips:?}, zone blocks outside its chain: {recordless}");
        }
        let written = written_by_node(&spec, &node, name, shown);
        println!("{name}: records the node wrote {written:?}");
        (spec, halt, written)
    }

    /// The blocks of a DAG given by parent sets, in id order.
    fn blocks_of(parents: &[Vec<u64>], bits: &[u32]) -> Vec<(u64, Vec<u64>, u32)> {
        parents.iter().enumerate().map(|(i, ps)| (i as u64 + 1, ps.clone(), bits[i])).collect()
    }

    /// Compact bits of a block with the work `work`: mantissa 2^24 / (`work` + 1) at exponent 32,
    /// which is exact when `work` + 1 is a power of two.
    fn bits_of(work: u64) -> u32 {
        0x2000_0000 | (16_777_216 / (work + 1)) as u32
    }

    // F1 as a node meets it. One bits value for every header, parent sets only.
    //
    // 1 ─ 2 = c ─┬─ 3 = N ─┬─ 4 = T1 ─ 5 = T2 ─ 15 .. 21 = T3 .. T9 ─────┐
    //    │       │          └─────────────────────────────┐               │
    //    │       └─ 6 = T ────────────────────────────────┼───────────────┼─ 23 = B2
    //    └─ 8 ─ 9 ─ 10 ─ 11 ─ 12 ── 14 = r: parents [13, 12] ────────────┤
    //                              13 = u: parent N, arrives late        │
    //                                            22 = X: parents [21, 14] ┘
    //
    // 7 = B1: parents [4, 5, 6]. It is the first block whose parents meet at c, so the node colors
    // N, T1, T2, T under c. u arrives after it, and r takes its chain to 12, outside c: u lies in
    // the future of no recorded block. At X the protocol keeps the chain on 21. At B2 the node
    // orders the tips [T, X] under c again: the walk for X meets u, which agrees, and reads the
    // record that the resumed fill did not write.
    //
    // Asserts that `dagknight()` does not halt. It halts at 23 on this head.
    #[test]
    fn test_node_does_not_halt_on_a_protocol_ordered_dag() {
        let parents: Vec<Vec<u64>> = vec![
            vec![],
            vec![1],
            vec![2],
            vec![3],
            vec![3],
            vec![2],
            vec![4, 5, 6],
            vec![1],
            vec![8],
            vec![9],
            vec![10],
            vec![11],
            vec![3],
            vec![13, 12],
            vec![5],
            vec![15],
            vec![16],
            vec![17],
            vec![18],
            vec![19],
            vec![20],
            vec![21, 14],
            vec![6, 22],
        ];
        let (_, halt, _) = node_on_dag("F1 as a node meets it", &parents, &vec![LOW; parents.len()], 4);
        assert!(halt.is_none(), "dagknight() halts at block {} :: {}", halt.as_ref().unwrap().0, halt.as_ref().unwrap().1);
    }

    // The bound `u` as a node meets it. `h` merges `c` with a block outside the zone and keeps
    // its chain there, so it gets no record under `c`. At `g = [h, a8]` the protocol keeps the
    // chain on `a8`. For `X = [g, t]` the search takes the bound from the records of `g` and `t`,
    // and both skip `h`.
    //
    // 1 ─┬─ 2 = c ─┬─ 5 .. 12 = a1 .. a8 ── 13 = g ──┐
    //    │         ├─ 14 = t ───────────────────────┼─ 15 = X
    //    │         └─ 16 = T: second tip            │
    //    └─ 3 ── 4 = h: work 15 ────────────────────┘
    //
    // Asserts that the bound covers the heaviest other block of the zone past of `X`. On this head
    // it is 2 against 15 at k = 0 and at k = 1. The records that the node writes for this DAG
    // equal the rule.
    #[test]
    fn test_bound_the_node_takes_covers_the_heaviest_block() {
        let parents: Vec<Vec<u64>> = vec![
            vec![],
            vec![1],
            vec![1],
            vec![2, 3],
            vec![2],
            vec![5],
            vec![6],
            vec![7],
            vec![8],
            vec![9],
            vec![10],
            vec![11],
            vec![4, 12],
            vec![2],
            vec![13, 14],
            vec![2],
        ];
        let mut bits = vec![LOW; parents.len()];
        bits[3] = bits_of(15);
        let (spec, halt, node) = order_by_protocol(&blocks_of(&parents, &bits));
        assert!(halt.is_none(), "dagknight() halts at block {} :: {}", halt.as_ref().unwrap().0, halt.as_ref().unwrap().1);
        let sp = |b: u64| spec[b as usize - 1].2;
        assert_eq!([sp(4), sp(13), sp(15)], [3, 12, 13], "the protocol picks other chain parents");
        let mut failures = Vec::new();
        for k in 0..=1u16 {
            let (bound, heaviest, heaviest_block) = bound_and_heaviest(&node, 2, 15, k);
            println!(
                "bound the node takes at k={k}: {bound}; heaviest other block of the zone past: {heaviest_block} with {heaviest}"
            );
            if bound < heaviest {
                failures.push(format!("k={k}: the bound is {bound} and block {heaviest_block} of the zone past has {heaviest}"));
            }
        }
        assert!(failures.is_empty(), "{}", failures.join("\n"));
    }

    // An 18-block DAG of the random run below, with its drawn bits (four work levels). Through the
    // node it gives six records below the rule: at k = 2 and at k = 3, for blocks 14 and 16 the
    // rule anchors at 4 with the packet [10, 12, 9] or [10, 12, 9, 8], and block 18 inherits. The
    // bound holds everywhere in this DAG: block 4 agrees and lies below the frontier block 12
    // through blocks that do not agree, and the search never scores it.
    //
    // Asserts that every record the node wrote equals the rule.
    #[test]
    fn test_records_the_node_writes_match_the_rule() {
        let parents: Vec<Vec<u64>> = vec![
            vec![],
            vec![1],
            vec![2],
            vec![3],
            vec![3],
            vec![1],
            vec![1],
            vec![4, 6],
            vec![4, 6, 7],
            vec![5, 8, 9],
            vec![10],
            vec![5, 7, 8],
            vec![11, 12],
            vec![10, 12],
            vec![13, 14],
            vec![10, 12],
            vec![13, 16],
            vec![11, 14, 16],
        ];
        let bits = [LOW, LOW, LOW, LOW, MID, MID, MID, MID, HIGH, LOW, MID, HIGH, HUGE, LOW, HIGH, HIGH, LOW, HUGE];
        let (_, halt, written) = node_on_dag("18-block DAG of the random run", &parents, &bits, 8);
        assert!(halt.is_none(), "dagknight() halts at block {} :: {}", halt.as_ref().unwrap().0, halt.as_ref().unwrap().1);
        assert!(written.is_clean(), "the node wrote {written:?}");
    }

    // The DAGs of `random_zone_dag`, through the node. Two settings: one bits value for every
    // header, and four work levels.
    //
    // Asserts that `dagknight()` does not halt and that every record the node wrote equals the
    // rule.
    #[ignore = "40k random DAGs through the node: about an hour in debug. Run manually with \
    cargo test --release -p kaspa-consensus --lib -- --ignored anchor_search_probes"]
    #[test]
    fn test_random_dags_through_the_node() {
        let mut failures = Vec::new();
        for (label, seed, uniform) in [("one bits value", 0x1190_a401u64, true), ("four work levels", 0x1190_a403, false)] {
            let (written, halts, _) = node_on_random_dags(label, 20_000, seed, uniform, 3);
            if halts > 0 {
                failures.push(format!("{label}: dagknight() halted on {halts} DAGs"));
            }
            if !written.is_clean() {
                failures.push(format!("{label}: the node wrote {written:?}"));
            }
        }
        assert!(failures.is_empty(), "{}", failures.join("\n"));
    }

    /// The same sweep at proof size with the baseline cross-check live: with
    /// `baseline-debugging` every vote of `dagknight()` also recomputes the
    /// ordinary-UMC baseline and panics on a disagreement, so a halt here is a
    /// tree-vs-baseline bug, not a search gap.
    #[ignore = "400 random DAGs through the node with the live cross-check: about a minute in debug. Run manually with \
    cargo test --release -p kaspa-consensus --lib --features baseline-debugging -- --ignored"]
    #[cfg(feature = "baseline-debugging")]
    #[test]
    fn test_random_dags_match_the_baseline() {
        let mut failures = Vec::new();
        for (label, seed, uniform) in [("one bits value", 0x1190_b501u64, true), ("four work levels", 0x1190_b503, false)] {
            let (_, halts, _) = node_on_random_dags(label, 200, seed, uniform, 3);
            if halts > 0 {
                failures.push(format!("{label}: dagknight() halted on {halts} DAGs"));
            }
        }
        assert!(failures.is_empty(), "{}", failures.join("\n"));
    }

    // The chain parents that the protocol picks on the parent sets of the fixtures that the first
    // version of this branch gave by hand. Prints; asserts nothing.
    #[test]
    fn test_protocol_order_on_the_fixture_shapes() {
        let f3 = vec![
            vec![],
            vec![1],
            vec![2],
            vec![3],
            vec![4],
            vec![5],
            vec![2],
            vec![7, 6],
            vec![7, 6],
            vec![3],
            vec![10, 8],
            vec![11, 9],
            vec![7],
        ];
        node_on_dag("F3 fixture, parent sets", &f3, &[LOW; 13], 6);
        let f2 = vec![vec![], vec![1], vec![1], vec![2, 3], vec![2], vec![4, 5], vec![2], vec![6, 7], vec![2]];
        let mut heavy = vec![LOW; 9];
        heavy[3] = MID;
        node_on_dag("F2 fixture, parent sets, p at work 256", &f2, &heavy, 6);
    }
}

// The diamond-coloring vote fixtures: the tree vote and the from-scratch baseline
// must agree on the leaf scores, the root minimum and the decision of every zone
// whose blocks draw diamond packets. The module runs only with the
// baseline-debugging feature on, so the default suite is unaffected by fixtures
// that pin behavior the incremental scorer does not yet have.
#[cfg(all(test, feature = "baseline-debugging"))]
#[allow(clippy::arc_with_non_send_sync)]
mod diamond_fixtures {
    use super::*;
    use crate::model::stores::{
        conflict_zone_coloring::DbConflictZoneColoringStore, headers::MemoryHeaderStore, reachability::MemoryReachabilityStore,
        relations::MemoryRelationsStore,
    };
    use crate::processes::dagknight::umc_baseline::BaselineUmcVoter;
    use crate::processes::dagknight::umc_tree::UmcTreeStoreReader;
    use crate::processes::dagknight::umc_tree::test_support::test_facade_with_coloring;
    use crate::processes::dagknight::umc_tree_voter::{TreeUmcVoter, umc_deficit_work};
    use crate::processes::dagknight::umc_voting::{
        ForeignRedsSide, UmcVoter, UmcVotingContext, VoteResult,
        test_fixtures::{MemoryColoringReader, make_cd},
    };
    use crate::processes::reachability::tests::{DagBlock, DagBuilder};
    use kaspa_consensus_core::blockhash::ORIGIN;
    use kaspa_consensus_core::header::Header;
    use kaspa_database::utils::DbLifetime;
    use parking_lot::RwLock;
    use std::collections::BTreeMap;

    const LOW: u32 = 0x207fffff; // work 2
    const HIGH: u32 = 0x1f0fffff; // work 4096

    fn h(x: u64) -> Hash {
        Hash::from_u64_word(x)
    }

    fn id(x: &Hash) -> u64 {
        x.to_le_u64()[3]
    }

    type Manager = ConflictZoneManager<DbConflictZoneColoringStore, MemoryHeaderStore, MemoryRelationsStore, MemoryReachabilityStore>;

    /// The shared stores of one growing zone: headers, reachability, relations and
    /// the UMC tree and coloring stores over one temporary database, exactly the
    /// image a node holds while its DAG grows.
    struct Zone {
        headers: Arc<MemoryHeaderStore>,
        reach: MTReachabilityService<MemoryReachabilityStore>,
        reach_store: Arc<RwLock<MemoryReachabilityStore>>,
        relations: Arc<RwLock<MemoryRelationsStore>>,
        tree_store: Arc<UmcTreeStores<Hash, SignedWork>>,
        coloring: Arc<DbConflictZoneColoringStore>,
        _db: DbLifetime,
    }

    impl Zone {
        fn new() -> Self {
            let (db, tree_store, coloring, _arc_db) = test_facade_with_coloring();
            let mut reachability = MemoryReachabilityStore::new();
            let mut relations = MemoryRelationsStore::new();
            DagBuilder::new(&mut reachability, &mut relations).init();
            let reach_store = Arc::new(RwLock::new(reachability));
            let relations = Arc::new(RwLock::new(relations));
            Self {
                headers: Arc::new(MemoryHeaderStore::new()),
                reach: MTReachabilityService::new(reach_store.clone()),
                reach_store,
                relations,
                tree_store,
                coloring,
                _db: db,
            }
        }

        /// Add block `i` with `parents`, chain parent `sp` (0 for the pre-zone
        /// genesis), per-block work `bits` and header blue work `blue_work`.
        fn add_block(&self, i: u64, parents: &[u64], sp: u64, bits: u32, blue_work: u64) {
            let hashes: Vec<Hash> = parents.iter().copied().map(h).collect();
            DagBuilder::new(&mut *self.reach_store.write(), &mut *self.relations.write())
                .add_block_with_selected_parent(DagBlock::new(h(i), hashes.clone()), if sp == 0 { ORIGIN } else { h(sp) });
            let mut header = Header::from_precomputed_hash(h(i), hashes);
            header.bits = bits;
            header.blue_work = BlueWorkType::from_u64(blue_work);
            self.headers.insert(Arc::new(header));
        }

        /// The committed zone manager for `(k, root)`, over the shared stores.
        fn manager(&self, k: u16, root: u64) -> Manager {
            Manager::new(
                k,
                h(root),
                self.coloring.clone(),
                self.headers.clone(),
                FutureIntersectRelations::new(self.relations.read().clone(), self.reach.clone(), h(root)),
                self.reach.clone(),
                self.tree_store.clone(),
            )
        }

        /// The tips' latest common chain ancestor, as the executor computes it.
        fn lcca(&self, tips: &[u64]) -> u64 {
            let sp = |x: u64| id(&self.reach.get_chain_parent(h(x)));
            let on_chain = |x: u64, a: u64| {
                let mut cur = a;
                while cur != 0 {
                    if cur == x {
                        return true;
                    }
                    cur = if cur == 1 { 0 } else { sp(cur) };
                }
                false
            };
            let mut cur = tips[0];
            while cur != 1 {
                if tips[1..].iter().all(|&t| on_chain(cur, t)) {
                    return cur;
                }
                cur = sp(cur);
            }
            1
        }
    }

    /// Both voters' answer over one side's virtual endpoint, plus the state the
    /// tree vote answered from, for the leaf-score comparison.
    struct VotePair {
        tree: VoteResult,
        baseline: VoteResult,
        /// The tree state's leaf scores, in leaf order.
        tree_scores: Vec<(Hash, SignedWork)>,
        /// The baseline's raw scores, one entry per zone blue.
        baseline_scores: Vec<(Hash, SignedWork)>,
    }

    /// Run both voters over the virtual endpoint the executor would draw for
    /// `subgroup` among `tips`, and collect everything the fixture asserts on.
    fn vote_pair(zone: &Zone, mgr: &Manager, k: u16, root: u64, subgroup: &[u64], tips: &[u64]) -> VotePair {
        let tip_hashes: Vec<Hash> = tips.iter().copied().map(h).collect();
        let subgroup_hashes: Vec<Hash> = subgroup.iter().copied().map(h).collect();
        let nca = zone.reach.get_next_chain_ancestor(subgroup_hashes[0], h(root));
        let virtual_cd = mgr.find_selected_anchor(&tip_hashes, k, Some(nca), None);
        let ctx = UmcVotingContext {
            conflict_genesis: h(root),
            subgroup: &subgroup_hashes,
            virtual_cd: &virtual_cd,
            k,
            coloring_reader: mgr,
        };
        let deficit = umc_deficit_work(k, h(root), &zone.headers);
        let tree = TreeUmcVoter::new(zone.headers.clone(), zone.reach.clone(), zone.tree_store.clone(), deficit);
        let baseline = BaselineUmcVoter::new(zone.headers.clone(), zone.reach.clone());
        let tree_result = tree.vote(&ctx);
        let baseline_result = baseline.vote(&ctx);
        let answered_state = tree_result.answered_state.expect("the tree vote names the state it answered from");
        let tree_scores =
            zone.tree_store.scores(k, answered_state).unwrap().into_iter().map(|leaf| (leaf.value, leaf.score)).collect();
        let baseline_scores = baseline.raw_scores(&ctx);
        VotePair { tree: tree_result, baseline: baseline_result, tree_scores, baseline_scores }
    }

    /// Hash-keyed score map; the tree state may leaf one block twice, in which
    /// case the duplicate's two scores are reported instead of silently dropped.
    fn score_map(scores: &[(Hash, SignedWork)]) -> (BTreeMap<u64, SignedWork>, Vec<String>) {
        let mut map: BTreeMap<u64, SignedWork> = BTreeMap::new();
        let mut conflicts = Vec::new();
        for &(hash, score) in scores {
            match map.entry(id(&hash)) {
                std::collections::btree_map::Entry::Vacant(v) => {
                    v.insert(score);
                }
                std::collections::btree_map::Entry::Occupied(o) if *o.get() != score => {
                    conflicts.push(format!("leaf {} carries both {} and {}", id(&hash), o.get(), score));
                }
                std::collections::btree_map::Entry::Occupied(_) => {}
            }
        }
        (map, conflicts)
    }

    /// The pinned three-way comparison every diamond fixture asserts: the state
    /// the vote answered from carries exactly the baseline's raw scores, the same
    /// root minimum and the same decision. The panic message is the fixture's
    /// evidence, so it prints both score maps in full.
    fn assert_vote_matches_baseline(pair: &VotePair, name: &str) {
        let (tree_map, tree_conflicts) = score_map(&pair.tree_scores);
        let (baseline_map, _) = score_map(&pair.baseline_scores);
        assert_eq!(
            tree_map,
            baseline_map,
            "{name}: leaf score disagreement\n  tree leaves {:?}\n  baseline scores {:?}\n  tree duplicate leaves: {}",
            pair.tree_scores.iter().map(|(x, s)| (id(x), s)).collect::<Vec<_>>(),
            pair.baseline_scores.iter().map(|(x, s)| (id(x), s)).collect::<Vec<_>>(),
            tree_conflicts.join("; ")
        );
        assert_eq!(
            pair.tree.root_minimum, pair.baseline.root_minimum,
            "{name}: root minimum disagreement (tree {}, baseline {})",
            pair.tree.root_minimum, pair.baseline.root_minimum
        );
        assert_eq!(
            pair.tree.accepted, pair.baseline.accepted,
            "{name}: decision disagreement (tree {}, baseline {})",
            pair.tree.accepted, pair.baseline.accepted
        );
    }

    /// One vote over `subgroup` among `tips` in the zone rooted at `root`, with
    /// the zone filled first, as the executor evaluates one rank width.
    fn vote_once(zone: &Zone, k: u16, root: u64, subgroup: &[u64], tips: &[u64]) -> VotePair {
        let mgr = zone.manager(k, root);
        let tip_hashes: Vec<Hash> = tips.iter().copied().map(h).collect();
        mgr.fill_zone_data(&tip_hashes);
        vote_pair(zone, &mgr, k, root, subgroup, tips)
    }

    /// The virtual coloring the executor would draw for `subgroup` among `tips`.
    fn virtual_coloring(zone: &Zone, k: u16, root: u64, subgroup: &[u64], tips: &[u64]) -> ColoringData {
        let mgr = zone.manager(k, root);
        let tip_hashes: Vec<Hash> = tips.iter().copied().map(h).collect();
        let nca = zone.reach.get_next_chain_ancestor(h(subgroup[0]), h(root));
        mgr.find_selected_anchor(&tip_hashes, k, Some(nca), None)
    }

    /// A from-scratch rebuild of one vote's state: the selected parent's committed
    /// state with the whole current run applied, unpublished. The resume-validity
    /// fixtures compare the vote's answered state against this.
    fn from_scratch_scores(zone: &Zone, k: u16, root: u64, subgroup: &[u64], virtual_cd: &ColoringData) -> Vec<(Hash, SignedWork)> {
        let work = |hash: Hash| SignedWork::from(calc_work(zone.headers.get_bits(hash).unwrap()));
        let events: Vec<Arrival<Hash, SignedWork>> = {
            let mut events: Vec<Arrival<Hash, SignedWork>> = merged_blues(virtual_cd, &work).collect();
            events.extend(foreign_reds(
                virtual_cd,
                ForeignRedsSide { side_block: h(subgroup[0]), conflict_genesis: h(root) },
                &zone.reach,
                &work,
            ));
            events
        };
        let committed = zone
            .tree_store
            .resolve_anchor(&ConflictZoneColoringKey::new(h(root), virtual_cd.selected_anchor, k, false))
            .unwrap()
            .expect("the selected parent carries a committed state");
        let publishes_at = zone.tree_store.allocate().unwrap();
        let reach = zone.reach.clone();
        let mut builder = TreeBuilder::begin(
            zone.tree_store.as_ref(),
            k,
            OpenTree { extends: Some(committed), publishes_at },
            |probe: AncestryProbe<'_, Hash>| reach.is_dag_ancestor_of(*probe.leaf, *probe.block),
        );
        builder.apply_delta(events.iter().copied(), SignedWork::zero());
        builder.scores().into_iter().map(|leaf| (leaf.value, leaf.score)).collect()
    }

    /// One block of a synthetic zone: id, parents, chain parent (0 for the
    /// pre-zone genesis) and header bits. Ids are numbered in topological order.
    type SynSpec = Vec<(u64, Vec<u64>, u64, u32)>;
    /// Hand-made coloring data of one chain block: the block, its selected
    /// anchor, its blue set (anchor first) and its red set.
    type SynCd = (u64, u64, Vec<u64>, Vec<u64>);

    /// A synthetic diamond zone: the DAG and headers, the hand-made colorings of
    /// the chain blocks, and the committed UMC states those colorings build, all
    /// over the fixtures' own stores. The chain is the selected-anchor chain of
    /// the colorings, exactly the walk the baseline runs and the states extend.
    struct SyntheticZone {
        headers: Arc<MemoryHeaderStore>,
        reach: MTReachabilityService<MemoryReachabilityStore>,
        reader: MemoryColoringReader,
        tree_store: Arc<UmcTreeStores<Hash, SignedWork>>,
        _db: DbLifetime,
    }

    impl SyntheticZone {
        /// Build the zone's DAG, register the chain blocks' committed states and
        /// publish each chain block's state over its selected anchor's, applying
        /// exactly the arrivals a committed coloring applies.
        fn new(k: u16, root: u64, spec: &SynSpec, cds: &[SynCd]) -> Self {
            let (db, tree_store, _coloring, _arc_db) = test_facade_with_coloring();
            let mut reachability = MemoryReachabilityStore::new();
            let mut relations = MemoryRelationsStore::new();
            DagBuilder::new(&mut reachability, &mut relations).init();
            let headers = Arc::new(MemoryHeaderStore::new());
            for &(i, ref parents, sp, bits) in spec {
                let hashes: Vec<Hash> = parents.iter().copied().map(h).collect();
                DagBuilder::new(&mut reachability, &mut relations)
                    .add_block_with_selected_parent(DagBlock::new(h(i), hashes.clone()), if sp == 0 { ORIGIN } else { h(sp) });
                let mut header = Header::from_precomputed_hash(h(i), hashes);
                header.bits = bits;
                headers.insert(Arc::new(header));
            }
            let reach = MTReachabilityService::new(Arc::new(RwLock::new(reachability)));
            let mut reader = MemoryColoringReader::default();
            for &(block, anchor, ref blues, ref reds) in cds {
                let blue_work: u64 = blues.iter().copied().map(|b| calc_work(headers.get_bits(h(b)).unwrap()).as_u64()).sum();
                reader.add(
                    h(block),
                    make_cd(h(anchor), blues.iter().copied().map(h).collect(), reds.iter().copied().map(h).collect(), blue_work),
                );
            }
            let zone = Self { headers, reach, reader, tree_store, _db: db };
            zone.publish_chain_states(k, root, cds);
            zone
        }

        /// The chain of a zone's colorings, bottom-up: the root first, then every
        /// block whose selected anchor is already in the chain.
        fn chain_order(cds: &[SynCd], root: u64) -> Vec<u64> {
            let mut order = vec![root];
            loop {
                let mut grew = false;
                for &(block, anchor, _, _) in cds {
                    if order.contains(&anchor) && !order.contains(&block) {
                        order.push(block);
                        grew = true;
                    }
                }
                if !grew {
                    return order;
                }
            }
        }

        /// Publish every chain block's committed state, extending its selected
        /// anchor's state by its own coloring's arrivals, bottom-up.
        fn publish_chain_states(&self, k: u16, root: u64, cds: &[SynCd]) {
            let work = |hash: Hash| SignedWork::from(calc_work(self.headers.get_bits(hash).unwrap()));
            let mut state_ids: BTreeMap<u64, u64> = BTreeMap::new();
            for block in Self::chain_order(cds, root) {
                let anchor = if block == root { None } else { Some(id(&self.reader.get_coloring_data(h(block)).selected_anchor)) };
                let extends = anchor.and_then(|a| state_ids.get(&a).copied());
                let publishes_at =
                    self.tree_store.register_version(ConflictZoneColoringKey::new(h(root), h(block), k, false)).unwrap();
                let mut builder = TreeBuilder::begin(self.tree_store.as_ref(), k, OpenTree { extends, publishes_at }, self.probe());
                if block == root {
                    builder.apply(Arrival { block: h(block), blue: true, work: work(h(block)) });
                    builder.publish().unwrap();
                    state_ids.insert(block, publishes_at);
                    continue;
                }
                let cd = self.reader.get_coloring_data(h(block));
                let mut events: Vec<Arrival<Hash, SignedWork>> = merged_blues(&cd, &work).collect();
                events.push(Arrival { block: h(block), blue: true, work: work(h(block)) });
                events.extend(foreign_reds(
                    &cd,
                    ForeignRedsSide { side_block: h(block), conflict_genesis: h(root) },
                    &self.reach,
                    &work,
                ));
                for arrival in events {
                    builder.apply(arrival);
                }
                builder.publish().unwrap();
                state_ids.insert(block, publishes_at);
            }
        }

        /// DAG ancestry through the zone's reachability.
        fn probe(&self) -> impl Fn(AncestryProbe<'_, Hash>) -> bool + '_ {
            |probe: AncestryProbe<'_, Hash>| self.reach.is_dag_ancestor_of(*probe.leaf, *probe.block)
        }

        /// Both voters' answer over one hand-made virtual endpoint, with the leaf
        /// scores of the state the tree vote answered from.
        fn vote(&self, k: u16, root: u64, subgroup: &[u64], virtual_cd: &ColoringData) -> VotePair {
            let subgroup_hashes: Vec<Hash> = subgroup.iter().copied().map(h).collect();
            let ctx = UmcVotingContext {
                conflict_genesis: h(root),
                subgroup: &subgroup_hashes,
                virtual_cd,
                k,
                coloring_reader: &self.reader,
            };
            let deficit = umc_deficit_work(k, h(root), &self.headers);
            let tree = TreeUmcVoter::new(self.headers.clone(), self.reach.clone(), self.tree_store.clone(), deficit);
            let baseline = BaselineUmcVoter::new(self.headers.clone(), self.reach.clone());
            let tree_result = tree.vote(&ctx);
            let baseline_result = baseline.vote(&ctx);
            let answered_state = tree_result.answered_state.expect("the tree vote names the state it answered from");
            let tree_scores =
                self.tree_store.scores(k, answered_state).unwrap().into_iter().map(|leaf| (leaf.value, leaf.score)).collect();
            let baseline_scores = baseline.raw_scores(&ctx);
            VotePair { tree: tree_result, baseline: baseline_result, tree_scores, baseline_scores }
        }
    }

    // The four diamond fixtures share one zone skeleton: a conflict genesis CG
    // with a deep chain block D above it, a recordless escape branch u beside the
    // zone, and packet candidates hanging off D through u. Every chain block's
    // coloring is hand-made, pinning exactly the classification diamond coloring
    // produces per point of view, and the committed states are published from
    // those colorings the way a node publishes them.
    //
    // 1 genesis - 2 CG -- 4 D -- 6 T1 -- 8 T2   the chain the walk follows
    // 1 genesis - 3 u                          the recordless escape branch
    // off D via u: the packet candidates
    fn diamond_zone(k: u16, spec: &SynSpec, cds: &[SynCd]) -> SyntheticZone {
        SyntheticZone::new(k, 2, spec, cds)
    }

    fn diamond_spec() -> SynSpec {
        vec![
            (1, vec![], 0, LOW),
            (2, vec![1], 1, LOW),
            (3, vec![1], 1, LOW),
            (4, vec![2], 2, LOW),
            (5, vec![4, 3], 3, LOW),
            (6, vec![4, 5], 4, LOW),
            (7, vec![4, 3], 3, LOW),
            (8, vec![6, 7], 6, LOW),
        ]
    }

    // A chain block and the virtual endpoint draw diamond packets over the same
    // candidate set with different winners. The virtual's first draw over the
    // tips picks P2; the next draw, over the same candidates after they settled,
    // picks nobody, so the vote answers from the committed state. The side's
    // published entry still holds the first draw, and the comparison reads that
    // stale state against the current view: the entry's leaf set carries the
    // first winner P2 while the baseline's blue set never heard of it.
    #[test]
    fn diamond_packet_competition_between_a_chain_block_and_the_virtual() {
        let spec = diamond_spec();
        let cds: Vec<SynCd> = vec![(4, 2, vec![2], vec![]), (6, 4, vec![4, 5], vec![])];
        let zone = diamond_zone(0, &spec, &cds);
        let root = 2;
        let first_cd = make_cd(h(6), vec![h(6), h(7)], vec![], 0);
        let first = zone.vote(0, root, &[6], &first_cd);
        assert_vote_matches_baseline(&first, "packet competition, first draw");

        // The second draw over the same candidates holds no packet: the vote
        // answers from the committed state and publishes nothing.
        let second_cd = make_cd(h(6), vec![h(6)], vec![], 0);
        let second = zone.vote(0, root, &[6], &second_cd);
        let (tree_map, _) = score_map(&second.tree_scores);
        assert_eq!(
            tree_map.get(&7).copied(),
            None,
            "the first draw's winner P2 is gone from the current view: tree {:?} baseline {:?}",
            second.tree_scores.iter().map(|(x, s)| (id(x), s)).collect::<Vec<_>>(),
            second.baseline_scores.iter().map(|(x, s)| (id(x), s)).collect::<Vec<_>>()
        );
        assert_vote_matches_baseline(&second, "packet competition, second draw");
    }

    // Two packet winners of successive chain colorings that are DAG-incomparable:
    // the k = 0 empty-window case. T1's coloring picks P1 blue; T2's coloring
    // picks T2's own incomparable sibling P2, and P2's work lands on every leaf
    // including P1's. The window that would re-debit P1's leaf holds 2k-1 = 0
    // leaves at k = 0, so the earlier winner's leaf carries the later winner's
    // +w while the baseline, whose rule is the strict future, never gives it.
    #[test]
    fn diamond_incomparable_winners_at_k0() {
        let spec = diamond_spec();
        let cds: Vec<SynCd> = vec![(4, 2, vec![2], vec![]), (6, 4, vec![4, 5], vec![]), (8, 6, vec![6, 7], vec![])];
        let zone = diamond_zone(0, &spec, &cds);
        let virtual_cd = make_cd(h(8), vec![h(8)], vec![], 0);
        let pair = zone.vote(0, 2, &[8], &virtual_cd);
        let (tree_map, _) = score_map(&pair.tree_scores);
        let (baseline_map, _) = score_map(&pair.baseline_scores);
        let stale = tree_map[&5] - baseline_map[&5];
        assert_eq!(
            stale,
            SignedWork::zero(),
            "the earlier winner P1's leaf carries +w from the later one: tree {:?} baseline {:?}",
            pair.tree_scores.iter().map(|(x, s)| (id(x), s)).collect::<Vec<_>>(),
            pair.baseline_scores.iter().map(|(x, s)| (id(x), s)).collect::<Vec<_>>()
        );
        assert_vote_matches_baseline(&pair, "incomparable winners at k=0");
    }

    // One block winning two chain colorings' packets: P1 wins T1's packet and
    // T2's packet too, so its blue event fires twice in the accumulated chain.
    // Its own leaf must stay free of its own work while its ancestors take +w per
    // occurrence: the baseline's duplicate blues entries carry identical scores,
    // so the map form of the comparison stays lossless.
    #[test]
    fn diamond_duplicate_winner_two_chain_colorings() {
        let spec = diamond_spec();
        let cds: Vec<SynCd> = vec![(4, 2, vec![2], vec![]), (6, 4, vec![4, 5], vec![]), (8, 6, vec![6, 5], vec![])];
        let zone = diamond_zone(0, &spec, &cds);
        let virtual_cd = make_cd(h(8), vec![h(8)], vec![], 0);
        let pair = zone.vote(0, 2, &[8], &virtual_cd);
        let (tree_map, tree_conflicts) = score_map(&pair.tree_scores);
        let (baseline_map, _) = score_map(&pair.baseline_scores);
        let own = tree_map[&5] - baseline_map[&5];
        assert_eq!(
            own,
            SignedWork::zero(),
            "the duplicate winner P1's own leaf carries its own work: tree {:?} baseline {:?} conflicts {}",
            pair.tree_scores.iter().map(|(x, s)| (id(x), s)).collect::<Vec<_>>(),
            pair.baseline_scores.iter().map(|(x, s)| (id(x), s)).collect::<Vec<_>>(),
            tree_conflicts.join("; ")
        );
        assert_vote_matches_baseline(&pair, "duplicate winner");
    }

    // A block blue in one chain coloring and red in a later one: P1 wins T1's
    // packet, then loses T2's packet to P2 and arrives as a foreign red in T2's
    // coloring. Its own red must never hit its own leaf, and its ancestors must
    // net zero from the pair of events.
    #[test]
    fn diamond_blue_then_red_double_classification() {
        let spec: SynSpec = vec![
            (1, vec![], 0, LOW),
            (2, vec![1], 1, LOW),
            (3, vec![1], 1, LOW),
            (4, vec![2], 2, LOW),
            (5, vec![4, 3], 3, LOW),
            (6, vec![4, 5], 4, LOW),
            (7, vec![5, 3], 3, LOW),
            (8, vec![6, 7], 6, LOW),
        ];
        let cds: Vec<SynCd> = vec![(4, 2, vec![2], vec![]), (6, 4, vec![4, 5], vec![]), (8, 6, vec![6, 7], vec![5])];
        let zone = diamond_zone(0, &spec, &cds);
        let virtual_cd = make_cd(h(8), vec![h(8)], vec![], 0);
        let pair = zone.vote(0, 2, &[8], &virtual_cd);
        let (tree_map, _) = score_map(&pair.tree_scores);
        let (baseline_map, _) = score_map(&pair.baseline_scores);
        let own = tree_map[&5] - baseline_map[&5];
        assert_eq!(
            own,
            SignedWork::zero(),
            "P1's own red hits its own leaf: tree {:?} baseline {:?}",
            pair.tree_scores.iter().map(|(x, s)| (id(x), s)).collect::<Vec<_>>(),
            pair.baseline_scores.iter().map(|(x, s)| (id(x), s)).collect::<Vec<_>>()
        );
        assert_vote_matches_baseline(&pair, "blue-then-red double classification");
    }

    // The fifth fixture, the virtual view's identity: two votes over the same
    // colored arrival multiset in different internal orders resolve the same
    // content key, so one registration id answers both, the second order from
    // the state the first published, and both agree with the baseline.
    //
    // The virtual endpoint anchored at T1 draws both packet candidates blue;
    // the two votes differ only in the mergeset's internal order.
    #[test]
    fn diamond_same_multiset_in_two_orders_answers_through_one_registration() {
        let spec = diamond_spec();
        let cds: Vec<SynCd> = vec![(4, 2, vec![2], vec![]), (6, 4, vec![4, 5], vec![])];
        let zone = diamond_zone(0, &spec, &cds);
        let root = 2;
        let first_cd = make_cd(h(6), vec![h(6), h(5), h(7)], vec![], 0);
        let second_cd = make_cd(h(6), vec![h(6), h(7), h(5)], vec![], 0);
        let first = zone.vote(0, root, &[6], &first_cd);
        let second = zone.vote(0, root, &[6], &second_cd);

        // One registration id: both orders resolve the same content key, and the id it names is the state the first order published and the second answered from.
        let voter = TreeUmcVoter::new(
            zone.headers.clone(),
            zone.reach.clone(),
            zone.tree_store.clone(),
            umc_deficit_work(0, h(root), &zone.headers),
        );
        let work = |hash: Hash| SignedWork::from(calc_work(zone.headers.get_bits(hash).unwrap()));
        let events_of = |cd: &ColoringData| -> Vec<Arrival<Hash, SignedWork>> {
            let mut events: Vec<Arrival<Hash, SignedWork>> = merged_blues(cd, &work).collect();
            events.extend(foreign_reds(cd, ForeignRedsSide { side_block: h(6), conflict_genesis: h(root) }, &zone.reach, &work));
            events
        };
        let key_of = |cd: &ColoringData| {
            let subgroup = [h(6)];
            let ctx = UmcVotingContext {
                conflict_genesis: h(root),
                subgroup: &subgroup,
                virtual_cd: cd,
                k: 0,
                coloring_reader: &zone.reader,
            };
            voter.content_key(&ctx, &events_of(cd))
        };
        let answered = first.tree.answered_state.expect("the first vote names the state it answered from");
        assert_eq!(
            zone.tree_store.resolve_anchor(&key_of(&first_cd)).unwrap(),
            Some(answered),
            "the first order's key names the published state"
        );
        assert_eq!(
            zone.tree_store.resolve_anchor(&key_of(&second_cd)).unwrap(),
            Some(answered),
            "the second order resolves the same registration id"
        );
        assert_eq!(second.tree.answered_state, Some(answered), "the second order answers from the first order's state");
        assert_eq!(second.tree.root_minimum, first.tree.root_minimum, "both orders answer identically");
        assert_eq!(second.tree.accepted, first.tree.accepted, "both orders decide identically");

        assert_vote_matches_baseline(&first, "same multiset, first order");
        assert_vote_matches_baseline(&second, "same multiset, second order");
    }

    // Speculative resume, extension valid: two consecutive votes for one side with
    // the same selected parent, the second over a grown mergeset with stable
    // colors. The extension must equal a from-scratch rebuild over the committed
    // state with the whole current run.
    //
    // 1 genesis - 2 CG -+-- 4 S -- Z1(6) -- Z2(8)   side N: S's chain, then two
    //                   |                                recordless candidates
    //                   +-- 7 Y1                             side Y tip
    //
    // The first vote runs over [Z1, Y1], the second, after Z2 arrives, over the
    // grown view; both anchor at S and the second extends the first.
    #[test]
    fn speculative_extension_valid_equals_a_from_scratch_rebuild() {
        let zone = Zone::new();
        zone.add_block(1, &[], 0, LOW, 0);
        zone.add_block(2, &[1], 1, LOW, 0);
        zone.add_block(3, &[1], 1, LOW, 0);
        zone.add_block(4, &[2], 2, LOW, 0);
        zone.add_block(5, &[4, 3], 3, LOW, 5);
        zone.add_block(6, &[4, 5], 4, LOW, 0);
        zone.add_block(7, &[2], 2, LOW, 0);
        let root = zone.lcca(&[6, 7]);
        let first = vote_once(&zone, 1, root, &[6], &[6, 7]);
        assert_vote_matches_baseline(&first, "extension valid, first view");

        // Z2 arrives on the same branch and the next block merges both candidates.
        zone.add_block(8, &[4, 3], 3, LOW, 8);
        zone.add_block(9, &[6, 8], 6, LOW, 0);
        let second = vote_once(&zone, 1, root, &[9], &[9, 7]);
        let virtual_cd = virtual_coloring(&zone, 1, root, &[9], &[9, 7]);
        let scratch = from_scratch_scores(&zone, 1, root, &[9], &virtual_cd);
        let (scratch_map, _) = score_map(&scratch);
        let (answered_map, _) = score_map(&second.tree_scores);
        assert_eq!(
            scratch_map, answered_map,
            "the extension must equal a from-scratch rebuild\n  answered {:?}\n  scratch {:?}",
            answered_map, scratch_map
        );
        assert_vote_matches_baseline(&second, "extension valid, second view");
    }

    // Speculative resume, reclassification: a packet winner changes color between
    // two votes. The vote must rebuild on the committed state and still equal a
    // from-scratch rebuild.
    //
    // 1 genesis - 2 CG -+-- 4 S -- W(6) -- M(9)   side N chain
    //                   |    \-- W(5) via u(3), then H(8) heavy via u(3)
    //                   +-- 7 Y1                        side Y tip
    //
    // The first vote's packet holds W; the heavy H arrives, wins the second vote's
    // packet and W turns red in the second view, forcing the fallback.
    #[test]
    fn speculative_reclassification_forces_a_committed_rebuild() {
        let zone = Zone::new();
        zone.add_block(1, &[], 0, LOW, 0);
        zone.add_block(2, &[1], 1, LOW, 0);
        zone.add_block(3, &[1], 1, LOW, 0);
        zone.add_block(4, &[2], 2, LOW, 0);
        zone.add_block(5, &[4, 3], 3, LOW, 5);
        zone.add_block(6, &[4, 5], 4, LOW, 0);
        zone.add_block(7, &[2], 2, LOW, 0);
        let root = zone.lcca(&[6, 7]);
        let first = vote_once(&zone, 1, root, &[6], &[6, 7]);
        assert_vote_matches_baseline(&first, "reclassification, first view");

        // The heavy H displaces W in the second vote's packet: W's color flips.
        zone.add_block(8, &[4, 3], 3, HIGH, 8);
        zone.add_block(9, &[6, 8], 6, LOW, 0);
        let second = vote_once(&zone, 1, root, &[9], &[9, 7]);
        let virtual_cd = virtual_coloring(&zone, 1, root, &[9], &[9, 7]);
        let scratch = from_scratch_scores(&zone, 1, root, &[9], &virtual_cd);
        let (scratch_map, _) = score_map(&scratch);
        let (answered_map, _) = score_map(&second.tree_scores);
        assert_eq!(
            scratch_map, answered_map,
            "the rebuild must equal a from-scratch rebuild\n  answered {:?}\n  scratch {:?}",
            answered_map, scratch_map
        );
        assert_vote_matches_baseline(&second, "reclassification, second view");
    }
}
