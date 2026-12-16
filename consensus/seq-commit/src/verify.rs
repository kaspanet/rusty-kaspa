//! IBD SMT verification: metadata check, and single-lane proofs ([`verify_lane_proof`]).
//!
//! Proof verification with branch caching uses [`SmtProof::compute_root_with_visitor`]
//! from `kaspa-smt` with `&mut ProofBranchCache` as the visitor.

use crate::hashing::{activity_root_hash, seq_state_root, smt_leaf_hash};
use crate::types::{SeqState, SmtLeafInput};
use kaspa_hashes::{Hash, HasherBase, SeqCommitActiveNode, SeqCommitMerkleBranch};
use kaspa_smt::proof::OwnedSmtProof;

/// Metadata sent before lane entries, verified against the pruning point header.
#[derive(Clone, Copy, Debug)]
pub struct SmtMetadata<'a> {
    pub lanes_root: &'a Hash,
    pub payload_and_ctx_digest: &'a Hash,
    pub parent_seq_commit: &'a Hash,
}

/// Error during SMT import verification.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum SmtVerifyError {
    #[error("seq_commit mismatch: expected {expected}, computed {computed}")]
    SeqCommitMismatch { expected: Hash, computed: Hash },

    #[error("parent_seq_commit mismatch: expected {expected}, got {got}")]
    ParentSeqCommitMismatch { expected: Hash, got: Hash },

    #[error("proof verification failed for lane at index {index}")]
    ProofFailed { index: usize },

    #[error("tree root mismatch: expected {expected}, computed {computed}")]
    RootMismatch { expected: Hash, computed: Hash },

    #[error("proof error: {0}")]
    ProofError(#[from] kaspa_smt::proof::SmtProofError),
}

/// Verify that the metadata is consistent with the header's `accepted_id_merkle_root` (= seq_commit).
pub fn verify_smt_metadata(
    metadata: &SmtMetadata<'_>,
    inactivity_shortcut: Hash,
    expected_seq_commit: Hash,
    expected_parent_seq_commit: Hash,
) -> Result<(), SmtVerifyError> {
    if *metadata.parent_seq_commit != expected_parent_seq_commit {
        return Err(SmtVerifyError::ParentSeqCommitMismatch {
            expected: expected_parent_seq_commit,
            got: *metadata.parent_seq_commit,
        });
    }

    let activity_root = activity_root_hash(&inactivity_shortcut, metadata.lanes_root);
    let state_root =
        seq_state_root(&SeqState { activity_root: &activity_root, payload_and_ctx_digest: metadata.payload_and_ctx_digest });
    let computed = {
        let mut h = SeqCommitMerkleBranch::new();
        h.update(metadata.parent_seq_commit).update(state_root);
        h.finalize()
    };
    if computed != expected_seq_commit {
        return Err(SmtVerifyError::SeqCommitMismatch { expected: expected_seq_commit, computed });
    }
    Ok(())
}

/// A single lane's proof against a block's `seq_commit` (KIP-21), as served by `GetSeqCommitLaneProof`.
#[derive(Clone, Copy, Debug)]
pub struct SmtLaneProof<'a> {
    /// The SMT proof in wire format (see `kaspa_smt::proof::OwnedSmtProof`).
    pub proof: &'a [u8],
    pub lane_key: &'a Hash,
    /// Entry the proof is claimed to prove, `None` for a non-inclusion proof.
    pub lane: Option<SmtLeafInput<'a>>,
    pub payload_and_ctx_digest: &'a Hash,
    pub parent_seq_commit: &'a Hash,
    pub inactivity_shortcut: Hash,
}

