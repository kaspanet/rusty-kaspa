//! OpMerkleFold hashes a value repeatedly or folds it up a Merkle branch.
//! The same optional domain key applies to every step.

use crate::{
    TxScriptError::{self, InvalidState},
    data_stack::{Stack, StackEntry},
};
use blake2::{Blake2s256, Blake2sMac256, digest::KeyInit};
use blake2b_simd::Params;
use kaspa_consensus_core::mass::ScriptUnits;
use sha2::{Digest, Sha256};

pub(super) struct MerkleFold {
    hash: FoldHash,
    input: FoldInput,
}

struct FoldInput {
    index: u64,
    steps: usize,
    value: StackEntry,
    siblings: StackEntry,
}

impl MerkleFold {
    /// Pops and validates the six arguments to `OpMerkleFold`. The opcode can
    /// advance a hash chain or reconstruct a Merkle ancestor from a starting
    /// node and its siblings. An empty `siblings` argument selects a hash chain.
    ///
    /// # Stack layout
    ///
    /// The top of the stack is on the right. The first three arguments are byte
    /// strings and the last three are script integers.
    ///
    /// ```text
    /// Before OpMerkleFold   ...  domain_key  value  siblings  index  steps  tag
    /// After  OpMerkleFold   ...  result
    /// ```
    ///
    /// - `domain_key` selects the hash domain. Push an empty byte string for
    ///   ordinary hashing. A nonempty key is public and stays fixed for the
    ///   entire chain or branch.
    /// - `value` is the initial chain value or starting node, from 1 to 32 bytes.
    ///   Its length determines the width of every intermediate value and the result.
    /// - `siblings` is empty or contains one sibling per step, concatenated in
    ///   order from the starting node toward the root. Each sibling has the
    ///   same width as `value`.
    /// - `index` is the zero-based position of the starting node at its level
    ///   in the tree. Chains ignore it, but it must still be nonnegative.
    /// - `steps` is the nonnegative number of hashes to apply. Zero steps require
    ///   empty `siblings` and leave `value` unchanged.
    /// - `tag` selects the hash algorithm and determines how it uses a nonempty key.
    ///
    /// | Tag | Algorithm | Domain key |
    /// | --- | --- | --- |
    /// | 0 | BLAKE2b-256 | Native keyed mode, 1 to 64 bytes |
    /// | 1 | BLAKE2s-256 | Native keyed mode, 1 to 32 bytes |
    /// | 2 | BLAKE3 | Native keyed mode, exactly 32 bytes |
    /// | 3 | SHA-256 | Any nonempty byte string |
    ///
    /// With a nonempty SHA-256 domain key, each step computes
    /// `SHA256(SHA256(domain_key) || message)`, where `||` denotes concatenation.
    ///
    /// # How the result is computed
    ///
    /// **Hash chain.** Each step hashes the current value.
    ///
    /// **Merkle branch.** Each step hashes the left child followed by the
    /// right child. The bits of `index`, read least significant first, determine
    /// which child is the current value. A zero puts it on the left and a one
    /// puts it on the right. For example, starting at index 2 (binary `10`)
    /// with siblings `s0` and `s1` gives the following tree.
    ///
    /// ```text
    ///             result
    ///             /    \
    ///           s1    parent
    ///                 /    \
    ///              value    s0
    /// ```
    ///
    /// In both modes, each step keeps the first `value.len()` bytes of the digest
    /// as the next value. The opcode pushes the final chain value or ancestor.
    /// To verify a Merkle proof, the script must compare that ancestor with the
    /// expected root.
    ///
    /// This method returns the validated fold. The VM charges its script units
    /// before calling [`Self::execute`] and pushing the result.
    pub(super) fn from_stack(stack: &mut Stack) -> Result<Self, TxScriptError> {
        let [index, steps, tag]: [i64; 3] = stack.pop_items()?;
        let [domain_key, value, siblings] = stack.pop_raw()?;
        let hash = FoldHash::new(tag, domain_key)?;
        let width = value.len();
        if !(1..=32).contains(&width) {
            return Err(InvalidState(format!("OpMerkleFold value is {width} bytes, expected 1 to 32")));
        }
        let index = u64::try_from(index).map_err(|_| InvalidState(format!("negative OpMerkleFold index {index}")))?;
        let steps = usize::try_from(steps).map_err(|_| InvalidState(format!("invalid OpMerkleFold step count {steps}")))?;
        if !siblings.is_empty() && siblings.len() != steps.saturating_mul(width) {
            return Err(InvalidState(format!("{} bytes of siblings for {steps} steps of {width} bytes", siblings.len())));
        }
        Ok(Self { hash, input: FoldInput { index, steps, value, siblings } })
    }

    pub(super) fn script_units(&self) -> ScriptUnits {
        let width = self.input.value.len();
        let input_len = if self.input.siblings.is_empty() { width } else { 2 * width };
        self.hash.script_units(input_len, self.input.steps as u64)
    }

