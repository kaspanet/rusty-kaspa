use hashbrown::hash_map::Entry::Vacant;
use std::{
    cmp::Reverse,
    collections::{BinaryHeap, HashSet},
    sync::Arc,
};

use itertools::Itertools;
use kaspa_consensus_core::{
    BlockHashMap, BlockHashSet, HashMapCustomHasher,
    blockhash::{BlockHashes, ORIGIN},
    errors::{
        block::RuleError,
        pruning::{PruningImportError, PruningImportResult},
    },
    header::Header,
    pruning::PruningPointProof,
    trusted::TrustedBlock,
};
use kaspa_core::{debug, trace};
use kaspa_database::prelude::StoreResultUnitExt;
use kaspa_hashes::Hash;
use kaspa_pow::calc_block_level;
use kaspa_utils::{binary_heap::BinaryHeapExtensions, vec::VecExtensions};
use rocksdb::WriteBatch;

use crate::{
    model::{
        services::{reachability::ReachabilityService, seq_commit_accessor::seq_commit_within_threshold},
        stores::{
            ghostdag::{GhostdagData, GhostdagStore},
            headers::HeaderStore,
            pruning::PruningProofDescriptor,
            reachability::StagingReachabilityStore,
            relations::StagingRelationsStore,
            selected_chain::SelectedChainStore,
            virtual_state::{VirtualState, VirtualStateStore},
        },
    },
    processes::{
        ghostdag::{mergeset::unordered_mergeset_without_selected_parent, ordering::SortableBlock},
        reachability::inquirer as reachability,
        relations::RelationsStoreExtensions,
    },
};

use super::{IMPORT_SCORE_LIMIT, PruningProofManager, validate_header_scores};