/// Verify a lane proof against `expected_seq_commit`, the `accepted_id_merkle_root` of the queried block taken from the chain
/// the caller follows itself, never from the proof.
///
/// This checks the lane state against that commitment; it does not show that the block is on the selected chain. If
/// `expected_parent_seq_commit` (the selected parent's) is given, the proof must name it as its parent.
pub fn verify_lane_proof(
    proof: &SmtLaneProof<'_>,
    expected_seq_commit: Hash,
    expected_parent_seq_commit: Option<Hash>,
) -> Result<(), SmtVerifyError> {
    let smt_proof = OwnedSmtProof::from_bytes(proof.proof)?;
    let leaf = proof.lane.as_ref().map(smt_leaf_hash);
    let lanes_root = smt_proof.compute_root::<SeqCommitActiveNode>(proof.lane_key, leaf)?;
    verify_smt_metadata(
        &SmtMetadata {
            lanes_root: &lanes_root,
            payload_and_ctx_digest: proof.payload_and_ctx_digest,
            parent_seq_commit: proof.parent_seq_commit,
        },
        proof.inactivity_shortcut,
        expected_seq_commit,
        expected_parent_seq_commit.unwrap_or(*proof.parent_seq_commit),
    )
}

#[cfg(test)]
mod tests {
    extern crate std;

    use super::*;
    use crate::hashing::{activity_root_hash, lane_key, smt_leaf_hash};
    use crate::types::{LaneId, SmtLeafInput};
    use kaspa_hashes::{SeqCommitActiveNode, ZERO_HASH};
    use kaspa_smt::proof::ProofBranchCache;
    use kaspa_smt::tree::SparseMerkleTree;

    type Smt = SparseMerkleTree<SeqCommitActiveNode>;

    fn lid(b: u8) -> LaneId {
        let mut id = [0u8; 20];
        id[0] = b;
        id
    }

    fn tip(b: u8) -> Hash {
        let mut bytes = [0u8; 32];
        bytes[0] = b;
        Hash::from_bytes(bytes)
    }

    fn lh(_lane_id: &LaneId, lane_tip: &Hash, blue_score: u64) -> Hash {
        smt_leaf_hash(&SmtLeafInput { lane_tip, blue_score })
    }

    fn build_ref(entries: &[(LaneId, Hash, u64)]) -> (Hash, Smt) {
        let mut tree = Smt::new();
        for (id, t, bs) in entries {
            tree.insert(lane_key(id), lh(id, t, *bs));
        }
        (tree.root(), tree)
    }

    fn sample_shortcut() -> Hash {
        Hash::from_bytes([7; 32])
    }

    fn build_expected_seq_commit(lr: &Hash, pd: &Hash, ps: &Hash, shortcut: Hash) -> Hash {
        let ar = activity_root_hash(&shortcut, lr);
        let sr = seq_state_root(&SeqState { activity_root: &ar, payload_and_ctx_digest: pd });
        let mut h = SeqCommitMerkleBranch::new();
        h.update(ps).update(sr);
        h.finalize()
    }

    #[test]
    fn metadata_correct() {
        let lr = Hash::from_bytes([1; 32]);
        let pd = Hash::from_bytes([3; 32]);
        let ps = Hash::from_bytes([4; 32]);
        let shortcut = sample_shortcut();

        let sc = build_expected_seq_commit(&lr, &pd, &ps, shortcut);
        let md = SmtMetadata { lanes_root: &lr, payload_and_ctx_digest: &pd, parent_seq_commit: &ps };
        assert!(verify_smt_metadata(&md, shortcut, sc, ps).is_ok());
    }

    #[test]
    fn metadata_wrong_parent() {
        let lr = Hash::from_bytes([1; 32]);
        let pd = Hash::from_bytes([3; 32]);
        let ps = Hash::from_bytes([4; 32]);
        let md = SmtMetadata { lanes_root: &lr, payload_and_ctx_digest: &pd, parent_seq_commit: &ps };
        assert!(matches!(
            verify_smt_metadata(&md, sample_shortcut(), ZERO_HASH, Hash::from_bytes([99; 32])),
            Err(SmtVerifyError::ParentSeqCommitMismatch { .. })
        ));
    }

    #[test]
    fn metadata_wrong_commit() {
        let lr = Hash::from_bytes([1; 32]);
        let pd = Hash::from_bytes([3; 32]);
        let ps = Hash::from_bytes([4; 32]);
        let md = SmtMetadata { lanes_root: &lr, payload_and_ctx_digest: &pd, parent_seq_commit: &ps };
        assert!(matches!(
            verify_smt_metadata(&md, sample_shortcut(), Hash::from_bytes([99; 32]), ps),
            Err(SmtVerifyError::SeqCommitMismatch { .. })
        ));
    }

