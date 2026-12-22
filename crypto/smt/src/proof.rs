//! Sparse Merkle Tree proof types and `no_std` verification.
//!
//! # Proof format
//!
//! A proof consists of sibling hashes compressed via a 32-byte bitmap.
//! When a sibling equals the canonical empty subtree hash for its level,
//! the bitmap bit is set and the sibling is omitted. This typically reduces
//! proof size from 8 KiB to a few hundred bytes.
//!
//! # SLO (Suffix-Only Leaf) optimization and [`ProofTerminal`]
//!
//! This SMT stores single-leaf subtrees as a single [`Collapsed`](crate::store::Node::Collapsed)
//! node instead of a full chain of internal nodes down to depth 255. As a result,
//! proof traversal can stop early when it reaches a collapsed subtree.
//!
//! [`ProofTerminal`] records *where* and *how* a proof stopped:
//! - [`Full`](ProofTerminal::Full) — traversal reached the leaf level (depth 256); classic SMT proof.
//! - [`Collapsed`](ProofTerminal::Collapsed) — traversal stopped at a collapsed subtree that
//!   contains the queried key (inclusion proof with early termination).
//! - [`CollapsedOther`](ProofTerminal::CollapsedOther) — traversal stopped at a collapsed subtree
//!   containing a *different* key; this is a non-inclusion witness that carries the conflicting
//!   leaf so the verifier can reconstruct the subtree hash.
//!
//! Without this information the verifier cannot know:
//! - the depth at which to begin hashing upward,
//! - whether the proof is an inclusion or non-inclusion witness, or
//! - the hash of a foreign leaf occupying the collapsed subtree.
//!
//! # Proof types
//!
//! - [`SmtProof`] — borrowed view, zero-alloc, usable in `no_std` / ZK.
//! - [`OwnedSmtProof`] — owned, delegates to `SmtProof` via `as_proof()`.

use alloc::collections::BTreeMap;
use alloc::vec::Vec;
use kaspa_hashes::{Hash, ZERO_HASH};

use crate::store::{BranchKey, CollapsedLeaf};
/// Cache of branch hashes recorded from verified proofs, keyed by `(depth, key_prefix)`.
///
/// Bound to a single tree root: verifying against a different root drops all
/// recorded entries and rebinds. Entries are committed only from successful
/// verifications, so every recorded hash chains to the bound root, and a later
/// proof whose recomputation matches a recorded hash is accepted at that depth
/// without walking the remaining levels.
pub struct ProofBranchCache {
    root: Option<Hash>,
    branches: BTreeMap<BranchKey, Hash>,
}

impl ProofBranchCache {
    /// Create an empty cache, not yet bound to any root.
    pub fn new() -> Self {
        Self { root: None, branches: BTreeMap::new() }
    }

    /// Number of recorded branch hashes.
    pub fn len(&self) -> usize {
        self.branches.len()
    }

    /// Whether no branch hashes are recorded.
    pub fn is_empty(&self) -> bool {
        self.branches.is_empty()
    }

    /// Bind to `root`, dropping recorded entries when the bound root differs.
    fn rebind(&mut self, root: Hash) {
        if self.root != Some(root) {
            self.branches.clear();
            self.root = Some(root);
        }
    }
}

impl Default for ProofBranchCache {
    fn default() -> Self {
        Self::new()
    }
}

use crate::{DEPTH, SmtHasher, bit_at, hash_node};

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum SmtProofError {
    #[error("sibling count mismatch: bitmap implies {expected} non-empty siblings, but got {actual}")]
    SiblingCountMismatch { expected: usize, actual: usize },
}

/// Returns `true` if the sibling at depth `d` is empty (its bitmap bit is set),
/// meaning it equals the canonical empty-subtree hash and was elided from the proof.
#[inline]
fn is_empty_at_depth(bitmap: &[u8; 32], d: usize) -> bool {
    bitmap[d / 8] & (1 << (d % 8)) != 0
}

/// Count non-empty siblings across all 256 depths (ignores terminal).
/// Used only during deserialization before the terminal is known.
fn bitmap_clear_count(bitmap: &[u8; 32]) -> usize {
    DEPTH - bitmap.iter().map(|b| b.count_ones() as usize).sum::<usize>()
}

