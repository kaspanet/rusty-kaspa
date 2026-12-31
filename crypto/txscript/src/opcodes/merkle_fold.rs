//! OpMerkleFold hashes a value repeatedly or folds it up a Merkle branch.
//! An optional prefix carries the big-endian address of each hash.

use super::HashAlgorithm;
use crate::{
    TxScriptError::{self, InvalidState},
    data_stack::{Stack, StackEntry},
};
use kaspa_consensus_core::mass::ScriptUnits;

pub(super) struct MerkleFold {
    algorithm: HashAlgorithm,
    index: u64,
    steps: usize,
    prefix: StackEntry,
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
    /// Before OpMerkleFold   ...  prefix  value  siblings  index  steps  tag
    /// After  OpMerkleFold   ...  result
    /// ```
    ///
    /// - `prefix` is a byte string prepended to every hash input. Leave it empty
    ///   for ordinary hashing. At each step the opcode overwrites the last 4 bytes
    ///   of a nonempty prefix in chain mode or the last 8 bytes in branch mode.
    ///   Any preceding bytes stay fixed.
    /// - `value` is the initial chain value or starting node, from 1 to 32 bytes.
    ///   Its length determines the width of every intermediate value and the result.
    /// - `siblings` is empty or contains one sibling per step, concatenated in
    ///   order from the starting node toward the root. Each sibling has the
    ///   same width as `value`.
    /// - `index` is the nonnegative starting address in a chain or the zero-based
    ///   position of the starting node at its level in the tree.
    /// - `steps` is the nonnegative number of hashes to apply. Zero steps require
    ///   empty `siblings` and leave `value` unchanged.
    /// - `tag` selects BLAKE2b-256 (`0`), BLAKE2s-256 (`1`), BLAKE3 (`2`), or SHA-256 (`3`).
    ///
    /// # How the result is computed
    ///
    /// **Hash chain.** Each step hashes the prefix followed by the current value.
    /// If present, the prefix ends in a four-byte address that starts at `index`
    /// and increases by one per step. With an empty prefix, `index` has no effect.
    ///
    /// **Merkle branch.** Each step hashes the prefix followed by the left and
    /// right children. The bits of `index`, read least significant first, determine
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
    /// A nonempty branch prefix ends in two four-byte fields, the parent height
    /// (starting at 1) and the parent index (the current index shifted right by
    /// one bit). All address fields use unsigned big-endian integers.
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
        let [prefix, value, siblings] = stack.pop_raw()?;
        let algorithm = match tag {
            0 => HashAlgorithm::Blake2b,
            1 => HashAlgorithm::Blake2s,
            2 => HashAlgorithm::Blake3,
            3 => HashAlgorithm::Sha256,
            _ => return Err(InvalidState(format!("unknown hash chain tag {tag}"))),
        };
        let width = value.len();
        if !(1..=32).contains(&width) {
            return Err(InvalidState(format!("hash chain value of {width} bytes, expected 1 to 32")));
        }
        let (Ok(index), Ok(steps)) = (u64::try_from(index), usize::try_from(steps)) else {
            return Err(InvalidState(format!("negative hash chain index {index} or length {steps}")));
        };
        if !siblings.is_empty() && siblings.len() != steps.saturating_mul(width) {
            return Err(InvalidState(format!("{} bytes of siblings for {steps} steps of {width} bytes", siblings.len())));
        }
        let fold = Self { algorithm, index, steps, prefix, value, siblings };
        fold.validate_prefix()?;
        Ok(fold)
    }

    fn validate_prefix(&self) -> Result<(), TxScriptError> {
        let len = self.prefix.len();
        if len == 0 {
            return Ok(());
        }
        let Self { index, steps, .. } = *self;
        let fits = if self.siblings.is_empty() {
            len >= 4 && index.saturating_add(steps as u64) <= 1 << 32
        } else {
            len >= 8 && index <= u32::MAX as u64 && steps <= u32::MAX as usize
        };
        if !fits {
            return Err(InvalidState(format!(
                "hash chain prefix of {len} bytes cannot hold addresses from {index} over {steps} steps"
            )));
        }
        Ok(())
    }

    pub(super) fn script_units(&self) -> ScriptUnits {
        let width = self.value.len();
        let input_len = self.prefix.len() + if self.siblings.is_empty() { width } else { 2 * width };
        ScriptUnits(self.algorithm.chain_step_units(input_len).saturating_mul(self.steps as u64))
    }

    pub(super) fn execute(self) -> StackEntry {
        let mut prefix = self.prefix.into_smallvec();
        let mut value = self.value.into_smallvec();
        if self.siblings.is_empty() {
            hash_chain(self.algorithm, &mut prefix, &mut value, self.index, self.steps);
        } else {
            fold_branch(self.algorithm, &mut prefix, &mut value, self.index, &self.siblings);
        }
        value.into()
    }
}

fn hash_chain(algorithm: HashAlgorithm, prefix: &mut [u8], value: &mut [u8], index: u64, steps: usize) {
    let width = value.len();
    for step in 0..steps {
        if let Some(address) = prefix.last_chunk_mut::<4>() {
            *address = ((index + step as u64) as u32).to_be_bytes();
        }
        let digest = algorithm.hash([prefix, value, &[]]);
        value.copy_from_slice(&digest[..width]);
    }
}

fn fold_branch(algorithm: HashAlgorithm, prefix: &mut [u8], value: &mut [u8], mut index: u64, siblings: &[u8]) {
    let width = value.len();
    for (level, sibling) in siblings.chunks_exact(width).enumerate() {
        let is_right = index & 1 != 0;
        index >>= 1;
        if let Some(address) = prefix.last_chunk_mut::<8>() {
            address[..4].copy_from_slice(&(level as u32 + 1).to_be_bytes());
            address[4..].copy_from_slice(&(index as u32).to_be_bytes());
        }
        let digest = algorithm.hash(if is_right { [prefix, sibling, value] } else { [prefix, value, sibling] });
        value.copy_from_slice(&digest[..width]);
    }
}