    // A perturbed shortcut flows into `activity_root` and then `seq_state_root`,
    // so the failure surfaces as `SeqCommitMismatch`.
    #[test]
    fn metadata_wrong_inactivity_shortcut_detected_via_seq_commit() {
        let lr = Hash::from_bytes([1; 32]);
        let pd = Hash::from_bytes([3; 32]);
        let ps = Hash::from_bytes([4; 32]);
        let shortcut = sample_shortcut();
        let sc = build_expected_seq_commit(&lr, &pd, &ps, shortcut);
        let bad_shortcut = Hash::from_bytes([0xAB; 32]);
        let md = SmtMetadata { lanes_root: &lr, payload_and_ctx_digest: &pd, parent_seq_commit: &ps };
        assert!(matches!(verify_smt_metadata(&md, bad_shortcut, sc, ps), Err(SmtVerifyError::SeqCommitMismatch { .. })));
    }

    #[test]
    fn proof_verify_with_branch_cache() {
        let (root, tree) = build_ref(&[(lid(1), tip(10), 100)]);
        let lk = lane_key(&lid(1));
        let leaf = lh(&lid(1), &tip(10), 100);
        let proof = tree.prove(&lk).unwrap();

        let mut branches = ProofBranchCache::new();
        let ok = proof.as_proof().verify_cached::<SeqCommitActiveNode>(&lk, Some(leaf), root, &mut branches).unwrap();
        assert!(ok);
        assert!(branches.len() <= proof.non_empty_count());
    }

    #[test]
    fn proof_wrong_leaf_with_cache() {
        let (root, tree) = build_ref(&[(lid(1), tip(10), 100)]);
        let lk = lane_key(&lid(1));
        let proof = tree.prove(&lk).unwrap();

        let mut branches = ProofBranchCache::new();
        let ok =
            proof.as_proof().verify_cached::<SeqCommitActiveNode>(&lk, Some(Hash::from_bytes([99; 32])), root, &mut branches).unwrap();
        assert!(!ok);
    }

    #[test]
    fn proof_short_circuit_via_shared_branches() {
        let entries = [(lid(1), tip(10), 100), (lid(2), tip(20), 200)];
        let (root, tree) = build_ref(&entries);

        let mut branches = ProofBranchCache::new();

        let lk0 = lane_key(&lid(1));
        let proof0 = tree.prove(&lk0).unwrap();
        assert!(
            proof0
                .as_proof()
                .verify_cached::<SeqCommitActiveNode>(&lk0, Some(lh(&lid(1), &tip(10), 100)), root, &mut branches)
                .unwrap()
        );
        let after_first = branches.len();

        let lk1 = lane_key(&lid(2));
        let proof1 = tree.prove(&lk1).unwrap();
        assert!(
            proof1
                .as_proof()
                .verify_cached::<SeqCommitActiveNode>(&lk1, Some(lh(&lid(2), &tip(20), 200)), root, &mut branches)
                .unwrap()
        );
        assert!(branches.len() >= after_first);
        assert!(branches.len() < 512);
    }

    /// A lane proof served for one lane of a three-lane tree, and the `seq_commit` it verifies against.
    struct LaneProofFixture {
        proof: alloc::vec::Vec<u8>,
        key: Hash,
        lane: Option<(Hash, u64)>,
        payload_and_ctx_digest: Hash,
        parent_seq_commit: Hash,
        inactivity_shortcut: Hash,
        seq_commit: Hash,
    }

    impl LaneProofFixture {
        /// Lanes 1, 2 and 3 with tips derived from `salt`; the proof is for lane `queried`.
        fn new(queried: u8, salt: u8) -> Self {
            let entries: alloc::vec::Vec<(LaneId, Hash, u64)> =
                [1u8, 2, 3].iter().map(|&b| ([b; 20], tip(b ^ salt), 1000 + b as u64)).collect();
            let (lanes_root, tree) = build_ref(&entries);
            let key = lane_key(&[queried; 20]);
            let payload_and_ctx_digest = Hash::from_bytes([0xd0; 32]);
            let parent_seq_commit = Hash::from_bytes([0xd1; 32]);
            let inactivity_shortcut = Hash::from_bytes([0xd2; 32]);
            Self {
                proof: tree.prove(&key).unwrap().to_bytes(),
                key,
                lane: entries.iter().find(|(id, ..)| lane_key(id) == key).map(|(_, t, bs)| (*t, *bs)),
                payload_and_ctx_digest,
                parent_seq_commit,
                inactivity_shortcut,
                seq_commit: build_expected_seq_commit(&lanes_root, &payload_and_ctx_digest, &parent_seq_commit, inactivity_shortcut),
            }
        }