impl PruningProofManager {
    pub fn apply_proof(
        &self,
        proof: PruningPointProof,
        trusted_set: &[TrustedBlock],
        header_only_chain_segment: &[Arc<Header>],
    ) -> PruningImportResult<()> {
        // Following validation of a pruning proof, various consensus storages must be updated

        for trusted_block in trusted_set {
            validate_header_scores(&trusted_block.block.header)?;
            if trusted_block.ghostdag.blue_score >= IMPORT_SCORE_LIMIT {
                return Err(PruningImportError::BlueScoreTooLarge(
                    trusted_block.block.hash(),
                    trusted_block.ghostdag.blue_score,
                    IMPORT_SCORE_LIMIT,
                ));
            }
        }
        for header in header_only_chain_segment {
            validate_header_scores(header)?;
        }

        for header in
            proof.iter().flatten().chain(trusted_set.iter().map(|tb| &tb.block.header)).chain(header_only_chain_segment.iter())
        {
            self.check_header_direct_parents(header)?;
        }

        // trusted headers and the chain segment are supplied separately from the validated proof, so they need origin validation here
        for header in trusted_set.iter().map(|tb| &tb.block.header).chain(header_only_chain_segment.iter()) {
            if header.parents_by_level.raw().iter().any(|(_, parents)| parents.contains(&ORIGIN)) {
                return Err(RuleError::OriginParent.into());
            }
        }

        let pruning_point_header = proof[0].last().unwrap().clone();
        let pruning_point = pruning_point_header.hash;

        // Build the descriptor based on the new proof before modifying it
        let descriptor = PruningProofDescriptor::from_proof(&proof, pruning_point, true);

        // Create a copy of the proof, since we're going to be mutating the proof passed to us
        let proof_sets = (0..=self.max_block_level)
            .map(|level| BlockHashSet::from_iter(proof[level as usize].iter().map(|header| header.hash)))
            .collect_vec();

        let mut expanded_proof = proof;
        let mut trusted_gd_map: BlockHashMap<GhostdagData> = BlockHashMap::new();
        let mut trusted_header_map: BlockHashMap<Arc<Header>> = BlockHashMap::new();

        // This loop expands the proof with the headers of the trusted set
        // and creates a hash to ghostdag data map of the trusted set
        for tb in trusted_set.iter() {
            trusted_gd_map.insert(tb.block.hash(), tb.ghostdag.clone().into());
            trusted_header_map.insert(tb.block.hash(), tb.block.header.clone());
            let tb_block_level = calc_block_level(&tb.block.header, self.max_block_level);

            (0..=tb_block_level).for_each(|current_proof_level| {
                // If this block was in the original proof, ignore it
                if proof_sets[current_proof_level as usize].contains(&tb.block.hash()) {
                    return;
                }
                // otherwise, add this block to the proof data
                expanded_proof[current_proof_level as usize].push(tb.block.header.clone());
            });
        }
        for header in header_only_chain_segment.iter() {
            if let Vacant(entry) = trusted_header_map.entry(header.hash) {
                entry.insert(header.clone());
            }
        }

        // Topologically sort every level in the proof
        expanded_proof.iter_mut().for_each(|level_proof| {
            level_proof.sort_by_key(|a| a.blue_work);
        });

        // Build selected-parent mapping for the PP chain segment
        let chain_segment_map = self.verify_and_build_chain_segment_map(
            pruning_point,
            &pruning_point_header,
            &trusted_header_map,
            header_only_chain_segment,
        )?;

        // Populate headers/reachability (using the PP chain segment mapping)
        self.populate_reachability_and_headers(&expanded_proof, header_only_chain_segment, &chain_segment_map)?;

        // Sanity check
        {
            let reachability_read = self.reachability_store.read();
            for tb in trusted_set.iter() {
                // A trusted block not in the past of the pruning point is in its anticone and thus must have a body
                if tb.block.is_header_only() && !reachability_read.is_dag_ancestor_of(tb.block.hash(), pruning_point) {
                    return Err(PruningImportError::PruningPointAnticoneMissingBody(tb.block.hash()));
                }

                // Trusted blocks are expected to be in the pruning point anti-future.
                if tb.block.hash() != pruning_point && reachability_read.is_dag_ancestor_of(pruning_point, tb.block.hash()) {
                    return Err(PruningImportError::TrustedBlockInPruningPointFuture(tb.block.hash(), pruning_point));
                }
            }
        }
        // Populate ghostdag_store and relation store for every block in the proof
        trace!("Applying level 0 from the pruning point proof");
        // We are only interested in those ancestors that belong to the pruning proof,
        // so other parents are filtered out.
        // Since the dag is topologically sorted, we can construct the ancestors
        // on the fly rather than constructing it ahead of time
        let mut ancestors: HashSet<Hash> = HashSet::new();
        ancestors.insert(ORIGIN);

        for header in expanded_proof[0].iter() {
            let parents = Arc::new(
                self.parents_manager
                    .parents_at_level(header, 0)
                    .iter()
                    .copied()
                    .filter(|parent| ancestors.contains(parent))
                    .collect_vec()
                    .push_if_empty(ORIGIN),
            );

            // Level-0 parents are bounded by `max_block_parents`, and `self.reachability_store`
            // combines edges from all levels and `header_only_chain_segment`, so validate the
            // antichain directly against reachability for both trusted and non-trusted headers.
            {
                let reachability_store = self.reachability_store.read();
                for (parent_a, parent_b) in parents.iter().copied().tuple_combinations() {
                    for (ancestor, descendant) in [(parent_a, parent_b), (parent_b, parent_a)] {
                        if reachability::is_dag_ancestor_of(&*reachability_store, ancestor, descendant)
                            .map_err(|err| PruningImportError::PruningProofReachabilityError(header.hash, 0, err.to_string()))?
                        {
                            return Err(PruningImportError::PruningProofInvalidParentsRelation(header.hash, parent_a, parent_b, 0));
                        }
                    }
                }
            }

            let gd = if let Some(gd) = trusted_gd_map.get(&header.hash) {
                gd.clone()
            } else {
                let calculated_gd = self.ghostdag_manager.ghostdag(&parents);
                // Override the ghostdag data with the real blue score and blue work
                GhostdagData {
                    blue_score: header.blue_score,
                    blue_work: header.blue_work,
                    selected_parent: calculated_gd.selected_parent,
                    mergeset_blues: calculated_gd.mergeset_blues,
                    mergeset_reds: calculated_gd.mergeset_reds,
                    blues_anticone_sizes: calculated_gd.blues_anticone_sizes,
                }
            };
            self.relations_store.write().insert(header.hash, parents.clone()).unwrap();
            self.ghostdag_store.insert(header.hash, Arc::new(gd)).unwrap();

            ancestors.insert(header.hash);
        }

        // Once applied, store the descriptor
        self.pruning_point_store.write().set_pruning_proof_descriptor(descriptor).unwrap();

        // Update virtual state based on proof derived pruning point.
        // updating of the utxoset is done separately as it requires downloading the new utxoset in its entirety.
        let virtual_parents = vec![pruning_point];
        let virtual_state = Arc::new(VirtualState {
            parents: virtual_parents.clone(),
            ghostdag_data: self.ghostdag_manager.ghostdag(&virtual_parents),
            ..VirtualState::default()
        });
        self.virtual_stores.write().state.set(virtual_state).unwrap();

        let mut batch = WriteBatch::default();
        self.body_tips_store.write().init_batch(&mut batch, &virtual_parents).unwrap();
        self.headers_selected_tip_store
            .write()
            .set_batch(&mut batch, SortableBlock { hash: pruning_point, blue_work: pruning_point_header.blue_work })
            .unwrap();
        self.selected_chain_store.write().init_with_pruning_point(&mut batch, pruning_point).unwrap();
        self.depth_store.insert_batch(&mut batch, pruning_point, ORIGIN, ORIGIN).unwrap();
        self.db.write(batch).unwrap();

        Ok(())
    }