/// Describes how proof traversal terminated.
///
/// Because this SMT uses the SLO (Suffix-Only Leaf) optimization, a subtree with
/// exactly one leaf is stored as a single [`Collapsed`](crate::store::Node::Collapsed)
/// node rather than a full chain of 256 internal nodes. Proof generation can therefore
/// stop before reaching the leaf level.
///
/// The verifier needs this information for three reasons:
/// 1. **Loop bound** — `depth()` tells the verifier where to start hashing upward.
/// 2. **Sibling count** — only siblings at depths `0..depth()` are present in the proof.
/// 3. **Semantic distinction** — `CollapsedOther` changes the initial hash seed
///    (the verifier starts from the foreign leaf hash, not the queried key).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProofTerminal {
    /// Proof descends the full 256 levels to the leaf layer. This is the classic
    /// SMT proof where every level has a real internal node.
    Full,

    /// Proof stopped at `depth` because the queried key lives inside a collapsed
    /// (single-leaf) subtree. This is an inclusion proof with early termination.
    /// The verifier seeds with `hash(collapsed_hasher, queried_key, leaf_hash)` and
    /// hashes upward from `depth - 1` to the root.
    Collapsed { depth: u8 },

    /// Proof stopped at `depth` because a *different* key occupies the collapsed subtree.
    /// This is a non-inclusion witness: the queried key is absent, and `leaf` is the
    /// conflicting [`CollapsedLeaf`] that the verifier needs to reconstruct the subtree hash.
    CollapsedOther { depth: u8, leaf: CollapsedLeaf },
}

impl ProofTerminal {
    /// Wire-format tag for [`Full`](Self::Full).
    pub const FULL_TAG: u8 = 0;
    /// Wire-format tag for [`Collapsed`](Self::Collapsed).
    pub const COLLAPSED_TAG: u8 = 1;
    /// Wire-format tag for [`CollapsedOther`](Self::CollapsedOther).
    pub const COLLAPSED_OTHER_TAG: u8 = 2;

    /// The tree depth at which this proof terminates.
    ///
    /// - `Full` → `DEPTH` (256): the proof covers all levels.
    /// - `Collapsed` / `CollapsedOther` → the depth of the collapsed node.
    ///
    /// The verifier uses this to determine:
    /// - how many siblings to expect (only levels `0..depth()` are present), and
    /// - the starting level for the upward hashing loop (`depth() - 1`).
    pub fn depth(self) -> usize {
        match self {
            Self::Full => DEPTH,
            Self::Collapsed { depth } | Self::CollapsedOther { depth, .. } => depth as usize,
        }
    }
}

/// Count non-empty siblings in `bitmap` up to (but not including) the terminal depth.
///
/// Only levels `0..terminal.depth()` contribute siblings to the proof. Levels at or
/// beyond the terminal depth are either inside the collapsed subtree or absent, so
/// their bitmap bits are ignored for sibling-count validation.
fn bitmap_clear_count_before(bitmap: &[u8; 32], terminal: ProofTerminal) -> usize {
    let limit = terminal.depth();
    (0..limit).filter(|&d| !is_empty_at_depth(bitmap, d)).count()
}

/// Root reconstruction result plus branch-cache bookkeeping.
struct RootComputation {
    /// Hash produced by the walk: the reconstructed root when the walk ran to
    /// completion, or the branch hash where a cache match stopped it.
    hash: Hash,
    /// How the walk ended relative to the branch cache.
    outcome: WalkOutcome,
    /// Recomputed branch hashes at depths absent from the cache.
    staged: Vec<(BranchKey, Hash)>,
}

/// How a root reconstruction walk ended relative to the branch cache.
enum WalkOutcome {
    /// The walk ran to the root with no cache interaction.
    Completed,
    /// A cached branch matched the recomputed hash; recorded hashes chain to
    /// the cache's bound root, so the remaining levels need no verification.
    CacheHit,
    /// A cached branch disagreed with the recomputed hash.
    CacheMismatch,
}