    pub(super) fn execute(self) -> StackEntry {
        if self.input.steps == 0 {
            return self.input.value;
        }
        self.hash.fold(self.input)
    }
}

enum FoldHash {
    Blake2b(StackEntry),
    Blake2s(Option<Blake2sMac256>),
    Blake3(Option<[u8; blake3::KEY_LEN]>),
    Sha256(StackEntry),
}

impl FoldHash {
    fn new(tag: i64, key: StackEntry) -> Result<Self, TxScriptError> {
        match tag {
            0 if key.len() <= blake2b_simd::KEYBYTES => Ok(Self::Blake2b(key)),
            0 => Err(InvalidState("BLAKE2b domain key exceeds 64 bytes".into())),
            1 if key.is_empty() => Ok(Self::Blake2s(None)),
            1 => Blake2sMac256::new_from_slice(&key)
                .map(|mac| Self::Blake2s(Some(mac)))
                .map_err(|_| InvalidState("BLAKE2s domain key exceeds 32 bytes".into())),
            2 if key.is_empty() => Ok(Self::Blake3(None)),
            2 => key
                .as_slice()
                .try_into()
                .map(|key| Self::Blake3(Some(key)))
                .map_err(|_| InvalidState("BLAKE3 domain key must be 32 bytes".into())),
            3 => Ok(Self::Sha256(key)),
            _ => Err(InvalidState(format!("unknown OpMerkleFold hash tag {tag}"))),
        }
    }

    fn script_units(&self, input_len: usize, steps: u64) -> ScriptUnits {
        if steps == 0 {
            return ScriptUnits(0);
        }
        // Messages are at most 64 bytes. Keyed BLAKE2 compresses a padded key
        // block per step. BLAKE3 incorporates its key into the initial state.
        let (units_per_block, setup_blocks, blocks_per_step) = match self {
            Self::Blake2b(key) => (1200, 0, if key.is_empty() { 1 } else { 2 }),
            Self::Blake2s(key) => (900, 0, if key.is_none() { 1 } else { 2 }),
            Self::Blake3(_) => (800, 0, 1),
            Self::Sha256(key) => {
                // Hash the key once. Its 32-byte digest shares the first block
                // with each message. SHA-256 padding needs at least nine bytes.
                let blocks = |len: usize| (len + 9).div_ceil(64) as u64;
                if key.is_empty() { (1100, 0, blocks(input_len)) } else { (1100, blocks(key.len()), blocks(32 + input_len)) }
            }
        };
        let blocks = steps.saturating_mul(blocks_per_step).saturating_add(setup_blocks);
        ScriptUnits(blocks.saturating_mul(units_per_block))
    }

    fn fold(self, input: FoldInput) -> StackEntry {
        match self {
            Self::Blake2b(key) => {
                let mut params = Params::new();
                params.hash_length(32).key(&key);
                input.apply(|data| params.hash(data).as_bytes().try_into().expect("BLAKE2b configured for a 32-byte digest"))
            }
            Self::Blake2s(None) => input.apply(|data| Blake2s256::digest(data).into()),
            Self::Blake2s(Some(mac)) => {
                use blake2::digest::Mac;
                input.apply(|data| mac.clone().chain_update(data).finalize().into_bytes().into())
            }
            Self::Blake3(None) => input.apply(|data| *blake3::hash(data).as_bytes()),
            Self::Blake3(Some(key)) => input.apply(|data| *blake3::keyed_hash(&key, data).as_bytes()),
            Self::Sha256(key) => {
                let mut state = Sha256::new();
                if !key.is_empty() {
                    let tag = Sha256::digest(&key);
                    state.update(tag);
                }
                input.apply(|data| state.clone().chain_update(data).finalize().into())
            }
        }
    }
}

impl FoldInput {
    fn apply(self, hash: impl Fn(&[u8]) -> [u8; 32]) -> StackEntry {
        let mut value = self.value.into_smallvec();
        if self.siblings.is_empty() {
            hash_chain(hash, &mut value, self.steps);
        } else {
            fold_branch(hash, &mut value, self.index, &self.siblings);
        }
        value.into()
    }
}

fn hash_chain(hash: impl Fn(&[u8]) -> [u8; 32], value: &mut [u8], steps: usize) {
    let width = value.len();
    for _ in 0..steps {
        let digest = hash(value);
        value.copy_from_slice(&digest[..width]);
    }
}

fn fold_branch(hash: impl Fn(&[u8]) -> [u8; 32], value: &mut [u8], mut index: u64, siblings: &[u8]) {
    let width = value.len();
    let mut pair = [0; 64];
    let pair = &mut pair[..2 * width];
    for sibling in siblings.chunks_exact(width) {
        let (left, right) = pair.split_at_mut(width);
        let is_even = index & 1 == 0;
        let (current, other) = if is_even { (left, right) } else { (right, left) };
        current.copy_from_slice(value);
        other.copy_from_slice(sibling);
        index >>= 1;
        value.copy_from_slice(&hash(pair)[..width]);
    }
}