    pub fn populate_reachability_and_headers(
        &self,
        proof: &PruningPointProof,
        header_only_chain_segment: &[Arc<Header>],
        chain_segment_map: &BlockHashMap<Hash>,
    ) -> PruningImportResult<()> {
        let capacity_estimate = self.estimate_proof_unique_size(proof);
        let mut dag = BlockHashMap::with_capacity(capacity_estimate);
        let mut up_heap = BinaryHeap::with_capacity(capacity_estimate);
        for header in proof.iter().flatten().chain(header_only_chain_segment.iter()).cloned() {
            if let Vacant(e) = dag.entry(header.hash) {
                // pow passing has already been checked during validation
                let block_level = calc_block_level(&header, self.max_block_level);
                self.headers_store.insert(header.hash, header.clone(), block_level).idempotent().unwrap();

                let mut parents = BlockHashSet::with_capacity(header.direct_parents().len() * 2);
                // We collect all available parent relations in order to maximize reachability information.
                // By taking into account parents from all levels we ensure that the induced DAG has valid
                // reachability information for each level-specific sub-DAG -- hence a single reachability
                // oracle can serve them all
                for level in 0..=self.max_block_level {
                    for parent in self.parents_manager.parents_at_level(&header, level) {
                        parents.insert(*parent);
                    }
                }

                struct DagEntry {
                    header: Arc<Header>,
                    parents: Arc<BlockHashSet>,
                }

                up_heap.push(Reverse(SortableBlock { hash: header.hash, blue_work: header.blue_work }));
                e.insert(DagEntry { header, parents: Arc::new(parents) });
            }
        }

        debug!("Estimated proof size: {}, actual size: {}", capacity_estimate, dag.len());

        for reverse_sortable_block in up_heap.into_sorted_iter() {
            // TODO: Convert to into_iter_sorted once it gets stable
            let hash = reverse_sortable_block.0.hash;
            let dag_entry = dag.get(&hash).unwrap();

            // Filter only existing parents
            let parents_in_dag = BinaryHeap::from_iter(
                dag_entry
                    .parents
                    .iter()
                    .cloned()
                    .filter(|parent| dag.contains_key(parent))
                    .map(|parent| SortableBlock { hash: parent, blue_work: dag.get(&parent).unwrap().header.blue_work }),
            );

            let reachability_read = self.reachability_store.upgradable_read();

            // Find the maximal parent antichain from the possibly redundant set of existing parents
            let mut reachability_parents: Vec<SortableBlock> = Vec::new();
            for parent in parents_in_dag.into_sorted_iter() {
                // Reject a if entry parents have greater blue work than this entry
                if parent.blue_work >= dag_entry.header.blue_work {
                    return Err(PruningImportError::PruningProofNonTopologicalParent(hash, parent.hash));
                }

                if reachability_read.is_dag_ancestor_of_any(parent.hash, &mut reachability_parents.iter().map(|parent| parent.hash)) {
                    continue;
                }

                reachability_parents.push(parent);
            }
            let reachability_parents_hashes =
                BlockHashes::new(reachability_parents.iter().map(|parent| parent.hash).collect_vec().push_if_empty(ORIGIN));

            // Prefer the specified chain segment parent when provided; otherwise infer as usual.
            let selected_parent = match chain_segment_map.get(&hash).copied() {
                Some(specified_parent) if reachability_parents_hashes.contains(&specified_parent) => specified_parent,
                Some(specified_parent) => {
                    return Err(PruningImportError::TrustedBlockSelectedParentMissing(hash, specified_parent));
                }
                None => reachability_parents.iter().max().map(|parent| parent.hash).unwrap_or(ORIGIN),
            };

            // Prepare batch
            let mut batch = WriteBatch::default();
            let mut reachability_relations_write = self.reachability_relations_store.write();
            let mut staging_reachability = StagingReachabilityStore::new(reachability_read);
            let mut staging_reachability_relations = StagingRelationsStore::new(&mut reachability_relations_write);

            // Stage
            staging_reachability_relations.insert(hash, reachability_parents_hashes.clone()).unwrap();
            let mergeset = unordered_mergeset_without_selected_parent(
                &staging_reachability_relations,
                &staging_reachability,
                selected_parent,
                &reachability_parents_hashes,
            );
            reachability::add_block(&mut staging_reachability, hash, selected_parent, &mut mergeset.iter().copied()).unwrap();

            // Commit
            let reachability_write = staging_reachability.commit(&mut batch).unwrap();
            staging_reachability_relations.commit(&mut batch).unwrap();

            // Write
            self.db.write(batch).unwrap();

            // Drop
            drop(reachability_write);
            drop(reachability_relations_write);
        }

        Ok(())
    }