/// Reconstruct the Merkle root from a proof, optionally validating against a branch cache.
///
/// # Terminal-dependent initial state
///
/// The starting hash (`current`) depends on [`ProofTerminal`]:
///
/// | Terminal | `leaf_hash` | Initial `current` |
/// |---|---|---|
/// | `CollapsedOther` | `None`, different key | `hash(collapsed, foreign_key, foreign_leaf)` — non-inclusion witness |
/// | `CollapsedOther` | `None`, same key | `ZERO_HASH` — proves non-membership inside that subtree |
/// | any | `Some(lh)` | `hash(collapsed, queried_key, lh)` — inclusion proof |
/// | any | `None` | `ZERO_HASH` — non-inclusion (empty subtree) |
///
/// After seeding `current`, the function hashes upward from `terminal.depth() - 1`
/// to the root (depth 0), consuming siblings in reverse bitmap order.
///
/// If `cache` is provided, every recomputed branch hash is compared against any
/// recorded entry for the same branch. A match stops the walk early: recorded
/// hashes chain to the cache's bound root, so the proof needs no further levels.
/// A disagreement rejects the proof. Hashes at depths missing from the cache are
/// staged in the returned [`RootComputation`] for the caller to commit only after
/// the proof verifies.
fn compute_root_inner<H: SmtHasher>(
    bitmap: &[u8; 32],
    siblings: &[Hash],
    terminal: ProofTerminal,
    key: &Hash,
    leaf_hash: Option<Hash>,
    cache: Option<&ProofBranchCache>,
) -> Result<RootComputation, SmtProofError> {
    // Validate that the sibling count matches the bitmap up to the terminal depth.
    let expected = bitmap_clear_count_before(bitmap, terminal);
    if siblings.len() != expected {
        return Err(SmtProofError::SiblingCountMismatch { expected, actual: siblings.len() });
    }

    // Seed the initial hash based on the terminal variant and queried leaf.
    let mut current = match (terminal, leaf_hash) {
        // Non-inclusion: collapsed subtree holds a different key → start from foreign leaf hash.
        (ProofTerminal::CollapsedOther { leaf, .. }, None) if leaf.lane_key != *key => {
            hash_node::<H::CollapsedHasher>(leaf.lane_key, leaf.leaf_hash)
        }
        // Edge case: CollapsedOther but the key matches → treat as empty (non-membership).
        (ProofTerminal::CollapsedOther { .. }, None) => ZERO_HASH,
        // Inclusion proof: hash the queried key with its leaf value.
        (_, Some(leaf_hash)) => hash_node::<H::CollapsedHasher>(*key, leaf_hash),
        // Non-inclusion: subtree is empty.
        (_, None) => ZERO_HASH,
    };
    let mut sib_idx = siblings.len();
    let limit = terminal.depth();
    let mut staged = Vec::new();

    // d ranges from limit-1 down to 0. limit <= DEPTH (256).
    // EMPTY_HASHES[DEPTH - 1 - d]: d < DEPTH, so index is in 0..=255 (safe).
    // BranchKey::new(d as u8, ..): d < 256, so u8 cast is safe.
    for d in (0..limit).rev() {
        let sibling = if is_empty_at_depth(bitmap, d) {
            H::EMPTY_HASHES[DEPTH - 1 - d]
        } else {
            sib_idx -= 1;
            siblings[sib_idx]
        };

        let (left, right) = if bit_at(key, d) { (sibling, current) } else { (current, sibling) };

        let node_hash = hash_node::<H>(left, right);
        if let Some(cache) = cache {
            let bk = BranchKey::new(d as u8, key);
            match cache.branches.get(&bk) {
                Some(&cached_hash) if cached_hash == node_hash => {
                    return Ok(RootComputation { hash: node_hash, outcome: WalkOutcome::CacheHit, staged });
                }
                Some(_) => {
                    return Ok(RootComputation { hash: node_hash, outcome: WalkOutcome::CacheMismatch, staged: Vec::new() });
                }
                None => staged.push((bk, node_hash)),
            }
        }
        current = node_hash;
    }

    Ok(RootComputation { hash: current, outcome: WalkOutcome::Completed, staged })
}