        fn lane_proof(&self) -> SmtLaneProof<'_> {
            SmtLaneProof {
                proof: &self.proof,
                lane_key: &self.key,
                lane: self.lane.as_ref().map(|(lane_tip, blue_score)| SmtLeafInput { lane_tip, blue_score: *blue_score }),
                payload_and_ctx_digest: &self.payload_and_ctx_digest,
                parent_seq_commit: &self.parent_seq_commit,
                inactivity_shortcut: self.inactivity_shortcut,
            }
        }

        fn verify(&self) -> Result<(), SmtVerifyError> {
            verify_lane_proof(&self.lane_proof(), self.seq_commit, None)
        }
    }

    #[test]
    fn lane_proof_active_lane_verifies() {
        let f = LaneProofFixture::new(2, 0);
        assert_eq!(f.lane, Some((tip(2), 1002)));
        assert!(f.verify().is_ok());
        assert!(verify_lane_proof(&f.lane_proof(), f.seq_commit, Some(f.parent_seq_commit)).is_ok());
    }

    #[test]
    fn lane_proof_absent_lane_verifies_as_inactive() {
        let f = LaneProofFixture::new(9, 0);
        assert!(f.lane.is_none());
        assert!(f.verify().is_ok());
    }

    #[test]
    fn lane_proof_altered_fields_are_rejected() {
        let base = LaneProofFixture::new(2, 0);
        let reject = |change: &dyn Fn(&mut LaneProofFixture)| {
            let mut f = LaneProofFixture::new(2, 0);
            change(&mut f);
            assert!(f.verify().is_err());
        };
        assert!(base.verify().is_ok());
        reject(&|f| f.lane = Some((tip(7), 1002)));
        reject(&|f| f.lane = Some((tip(2), 1003)));
        // An active lane cannot pass as absent.
        reject(&|f| f.lane = None);
        reject(&|f| f.payload_and_ctx_digest = Hash::from_bytes([0xee; 32]));
        reject(&|f| f.inactivity_shortcut = Hash::from_bytes([0xee; 32]));
        reject(&|f| f.parent_seq_commit = Hash::from_bytes([0xee; 32]));
        reject(&|f| {
            let last = f.proof.len() - 1;
            f.proof[last] ^= 1;
        });
        reject(&|f| f.proof.truncate(10));
    }

    #[test]
    fn lane_proof_wrong_block_lane_or_parent_is_rejected() {
        let f = LaneProofFixture::new(2, 0);
        assert!(verify_lane_proof(&f.lane_proof(), Hash::from_bytes([0xee; 32]), None).is_err());
        let other_key = lane_key(&[3; 20]);
        assert!(verify_lane_proof(&SmtLaneProof { lane_key: &other_key, ..f.lane_proof() }, f.seq_commit, None).is_err());
        assert!(matches!(
            verify_lane_proof(&f.lane_proof(), f.seq_commit, Some(Hash::from_bytes([0xee; 32]))),
            Err(SmtVerifyError::ParentSeqCommitMismatch { .. })
        ));
    }

    #[test]
    fn lane_proof_for_another_commitment_is_rejected() {
        let real = LaneProofFixture::new(2, 0);
        let forged = LaneProofFixture::new(2, 0x40);
        // The forged proof is valid against its own commitment, but not against the one the caller tracks.
        assert!(forged.verify().is_ok());
        assert!(matches!(
            verify_lane_proof(&forged.lane_proof(), real.seq_commit, None),
            Err(SmtVerifyError::SeqCommitMismatch { .. })
        ));
    }
}