    /// Verify and build a map from pruning-point chain blocks to their selected parent for reachability seeding.
    ///
    /// The map is populated only within the seqcommit threshold range; it relies on the
    /// chain-qualification rule (first direct parent is the selected parent).
    fn verify_and_build_chain_segment_map(
        &self,
        pruning_point: Hash,
        pruning_point_header: &Arc<Header>,
        trusted_header_map: &BlockHashMap<Arc<Header>>,
        header_only_chain_segment: &[Arc<Header>],
    ) -> PruningImportResult<BlockHashMap<Hash>> {
        let mut chain_segment_map: BlockHashMap<Hash> = BlockHashMap::new();
        let mut expected_chain_segment_hashes = BlockHashSet::new();

        // Pruning point txs are validated with the pruning point selected parent as seqcommit context.
        // The selected-parent context carries the full threshold range needed for both
        // seqcommit access and the inactivity shortcut anchor.
        let sp = pruning_point_header.direct_parents().first().copied().unwrap_or(pruning_point); // In case of genesis, we fall back to genesis itself
        let context_blue_score =
            trusted_header_map.get(&sp).ok_or(PruningImportError::MissingPruningPointChainSegment(sp))?.blue_score;

        let threshold = self.finality_depth;
        let mut current = pruning_point;
        loop {
            expected_chain_segment_hashes.insert(current);
            let current_header =
                trusted_header_map.get(&current).ok_or(PruningImportError::MissingPruningPointChainSegment(current))?;

            // pp.sp.bs context: a block failing the check satisfies `current.bs + F <= pp.sp.bs`,
            // and chain qualification gives pp.sp.bs = pp.bs - 1, so `current.bs <= pp.bs - F - 1`.
            // `pp.inactivity_shortcut` is defined as the highest chain block with that property
            // (see `compute_inactivity_shortcut_block`), so its bs is at least the break block's bs
            // and is reached by the iteration before (or at) the break.
            if !seq_commit_within_threshold(context_blue_score, current_header.blue_score, threshold) {
                break;
            }

            // Walk the selected-parent chain until we cross the threshold or hit genesis.
            // Relies on the chain-qualification rule: the first direct parent is the selected parent.
            match current_header.direct_parents().first().copied() {
                Some(selected_parent) => {
                    chain_segment_map.insert(current, selected_parent);
                    current = selected_parent;
                }
                None if current == self.genesis_hash => {
                    break;
                }
                None => {
                    return Err(PruningImportError::MissingPruningPointChainSegment(current));
                }
            }
        }

        for header in header_only_chain_segment {
            if !expected_chain_segment_hashes.contains(&header.hash) {
                return Err(PruningImportError::UnexpectedPruningPointChainSegmentBlock(header.hash));
            }
        }

        Ok(chain_segment_map)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::consensus::test_consensus::TestConsensus;
    use kaspa_consensus_core::{
        api::ConsensusApi,
        block::Block,
        config::{ConfigBuilder, params::DEVNET_PARAMS},
        trusted::ExternalGhostdagData,
    };

    fn make_header(genesis: &Header, parents_by_level: Vec<Vec<Hash>>, blue_score: u64, blue_work: u64, nonce: u64) -> Arc<Header> {
        let mut header = genesis.clone();
        header.parents_by_level = parents_by_level.try_into().unwrap();
        header.blue_score = blue_score;
        header.blue_work = blue_work.into();
        header.nonce = nonce;
        header.finalize();
        Arc::new(header)
    }

    #[test]
    fn apply_proof_rejects_cross_level_and_duplicate_parents_for_non_trusted_headers() {
        let config = ConfigBuilder::new(DEVNET_PARAMS).skip_proof_of_work().skip_adding_genesis().build();
        let genesis = Arc::new(Header::from(&config.params.genesis));
        let a = make_header(&genesis, vec![vec![genesis.hash]], 1, 1, 1);
        let p = make_header(&genesis, vec![vec![genesis.hash]], 1, 1, 2);
        // `b` only reaches `a` via level 1; at level 0 its parent is `p`.
        let b = make_header(&genesis, vec![vec![p.hash], vec![a.hash]], 2, 2, 3);
        let s = make_header(&genesis, vec![vec![genesis.hash]], 1, 10, 4);
        let pp = make_header(&genesis, vec![vec![s.hash]], 2, 12, 6);

        let trusted_pp = TrustedBlock::new(
            Block::from_header_arc(pp.clone()),
            ExternalGhostdagData {
                blue_score: pp.blue_score,
                blue_work: pp.blue_work,
                selected_parent: ORIGIN,
                mergeset_blues: vec![],
                mergeset_reds: vec![],
                blues_anticone_sizes: Default::default(),
            },
        );
        let chain_segment = vec![s.clone(), genesis.clone()];
        let build_proof = |h: Arc<Header>| {
            let mut proof = vec![vec![genesis.clone()]; config.params.max_block_level as usize + 1];
            proof[0] = vec![genesis.clone(), a.clone(), p.clone(), b.clone(), s.clone(), h, pp.clone()];
            proof
        };

        // Non-trusted header `h` declares [s, b, a]: `a` is an ancestor of `b` in reachability_store
        // (via level 1) even though no level-0 path from `b` to `a` exists in relations_store.
        let h_related = make_header(&genesis, vec![vec![s.hash, b.hash, a.hash]], 3, 11, 5);
        let consensus = TestConsensus::new(&config);
        assert!(matches!(
            consensus.apply_pruning_proof(build_proof(h_related.clone()), std::slice::from_ref(&trusted_pp), &chain_segment),
            Err(PruningImportError::PruningProofInvalidParentsRelation(hash, p1, p2, 0))
                if hash == h_related.hash && p1 == b.hash && p2 == a.hash
        ));

        // Duplicate level-0 parents on a non-trusted header are also rejected.
        let h_duplicate = make_header(&genesis, vec![vec![s.hash, s.hash]], 3, 11, 7);
        let consensus = TestConsensus::new(&config);
        assert!(matches!(
            consensus.apply_pruning_proof(build_proof(h_duplicate.clone()), std::slice::from_ref(&trusted_pp), &chain_segment),
            Err(PruningImportError::PruningProofInvalidParentsRelation(hash, p1, p2, 0))
                if hash == h_duplicate.hash && p1 == s.hash && p2 == s.hash
        ));

        // Replacing [s, b, a] with the valid antichain [s, b] succeeds.
        let h_valid = make_header(&genesis, vec![vec![s.hash, b.hash]], 3, 11, 8);
        let consensus = TestConsensus::new(&config);
        consensus.apply_pruning_proof(build_proof(h_valid), std::slice::from_ref(&trusted_pp), &chain_segment).unwrap();
    }
}