/// Borrowed, zero-copy compressed proof for a 256-bit Sparse Merkle Tree.
///
/// Suitable for `no_std` / ZK contexts since it requires no allocation.
/// See [`OwnedSmtProof`] for the owned variant and [`OwnedSmtProof::as_proof`] for conversion.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SmtProof<'a> {
    /// 32-byte bitmap (256 bits). A set bit at position `d` means the sibling at depth `d`
    /// equals the canonical empty-subtree hash and is therefore omitted from `siblings`.
    pub bitmap: &'a [u8; 32],
    /// Non-empty sibling hashes, in ascending depth order, up to [`terminal.depth()`](ProofTerminal::depth).
    pub siblings: &'a [Hash],
    /// How proof traversal ended. Determines verification loop bounds and initial hash seed.
    pub terminal: ProofTerminal,
}

impl<'a> SmtProof<'a> {
    /// Reconstruct the Merkle root that this proof implies for `key` with an optional `leaf_hash`.
    ///
    /// - `leaf_hash = Some(h)` — inclusion proof: the key is present with value `h`.
    /// - `leaf_hash = None` — non-inclusion proof: the key is absent.
    ///
    /// The reconstruction respects [`self.terminal`](ProofTerminal) to determine the starting
    /// hash and loop depth. Returns an error if the sibling count doesn't match the bitmap.
    pub fn compute_root<H: SmtHasher>(&self, key: &Hash, leaf_hash: Option<Hash>) -> Result<Hash, SmtProofError> {
        Ok(compute_root_inner::<H>(self.bitmap, self.siblings, self.terminal, key, leaf_hash, None)?.hash)
    }

    /// Verify that the proof is consistent with the given `root`.
    ///
    /// Equivalent to `self.compute_root(key, leaf_hash)? == root`.
    pub fn verify<H: SmtHasher>(&self, key: &Hash, leaf_hash: Option<Hash>, root: Hash) -> Result<bool, SmtProofError> {
        Ok(self.compute_root::<H>(key, leaf_hash)? == root)
    }

    /// Verify the proof while checking and populating `cache`.
    ///
    /// The cache is bound to one root: verifying against a different root drops
    /// its recorded entries first. Every level's hash is recomputed locally; a
    /// match against a recorded entry accepts the proof at that depth without
    /// walking the remaining levels, since recorded hashes chain to the bound
    /// root, while a disagreement rejects it. Hashes recomputed by an accepted
    /// proof are recorded in the cache, and nothing is recorded otherwise.
    pub fn verify_cached<H: SmtHasher>(
        &self,
        key: &Hash,
        leaf_hash: Option<Hash>,
        root: Hash,
        cache: &mut ProofBranchCache,
    ) -> Result<bool, SmtProofError> {
        cache.rebind(root);
        let computation = compute_root_inner::<H>(self.bitmap, self.siblings, self.terminal, key, leaf_hash, Some(&*cache))?;
        let verified = match computation.outcome {
            WalkOutcome::CacheMismatch => false,
            WalkOutcome::CacheHit => true,
            WalkOutcome::Completed => computation.hash == root,
        };
        if verified {
            cache.branches.extend(computation.staged);
        }
        Ok(verified)
    }

    /// Number of non-empty (explicitly stored) sibling hashes in this proof.
    pub fn non_empty_count(&self) -> usize {
        self.siblings.len()
    }

    /// Number of empty (bitmap-elided) sibling positions in this proof.
    pub fn empty_count(&self) -> usize {
        DEPTH - self.siblings.len()
    }
}

/// Owned compressed proof for a 256-bit Sparse Merkle Tree.
///
/// This is the serializable/deserializable form of a proof. Use [`as_proof`](Self::as_proof)
/// to obtain a borrowed [`SmtProof`] for verification.
///
/// # Wire format
///
/// ```text
/// bitmap[32] || terminal_tag[1] || terminal_payload || siblings[N × 32]
/// ```
///
/// - `Full`: tag `0`, no payload.
/// - `Collapsed`: tag `1`, payload = `depth[1]`.
/// - `CollapsedOther`: tag `2`, payload = `depth[1] || lane_key[32] || leaf_hash[32]`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OwnedSmtProof {
    /// 32-byte bitmap. See [`SmtProof::bitmap`].
    pub bitmap: [u8; 32],
    /// Non-empty sibling hashes. See [`SmtProof::siblings`].
    pub siblings: Vec<Hash>,
    /// How proof traversal ended. See [`ProofTerminal`].
    pub terminal: ProofTerminal,
}

impl OwnedSmtProof {
    /// Parse from wire format: `bitmap[32] || terminal_tag[1] || terminal_payload || siblings[N * 32]`.
    pub fn from_bytes(data: &[u8]) -> Result<Self, SmtProofError> {
        let Some((&bitmap, rem)) = data.split_first_chunk::<32>() else {
            return Err(SmtProofError::SiblingCountMismatch { expected: 0, actual: 0 });
        };
        let Some((&tag, rem)) = rem.split_first() else {
            return Err(SmtProofError::SiblingCountMismatch { expected: bitmap_clear_count(&bitmap), actual: 0 });
        };
        let (terminal, sibling_bytes) = match tag {
            ProofTerminal::FULL_TAG => (ProofTerminal::Full, rem),
            ProofTerminal::COLLAPSED_TAG => {
                let Some((&depth, rem)) = rem.split_first() else {
                    return Err(SmtProofError::SiblingCountMismatch { expected: 0, actual: 0 });
                };
                (ProofTerminal::Collapsed { depth }, rem)
            }
            ProofTerminal::COLLAPSED_OTHER_TAG => {
                let Some((&depth, rem)) = rem.split_first() else {
                    return Err(SmtProofError::SiblingCountMismatch { expected: 0, actual: 0 });
                };
                let Some((&lane_key, rem)) = rem.split_first_chunk::<32>() else {
                    return Err(SmtProofError::SiblingCountMismatch { expected: 0, actual: 0 });
                };
                let Some((&leaf_hash, rem)) = rem.split_first_chunk::<32>() else {
                    return Err(SmtProofError::SiblingCountMismatch { expected: 0, actual: 0 });
                };
                (
                    ProofTerminal::CollapsedOther {
                        depth,
                        leaf: CollapsedLeaf { lane_key: Hash::from_bytes(lane_key), leaf_hash: Hash::from_bytes(leaf_hash) },
                    },
                    rem,
                )
            }
            _ => return Err(SmtProofError::SiblingCountMismatch { expected: bitmap_clear_count(&bitmap), actual: rem.len() / 32 }),
        };
        let (siblings, rem) = sibling_bytes.as_chunks::<32>();
        if !rem.is_empty() {
            return Err(SmtProofError::SiblingCountMismatch {
                expected: bitmap_clear_count_before(&bitmap, terminal),
                actual: sibling_bytes.len() / 32,
            });
        }
        let expected = bitmap_clear_count_before(&bitmap, terminal);
        if siblings.len() != expected {
            return Err(SmtProofError::SiblingCountMismatch { expected, actual: siblings.len() });
        }
        let siblings = siblings.iter().copied().map(Hash::from_bytes).collect::<Vec<_>>();
        Ok(Self { bitmap, siblings, terminal })
    }

    /// Serialize to wire format: `bitmap[32] || terminal_tag[1] || terminal_payload || siblings[N × 32]`.
    pub fn to_bytes(&self) -> Vec<u8> {
        let terminal_len = match self.terminal {
            ProofTerminal::Full => 1,
            ProofTerminal::Collapsed { .. } => 2,
            ProofTerminal::CollapsedOther { .. } => 66,
        };
        let mut out = Vec::with_capacity(32 + terminal_len + self.siblings.len() * 32);
        out.extend_from_slice(&self.bitmap);
        match self.terminal {
            ProofTerminal::Full => out.push(ProofTerminal::FULL_TAG),
            ProofTerminal::Collapsed { depth } => {
                out.push(ProofTerminal::COLLAPSED_TAG);
                out.push(depth);
            }
            ProofTerminal::CollapsedOther { depth, leaf } => {
                out.push(ProofTerminal::COLLAPSED_OTHER_TAG);
                out.push(depth);
                out.extend_from_slice(leaf.lane_key.as_bytes().as_slice());
                out.extend_from_slice(leaf.leaf_hash.as_bytes().as_slice());
            }
        }
        for sibling in &self.siblings {
            out.extend_from_slice(sibling.as_bytes().as_slice());
        }
        out
    }

    /// Borrow as a [`SmtProof`] for zero-copy verification.
    pub fn as_proof(&self) -> SmtProof<'_> {
        SmtProof { bitmap: &self.bitmap, siblings: &self.siblings, terminal: self.terminal }
    }

    /// Reconstruct the Merkle root. Delegates to [`SmtProof::compute_root`].
    pub fn compute_root<H: SmtHasher>(&self, key: &Hash, leaf_hash: Option<Hash>) -> Result<Hash, SmtProofError> {
        self.as_proof().compute_root::<H>(key, leaf_hash)
    }

    /// Verify against `root`. Delegates to [`SmtProof::verify`].
    pub fn verify<H: SmtHasher>(&self, key: &Hash, leaf_hash: Option<Hash>, root: Hash) -> Result<bool, SmtProofError> {
        self.as_proof().verify::<H>(key, leaf_hash, root)
    }

    /// Number of non-empty (explicitly stored) sibling hashes.
    pub fn non_empty_count(&self) -> usize {
        self.siblings.len()
    }

    /// Number of empty (bitmap-elided) sibling positions.
    pub fn empty_count(&self) -> usize {
        DEPTH - self.siblings.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::{BTreeSmtStore, LeafUpdate, SortedLeafUpdates};
    use crate::tree::{SparseMerkleTree, compute_root_update};
    use kaspa_hashes::SeqCommitActiveNode;

    type H = SeqCommitActiveNode;

    fn key(b: u8) -> Hash {
        Hash::from_bytes([b; 32])
    }

    /// Build a tree over the given entries via the pure update path.
    fn tree_from(entries: &[(Hash, Hash)]) -> SparseMerkleTree<H> {
        let mut store = BTreeSmtStore::new();
        for &(k, v) in entries {
            store.insert_leaf(k, v);
        }
        let updates = SortedLeafUpdates::from_unsorted(entries.iter().map(|&(k, v)| LeafUpdate { key: k, leaf_hash: v }));
        let (root, changes) = compute_root_update::<H, _>(&store, H::empty_root(), updates).unwrap();
        for (bk, node) in &changes {
            store.insert_node(*bk, *node);
        }
        SparseMerkleTree::from_root(store, root)
    }

    /// Two-leaf tree whose keys diverge at bit 2, so proofs stop at depth 1.
    fn two_leaf_tree() -> (SparseMerkleTree<H>, Hash, Hash) {
        let tree = tree_from(&[(key(0x11), key(0xaa)), (key(0x22), key(0xbb))]);
        (tree, key(0x11), key(0x22))
    }

    /// Keys differing only in bit 255, so proofs descend to the leaf level.
    fn bit255_pair(base: u8) -> (Hash, Hash) {
        let mut right = [base; 32];
        right[31] |= 0x01;
        (Hash::from_bytes([base; 32]), Hash::from_bytes(right))
    }

    #[test]
    fn warm_cache_rejects_wrong_leaf_for_verified_key() {
        let (tree, k1, _k2) = two_leaf_tree();
        let root = tree.root();
        let leaf = key(0xaa);
        let wrong_leaf = key(0x99);
        let proof = tree.prove(&k1).unwrap();

        assert!(!proof.verify::<H>(&k1, Some(wrong_leaf), root).unwrap());

        let mut cache = ProofBranchCache::new();
        assert!(proof.as_proof().verify_cached::<H>(&k1, Some(leaf), root, &mut cache).unwrap());
        assert!(!proof.as_proof().verify_cached::<H>(&k1, Some(wrong_leaf), root, &mut cache).unwrap());
    }

    #[test]
    fn warm_cache_rejects_non_inclusion_flip_for_present_key() {
        let (tree, k1, _k2) = two_leaf_tree();
        let root = tree.root();
        let leaf = key(0xaa);
        let proof = tree.prove(&k1).unwrap();

        assert!(!proof.verify::<H>(&k1, None, root).unwrap());

        let mut cache = ProofBranchCache::new();
        assert!(proof.as_proof().verify_cached::<H>(&k1, Some(leaf), root, &mut cache).unwrap());
        assert!(!proof.as_proof().verify_cached::<H>(&k1, None, root, &mut cache).unwrap());
    }

    #[test]
    fn warm_cache_rejects_fabricated_proof_for_foreign_key() {
        let (tree, k1, _k2) = two_leaf_tree();
        let root = tree.root();
        let leaf = key(0xaa);
        let proof = tree.prove(&k1).unwrap();

        let bitmap = [0xFFu8; 32];
        let forged = SmtProof { bitmap: &bitmap, siblings: &[], terminal: ProofTerminal::Collapsed { depth: 1 } };
        let fake_key = key(0xee);
        let fake_leaf = key(0xdd);
        assert!(!forged.verify::<H>(&fake_key, Some(fake_leaf), root).unwrap());

        let mut cache = ProofBranchCache::new();
        assert!(proof.as_proof().verify_cached::<H>(&k1, Some(leaf), root, &mut cache).unwrap());
        assert!(!forged.verify_cached::<H>(&fake_key, Some(fake_leaf), root, &mut cache).unwrap());
    }

    #[test]
    fn failed_proof_does_not_poison_cache_for_valid_proof() {
        let (tree, k1, k2) = two_leaf_tree();
        let root = tree.root();
        let wrong_leaf = key(0x99);
        let proof1 = tree.prove(&k1).unwrap();
        let proof2 = tree.prove(&k2).unwrap();

        let mut cache = ProofBranchCache::new();
        assert!(!proof1.as_proof().verify_cached::<H>(&k1, Some(wrong_leaf), root, &mut cache).unwrap());
        assert!(proof2.as_proof().verify_cached::<H>(&k2, Some(key(0xbb)), root, &mut cache).unwrap());
    }

    #[test]
    fn warm_cache_accepts_valid_proof_for_sibling_key() {
        let (a, b) = bit255_pair(0x34);
        let (la, lb) = (key(0xaa), key(0xbb));
        let tree = tree_from(&[(a, la), (b, lb)]);
        let root = tree.root();

        let mut cache = ProofBranchCache::new();
        assert!(tree.prove(&a).unwrap().as_proof().verify_cached::<H>(&a, Some(la), root, &mut cache).unwrap());
        // Shares every branch prefix with the first proof, so this is accepted
        // via the recorded branch hashes without walking the remaining levels.
        assert!(tree.prove(&b).unwrap().as_proof().verify_cached::<H>(&b, Some(lb), root, &mut cache).unwrap());

        for _ in 0..10 {
            assert!(tree.prove(&a).unwrap().as_proof().verify_cached::<H>(&a, Some(la), root, &mut cache).unwrap());
        }
        assert!(!tree.prove(&a).unwrap().as_proof().verify_cached::<H>(&a, Some(key(0x99)), root, &mut cache).unwrap());
        assert!(!tree.prove(&b).unwrap().as_proof().verify_cached::<H>(&b, None, root, &mut cache).unwrap());
    }

    #[test]
    fn cache_rebinds_across_roots() {
        let tree_a = tree_from(&[(key(0x11), key(0xaa)), (key(0x22), key(0xbb))]);
        let root_a = tree_a.root();
        let tree_b = tree_from(&[(key(0x33), key(0xcc)), (key(0x44), key(0xdd))]);
        let root_b = tree_b.root();
        assert_ne!(root_a, root_b);

        let mut cache = ProofBranchCache::new();
        let ka = key(0x11);
        assert!(tree_a.prove(&ka).unwrap().as_proof().verify_cached::<H>(&ka, Some(key(0xaa)), root_a, &mut cache).unwrap());

        // A valid proof against a different root must be accepted after the
        // cache rebinds, and a forgery against that root must stay rejected.
        let kb = key(0x33);
        let proof_b = tree_b.prove(&kb).unwrap();
        assert!(proof_b.as_proof().verify_cached::<H>(&kb, Some(key(0xcc)), root_b, &mut cache).unwrap());
        assert!(!proof_b.as_proof().verify_cached::<H>(&kb, Some(key(0x99)), root_b, &mut cache).unwrap());
    }
}
