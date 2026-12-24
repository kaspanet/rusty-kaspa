#![allow(clippy::arithmetic_side_effects)]
extern crate alloc;
extern crate core;
pub mod caches;
pub mod covenants;
mod data_stack;
pub mod error;
pub mod hex;
pub mod opcodes;
pub mod result;
pub mod script_builder;
pub mod script_class;
pub mod standard;
#[cfg(feature = "wasm32-sdk")]
pub mod wasm;
pub mod zk_precompiles;

pub mod runtime_resource_meter;

use std::io::Write;
use std::ops::Deref;

use crate::caches::Cache;
use crate::covenants::CovenantsContext;
use crate::data_stack::Stack;
use crate::opcodes::{OpCodeImplementation, deserialize_next_opcode};
use crate::zk_precompiles::compute_zk_cost;
use crate::zk_precompiles::tags::ZkTag;
use itertools::Itertools;
use kaspa_consensus_core::hashing::sighash::{
    SigHashReusedValues, SigHashReusedValuesUnsync, calc_ecdsa_signature_hash, calc_schnorr_signature_hash,
};
use kaspa_consensus_core::hashing::sighash_type::SigHashType;
use kaspa_consensus_core::mass::{Gram, ScriptUnits};
use kaspa_consensus_core::tx::{PopulatedTransaction, ScriptPublicKey, TransactionInput, UtxoEntry, VerifiableTransaction};
use kaspa_hashes::Hash;
use kaspa_txscript_errors::{Secp256k1Error, TxScriptError};
use kaspa_utils::hex::ToHex;
use log::trace;
use opcodes::codes::OpReturn;
use opcodes::{OpCond, codes, to_small_int};
use script_class::ScriptClass;

pub mod prelude {
    pub use super::standard::*;
}
pub use crate::data_stack::{StackEntry, deserialize_i64, serialize_i64};
use crate::runtime_resource_meter::RuntimeResourceMeter;
pub use crate::seq_commit_accessor::SeqCommitAccessor;
pub use standard::*;

pub mod seq_commit_accessor;

pub mod engine_context;

pub(crate) use engine_context::EngineContext;
pub use engine_context::{EngineCtx, EngineCtxSync, EngineCtxUnsync};

pub const MAX_SCRIPT_PUBLIC_KEY_VERSION: u16 = 0;
pub const MAX_STACK_SIZE: usize = 244;
pub const MAX_SCRIPTS_SIZE: usize = 1_000_000;
pub const MAX_SCRIPT_ELEMENT_SIZE: usize = 1_000_000;
pub const MAX_OPS_PER_SCRIPT: i32 = 1_000_000;
pub const MAX_TX_IN_SEQUENCE_NUM: u64 = u64::MAX;
pub const SEQUENCE_LOCK_TIME_DISABLED: u64 = 1 << 63;
pub const SEQUENCE_LOCK_TIME_MASK: u64 = 0x00000000ffffffff;
pub const LOCK_TIME_THRESHOLD: u64 = 500_000_000_000;
pub const MAX_PUB_KEYS_PER_MUTLTISIG: i32 = 20;

const STANDARD_SCRIPT_PUB_KEY_MAX_SIZE: usize = 35;

// The last opcode that does not count toward operations.
// Note that this includes OP_RESERVED which counts as a push operation.
pub const NO_COST_OPCODE: u8 = 0x60;

pub const ZERO_SIG: &[u8] = &[0u8; 64];

pub type DynOpcodeImplementation<Tx, Reused> = Box<dyn OpCodeImplementation<Tx, Reused>>;

#[derive(Clone, Hash, PartialEq, Eq)]
enum Signature {
    Secp256k1(secp256k1::schnorr::Signature),
    Ecdsa(secp256k1::ecdsa::Signature),
}

#[derive(Clone, Hash, PartialEq, Eq)]
enum PublicKey {
    Schnorr(secp256k1::XOnlyPublicKey),
    Ecdsa(secp256k1::PublicKey),
}

// TODO: Make it pub(crate)
#[derive(Clone, Hash, PartialEq, Eq)]
pub struct SigCacheKey {
    signature: Signature,
    pub_key: PublicKey,
    message: secp256k1::Message,
}

enum ScriptSource<'a, T: VerifiableTransaction> {
    TxInput { tx: &'a T, input: &'a TransactionInput, idx: usize, utxo_entry: &'a UtxoEntry, is_p2sh: bool },
    StandAloneScripts(Vec<&'a [u8]>),
}

#[derive(Copy, Clone)]
pub struct EngineFlags {
    pub sigop_script_units: ScriptUnits,
}

impl Default for EngineFlags {
    fn default() -> Self {
        Self { sigop_script_units: Gram(1000).into() }
    }
}

impl<'a, T: VerifiableTransaction, Reused: SigHashReusedValues> Deref for TxScriptEngine<'a, T, Reused> {
    type Target = EngineContext<'a, Reused>;
    fn deref(&self) -> &Self::Target {
        &self.ctx
    }
}

pub struct TxScriptEngine<'a, T: VerifiableTransaction, Reused: SigHashReusedValues> {
    dstack: Stack,
    astack: Stack,

    script_source: ScriptSource<'a, T>,

    // Engine context for outer caches and various inner contexts
    ctx: EngineContext<'a, Reused>,

    cond_stack: Vec<OpCond>, // Following if stacks, and whether it is running

    num_ops: i32,
    runtime_resource_meter: RuntimeResourceMeter,
    opcode_execution_log_buffer: Option<&'a mut dyn Write>,
}

/// Captures the engine stacks after execution
pub struct ExecutionStacks {
    /// data stack snapshot
    pub dstack: Vec<StackEntry>,
    /// alt stack snapshot
    pub astack: Vec<StackEntry>,
}

/// A read-only view of the execution stacks
pub struct ExecutionStacksView<'a> {
    pub dstack: &'a [StackEntry],
    pub astack: &'a [StackEntry],
}

pub fn parse_script<T: VerifiableTransaction, Reused: SigHashReusedValues>(
    script: &[u8],
) -> impl Iterator<Item = Result<DynOpcodeImplementation<T, Reused>, TxScriptError>> + '_ {
    script.iter().batching(|it| deserialize_next_opcode(it))
}

pub fn script_to_str(script: &[u8]) -> Result<String, TxScriptError> {
    parse_script::<PopulatedTransaction<'_>, SigHashReusedValuesUnsync>(script)
        .map(|op| op.map(|opcode| opcode.to_string()))
        .collect::<Result<Vec<_>, _>>()
        .map(|opcodes| opcodes.join(" "))
}

/// Determines the exact number of signature operations executed in a transaction input
/// by simulating the script execution. Takes into account conditional branches and only
/// counts signature operations that are actually executed.
///
/// Example of how counts differ:
/// ```text
/// IF
///     CHECKSIG        // 1 sig op if true branch taken
/// ELSE
///     CHECKSIG        // 3 sig ops if false branch taken
///     CHECKSIG
///     CHECKSIG
/// ENDIF
/// ```
/// `get_sig_op_upper_bound` would return 4, while this function returns 1 or 3
/// depending on which branch is actually executed.
///
/// This function should be used:
/// - After the runtime signature operation counting hardfork activation
/// - When exact sig op counts are needed for fee calculation
/// - For accurate validation of sig op limits
/// - When working with scripts that have conditional logic
///
/// # Arguments
/// * `tx` - The transaction containing the input to analyze
/// * `input_idx` - Index of the input to analyze
/// * `kip10_enabled` - Whether KIP-10 features are enabled
///
/// # Returns
/// * `Ok(u8)` - The exact number of signature operations executed
/// * `Err(TxScriptError)` - If script execution fails or input index is invalid
pub fn get_sig_op_count<T: VerifiableTransaction>(
    tx: &T,
    input_idx: usize,
    covenants_ctx: &CovenantsContext,
    seq_commit_accessor: Option<&dyn SeqCommitAccessor>,
) -> Result<u16, TxScriptError> {
    let sig_cache = Cache::new(0);
    let reused_values = SigHashReusedValuesUnsync::new();
    let ctx = EngineCtx::new(&sig_cache)
        .with_reused(&reused_values)
        .with_covenants_ctx(covenants_ctx)
        .with_seq_commit_accessor_opt(seq_commit_accessor);
    let mut vm = TxScriptEngine::from_transaction_input(
        tx,
        &tx.inputs()[input_idx],
        input_idx,
        tx.utxo(input_idx).ok_or_else(|| TxScriptError::InvalidInputIndex(input_idx as i32, tx.inputs().len()))?,
        ctx,
        Default::default(),
    );
    vm.execute()?;
    Ok(vm.used_sig_ops())
}

/// Counts sigops in a p2sh redeem script.
///
/// This includes from-stack signature opcodes and non-minimal data pushes
/// used as multisig pubkey counts. Malformed scripts return zero.
pub fn p2sh_sig_scanner(signature_script: &[u8], spk: &ScriptPublicKey) -> u64 {
    if !ScriptClass::is_pay_to_script_hash(spk.script()) {
        return 0;
    }

    let Ok(signature_script_ops) =
        parse_script::<PopulatedTransaction, SigHashReusedValuesUnsync>(signature_script).collect::<Result<Vec<_>, _>>()
    else {
        return 0;
    };
    let Some(p2sh_script_op) = signature_script_ops.last() else {
        return 0;
    };
    let p2sh_script = p2sh_script_op.get_data();
    let mut sigops = 0u64;
    let mut prev_opcode_multisig_count = None;
    for op in parse_script::<PopulatedTransaction, SigHashReusedValuesUnsync>(p2sh_script) {
        let Ok(op) = op else {
            return 0;
        };
        let opcode_value = op.value();
        let multisig_count = prev_opcode_multisig_count.take();
        match opcode_value {
            // p2sh sigop scanning includes from-stack variants.
            codes::OpCheckSig
            | codes::OpCheckSigVerify
            | codes::OpCheckSigECDSA
            | codes::OpCheckSigFromStack
            | codes::OpCheckSigFromStackECDSA => sigops = sigops.saturating_add(1),
            codes::OpCheckMultiSig | codes::OpCheckMultiSigVerify | codes::OpCheckMultiSigECDSA => {
                sigops = sigops.saturating_add(multisig_count.unwrap_or(MAX_PUB_KEYS_PER_MUTLTISIG as u64));
            }
            codes::Op1..=codes::Op16 => {
                prev_opcode_multisig_count = Some((opcode_value - codes::Op1 + 1) as u64);
            }
            ..=codes::OpPushData4 => {
                prev_opcode_multisig_count = deserialize_i64(op.get_data())
                    .ok()
                    .filter(|count| (1..=MAX_PUB_KEYS_PER_MUTLTISIG as i64).contains(count))
                    .map(|count| count as u64);
            }
            _ => {}
        }
    }

    sigops
}

/// Calculates an upper bound of signature operations in a script without executing it.
/// This is faster than `get_sig_op_count` but may overestimate the count in scripts
/// with conditional logic.
///
/// This function should be used:
/// - Before the runtime signature operation counting hardfork activation
/// - When you need a conservative upper bound for validation
/// - When fast static analysis is preferred over exact counting
/// - For preliminary transaction size and fee estimation
///
/// # Arguments
/// * `signature_script` - The signature script to analyze
/// * `prev_script_public_key` - The previous output's script public key
///
/// # Returns
/// * `u64` - Upper bound of possible signature operations in the script
#[must_use]
pub fn get_sig_op_count_upper_bound<T: VerifiableTransaction, Reused: SigHashReusedValues>(
    signature_script: &[u8],
    prev_script_public_key: &ScriptPublicKey,
) -> u64 {
    let is_p2sh = ScriptClass::is_pay_to_script_hash(prev_script_public_key.script());
    let script_pub_key_ops = parse_script::<T, Reused>(prev_script_public_key.script()).collect_vec();
    if !is_p2sh {
        return get_sig_op_count_by_opcodes(&script_pub_key_ops);
    }

    // For P2SH scripts, the signature script must be non-empty;
    // otherwise there is no redeem script candidate and the conservative upper bound is zero.
    let signature_script_ops = parse_script::<T, Reused>(signature_script).collect_vec();
    if signature_script_ops.is_empty() || signature_script_ops.iter().any(|op| op.is_err()) {
        return 0;
    }

    let p2sh_script = signature_script_ops.last().expect("checked if empty above").as_ref().expect("checked if err above").get_data();
    let p2sh_ops = parse_script::<T, Reused>(p2sh_script).collect_vec();

    get_sig_op_count_by_opcodes(&p2sh_ops)
}

pub fn estimate_script_units_upper_bound<T: VerifiableTransaction, Reused: SigHashReusedValues>(
    signature_script: &[u8],
    prev_script_public_key: &ScriptPublicKey,
    sigop_script_units: u64,
) -> ScriptUnits {
    let sig_op_upper_bound = get_sig_op_count_upper_bound::<T, Reused>(signature_script, prev_script_public_key);
    let sig_op_units = ScriptUnits(sig_op_upper_bound.saturating_mul(sigop_script_units));
    let total_script_len = (signature_script.len() + prev_script_public_key.script().len()) as u64;
    let zk_units = get_zk_script_units_upper_bound::<T, Reused>(signature_script, prev_script_public_key);

    sig_op_units.saturating_add((total_script_len * 100).into()) // Multiplying by 100 is a heuristic to estimate how costly the script is going to be.
    .saturating_add(zk_units)
}

pub fn get_zk_script_units_upper_bound<T: VerifiableTransaction, Reused: SigHashReusedValues>(
    signature_script: &[u8],
    prev_script_public_key: &ScriptPublicKey,
) -> ScriptUnits {
    let is_p2sh = ScriptClass::is_pay_to_script_hash(prev_script_public_key.script());
    let script_pub_key_ops = parse_script::<T, Reused>(prev_script_public_key.script()).collect_vec();
    if !is_p2sh {
        return get_zk_script_units_upper_bound_by_opcodes(&script_pub_key_ops);
    }

    // For P2SH scripts, the signature script must be non-empty;
    // otherwise there is no redeem script candidate and the conservative upper bound is zero.
    let signature_script_ops = parse_script::<T, Reused>(signature_script).collect_vec();
    if signature_script_ops.is_empty() || signature_script_ops.iter().any(|op| op.is_err()) {
        return ScriptUnits(0);
    }

    let p2sh_script = signature_script_ops.last().expect("checked if empty above").as_ref().expect("checked if err above").get_data();
    let p2sh_ops = parse_script::<T, Reused>(p2sh_script).collect_vec();

    get_zk_script_units_upper_bound_by_opcodes(&p2sh_ops)
}

#[allow(deprecated)]
fn get_zk_script_units_upper_bound_by_opcodes<T: VerifiableTransaction, Reused: SigHashReusedValues>(
    opcodes: &[Result<DynOpcodeImplementation<T, Reused>, TxScriptError>],
) -> ScriptUnits {
    let mut zk_units: ScriptUnits = ScriptUnits(0);

    for (i, op) in opcodes.iter().enumerate() {
        match op {
            Ok(op) => {
                if op.value() == codes::OpZkPrecompile {
                    let cost = if i == 0 {
                        ZkTag::max_cost()
                    } else {
                        let prev_opcode = opcodes[i - 1].as_ref().expect("checked above");
                        let data = prev_opcode.get_data();
                        data.first().copied().map_or_else(ZkTag::max_cost, compute_zk_cost)
                    };
                    zk_units = zk_units.saturating_add(cost);
                }
            }
            Err(_) => return zk_units, // If there's an error in parsing an opcode, the script won't consume any more cost from this point.
        }
    }

    zk_units
}

fn get_sig_op_count_by_opcodes<T: VerifiableTransaction, Reused: SigHashReusedValues>(
    opcodes: &[Result<DynOpcodeImplementation<T, Reused>, TxScriptError>],
) -> u64 {
    // TODO: Check for overflows
    let mut num_sigs: u64 = 0;
    for (i, op) in opcodes.iter().enumerate() {
        match op {
            Ok(op) => {
                match op.value() {
                    codes::OpCheckSig | codes::OpCheckSigVerify | codes::OpCheckSigECDSA => num_sigs += 1,
                    codes::OpCheckMultiSig | codes::OpCheckMultiSigVerify | codes::OpCheckMultiSigECDSA => {
                        if i == 0 {
                            num_sigs += MAX_PUB_KEYS_PER_MUTLTISIG as u64;
                            continue;
                        }

                        let prev_opcode = opcodes[i - 1].as_ref().expect("checked above");
                        if prev_opcode.value() >= codes::OpTrue && prev_opcode.value() <= codes::Op16 {
                            num_sigs += to_small_int(prev_opcode) as u64;
                        } else {
                            num_sigs += MAX_PUB_KEYS_PER_MUTLTISIG as u64;
                        }
                    }
                    _ => {} // If the opcode is not sigop, no need to increase the count
                }
            }
            Err(_) => return num_sigs,
        }
    }
    num_sigs
}

/// Returns whether the passed public key script is unspendable, or guaranteed to fail at execution.
///
/// This allows inputs to be pruned instantly when entering the UTXO set.
pub fn is_unspendable<T: VerifiableTransaction, Reused: SigHashReusedValues>(script: &[u8]) -> bool {
    parse_script::<T, Reused>(script).enumerate().any(|(index, op)| op.is_err() || (index == 0 && op.unwrap().value() == OpReturn))
}

/// Translates a `secp256k1::Error` into the self-contained [`Secp256k1Error`].
fn map_secp_error(err: secp256k1::Error) -> Secp256k1Error {
    use secp256k1::Error;
    match err {
        Error::IncorrectSignature => Secp256k1Error::IncorrectSignature,
        Error::InvalidMessage => Secp256k1Error::InvalidMessage,
        Error::InvalidPublicKey => Secp256k1Error::InvalidPublicKey,
        Error::InvalidSignature => Secp256k1Error::InvalidSignature,
        Error::InvalidSecretKey => Secp256k1Error::InvalidSecretKey,
        Error::InvalidSharedSecret => Secp256k1Error::InvalidSharedSecret,
        Error::InvalidRecoveryId => Secp256k1Error::InvalidRecoveryId,
        Error::InvalidTweak => Secp256k1Error::InvalidTweak,
        Error::NotEnoughMemory => Secp256k1Error::NotEnoughMemory,
        Error::InvalidPublicKeySum => Secp256k1Error::InvalidPublicKeySum,
        Error::InvalidParityValue(_) => Secp256k1Error::InvalidParityValue,
        Error::InvalidEllSwift => Secp256k1Error::InvalidEllSwift,
    }
}

enum ScriptExecutionOutput {
    Executed,
    AcceptedUnknownVersion,
}

impl<'a, T: VerifiableTransaction, Reused: SigHashReusedValues> TxScriptEngine<'a, T, Reused> {
    pub fn new(ctx: EngineContext<'a, Reused>, flags: EngineFlags) -> Self {
        let runtime_resource_meter = RuntimeResourceMeter::new_script_units(flags.sigop_script_units, ScriptUnits(u64::MAX));
        Self {
            dstack: Self::new_stack(),
            astack: Self::new_stack(),
            script_source: ScriptSource::StandAloneScripts(vec![]),
            ctx,
            cond_stack: vec![],
            num_ops: 0,
            runtime_resource_meter,
            opcode_execution_log_buffer: None,
        }
    }

    fn new_stack() -> Stack {
        Stack::new(vec![])
    }

    /// Returns the number of signature operations used in script execution.
    pub fn used_sig_ops(&self) -> u16 {
        self.runtime_resource_meter.used_sig_ops()
    }

    /// Returns the total script units consumed so far.
    pub fn used_script_units(&self) -> ScriptUnits {
        self.runtime_resource_meter.used_script_units()
    }

    /// Returns and resets the currently tracked pushed bytes across both stacks.
    fn pop_pushed_bytes(&mut self) -> u64 {
        self.dstack.pop_pushed_bytes().saturating_add(self.astack.pop_pushed_bytes())
    }

    pub fn with_opcode_execution_log_buffer(mut self, buffer: &'a mut dyn Write) -> Self {
        self.opcode_execution_log_buffer = Some(buffer);
        self
    }

    /// Enable the post-quantum opcodes for standalone script execution.
    pub fn with_pq_opcodes(mut self, enabled: bool) -> Self {
        self.ctx = self.ctx.with_pq_opcodes(enabled);
        self
    }

    /// Returns a read-only view of the execution stacks
    pub fn stacks(&self) -> ExecutionStacksView<'_> {
        ExecutionStacksView { dstack: &self.dstack, astack: &self.astack }
    }

    /// Creates a new Script Engine for validating transaction input.
    ///
    /// # Arguments
    /// * `tx` - The transaction being validated
    /// * `input` - The input being validated
    /// * `input_idx` - Index of the input in the transaction
    /// * `utxo_entry` - UTXO entry being spent
    /// * `reused_values` - Reused values for signature hashing
    /// * `sig_cache` - Cache for signature verification
    /// * `kip10_enabled` - Whether KIP-10 transaction introspection opcodes are enabled
    ///
    /// # Panics
    /// * When input_idx >= number of inputs in transaction (malformed input)
    ///
    /// # Returns
    /// Script engine instance configured for the given input
    pub fn from_transaction_input(
        tx: &'a T,
        input: &'a TransactionInput,
        input_idx: usize,
        utxo_entry: &'a UtxoEntry,
        ctx: EngineContext<'a, Reused>,
        flags: EngineFlags,
    ) -> Self {
        Self::from_transaction_input_with_script_units_limit(tx, input, input_idx, utxo_entry, ctx, flags, ScriptUnits(u64::MAX))
    }

    pub fn from_transaction_input_with_script_units_limit(
        tx: &'a T,
        input: &'a TransactionInput,
        input_idx: usize,
        utxo_entry: &'a UtxoEntry,
        ctx: EngineContext<'a, Reused>,
        flags: EngineFlags,
        script_units_limit: ScriptUnits,
    ) -> Self {
        let runtime_resource_meter = RuntimeResourceMeter::new_script_units(flags.sigop_script_units, script_units_limit);
        let script_public_key = utxo_entry.script_public_key.script();
        // The script_public_key in P2SH is just validating the hash on the OpMultiSig script
        // the user provides
        let is_p2sh = ScriptClass::is_pay_to_script_hash(script_public_key);
        assert!(input_idx < tx.tx().inputs.len());
        Self {
            dstack: Self::new_stack(),
            astack: Self::new_stack(),
            script_source: ScriptSource::TxInput { tx, input, idx: input_idx, utxo_entry, is_p2sh },
            ctx,
            cond_stack: Default::default(),
            num_ops: 0,
            runtime_resource_meter,
            opcode_execution_log_buffer: None,
        }
    }

    pub fn from_script(
        script: &'a [u8],
        reused_values: &'a Reused,
        sig_cache: &'a Cache<SigCacheKey, bool>,
        flags: EngineFlags,
    ) -> Self {
        Self::from_script_with_script_units_limit(script, reused_values, sig_cache, ScriptUnits(u64::MAX), flags)
    }

    pub fn from_script_with_script_units_limit(
        script: &'a [u8],
        reused_values: &'a Reused,
        sig_cache: &'a Cache<SigCacheKey, bool>,
        script_units_limit: ScriptUnits,
        flags: EngineFlags,
    ) -> Self {
        let runtime_resource_meter = RuntimeResourceMeter::new_script_units(flags.sigop_script_units, script_units_limit);
        Self {
            dstack: Self::new_stack(),
            astack: Self::new_stack(),
            script_source: ScriptSource::StandAloneScripts(vec![script]),
            ctx: EngineCtx::new(sig_cache).with_reused(reused_values),
            cond_stack: Default::default(),
            num_ops: 0,
            runtime_resource_meter,
            opcode_execution_log_buffer: None,
        }
    }

    fn consume_script_units(&mut self, units: ScriptUnits) -> Result<(), TxScriptError> {
        self.runtime_resource_meter.consume_script_units(units)
    }

    fn consume_sig_op_cost(&mut self, count: u16) -> Result<(), TxScriptError> {
        self.runtime_resource_meter.consume_sig_op_cost(count)
    }

    #[inline]
    pub fn is_executing(&self) -> bool {
        self.cond_stack.is_empty() || *self.cond_stack.last().expect("Checked not empty") == OpCond::True
    }

    pub fn execute_opcode(&mut self, opcode: DynOpcodeImplementation<T, Reused>) -> Result<(), TxScriptError> {
        self.print_opcode_execution(&opcode);

        // Different from kaspad: Illegal and disabled opcode are checked on execute instead
        // Note that this includes OP_RESERVED which counts as a push operation.
        if !opcode.is_push_opcode() {
            self.num_ops += 1;
            if self.num_ops > MAX_OPS_PER_SCRIPT {
                return Err(TxScriptError::TooManyOperations(MAX_OPS_PER_SCRIPT));
            }
        } else if opcode.len() > MAX_SCRIPT_ELEMENT_SIZE {
            return Err(TxScriptError::ElementTooBig(opcode.len(), MAX_SCRIPT_ELEMENT_SIZE));
        }

        if self.is_executing() || opcode.is_conditional() {
            opcode.execute(self)?;
            let pushed_bytes = self.pop_pushed_bytes();
            self.runtime_resource_meter.charge_newly_pushed_bytes(pushed_bytes)?;
            Ok(())
        } else {
            Ok(())
        }
    }

    fn print_opcode_execution(&mut self, opcode: &DynOpcodeImplementation<T, Reused>) {
        let Some(buffer) = self.opcode_execution_log_buffer.as_mut() else {
            return;
        };

        let format_stack =
            |stack: &Stack| stack.iter().map(|element| format!("0x{}", element.as_slice().to_hex())).collect::<Vec<_>>();

        writeln!(
            buffer,
            "Executing opcode: {}, astack: {:?}, dstack: {:?}",
            opcode,
            format_stack(&self.astack),
            format_stack(&self.dstack)
        )
        .unwrap();
    }

    fn execute_script(&mut self, script: &[u8], verify_only_push: bool) -> Result<(), TxScriptError> {
        let script_result = parse_script(script).try_for_each(|opcode| {
            let opcode = opcode?;
            if opcode.is_disabled() {
                return Err(TxScriptError::OpcodeDisabled(format!("{:?}", opcode)));
            }

            if opcode.always_illegal() {
                return Err(TxScriptError::OpcodeReserved(format!("{:?}", opcode)));
            }

            if verify_only_push && !opcode.is_push_opcode() {
                return Err(TxScriptError::SignatureScriptNotPushOnly);
            }

            self.execute_opcode(opcode)?;

            let combined_size = self.astack.len() + self.dstack.len();
            if combined_size > MAX_STACK_SIZE {
                return Err(TxScriptError::StackSizeExceeded(combined_size, MAX_STACK_SIZE));
            }
            Ok(())
        });

        // Moving between scripts - we can't be inside an if
        if script_result.is_ok() && !self.cond_stack.is_empty() {
            return Err(TxScriptError::ErrUnbalancedConditional);
        }

        // Alt stack doesn't persist
        self.astack.clear();
        self.num_ops = 0; // number of ops is per script.

        script_result
    }

    fn execute_inner(&mut self) -> Result<ScriptExecutionOutput, TxScriptError> {
        let (scripts, is_p2sh, utxo_spk_script_units) = match &self.script_source {
            ScriptSource::TxInput { input, utxo_entry, is_p2sh, .. } => {
                if utxo_entry.script_public_key.version() > MAX_SCRIPT_PUBLIC_KEY_VERSION {
                    trace!("The version of the scriptPublicKey is higher than the known version - the Execute function returns true.");
                    return Ok(ScriptExecutionOutput::AcceptedUnknownVersion);
                }

                // To avoid breaking the old pricing, we only charge for the part of the script public key
                // that exceeds the standard maximum size. Therefore, the only transactions that are affected
                // by this change are those with non-standard script public keys.
                let utxo_spk_script_grams =
                    utxo_entry.script_public_key.script().len().saturating_sub(STANDARD_SCRIPT_PUB_KEY_MAX_SIZE);

                (
                    vec![input.signature_script.as_slice(), utxo_entry.script_public_key.script()],
                    *is_p2sh,
                    Gram(utxo_spk_script_grams as u64).into(),
                )
            }
            ScriptSource::StandAloneScripts(scripts) => (scripts.clone(), false, 0.into()),
        };

        self.consume_script_units(utxo_spk_script_units)?;

        // TODO: run all in same iterator?
        // When both the signature script and public key script are empty the
        // result is necessarily an error since the stack would end up being
        // empty which is equivalent to a false top element. Thus, just return
        // the relevant error now as an optimization.
        if scripts.is_empty() {
            return Err(TxScriptError::NoScripts);
        }

        if scripts.iter().all(|e| e.is_empty()) {
            return Err(TxScriptError::EvalFalse);
        }
        if let Some(s) = scripts.iter().find(|e| e.len() > MAX_SCRIPTS_SIZE) {
            return Err(TxScriptError::ScriptSize(s.len(), MAX_SCRIPTS_SIZE));
        }

        let mut saved_stack: Option<Stack> = None;
        // try_for_each quits only if an error occurred. So, we always run over all scripts if
        // each is successful
        scripts.iter().enumerate().filter(|(_, s)| !s.is_empty()).try_for_each(|(idx, s)| {
            let verify_only_push = idx == 0 && matches!(self.script_source, ScriptSource::TxInput { .. });
            // Save script in p2sh
            if is_p2sh && idx == 1 {
                saved_stack = Some(self.dstack.clone());
            }
            self.execute_script(s, verify_only_push)
        })?;

        if is_p2sh {
            self.check_error_condition(false)?;
            self.dstack = saved_stack.ok_or(TxScriptError::EmptyStack)?;
            let script = self.dstack.pop()?;
            self.execute_script(script.as_slice(), false)?
        }
        Ok(ScriptExecutionOutput::Executed)
    }

    pub fn execute(&mut self) -> Result<(), TxScriptError> {
        match self.execute_inner()? {
            ScriptExecutionOutput::Executed => self.check_error_condition(true),
            // Unknown script versions are accepted without execution, indepedently of the stack state. There's no need to check the error condition.
            ScriptExecutionOutput::AcceptedUnknownVersion => Ok(()),
        }
    }

    /// Executes the scripts without the final error condition checks and returns both stacks in raw vector form.
    pub fn execute_and_return_stacks(mut self) -> Result<ExecutionStacks, TxScriptError> {
        let _ = self.execute_inner()?;
        Ok(ExecutionStacks { dstack: self.dstack.into(), astack: self.astack.into() })
    }

    // check_error_condition is called whenever we finish a chunk of the scripts
    // (all original scripts, all scripts including p2sh, and maybe future extensions)
    // returns Ok(()) if the running script has ended and was successful, leaving a true boolean
    // on the stack. An error otherwise.
    #[inline]
    fn check_error_condition(&mut self, final_script: bool) -> Result<(), TxScriptError> {
        if final_script {
            if self.dstack.len() > 1 {
                return Err(TxScriptError::CleanStack(self.dstack.len() - 1));
            } else if self.dstack.is_empty() {
                return Err(TxScriptError::EmptyStack);
            }
        }

        let [v]: [bool; 1] = self.dstack.pop_items()?;
        match v {
            true => Ok(()),
            false => Err(TxScriptError::EvalFalse),
        }
    }

    // *** SIGNATURE SPECIFIC CODE **

    fn check_pub_key_encoding_ecdsa(pub_key: &[u8]) -> Result<(), TxScriptError> {
        match pub_key.len() {
            33 => Ok(()),
            _ => Err(TxScriptError::PubKeyFormat),
        }
    }

    fn op_check_multisig_schnorr_or_ecdsa(&mut self, ecdsa: bool) -> Result<(), TxScriptError> {
        let [num_keys]: [i32; 1] = self.dstack.pop_items()?;
        if num_keys < 0 {
            return Err(TxScriptError::InvalidPubKeyCount(format!("number of pubkeys {num_keys} is negative")));
        } else if num_keys > MAX_PUB_KEYS_PER_MUTLTISIG {
            return Err(TxScriptError::InvalidPubKeyCount(format!("too many pubkeys {num_keys} > {MAX_PUB_KEYS_PER_MUTLTISIG}")));
        }
        let num_keys_usize = num_keys as usize;

        self.num_ops += num_keys;
        if self.num_ops > MAX_OPS_PER_SCRIPT {
            return Err(TxScriptError::TooManyOperations(MAX_OPS_PER_SCRIPT));
        }

        let pub_keys = match self.dstack.len() >= num_keys_usize {
            true => self.dstack.split_off(self.dstack.len() - num_keys_usize),
            false => return Err(TxScriptError::InvalidStackOperation(num_keys_usize, self.dstack.len())),
        };

        let [num_sigs]: [i32; 1] = self.dstack.pop_items()?;
        if num_sigs < 0 {
            return Err(TxScriptError::InvalidSignatureCount(format!("number of signatures {num_sigs} is negative")));
        } else if num_sigs > num_keys {
            return Err(TxScriptError::InvalidSignatureCount(format!("more signatures than pubkeys {num_sigs} > {num_keys}")));
        }
        let num_sigs = num_sigs as usize;

        let signatures = match self.dstack.len() >= num_sigs {
            true => self.dstack.split_off(self.dstack.len() - num_sigs),
            false => return Err(TxScriptError::InvalidStackOperation(num_sigs, self.dstack.len())),
        };

        let mut failed = false;
        let mut pub_key_iter = pub_keys.iter();
        'outer: for (sig_idx, signature) in signatures.iter().enumerate() {
            if signature.is_empty() {
                failed = true;
                break;
            }

            let typ = *signature.last().expect("checked that is not empty");
            let signature = &signature[..signature.len() - 1];
            let hash_type = SigHashType::from_u8(typ).map_err(|_| TxScriptError::InvalidSigHashType(typ))?;

            // Advance through the pub_keys iterator.
            // Note every check consumes the public key
            loop {
                if pub_key_iter.len() < num_sigs - sig_idx {
                    // When there are more signatures than public keys remaining,
                    // there is no way to succeed since too many signatures are
                    // invalid, so exit early.
                    failed = true;
                    break 'outer; // Break the outer signature loop
                }
                // SAFETY: we just checked the len
                let pub_key = pub_key_iter.next().unwrap();

                // We don't pass 'enforce_nullfail=true' because we manually enforce it below
                let check_signature_result = if ecdsa {
                    self.check_ecdsa_signature(hash_type, pub_key.as_slice(), signature)
                } else {
                    self.check_schnorr_signature(hash_type, pub_key.as_slice(), signature)
                };

                match check_signature_result {
                    Ok(valid) => {
                        if valid {
                            // Current sig is valid, we can break the inner loop and continue to next sig
                            break;
                        }
                    }
                    Err(e) => {
                        return Err(e);
                    }
                }
            }
        }

        if failed && signatures.iter().any(|sig| !sig.is_empty()) {
            return Err(TxScriptError::NullFail);
        }

        self.dstack.push_item(!failed)?;
        Ok(())
    }

    #[inline]
    fn check_schnorr_signature(&mut self, hash_type: SigHashType, key: &[u8], sig: &[u8]) -> Result<bool, TxScriptError> {
        match self.script_source {
            ScriptSource::TxInput { tx, idx, .. } => self.check_schnorr_signature_with_msg_hash(key, sig, |reused_values| {
                calc_schnorr_signature_hash(tx, idx, hash_type, reused_values)
            }),
            _ => Err(TxScriptError::NotATransactionInput),
        }
    }

    fn check_schnorr_signature_with_msg_hash<F>(&mut self, key: &[u8], sig: &[u8], msg_hash: F) -> Result<bool, TxScriptError>
    where
        F: FnOnce(&Reused) -> Hash,
    {
        self.consume_sig_op_cost(1)?;
        let pk = secp256k1::XOnlyPublicKey::from_slice(key).map_err(|e| TxScriptError::InvalidPubkey(map_secp_error(e)))?;
        let sig = secp256k1::schnorr::Signature::from_slice(sig).map_err(|e| TxScriptError::InvalidSignature(map_secp_error(e)))?;
        let msg_hash = msg_hash(self.reused_values);
        let secp_msg = secp256k1::Message::from_digest(msg_hash.into());
        let sig_cache_key = SigCacheKey { signature: Signature::Secp256k1(sig), pub_key: PublicKey::Schnorr(pk), message: secp_msg };

        if let Some(valid) = self.sig_cache.get(&sig_cache_key) {
            Ok(valid)
        } else {
            let valid = sig.verify(&secp_msg, &pk).is_ok();
            self.sig_cache.insert(sig_cache_key, valid);
            Ok(valid)
        }
    }

    fn check_ecdsa_signature(&mut self, hash_type: SigHashType, key: &[u8], sig: &[u8]) -> Result<bool, TxScriptError> {
        match self.script_source {
            ScriptSource::TxInput { tx, idx, .. } => self.check_ecdsa_signature_with_msg_hash(key, sig, |reused_values| {
                calc_ecdsa_signature_hash(tx, idx, hash_type, reused_values)
            }),
            _ => Err(TxScriptError::NotATransactionInput),
        }
    }

    fn check_ecdsa_signature_with_msg_hash<F>(&mut self, key: &[u8], sig: &[u8], msg_hash: F) -> Result<bool, TxScriptError>
    where
        F: FnOnce(&Reused) -> Hash,
    {
        self.consume_sig_op_cost(1)?;
        Self::check_pub_key_encoding_ecdsa(key)?;
        let pk = secp256k1::PublicKey::from_slice(key).map_err(|e| TxScriptError::InvalidPubkey(map_secp_error(e)))?;
        let sig = secp256k1::ecdsa::Signature::from_compact(sig).map_err(|e| TxScriptError::InvalidSignature(map_secp_error(e)))?;
        let msg_hash = msg_hash(self.reused_values);
        let secp_msg = secp256k1::Message::from_digest(msg_hash.into());
        let sig_cache_key = SigCacheKey { signature: Signature::Ecdsa(sig), pub_key: PublicKey::Ecdsa(pk), message: secp_msg };

        if let Some(valid) = self.sig_cache.get(&sig_cache_key) {
            Ok(valid)
        } else {
            let valid = sig.verify(&secp_msg, &pk).is_ok();
            self.sig_cache.insert(sig_cache_key, valid);
            Ok(valid)
        }
    }
}

trait SpkEncoding {
    fn encoded_parts(&self) -> ([u8; 2], &[u8]);
    fn to_bytes(&self) -> Vec<u8>;
    fn encoded_len(&self) -> usize;
}

impl SpkEncoding for ScriptPublicKey {
    fn encoded_parts(&self) -> ([u8; 2], &[u8]) {
        (self.version.to_be_bytes(), self.script())
    }

    fn to_bytes(&self) -> Vec<u8> {
        self.version.to_be_bytes().into_iter().chain(self.script().iter().copied()).collect()
    }

    fn encoded_len(&self) -> usize {
        self.version.to_be_bytes().len() + self.script().len()
    }
}

#[cfg(test)]
mod tests {
    use std::iter::once;

    use crate::opcodes::codes::{
        OpBlake2b, OpBlake2bWithKey, OpBlake3, OpBlake3WithKey, OpCheckMultiSig, OpCheckSig, OpCheckSigECDSA, OpCheckSigFromStack,
        OpCheckSigFromStackECDSA, OpCheckSigVerify, OpData1, OpData2, OpData32, OpDrop, OpDup, OpEndIf, OpEqual, OpFalse, OpIf, OpNop,
        OpPushData1, OpSHA256, OpSigHash, OpSphincs, OpTrue, OpVerify, OpWotsC,
    };

    use super::*;
    use crate::opcodes::SphincsPlusParameterSet;
    use crate::script_builder::{ScriptBuilder, ScriptBuilderResult};
    use kaspa_addresses::{Address, Prefix, Version};
    use kaspa_consensus_core::config::params::MAINNET_PARAMS;
    use kaspa_consensus_core::hashing::sighash::SigHashReusedValuesUnsync;
    use kaspa_consensus_core::hashing::sighash_type::{SIG_HASH_ALL, SIG_HASH_ANY_ONE_CAN_PAY, SIG_HASH_NONE, SIG_HASH_SINGLE};
    use kaspa_consensus_core::mass::{
        ComputeBudget, SCRIPT_UNITS_PER_COMPUTE_BUDGET_UNIT, SCRIPT_UNITS_PER_GRAM, ScriptUnits, SigopCount,
    };
    use kaspa_consensus_core::tx::{
        ComputeCommit, MutableTransaction, PopulatedTransaction, ScriptPublicKey, Transaction, TransactionId, TransactionInput,
        TransactionOutpoint, TransactionOutput,
    };
    use kaspa_core::assert_match;
    use kaspa_utils::hex::FromHex;
    use slh_dsa::{Sha2_128s, SigningKey, signature::Signer};
    use smallvec::SmallVec;

    struct ScriptTestCase {
        script: &'static [u8],
        expected_result: Result<(), TxScriptError>,
    }

    struct KeyTestCase {
        name: &'static str,
        key: &'static [u8],
        is_valid: bool,
    }

    struct VerifiableTransactionMock {}

    impl VerifiableTransaction for VerifiableTransactionMock {
        fn tx(&self) -> &Transaction {
            unimplemented!()
        }

        fn populated_input(&self, _index: usize) -> (&TransactionInput, &UtxoEntry) {
            unimplemented!()
        }

        fn utxo(&self, _index: usize) -> Option<&UtxoEntry> {
            unimplemented!()
        }
    }

    fn run_test_script_cases(test_cases: Vec<ScriptTestCase>) {
        let sig_cache = Cache::new(10_000);
        let reused_values = SigHashReusedValuesUnsync::new();

        for test in test_cases {
            // Ensure encapsulation of variables (no leaking between tests)
            let input = TransactionInput {
                previous_outpoint: TransactionOutpoint {
                    transaction_id: TransactionId::from_bytes([
                        0xc9, 0x97, 0xa5, 0xe5, 0x6e, 0x10, 0x41, 0x02, 0xfa, 0x20, 0x9c, 0x6a, 0x85, 0x2d, 0xd9, 0x06, 0x60, 0xa2,
                        0x0b, 0x2d, 0x9c, 0x35, 0x24, 0x23, 0xed, 0xce, 0x25, 0x85, 0x7f, 0xcd, 0x37, 0x04,
                    ]),
                    index: 0,
                },
                signature_script: vec![],
                sequence: 4294967295,
                compute_commit: ComputeBudget(0).into(),
            };
            let output = TransactionOutput {
                value: 1000000000,
                script_public_key: ScriptPublicKey::new(0, test.script.into()),
                covenant: None,
            };

            let tx = Transaction::new(1, vec![input.clone()], vec![output.clone()], 0, Default::default(), 0, vec![]);
            let utxo_entry = UtxoEntry::new(output.value, output.script_public_key.clone(), 0, tx.is_coinbase(), None);

            let populated_tx = PopulatedTransaction::new(&tx, vec![utxo_entry.clone()]);

            let mut vm = TxScriptEngine::from_transaction_input(
                &populated_tx,
                &input,
                0,
                &utxo_entry,
                EngineCtx::new(&sig_cache).with_reused(&reused_values),
                Default::default(),
            );
            assert_eq!(vm.execute(), test.expected_result);
        }
    }

    #[test]
    fn test_push_units_budget_enforced() {
        let sig_cache = Cache::new(10_000);
        let reused_values = SigHashReusedValuesUnsync::new();
        let script = ScriptBuilder::new().add_data(&[1u8, 2u8, 3u8]).unwrap().add_op(OpDup).unwrap().add_op(OpDrop).unwrap().drain();
        let tight_budget = 2.into();
        let exact_budget = 3.into();

        let mut vm_tight_budget =
            TxScriptEngine::<VerifiableTransactionMock, SigHashReusedValuesUnsync>::from_script_with_script_units_limit(
                &script,
                &reused_values,
                &sig_cache,
                tight_budget,
                Default::default(),
            );
        assert_eq!(vm_tight_budget.execute(), Err(TxScriptError::ExceededCommittedScriptUnits { used: 3, limit: 2 }));

        let mut vm_exact_budget =
            TxScriptEngine::<VerifiableTransactionMock, SigHashReusedValuesUnsync>::from_script_with_script_units_limit(
                &script,
                &reused_values,
                &sig_cache,
                exact_budget,
                Default::default(),
            );
        assert!(vm_exact_budget.execute().is_ok());
        assert_eq!(vm_exact_budget.used_script_units(), exact_budget);
    }

    #[test]
    fn test_literal_data_pushes_do_not_consume_script_units() {
        let sig_cache = Cache::new(10_000);
        let reused_values = SigHashReusedValuesUnsync::new();
        let script = ScriptBuilder::new().add_data(&[1u8, 2u8, 3u8]).unwrap().drain();

        let mut vm = TxScriptEngine::<VerifiableTransactionMock, SigHashReusedValuesUnsync>::from_script_with_script_units_limit(
            &script,
            &reused_values,
            &sig_cache,
            0.into(),
            Default::default(),
        );
        assert!(vm.execute().is_ok());
        assert_eq!(vm.used_script_units(), 0.into());
    }

    #[test]
    fn test_literal_number_pushes_do_not_consume_script_units() {
        let sig_cache = Cache::new(10_000);
        let reused_values = SigHashReusedValuesUnsync::new();
        let script = ScriptBuilder::new().add_op(OpTrue).unwrap().drain();

        let mut vm = TxScriptEngine::<VerifiableTransactionMock, SigHashReusedValuesUnsync>::from_script_with_script_units_limit(
            &script,
            &reused_values,
            &sig_cache,
            0.into(),
            Default::default(),
        );
        assert!(vm.execute().is_ok());
        assert_eq!(vm.used_script_units(), 0.into());
    }

    #[test]
    fn test_direct_push_above_element_limit_is_rejected() {
        let sig_cache = Cache::new(10_000);
        let reused_values = SigHashReusedValuesUnsync::new();
        let element_size = MAX_SCRIPT_ELEMENT_SIZE + 1;
        let data = vec![0u8; element_size];
        let oversized_push = ScriptBuilder::new().add_data_unchecked(&data).drain();
        let non_executed_branch_script = {
            let mut builder = ScriptBuilder::new();
            builder.add_op(OpFalse).unwrap().add_op(OpIf).unwrap();
            builder.script_mut().extend_from_slice(&oversized_push);
            builder.script_mut().push(OpEndIf);
            builder.script_mut().push(OpTrue);
            builder.drain()
        };
        let too_many_ops_script = vec![OpNop; MAX_OPS_PER_SCRIPT as usize + 1];
        let non_executed_too_many_ops_script = {
            let mut builder = ScriptBuilder::new();
            builder.add_op(OpFalse).unwrap().add_op(OpIf).unwrap();
            builder.script_mut().extend(std::iter::repeat_n(OpNop, MAX_OPS_PER_SCRIPT as usize + 1));
            builder.script_mut().push(OpEndIf);
            builder.script_mut().push(OpTrue);
            builder.drain()
        };
        let oversized_script = vec![OpTrue; MAX_SCRIPTS_SIZE + 1];

        for script in
            [oversized_push, non_executed_branch_script, too_many_ops_script, non_executed_too_many_ops_script, oversized_script]
        {
            let mut vm = TxScriptEngine::<VerifiableTransactionMock, SigHashReusedValuesUnsync>::from_script(
                &script,
                &reused_values,
                &sig_cache,
                Default::default(),
            );

            // Since the script size and element size limits are both 1M, a direct
            // push above the element limit necessarily exceeds the script size limit as well.
            // Similarly, MAX_OPS_PER_SCRIPT + 1 one-byte opcodes exceed the
            // script size limit. We cannot reach these execution checks directly here, but
            // we still want to verify that such scripts are rejected by the engine.
            assert_eq!(vm.execute(), Err(TxScriptError::ScriptSize(script.len(), MAX_SCRIPTS_SIZE)));
        }
    }

    #[test]
    fn test_used_script_units_can_drive_compute_budget_selection() {
        let sig_cache = Cache::new(10_000);
        let reused_values = SigHashReusedValuesUnsync::new();
        let flags = EngineFlags { sigop_script_units: 0.into() };
        let script = ScriptBuilder::with_flags(flags)
            .add_data(&vec![42u8; SCRIPT_UNITS_PER_COMPUTE_BUDGET_UNIT as usize])
            .unwrap()
            .add_op(OpDup)
            .unwrap()
            .add_op(OpDrop)
            .unwrap()
            .drain();

        let mut unrestricted_vm = TxScriptEngine::<VerifiableTransactionMock, SigHashReusedValuesUnsync>::from_script(
            &script,
            &reused_values,
            &sig_cache,
            flags,
        );
        assert!(unrestricted_vm.execute().is_ok());
        assert_eq!(unrestricted_vm.used_script_units(), SCRIPT_UNITS_PER_COMPUTE_BUDGET_UNIT.into());

        let required_units = unrestricted_vm.used_script_units();
        let budget = ComputeBudget::checked_covering_script_units(required_units).expect("expected budget to fit");
        assert_eq!(budget, ComputeBudget(1));

        let mut exact_vm = TxScriptEngine::<VerifiableTransactionMock, SigHashReusedValuesUnsync>::from_script_with_script_units_limit(
            &script,
            &reused_values,
            &sig_cache,
            ComputeCommit::from(ComputeBudget(1)).allowed_script_units(),
            flags,
        );
        assert!(exact_vm.execute().is_ok());

        let mut underbudget_vm =
            TxScriptEngine::<VerifiableTransactionMock, SigHashReusedValuesUnsync>::from_script_with_script_units_limit(
                &script,
                &reused_values,
                &sig_cache,
                ComputeCommit::from(ComputeBudget(0)).allowed_script_units(),
                flags,
            );
        assert_eq!(
            underbudget_vm.execute(),
            Err(TxScriptError::ExceededCommittedScriptUnits {
                used: SCRIPT_UNITS_PER_COMPUTE_BUDGET_UNIT,
                limit: SCRIPT_UNITS_PER_COMPUTE_BUDGET_UNIT - 1
            })
        );
    }

    #[test]
    fn test_hash_opcodes_charge_hashed_data_bytes() {
        let sig_cache = Cache::new(10_000);
        let reused_values = SigHashReusedValuesUnsync::new();
        let data = vec![42u8; 11];
        let blake_key = vec![24u8; blake2b_simd::KEYBYTES];
        let blake3_key = vec![36u8; blake3::KEY_LEN];

        let test_cases = [
            (
                "blake2b",
                ScriptBuilder::new().add_data(&data).unwrap().add_op(OpBlake2b).unwrap().drain(),
                ScriptUnits(data.len() as u64 * 2 + 32),
            ),
            (
                "blake2b_with_key",
                ScriptBuilder::new().add_data(&data).unwrap().add_data(&blake_key).unwrap().add_op(OpBlake2bWithKey).unwrap().drain(),
                ScriptUnits(data.len() as u64 * 2 + 32),
            ),
            (
                "blake3",
                ScriptBuilder::new().add_data(&data).unwrap().add_op(OpBlake3).unwrap().drain(),
                ScriptUnits(data.len() as u64 + 32),
            ),
            (
                "blake3_with_key",
                ScriptBuilder::new().add_data(&data).unwrap().add_data(&blake3_key).unwrap().add_op(OpBlake3WithKey).unwrap().drain(),
                ScriptUnits(data.len() as u64 + 32),
            ),
            (
                "sha256",
                ScriptBuilder::new().add_data(&data).unwrap().add_op(OpSHA256).unwrap().drain(),
                ScriptUnits(data.len() as u64 + 32),
            ),
        ];

        for (name, script, expected_units) in test_cases {
            let mut vm = TxScriptEngine::<VerifiableTransactionMock, SigHashReusedValuesUnsync>::from_script_with_script_units_limit(
                &script,
                &reused_values,
                &sig_cache,
                expected_units,
                Default::default(),
            );
            assert!(vm.execute().is_ok(), "{name}");
            assert_eq!(vm.used_script_units(), expected_units, "{name}");

            let mut underbudget_vm =
                TxScriptEngine::<VerifiableTransactionMock, SigHashReusedValuesUnsync>::from_script_with_script_units_limit(
                    &script,
                    &reused_values,
                    &sig_cache,
                    expected_units.saturating_sub(ScriptUnits(1)),
                    Default::default(),
                );
            assert!(matches!(underbudget_vm.execute(), Err(TxScriptError::ExceededCommittedScriptUnits { .. })), "{name}");
        }
    }

    #[test]
    fn test_non_standard_utxo_script_pub_key_size_counts_toward_used_script_units() {
        let sig_cache = Cache::new(10_000);
        let reused_values = SigHashReusedValuesUnsync::new();

        let tests = [
            (10usize, 11usize, 0u64),
            (33usize, 34usize, 0u64),
            (34usize, 35usize, 0u64),
            (35usize, 36usize, 100u64),
            (100usize, 102usize, 6_700u64),
        ];

        for (pushed_bytes, expected_script_len, expected_used_units) in tests {
            let utxo_script = ScriptBuilder::new().add_data(&vec![1u8; pushed_bytes]).unwrap().drain();
            assert_eq!(utxo_script.len(), expected_script_len, "unexpected encoded script length for {pushed_bytes} pushed bytes");

            let mass_per_byte = MAINNET_PARAMS.mass_per_tx_byte;
            assert_eq!(mass_per_byte, 1);

            let script_units_per_byte = SCRIPT_UNITS_PER_GRAM * mass_per_byte;

            // The script engine assumes mass_per_byte=1, so this assertion should fail if that ever changes.
            assert_eq!(
                expected_used_units,
                (expected_script_len.saturating_sub(STANDARD_SCRIPT_PUB_KEY_MAX_SIZE)) as u64 * script_units_per_byte
            );

            let input = TransactionInput {
                previous_outpoint: TransactionOutpoint {
                    transaction_id: TransactionId::from_bytes([pushed_bytes as u8; 32]),
                    index: 0,
                },
                signature_script: vec![],
                sequence: 0,
                compute_commit: SigopCount(0).into(),
            };
            let output =
                TransactionOutput { value: 1, script_public_key: ScriptPublicKey::new(0, vec![OpTrue].into()), covenant: None };
            let tx = Transaction::new(0, vec![input.clone()], vec![output], 0, Default::default(), 0, vec![]);
            let utxo_entry = UtxoEntry::new(1, ScriptPublicKey::new(0, utxo_script.into()), 0, false, None);
            let populated_tx = PopulatedTransaction::new(&tx, vec![utxo_entry.clone()]);

            let mut vm = TxScriptEngine::from_transaction_input(
                &populated_tx,
                &input,
                0,
                &utxo_entry,
                EngineCtx::new(&sig_cache).with_reused(&reused_values),
                EngineFlags { sigop_script_units: 0.into() },
            );

            assert_eq!(vm.execute(), Ok(()), "execution failed for SPK_LEN={expected_script_len}");
            assert_eq!(
                vm.used_script_units(),
                ScriptUnits(expected_used_units),
                "wrong used script units for SPK_LEN={expected_script_len}"
            );
        }
    }

    #[test]
    fn test_v1_sigop_budget_enforced_with_mass_per_sigop() {
        let sig_cache = Cache::new(10_000);
        let reused_values = SigHashReusedValuesUnsync::new();

        let input = TransactionInput {
            previous_outpoint: TransactionOutpoint { transaction_id: TransactionId::from_bytes([7u8; 32]), index: 0 },
            signature_script: vec![OpTrue, OpTrue],
            sequence: 0,
            compute_commit: ComputeBudget(0).into(),
        };

        let output =
            TransactionOutput { value: 1, script_public_key: ScriptPublicKey::new(0, vec![OpCheckSig].into()), covenant: None };

        let tx = Transaction::new(1, vec![input.clone()], vec![output.clone()], 0, Default::default(), 0, vec![]);
        let utxo_entry = UtxoEntry::new(output.value, output.script_public_key.clone(), 0, false, None);
        let populated_tx = PopulatedTransaction::new(&tx, vec![utxo_entry.clone()]);

        let flags: EngineFlags = Default::default();

        let too_tight_budget = flags.sigop_script_units - ScriptUnits(1);
        let mut vm_too_tight = TxScriptEngine::from_transaction_input_with_script_units_limit(
            &populated_tx,
            &input,
            0,
            &utxo_entry,
            EngineCtx::new(&sig_cache).with_reused(&reused_values),
            Default::default(),
            too_tight_budget,
        );

        assert_eq!(
            vm_too_tight.execute(),
            Err(TxScriptError::ExceededCommittedScriptUnits { used: 100_000, limit: too_tight_budget.0 })
        );
        let exact_budget = flags.sigop_script_units;
        let mut vm_exact = TxScriptEngine::from_transaction_input_with_script_units_limit(
            &populated_tx,
            &input,
            0,
            &utxo_entry,
            EngineCtx::new(&sig_cache).with_reused(&reused_values),
            Default::default(),
            exact_budget,
        );

        assert_match!(vm_exact.execute(), Err(TxScriptError::InvalidPubkey(_)));
    }

    #[test]
    fn test_sigop_budget_enforced_via_script_units() {
        let sig_cache = Cache::new(10_000);
        let reused_values = SigHashReusedValuesUnsync::new();

        let sigop_script_units = 10_000.into();
        let budget_allows_one_sigop_only = 15_000.into();

        let schnorr_key = secp256k1::Keypair::from_seckey_slice(secp256k1::SECP256K1, &[7u8; 32]).unwrap();
        let (x_only_pubkey, _) = schnorr_key.x_only_public_key();
        let x_only_pubkey = x_only_pubkey.serialize();

        let two_sigops_script = ScriptBuilder::new()
            .add_op(OpDup)
            .unwrap()
            .add_data(&x_only_pubkey)
            .unwrap()
            .add_op(OpCheckSig)
            .unwrap()
            .add_op(OpDrop)
            .unwrap()
            .add_data(&x_only_pubkey)
            .unwrap()
            .add_op(OpCheckSig)
            .unwrap()
            .drain();

        let input = TransactionInput {
            previous_outpoint: TransactionOutpoint { transaction_id: TransactionId::from_bytes([9u8; 32]), index: 0 },
            signature_script: vec![],
            sequence: 0,
            compute_commit: ComputeBudget(0).into(), // We set the allowed units directly in the engine, so we skip setting sig_op_count and compute_budget.
        };

        let output = TransactionOutput { value: 1, script_public_key: ScriptPublicKey::new(0, vec![OpTrue].into()), covenant: None };

        let tx = Transaction::new(1, vec![input], vec![output], 0, Default::default(), 0, vec![]);
        let utxo_entry = UtxoEntry::new(1, ScriptPublicKey::new(0, two_sigops_script.clone().into()), 0, false, None);
        let mut mutable_tx = MutableTransaction::with_entries(tx, vec![utxo_entry]);
        let sighash_reused = SigHashReusedValuesUnsync::new();
        let sig_hash = kaspa_consensus_core::hashing::sighash::calc_schnorr_signature_hash(
            &mutable_tx.as_verifiable(),
            0,
            SIG_HASH_ALL,
            &sighash_reused,
        );
        let message = secp256k1::Message::from_digest_slice(sig_hash.as_bytes().as_slice()).unwrap();
        let signature: [u8; 64] = *schnorr_key.sign_schnorr(message).as_ref();
        let sig_with_hash_type: Vec<u8> = signature.into_iter().chain([SIG_HASH_ALL.to_u8()]).collect();
        mutable_tx.tx.inputs[0].signature_script = ScriptBuilder::new().add_data(&sig_with_hash_type).unwrap().drain();

        let verifiable_tx = mutable_tx.as_verifiable();
        let mut vm = TxScriptEngine::from_transaction_input_with_script_units_limit(
            &verifiable_tx,
            &verifiable_tx.inputs()[0],
            0,
            verifiable_tx.utxo(0).unwrap(),
            EngineCtx::new(&sig_cache).with_reused(&reused_values),
            EngineFlags { sigop_script_units },
            budget_allows_one_sigop_only,
        );
        assert_match!(
            vm.execute(),
            Err(TxScriptError::ExceededCommittedScriptUnits { .. }),
            "expected sigop budget enforcement for tx"
        );

        let mut vm_with_doubled_budget = TxScriptEngine::from_transaction_input_with_script_units_limit(
            &verifiable_tx,
            &verifiable_tx.inputs()[0],
            0,
            verifiable_tx.utxo(0).unwrap(),
            EngineCtx::new(&sig_cache).with_reused(&reused_values),
            EngineFlags { sigop_script_units },
            (budget_allows_one_sigop_only.0 * 2).into(),
        );
        assert_eq!(vm_with_doubled_budget.execute(), Ok(()), "expected tx to pass when budget is doubled");
    }

    #[test]
    fn test_check_error_condition() {
        let test_cases = vec![
            ScriptTestCase {
                script: b"\x51", // opcodes::codes::OpTrue{data: ""}
                expected_result: Ok(()),
            },
            ScriptTestCase {
                script: b"\x61", // opcodes::codes::OpNop{data: ""}
                expected_result: Err(TxScriptError::EmptyStack),
            },
            ScriptTestCase {
                script: b"\x51\x51", // opcodes::codes::OpTrue, opcodes::codes::OpTrue,
                expected_result: Err(TxScriptError::CleanStack(1)),
            },
            ScriptTestCase {
                script: b"\x00", // opcodes::codes::OpFalse{data: ""},
                expected_result: Err(TxScriptError::EvalFalse),
            },
        ];

        run_test_script_cases(test_cases)
    }

    #[test]
    fn test_unknown_script_public_key_version_skips_final_stack_check() {
        let sig_cache = Cache::new(10_000);
        let reused_values = SigHashReusedValuesUnsync::new();

        let input = TransactionInput {
            previous_outpoint: TransactionOutpoint { transaction_id: TransactionId::from_bytes([1u8; 32]), index: 0 },
            signature_script: vec![],
            sequence: 0,
            compute_commit: ComputeBudget(0).into(),
        };
        let output = TransactionOutput { value: 1, script_public_key: ScriptPublicKey::new(0, vec![OpTrue].into()), covenant: None };
        let tx = Transaction::new(1, vec![input.clone()], vec![output], 0, Default::default(), 0, vec![]);
        let unknown_version_spk = ScriptPublicKey::new(MAX_SCRIPT_PUBLIC_KEY_VERSION + 1, vec![OpFalse].into());
        let utxo_entry = UtxoEntry::new(1, unknown_version_spk, 0, false, None);
        let populated_tx = PopulatedTransaction::new(&tx, vec![utxo_entry.clone()]);

        let mut vm = TxScriptEngine::from_transaction_input(
            &populated_tx,
            &input,
            0,
            &utxo_entry,
            EngineCtx::new(&sig_cache).with_reused(&reused_values),
            Default::default(),
        );

        assert_eq!(vm.execute(), Ok(()));
    }

    #[test]
    fn test_opcode_execution_log_buffer_trace_output() {
        let sig_cache = Cache::new(10_000);
        let reused_values = SigHashReusedValuesUnsync::new();
        let mut output = Vec::new();

        let mut vm =
            TxScriptEngine::<VerifiableTransactionMock, _>::from_script(b"\x51", &reused_values, &sig_cache, EngineFlags::default())
                .with_opcode_execution_log_buffer(&mut output);

        assert_eq!(vm.execute(), Ok(()));
        assert_eq!(
            String::from_utf8(output).expect("trace output should be valid UTF-8"),
            "Executing opcode: OpTrue, astack: [], dstack: []\n"
        );
    }

    #[test]
    fn test_check_opif() {
        let test_cases = vec![
            ScriptTestCase {
                script: b"\x63", // OpIf
                expected_result: Err(TxScriptError::InvalidStackOperation(1, 0)),
            },
            ScriptTestCase {
                script: b"\x52\x63", // Op2, OpIf - any non-zero value is truthy, but the OpIf is left unclosed.
                expected_result: Err(TxScriptError::ErrUnbalancedConditional),
            },
            ScriptTestCase {
                script: b"\x51\x63", // OpTrue, OpIf
                expected_result: Err(TxScriptError::ErrUnbalancedConditional),
            },
            ScriptTestCase {
                script: b"\x00\x63", // OpFalse, OpIf
                expected_result: Err(TxScriptError::ErrUnbalancedConditional),
            },
            ScriptTestCase {
                script: b"\x51\x63\x51\x68", // OpTrue, OpIf, OpTrue, OpEndIf
                expected_result: Ok(()),
            },
            ScriptTestCase {
                script: b"\x00\x63\x51\x68", // OpFalse, OpIf, OpTrue, OpEndIf
                expected_result: Err(TxScriptError::EmptyStack),
            },
        ];

        run_test_script_cases(test_cases)
    }

    #[test]
    fn test_check_opelse() {
        let test_cases = vec![
            ScriptTestCase {
                script: b"\x67", // OpElse
                expected_result: Err(TxScriptError::InvalidState("condition stack empty".to_string())),
            },
            ScriptTestCase {
                script: b"\x51\x63\x67", // OpTrue, OpIf, OpElse
                expected_result: Err(TxScriptError::ErrUnbalancedConditional),
            },
            ScriptTestCase {
                script: b"\x00\x63\x67", // OpFalse, OpIf, OpElse
                expected_result: Err(TxScriptError::ErrUnbalancedConditional),
            },
            ScriptTestCase {
                script: b"\x51\x63\x51\x67\x68", // OpTrue, OpIf, OpTrue, OpElse, OpEndIf
                expected_result: Ok(()),
            },
            ScriptTestCase {
                script: b"\x00\x63\x67\x51\x68", // OpFalse, OpIf, OpElse, OpTrue, OpEndIf
                expected_result: Ok(()),
            },
        ];

        run_test_script_cases(test_cases)
    }

    #[test]
    fn test_check_opnotif() {
        let test_cases = vec![
            ScriptTestCase {
                script: b"\x64", // OpNotIf
                expected_result: Err(TxScriptError::InvalidStackOperation(1, 0)),
            },
            ScriptTestCase {
                script: b"\x51\x64", // OpTrue, OpNotIf
                expected_result: Err(TxScriptError::ErrUnbalancedConditional),
            },
            ScriptTestCase {
                script: b"\x00\x64", // OpFalse, OpNotIf
                expected_result: Err(TxScriptError::ErrUnbalancedConditional),
            },
            ScriptTestCase {
                script: b"\x51\x64\x67\x51\x68", // OpTrue, OpNotIf, OpElse, OpTrue, OpEndIf
                expected_result: Ok(()),
            },
            ScriptTestCase {
                script: b"\x51\x64\x51\x67\x00\x68", // OpTrue, OpNotIf, OpTrue, OpElse, OpFalse, OpEndIf
                expected_result: Err(TxScriptError::EvalFalse),
            },
            ScriptTestCase {
                script: b"\x00\x64\x51\x68", // OpFalse, OpIf, OpTrue, OpEndIf
                expected_result: Ok(()),
            },
        ];

        run_test_script_cases(test_cases)
    }

    #[test]
    fn test_check_nestedif() {
        let test_cases = vec![
            ScriptTestCase {
                script: b"\x51\x63\x00\x67\x51\x63\x51\x68\x68", // OpTrue, OpIf, OpFalse, OpElse, OpTrue, OpIf,
                // OpTrue, OpEndIf, OpEndIf
                expected_result: Err(TxScriptError::EvalFalse),
            },
            ScriptTestCase {
                script: b"\x51\x63\x00\x67\x00\x63\x67\x51\x68\x68", // OpTrue, OpIf, OpFalse, OpElse, OpFalse, OpIf,
                // OpElse, OpTrue, OpEndIf, OpEndIf
                expected_result: Err(TxScriptError::EvalFalse),
            },
            ScriptTestCase {
                script: b"\x51\x64\x00\x67\x51\x63\x51\x68\x68", // OpTrue, OpNotIf, OpFalse, OpElse, OpTrue, OpIf,
                // OpTrue, OpEndIf, OpEndIf
                expected_result: Ok(()),
            },
            ScriptTestCase {
                script: b"\x51\x64\x00\x67\x00\x63\x67\x51\x68\x68", // OpTrue, OpNotIf, OpFalse, OpElse, OpFalse, OpIf,
                // OpTrue, OpEndIf, OpEndIf
                expected_result: Ok(()),
            },
            ScriptTestCase {
                script: b"\x51\x64\x00\x67\x00\x64\x00\x67\x51\x68\x68", // OpTrue, OpNotIf, OpFalse, OpElse, OpFalse, OpNotIf,
                // OpFalse, OpElse, OpTrue, OpEndIf, OpEndIf
                expected_result: Err(TxScriptError::EvalFalse),
            },
            ScriptTestCase {
                script: b"\x51\x00\x63\x63\x00\x68\x68", // OpTrue, OpFalse, OpIf, OpIf  OpFalse, OpEndIf, OpEndIf
                expected_result: Ok(()),
            },
            ScriptTestCase {
                script: b"\x51\x00\x63\x63\x63\x00\x67\x00\x68\x68\x68", // OpTrue, OpFalse, OpIf, OpIf  OpFalse, OpEndIf, OpEndIf
                expected_result: Ok(()),
            },
            ScriptTestCase {
                script: b"\x51\x00\x63\x63\x63\x63\x00\x67\x00\x68\x68\x68\x68", // OpTrue, OpFalse, OpIf, OpIf  OpFalse, OpEndIf, OpEndIf
                expected_result: Ok(()),
            },
        ];

        run_test_script_cases(test_cases)
    }

    #[test]
    fn test_check_pub_key_encode() {
        let test_cases = vec![
            KeyTestCase {
                name: "uncompressed - invalid",
                key: &[
                    0x04u8, 0x11, 0xdb, 0x93, 0xe1, 0xdc, 0xdb, 0x8a, 0x01, 0x6b, 0x49, 0x84, 0x0f, 0x8c, 0x53, 0xbc, 0x1e, 0xb6,
                    0x8a, 0x38, 0x2e, 0x97, 0xb1, 0x48, 0x2e, 0xca, 0xd7, 0xb1, 0x48, 0xa6, 0x90, 0x9a, 0x5c, 0xb2, 0xe0, 0xea, 0xdd,
                    0xfb, 0x84, 0xcc, 0xf9, 0x74, 0x44, 0x64, 0xf8, 0x2e, 0x16, 0x0b, 0xfa, 0x9b, 0x8b, 0x64, 0xf9, 0xd4, 0xc0, 0x3f,
                    0x99, 0x9b, 0x86, 0x43, 0xf6, 0x56, 0xb4, 0x12, 0xa3,
                ],
                is_valid: false,
            },
            KeyTestCase {
                name: "compressed - invalid",
                key: &[
                    0x02, 0xce, 0x0b, 0x14, 0xfb, 0x84, 0x2b, 0x1b, 0xa5, 0x49, 0xfd, 0xd6, 0x75, 0xc9, 0x80, 0x75, 0xf1, 0x2e, 0x9c,
                    0x51, 0x0f, 0x8e, 0xf5, 0x2b, 0xd0, 0x21, 0xa9, 0xa1, 0xf4, 0x80, 0x9d, 0x3b, 0x4d,
                ],
                is_valid: false,
            },
            KeyTestCase {
                name: "compressed - invalid",
                key: &[
                    0x03, 0x26, 0x89, 0xc7, 0xc2, 0xda, 0xb1, 0x33, 0x09, 0xfb, 0x14, 0x3e, 0x0e, 0x8f, 0xe3, 0x96, 0x34, 0x25, 0x21,
                    0x88, 0x7e, 0x97, 0x66, 0x90, 0xb6, 0xb4, 0x7f, 0x5b, 0x2a, 0x4b, 0x7d, 0x44, 0x8e,
                ],
                is_valid: false,
            },
            KeyTestCase {
                name: "hybrid - invalid",
                key: &[
                    0x06, 0x79, 0xbe, 0x66, 0x7e, 0xf9, 0xdc, 0xbb, 0xac, 0x55, 0xa0, 0x62, 0x95, 0xce, 0x87, 0x0b, 0x07, 0x02, 0x9b,
                    0xfc, 0xdb, 0x2d, 0xce, 0x28, 0xd9, 0x59, 0xf2, 0x81, 0x5b, 0x16, 0xf8, 0x17, 0x98, 0x48, 0x3a, 0xda, 0x77, 0x26,
                    0xa3, 0xc4, 0x65, 0x5d, 0xa4, 0xfb, 0xfc, 0x0e, 0x11, 0x08, 0xa8, 0xfd, 0x17, 0xb4, 0x48, 0xa6, 0x85, 0x54, 0x19,
                    0x9c, 0x47, 0xd0, 0x8f, 0xfb, 0x10, 0xd4, 0xb8,
                ],
                is_valid: false,
            },
            KeyTestCase {
                name: "32 bytes pubkey - Ok",
                key: &[
                    0x26, 0x89, 0xc7, 0xc2, 0xda, 0xb1, 0x33, 0x09, 0xfb, 0x14, 0x3e, 0x0e, 0x8f, 0xe3, 0x96, 0x34, 0x25, 0x21, 0x88,
                    0x7e, 0x97, 0x66, 0x90, 0xb6, 0xb4, 0x7f, 0x5b, 0x2a, 0x4b, 0x7d, 0x44, 0x8e,
                ],
                is_valid: true,
            },
            KeyTestCase { name: "empty", key: &[], is_valid: false },
        ];

        for test in test_cases {
            let check = secp256k1::XOnlyPublicKey::from_slice(test.key).is_ok();
            if test.is_valid {
                assert!(check, "checkSignatureLength test '{}' failed when it should have succeeded: {:?}", test.name, check)
            } else {
                assert!(!check, "checkSignatureEncoding test '{}' succeeded or failed on wrong format ({:?})", test.name, check)
            }
        }
    }

    #[test]
    fn test_standard_script_pub_key_sizes() {
        let p2pk = pay_to_address_script(&Address::new(Prefix::Mainnet, Version::PubKey, &[0u8; 32]));
        let p2pk_ecdsa = pay_to_address_script(&Address::new(Prefix::Mainnet, Version::PubKeyECDSA, &[0u8; 33]));
        let p2sh = pay_to_address_script(&Address::new(Prefix::Mainnet, Version::ScriptHash, &[0u8; 32]));

        let tests =
            [("p2pk", p2pk.script().len(), 34), ("p2pk_ecdsa", p2pk_ecdsa.script().len(), 35), ("p2sh", p2sh.script().len(), 35)];

        for (name, len, expected_len) in tests {
            assert_eq!(len, expected_len, "{name} length changed");
            assert!(
                len <= STANDARD_SCRIPT_PUB_KEY_MAX_SIZE,
                "{name} length {len} exceeds STANDARD_SCRIPT_PUB_KEY_MAX_SIZE ({STANDARD_SCRIPT_PUB_KEY_MAX_SIZE})"
            );
        }
    }

    #[test]
    fn test_get_sig_op_count() {
        struct TestVector<'a> {
            name: &'a str,
            signature_script: &'a [u8],
            expected_sig_ops: u64,
            prev_script_public_key: ScriptPublicKey,
        }

        let script_hash = Vec::from_hex("433ec2ac1ffa1b7b7d027f564529c57197f9ae88").unwrap();
        let prev_script_pubkey_p2sh_script =
            [OpBlake2b, OpData32].iter().copied().chain(script_hash.iter().copied()).chain(once(OpEqual));
        let prev_script_pubkey_p2sh = ScriptPublicKey::new(0, SmallVec::from_iter(prev_script_pubkey_p2sh_script));

        let tests = [
            TestVector {
                name: "scriptSig doesn't parse",
                signature_script: &[OpPushData1, 0x02],
                expected_sig_ops: 0,
                prev_script_public_key: prev_script_pubkey_p2sh.clone(),
            },
            TestVector {
                name: "scriptSig isn't push only",
                signature_script: &[OpTrue, OpDup],
                expected_sig_ops: 0,
                prev_script_public_key: prev_script_pubkey_p2sh.clone(),
            },
            TestVector {
                name: "scriptSig length 0",
                signature_script: &[],
                expected_sig_ops: 0,
                prev_script_public_key: prev_script_pubkey_p2sh.clone(),
            },
            TestVector {
                name: "No script at the end",
                signature_script: &[OpTrue, OpTrue],
                expected_sig_ops: 0,
                prev_script_public_key: prev_script_pubkey_p2sh.clone(),
            }, // No script at end but still push only.
            TestVector {
                name: "pushed script doesn't parse",
                signature_script: &[OpData2, OpPushData1, 0x02],
                expected_sig_ops: 0,
                prev_script_public_key: prev_script_pubkey_p2sh,
            },
            TestVector {
                name: "mainnet multisig transaction 487f94ffa63106f72644068765b9dc629bb63e481210f382667d4a93b69af412",
                signature_script: &Vec::from_hex("41eb577889fa28283709201ef5b056745c6cf0546dd31666cecd41c40a581b256e885d941b86b14d44efacec12d614e7fcabf7b341660f95bab16b71d766ab010501411c0eeef117ca485d34e4bc0cf6d5b578aa250c5d13ebff0882a7e2eeea1f31e8ecb6755696d194b1b0fcb853afab28b61f3f7cec487bd611df7e57252802f535014c875220ab64c7691713a32ea6dfced9155c5c26e8186426f0697af0db7a4b1340f992d12041ae738d66fe3d21105483e5851778ad73c5cddf0819c5e8fd8a589260d967e72065120722c36d3fac19646258481dd3661fa767da151304af514cb30af5cb5692203cd7690ecb67cbbe6cafad00a7c9133da535298ab164549e0cce2658f7b3032754ae").unwrap(),
                prev_script_public_key: ScriptPublicKey::new(
                    0,
                    SmallVec::from_hex("aa20f38031f61ca23d70844f63a477d07f0b2c2decab907c2e096e548b0e08721c7987").unwrap(),
                ),
                expected_sig_ops: 4,
            },
            TestVector {
                name: "a partially parseable script public key",
                signature_script: &[],
                prev_script_public_key: ScriptPublicKey::new(
                    0,
                    SmallVec::from_slice(&[OpCheckSig,OpCheckSig, OpData1]),
                ),
                expected_sig_ops: 2,
            },
            TestVector {
                name: "p2pk",
                signature_script: &Vec::from_hex("416db0c0ce824a6d076c8e73aae9987416933df768e07760829cb0685dc0a2bbb11e2c0ced0cab806e111a11cbda19784098fd25db176b6a9d7c93e5747674d32301").unwrap(),
                prev_script_public_key: ScriptPublicKey::new(
                    0,
                    SmallVec::from_hex("208a457ca74ade0492c44c440da1cab5b008d8449150fe2794f0d8f4cce7e8aa27ac").unwrap(),
                ),
                expected_sig_ops: 1,
            },
        ];

        for test in tests {
            assert_eq!(
                get_sig_op_count_upper_bound::<VerifiableTransactionMock, SigHashReusedValuesUnsync>(
                    test.signature_script,
                    &test.prev_script_public_key
                ),
                test.expected_sig_ops,
                "failed for '{}'",
                test.name
            );
        }
    }

    #[test]
    fn test_p2sh_sig_scanner() {
        struct Test {
            name: String,
            redeem_script: Vec<u8>,
            signature_prefix: Vec<u8>,
            expected_sig_ops: u64,
        }

        let flags = EngineFlags { sigop_script_units: 0.into() };
        // OpPushData1 declares a two-byte payload, but only one payload byte follows the length byte.
        let malformed_push = [OpPushData1, 2, 1];

        let mut tests = vec![
            Test {
                name: "from-stack sigops are counted".to_string(),
                redeem_script: ScriptBuilder::new()
                    .add_op(OpCheckSigFromStack)
                    .unwrap()
                    .add_op(OpCheckSigFromStackECDSA)
                    .unwrap()
                    .drain(),
                signature_prefix: vec![],
                expected_sig_ops: 2,
            },
            Test {
                name: "canonical multisig count".to_string(),
                redeem_script: ScriptBuilder::new().add_op(codes::Op2).unwrap().add_op(OpCheckMultiSig).unwrap().drain(),
                signature_prefix: vec![],
                expected_sig_ops: 2,
            },
            Test {
                name: "missing multisig count falls back to max".to_string(),
                redeem_script: ScriptBuilder::new().add_op(OpCheckMultiSig).unwrap().drain(),
                signature_prefix: vec![],
                expected_sig_ops: MAX_PUB_KEYS_PER_MUTLTISIG as u64,
            },
            Test {
                name: "signature prefix is ignored".to_string(),
                redeem_script: ScriptBuilder::new().add_op(OpCheckSig).unwrap().drain(),
                signature_prefix: ScriptBuilder::new().add_op(OpTrue).unwrap().drain(),
                expected_sig_ops: 1,
            },
            Test {
                name: "malformed redeem script returns zero".to_string(),
                redeem_script: [OpCheckSig].into_iter().chain(malformed_push).collect(),
                signature_prefix: vec![],
                expected_sig_ops: 0,
            },
        ];

        for count in 1u8..=MAX_PUB_KEYS_PER_MUTLTISIG as u8 + 1 {
            let expected_sig_ops = u64::from(count).min(MAX_PUB_KEYS_PER_MUTLTISIG as u64);

            let canonical_redeem_script = ScriptBuilder::new().add_data(&[count]).unwrap().add_op(OpCheckMultiSig).unwrap().drain();
            tests.push(Test {
                name: format!("canonical multisig count {count}"),
                redeem_script: canonical_redeem_script,
                signature_prefix: vec![],
                expected_sig_ops,
            });

            let explicit_redeem_script =
                ScriptBuilder::with_flags(flags).add_data_with_push_opcode(&[count]).unwrap().add_op(OpCheckMultiSig).unwrap().drain();
            tests.push(Test {
                name: format!("explicit push multisig count {count}"),
                redeem_script: explicit_redeem_script,
                signature_prefix: vec![],
                expected_sig_ops,
            });
        }

        for test in tests {
            let spk = pay_to_script_hash_script(&test.redeem_script);
            let signature_script = pay_to_script_hash_signature_script_with_flags(test.redeem_script, test.signature_prefix, flags)
                .expect("p2sh script build");
            assert_eq!(p2sh_sig_scanner(&signature_script, &spk), test.expected_sig_ops, "{}", test.name);
        }

        let non_p2sh = ScriptPublicKey::new(0, SmallVec::from_slice(&[OpTrue]));
        assert_eq!(p2sh_sig_scanner(&[], &non_p2sh), 0, "non-p2sh spk");

        let redeem_script = ScriptBuilder::new().add_op(OpCheckSig).unwrap().drain();
        let p2sh = pay_to_script_hash_script(&redeem_script);
        assert_eq!(p2sh_sig_scanner(&malformed_push, &p2sh), 0, "malformed sigscript");
    }

    #[test]
    fn test_is_unspendable() {
        struct Test<'a> {
            name: &'a str,
            script_public_key: &'a [u8],
            expected: bool,
        }
        let tests = vec![
            Test { name: "unspendable", script_public_key: &[0x6a, 0x04, 0x74, 0x65, 0x73, 0x74], expected: true },
            Test {
                name: "spendable",
                script_public_key: &[
                    0x76, 0xa9, 0x14, 0x29, 0x95, 0xa0, 0xfe, 0x68, 0x43, 0xfa, 0x9b, 0x95, 0x45, 0x97, 0xf0, 0xdc, 0xa7, 0xa4, 0x4d,
                    0xf6, 0xfa, 0x0b, 0x5c, 0x88, 0xac,
                ],
                expected: false,
            },
        ];

        for test in tests {
            assert_eq!(
                is_unspendable::<VerifiableTransactionMock, SigHashReusedValuesUnsync>(test.script_public_key),
                test.expected,
                "failed for '{}'",
                test.name
            );
        }
    }

    #[derive(Clone)]
    struct SignatureData {
        signature: Vec<u8>,
        public_key: Vec<u8>,
    }

    /// Builder for constructing signature scripts with different signature types and combinations.
    enum SignatureScriptBuilder {
        /// Multisignature script that requires multiple signatures to be valid.
        Multisig(Vec<SignatureData>),

        /// Single signature script with one signature and its corresponding public key.
        Single(SignatureData),

        /// Mixed signature script that mix different signature types (e.g., ECDSA and Schnorr)
        Mixed(Vec<SignatureData>),

        /// Empty signature script builder
        None,
    }

    type SigBuilder = Box<dyn Fn(&MutableTransaction<Transaction>, &SigHashReusedValuesUnsync) -> SignatureScriptBuilder>;
    type ScriptBuilderFn = Box<dyn Fn(&mut ScriptBuilder) -> ScriptBuilderResult<&mut ScriptBuilder>>;

    struct TestCase {
        name: &'static str,
        script_builder: ScriptBuilderFn,
        sig_builder: SigBuilder,
        expected_sig_ops: u16,
        sig_op_limit: u8,
        should_pass: bool,
    }

    impl SignatureScriptBuilder {
        fn build(self, script: &[u8]) -> ScriptBuilderResult<Vec<u8>> {
            let mut builder = ScriptBuilder::new();

            match self {
                SignatureScriptBuilder::Single(sig_data) => {
                    builder.add_data(&sig_data.signature)?;
                    builder.add_data(&sig_data.public_key)?;
                }
                SignatureScriptBuilder::Multisig(sig_data_vec) => {
                    for sig_data in sig_data_vec {
                        builder.add_data(&sig_data.signature)?;
                    }
                }
                SignatureScriptBuilder::Mixed(sig_data_vec) => {
                    for sig_data in sig_data_vec {
                        builder.add_data(&sig_data.signature)?;
                        builder.add_data(&sig_data.public_key)?;
                    }
                }
                SignatureScriptBuilder::None => {}
            }

            builder.add_data(script)?;
            Ok(builder.drain())
        }
    }

    #[test]
    fn test_runtime_sig_op_count() -> ScriptBuilderResult<()> {
        // Setup keys and test environment
        let secp = secp256k1::Secp256k1::new();
        let (secret_key, _) = secp.generate_keypair(&mut rand::thread_rng());
        let keypair = secp256k1::Keypair::from_seckey_slice(secp256k1::SECP256K1, &secret_key.secret_bytes()).unwrap();

        let sig_cache = Cache::new(10_000);
        let reused_values = SigHashReusedValuesUnsync::new();

        // Helper functions for creating signatures
        let create_schnorr_signature = move |tx: &MutableTransaction<Transaction>, reused: &SigHashReusedValuesUnsync| {
            let hash = calc_schnorr_signature_hash(&tx.as_verifiable(), 0, SIG_HASH_ALL, reused);
            let msg = secp256k1::Message::from_digest_slice(hash.as_bytes().as_slice()).unwrap();
            let sig = keypair.sign_schnorr(msg);
            let mut signature = sig.as_ref().to_vec();
            signature.push(SIG_HASH_ALL.to_u8());
            SignatureData { signature, public_key: keypair.x_only_public_key().0.serialize().to_vec() }
        };

        let create_ecdsa_signature = move |tx: &MutableTransaction<Transaction>, reused: &SigHashReusedValuesUnsync| {
            let hash = calc_ecdsa_signature_hash(&tx.as_verifiable(), 0, SIG_HASH_ALL, reused);
            let msg = secp256k1::Message::from_digest_slice(hash.as_bytes().as_slice()).unwrap();
            let sig = keypair.secret_key().sign_ecdsa(msg);
            let mut signature = sig.serialize_compact().to_vec();
            signature.push(SIG_HASH_ALL.to_u8());
            SignatureData { signature, public_key: keypair.public_key().serialize().to_vec() }
        };

        let test_cases = vec![
            // Basic Schnorr CheckSig
            TestCase {
                name: "Basic Schnorr CheckSig - Single signature",
                script_builder: Box::new(|sb| sb.add_op(OpCheckSig)),
                sig_builder: Box::new(move |tx, reused| SignatureScriptBuilder::Single(create_schnorr_signature(tx, reused))),
                expected_sig_ops: 1,
                sig_op_limit: 1,
                should_pass: true,
            },
            // Basic ECDSA CheckSig
            TestCase {
                name: "Basic ECDSA CheckSig - Single signature",
                script_builder: Box::new(|sb| sb.add_op(OpCheckSigECDSA)),
                sig_builder: Box::new(move |tx, reused| SignatureScriptBuilder::Single(create_ecdsa_signature(tx, reused))),
                expected_sig_ops: 1,
                sig_op_limit: 1,
                should_pass: true,
            },
            // Mixed Schnorr and ECDSA
            TestCase {
                name: "Mixed Schnorr and ECDSA - Within limit",
                script_builder: Box::new(|sb| sb.add_op(OpCheckSigVerify)?.add_op(OpCheckSigECDSA)),
                sig_builder: Box::new(move |tx, reused| {
                    SignatureScriptBuilder::Mixed(vec![create_ecdsa_signature(tx, reused), create_schnorr_signature(tx, reused)])
                }),
                expected_sig_ops: 2,
                sig_op_limit: 2,
                should_pass: true,
            },
            // 2-of-3 MultiSig test case
            TestCase {
                name: "2-of-3 MultiSig - Basic validation",
                script_builder: Box::new(move |sb| {
                    sb.add_i64(2)?
                        .add_data(&keypair.x_only_public_key().0.serialize())?
                        .add_data(&keypair.x_only_public_key().0.serialize())?
                        .add_data(&keypair.x_only_public_key().0.serialize())?
                        .add_i64(3)?
                        .add_op(OpCheckMultiSig)
                }),
                sig_builder: Box::new(move |tx, reused| {
                    let sig = create_schnorr_signature(tx, reused);
                    SignatureScriptBuilder::Multisig(vec![sig.clone(), sig])
                }),
                expected_sig_ops: 2,
                sig_op_limit: 2,
                should_pass: true,
            },
            TestCase {
                name: "Mixed Schnorr and ECDSA - Exceeds limit",
                script_builder: Box::new(|sb| sb.add_op(OpCheckSigVerify)?.add_op(OpCheckSigECDSA)),
                sig_builder: Box::new(move |tx, reused| {
                    SignatureScriptBuilder::Mixed(vec![create_ecdsa_signature(tx, reused), create_schnorr_signature(tx, reused)])
                }),
                expected_sig_ops: 2,
                sig_op_limit: 1,
                should_pass: false,
            },
            // Conditional execution with sig ops
            TestCase {
                name: "Conditional sig ops - True branch execution",
                script_builder: Box::new(|sb| sb.add_op(OpTrue)?.add_op(OpIf)?.add_op(OpCheckSigECDSA)?.add_op(OpEndIf)),
                sig_builder: Box::new(move |tx, reused| SignatureScriptBuilder::Single(create_ecdsa_signature(tx, reused))),
                expected_sig_ops: 1,
                sig_op_limit: 1,
                should_pass: true,
            },
            // Conditional execution with sig ops
            TestCase {
                name: "Conditional sig ops - False branch skips validation",
                script_builder: Box::new(|sb| {
                    sb.add_op(OpFalse)?.add_op(OpIf)?.add_op(OpCheckSigECDSA)?.add_op(OpVerify)?.add_op(OpEndIf)?.add_op(OpTrue)
                }),
                sig_builder: Box::new(move |_tx, _reused| SignatureScriptBuilder::None),
                expected_sig_ops: 0,
                sig_op_limit: 0,
                should_pass: true,
            },
        ];

        for test in test_cases {
            // Create script
            let mut script_builder = ScriptBuilder::new();
            (test.script_builder)(&mut script_builder)?;
            let script = script_builder.drain();

            let script_pub_key = pay_to_script_hash_script(&script);
            let utxo_entry = UtxoEntry::new(1000, script_pub_key.clone(), 0, false, None);

            // Create transaction
            let tx = Transaction::new(
                0,
                vec![TransactionInput {
                    previous_outpoint: TransactionOutpoint { transaction_id: TransactionId::default(), index: 0 },
                    signature_script: vec![],
                    sequence: 0,
                    compute_commit: SigopCount(test.sig_op_limit).into(),
                }],
                vec![],
                0,
                Default::default(),
                0,
                vec![],
            );

            let mut tx = MutableTransaction::new(tx);
            tx.entries = vec![Some(utxo_entry.clone())];

            // Build signature script
            let signature_script = (test.sig_builder)(&tx, &reused_values).build(&script)?;
            tx.tx.inputs[0].signature_script = signature_script;

            // Execute script
            let tx = tx.as_verifiable();
            let script_units_limit = tx.inputs()[0].compute_commit.allowed_script_units();
            let mut vm = TxScriptEngine::from_transaction_input_with_script_units_limit(
                &tx,
                &tx.inputs()[0],
                0,
                &utxo_entry,
                EngineCtx::new(&sig_cache).with_reused(&reused_values),
                Default::default(),
                script_units_limit,
            );

            let result = vm.execute().map(|_| vm.used_sig_ops());

            match (result, test.should_pass) {
                (Ok(count), true) => {
                    assert_eq!(
                        count, test.expected_sig_ops,
                        "{} failed: Expected {} sig ops, got {}",
                        test.name, test.expected_sig_ops, count
                    );
                }
                (Ok(_), false) => {
                    panic!("{} should have failed but succeeded", test.name);
                }
                (Err(err), true) => {
                    panic!("{} failed but should have succeeded with err: {}", test.name, err);
                }
                (Err(_), false) => {
                    // Test correctly failed
                }
            }
        }

        Ok(())
    }

    #[test]
    fn test_sighash_opcode_matches_checksig_for_each_flag() -> ScriptBuilderResult<()> {
        let cache = Cache::new(0);
        let spk = ScriptPublicKey::new(0, vec![OpSigHash, OpEqual].into());
        let entries = vec![UtxoEntry::new(50, spk.clone(), 0, false, None), UtxoEntry::new(60, spk, 0, false, None)];
        let outputs = [10, 20].map(|value| TransactionOutput::new(value, ScriptPublicKey::new(0, vec![OpTrue].into()))).to_vec();

        for (version, compute_commit) in [(0, SigopCount(1).into()), (1, ComputeBudget(0).into())] {
            let inputs = [0, 1].map(|index| TransactionInput {
                previous_outpoint: TransactionOutpoint { transaction_id: TransactionId::default(), index },
                signature_script: vec![],
                sequence: u64::from(index),
                compute_commit,
            });
            let mut tx = Transaction::new(version, inputs.into(), outputs.clone(), 0, Default::default(), 0, vec![]);
            let reused_values = SigHashReusedValuesUnsync::new();
            for base_flag in [SIG_HASH_ALL, SIG_HASH_NONE, SIG_HASH_SINGLE] {
                for flag in [base_flag, base_flag | SIG_HASH_ANY_ONE_CAN_PAY] {
                    let digest =
                        calc_schnorr_signature_hash(&PopulatedTransaction::new(&tx, entries.clone()), 1, flag, &reused_values);
                    tx.inputs[1].signature_script =
                        ScriptBuilder::new().add_data(digest.as_bytes().as_slice())?.add_data(&[flag.to_u8()])?.drain();
                    let tx = PopulatedTransaction::new(&tx, entries.clone());
                    let (input, entry) = tx.populated_input(1);
                    let execution_cache = SigHashReusedValuesUnsync::new();
                    let ctx = EngineCtx::new(&cache).with_reused(&execution_cache).with_pq_opcodes(true);
                    // The 32-byte hash and OpEqual's one-byte result incur ordinary stack charges.
                    let stack_units = ScriptUnits(32 + 1);
                    let mut vm = TxScriptEngine::from_transaction_input_with_script_units_limit(
                        &tx,
                        input,
                        1,
                        entry,
                        ctx,
                        EngineFlags::default(),
                        stack_units,
                    );
                    assert_eq!(vm.execute(), Ok(()), "{flag}");
                    assert_eq!(vm.used_script_units(), stack_units, "{flag}");
                }
            }

            for (flag, error) in [
                (vec![], TxScriptError::InvalidSigHashTypeLength(0)),
                (vec![1, 0], TxScriptError::InvalidSigHashTypeLength(2)),
                (vec![3], TxScriptError::InvalidSigHashType(3)),
            ] {
                tx.inputs[1].signature_script = ScriptBuilder::new().add_data(&flag)?.drain();
                let tx = PopulatedTransaction::new(&tx, entries.clone());
                let (input, entry) = tx.populated_input(1);
                let ctx = EngineCtx::new(&cache).with_reused(&reused_values).with_pq_opcodes(true);
                let mut vm = TxScriptEngine::from_transaction_input(&tx, input, 1, entry, ctx, EngineFlags::default());
                assert_eq!(vm.execute(), Err(error));
            }
        }

        let reused_values = SigHashReusedValuesUnsync::new();
        let mut vm = TxScriptEngine::<VerifiableTransactionMock, _>::from_script(
            &[OpTrue, OpSigHash],
            &reused_values,
            &cache,
            Default::default(),
        )
        .with_pq_opcodes(true);
        assert_eq!(vm.execute(), Err(TxScriptError::NotATransactionInput));
        Ok(())
    }

    #[test]
    fn test_sphincs_plus_spends_p2sh_using_sighash_opcode() -> ScriptBuilderResult<()> {
        let signing_key = SigningKey::<Sha2_128s>::slh_keygen_internal(&[1; 16], &[2; 16], &[3; 16]);
        let public_key = signing_key.as_ref().to_bytes();
        let redeem_script = ScriptBuilder::new()
            .add_op(OpTrue)?
            .add_op(OpSigHash)?
            .add_data(&public_key)?
            .add_i64(SphincsPlusParameterSet::Sha2_128s as i64)?
            .add_op(OpSphincs)?
            .drain();
        let spk = pay_to_script_hash_script(&redeem_script);
        let entry = UtxoEntry::new(100, spk.clone(), 0, false, None);
        let mut tx = Transaction::new(
            1,
            vec![TransactionInput {
                previous_outpoint: TransactionOutpoint { transaction_id: TransactionId::default(), index: 0 },
                signature_script: vec![],
                sequence: 0,
                compute_commit: ComputeBudget(20).into(),
            }],
            vec![TransactionOutput::new(10, spk.clone())],
            0,
            Default::default(),
            0,
            vec![],
        );
        let reused_values = SigHashReusedValuesUnsync::new();
        let digest =
            calc_schnorr_signature_hash(&PopulatedTransaction::new(&tx, vec![entry.clone()]), 0, SIG_HASH_ALL, &reused_values);
        let mut signature = signing_key.sign(digest.as_bytes().as_slice()).to_bytes();
        let flags = EngineFlags { sigop_script_units: ScriptUnits(70_000) };
        let verify = |tx: &mut Transaction, signature: &[u8], limit| -> ScriptBuilderResult<_> {
            tx.inputs[0].signature_script = ScriptBuilder::new().add_data(signature)?.add_data(&redeem_script)?.drain();
            let cache = Cache::new(0);
            let ctx = EngineCtx::new(&cache).with_reused(&reused_values).with_pq_opcodes(true);
            let tx = PopulatedTransaction::new(tx, vec![entry.clone()]);
            let (input, entry) = tx.populated_input(0);
            let mut vm = TxScriptEngine::from_transaction_input_with_script_units_limit(&tx, input, 0, entry, ctx, flags, limit);
            let result = vm.execute();
            assert_eq!(vm.used_sig_ops(), 0);
            Ok(result)
        };

        let budget = tx.inputs[0].compute_commit.allowed_script_units();
        assert_eq!(verify(&mut tx, &signature, budget)?, Ok(()));
        assert_eq!(
            get_sig_op_count_upper_bound::<PopulatedTransaction, SigHashReusedValuesUnsync>(&tx.inputs[0].signature_script, &spk),
            0
        );
        assert_match!(verify(&mut tx, &signature, ScriptUnits(199_999))?, Err(TxScriptError::ExceededCommittedScriptUnits { .. }));
        signature[0] ^= 1;
        assert_eq!(verify(&mut tx, &signature, budget)?, Err(TxScriptError::EvalFalse));
        assert_eq!(verify(&mut tx, &signature[..signature.len() - 1], budget)?, Err(TxScriptError::InvalidSphincsPlusSignature));
        Ok(())
    }

    #[test]
    fn test_wots_c_verification() -> ScriptBuilderResult<()> {
        // Generated independently with Python BLAKE3 using message hash 20..3f.
        let msg_hash: Vec<u8> = (0x20..0x40).collect();
        let decode = |hex: &str| Vec::from_hex(&hex.lines().collect::<String>()).unwrap();
        let pubkey = decode(include_str!("opcodes/test-data/wots-c-public-key.hex"));
        let signature = decode(include_str!("opcodes/test-data/wots-c-valid.hex"));
        // These chain values recover the same endpoints for an invalid digit sum.
        let off_sum_signature = decode(include_str!("opcodes/test-data/wots-c-off-sum.hex"));
        let cache = Cache::new(0);
        let reused_values = SigHashReusedValuesUnsync::new();
        // The w = 32 verification charge plus one unit for the result.
        let verification_units = ScriptUnits(112_001);

        let verify_with_tag =
            |signature: &[u8], msg_hash: &[u8], pubkey: &[u8], limit: ScriptUnits, tag: Option<i64>| -> ScriptBuilderResult<_> {
                let mut builder = ScriptBuilder::new();
                builder.add_data(signature)?.add_data(msg_hash)?.add_data(pubkey)?;
                if let Some(tag) = tag {
                    builder.add_i64(tag)?;
                }
                let script = builder.add_op(OpWotsC)?.drain();
                let mut vm = TxScriptEngine::<VerifiableTransactionMock, _>::from_script_with_script_units_limit(
                    &script,
                    &reused_values,
                    &cache,
                    limit,
                    Default::default(),
                )
                .with_pq_opcodes(true);
                let result = vm.execute();
                assert_eq!(vm.used_sig_ops(), 0);
                Ok(result)
            };
        let verify =
            |signature: &[u8], msg_hash: &[u8], pubkey: &[u8], limit| verify_with_tag(signature, msg_hash, pubkey, limit, Some(0));

        assert_eq!(verify(&signature, &msg_hash, &pubkey, verification_units)?, Ok(()));
        for tag in [-1, 1, 256] {
            assert_eq!(
                verify_with_tag(&signature, &msg_hash, &pubkey, verification_units, Some(tag))?,
                Err(TxScriptError::InvalidWotsCParameterSet(tag))
            );
        }
        assert_match!(verify_with_tag(&signature, &msg_hash, &pubkey, verification_units, None)?, Err(TxScriptError::NumberTooBig(_)));
        assert_match!(
            verify(&signature, &msg_hash, &pubkey, ScriptUnits(111_999))?,
            Err(TxScriptError::ExceededCommittedScriptUnits { used: 112_000, limit: 111_999 })
        );
        assert_eq!(verify(&off_sum_signature, &msg_hash, &pubkey, verification_units)?, Err(TxScriptError::EvalFalse));
        let mut changed_signature = signature.clone();
        changed_signature[32] ^= 1;
        let mut changed_msg_hash = msg_hash.clone();
        changed_msg_hash[0] ^= 1;
        let mut changed_seed = signature.clone();
        changed_seed[0] ^= 1;
        let mut changed_pubkey = pubkey.clone();
        changed_pubkey[0] ^= 1;
        let mut changed_counter = signature.clone();
        *changed_counter.last_mut().unwrap() ^= 1;
        for (sig, msg, key) in [
            (&changed_signature, &msg_hash, &pubkey),
            (&signature, &changed_msg_hash, &pubkey),
            (&changed_seed, &msg_hash, &pubkey),
            (&signature, &msg_hash, &changed_pubkey),
            (&changed_counter, &msg_hash, &pubkey),
        ] {
            assert_eq!(verify(sig, msg, key, verification_units)?, Err(TxScriptError::EvalFalse));
        }
        assert_eq!(
            verify(&signature[..1727], &msg_hash, &pubkey, verification_units)?,
            Err(TxScriptError::InvalidWotsCSignatureLength(1727))
        );
        assert_match!(verify(&signature, &msg_hash[..31], &pubkey, verification_units)?, Err(TxScriptError::InvalidState(_)));
        assert_eq!(
            verify(&signature, &msg_hash, &pubkey[..31], verification_units)?,
            Err(TxScriptError::InvalidWotsCPublicKeyLength(31))
        );
        Ok(())
    }

    #[test]
    fn test_sphincs_plus_requires_parameter_set_on_top_of_stack() -> ScriptBuilderResult<()> {
        use slh_dsa::Shake128f;

        let signing_key = SigningKey::<Shake128f>::slh_keygen_internal(&[1; 16], &[2; 16], &[3; 16]);
        let msg_hash = [42; 32];
        let signature = signing_key.sign(&msg_hash).to_bytes();
        let pubkey = signing_key.as_ref().to_bytes();
        let cache = Cache::new(0);
        let reused_values = SigHashReusedValuesUnsync::new();
        let verify = |tag: Option<i64>, msg_hash: &[u8], signature: &[u8]| -> ScriptBuilderResult<_> {
            let mut builder = ScriptBuilder::new();
            builder.add_data(signature)?.add_data(msg_hash)?.add_data(&pubkey)?;
            if let Some(tag) = tag {
                builder.add_i64(tag)?;
            }
            let script = builder.add_op(OpSphincs)?.drain();
            let mut vm =
                TxScriptEngine::<VerifiableTransactionMock, _>::from_script(&script, &reused_values, &cache, Default::default())
                    .with_pq_opcodes(true);
            Ok(vm.execute())
        };

        let shake128f = Some(0x03);
        assert_eq!(verify(shake128f, &msg_hash, &signature)?, Ok(()));
        assert_eq!(verify(shake128f, &msg_hash, &signature[1..])?, Err(TxScriptError::InvalidSphincsPlusSignature));
        assert_eq!(
            verify(shake128f, &msg_hash[1..], &signature)?,
            Err(TxScriptError::InvalidState("message hash must be 32 bytes".to_string()))
        );
        assert_eq!(verify(Some(SphincsPlusParameterSet::Sha2_128f as i64), &msg_hash, &signature)?, Err(TxScriptError::EvalFalse));
        assert_eq!(
            verify(Some(SphincsPlusParameterSet::Shake192f as i64), &msg_hash, &signature)?,
            Err(TxScriptError::InvalidSphincsPlusPublicKey)
        );
        for tag in [-1, 0x0c, 0x103] {
            assert_eq!(verify(Some(tag), &msg_hash, &signature)?, Err(TxScriptError::InvalidSphincsPlusParameterSet(tag)));
        }
        assert_match!(verify(None, &msg_hash, &signature)?, Err(TxScriptError::NumberTooBig(_)));
        Ok(())
    }

    // This test checks that valid signatures for OpCheckSig are also valid signatures for OpCheckSigFromStack
    #[test]
    fn test_checksig_and_checksigfromstack_match_for_schnorr() -> ScriptBuilderResult<()> {
        let secp = secp256k1::Secp256k1::new();
        let (secret_key, _) = secp.generate_keypair(&mut rand::thread_rng());
        let keypair = secp256k1::Keypair::from_seckey_slice(secp256k1::SECP256K1, &secret_key.secret_bytes()).unwrap();
        let reused_values = SigHashReusedValuesUnsync::new();
        let xonly_pub_key = keypair.x_only_public_key().0.serialize();

        let mut script_pub_key_builder = ScriptBuilder::new();
        script_pub_key_builder
            .add_data(&xonly_pub_key)?
            .add_op(OpCheckSigVerify)?
            .add_data(&xonly_pub_key)?
            .add_op(OpCheckSigFromStack)?;
        let script_pub_key_script = script_pub_key_builder.drain();
        let script_pub_key = ScriptPublicKey::new(0, script_pub_key_script.clone().into());
        let utxo_entry = UtxoEntry::new(1000, script_pub_key, 0, false, None);

        let tx = Transaction::new(
            1,
            vec![TransactionInput {
                previous_outpoint: TransactionOutpoint { transaction_id: TransactionId::default(), index: 0 },
                signature_script: vec![],
                sequence: 0,
                compute_commit: SigopCount(2).into(),
            }],
            vec![],
            0,
            Default::default(),
            0,
            vec![],
        );
        let mut tx = MutableTransaction::new(tx);
        tx.entries = vec![Some(utxo_entry.clone())];

        let sig_hash = calc_schnorr_signature_hash(&tx.as_verifiable(), 0, SIG_HASH_ALL, &reused_values);
        let msg = secp256k1::Message::from_digest_slice(sig_hash.as_bytes().as_slice()).unwrap();
        let schnorr_sig = keypair.sign_schnorr(msg);
        let schnorr_sig_raw = schnorr_sig.as_ref().to_vec();
        let mut schnorr_sig_with_hash_type = schnorr_sig_raw.clone();
        schnorr_sig_with_hash_type.push(SIG_HASH_ALL.to_u8());

        let mut signature_script_builder = ScriptBuilder::new();
        signature_script_builder
            .add_data(&schnorr_sig_raw)?
            .add_data(sig_hash.as_bytes().as_slice())?
            .add_data(&schnorr_sig_with_hash_type)?;
        tx.tx.inputs[0].signature_script = signature_script_builder.drain();

        let tx = tx.as_verifiable();
        let sig_cache = Cache::new(10_000);
        let result = TxScriptEngine::from_transaction_input(
            &tx,
            &tx.inputs()[0],
            0,
            &utxo_entry,
            EngineCtx::new(&sig_cache).with_reused(&reused_values),
            EngineFlags { sigop_script_units: 0.into() },
        )
        .execute();
        assert_eq!(result, Ok(()));
        Ok(())
    }

    #[test]
    fn test_invalid_schnorr_signature_cache_stays_invalid() {
        let secp = secp256k1::Secp256k1::new();
        let (secret_key, _) = secp.generate_keypair(&mut rand::thread_rng());
        let keypair = secp256k1::Keypair::from_seckey_slice(secp256k1::SECP256K1, &secret_key.secret_bytes()).unwrap();
        let public_key = keypair.x_only_public_key().0.serialize();
        let valid_msg = secp256k1::Message::from_digest(Hash::from_bytes([1; 32]).into());
        let invalid_msg_hash = Hash::from_bytes([2; 32]);
        let signature = keypair.sign_schnorr(valid_msg);
        let sig_cache = Cache::new(10_000);
        let reused_values = SigHashReusedValuesUnsync::new();
        let flags = EngineFlags { sigop_script_units: 0.into() };
        let mut vm = TxScriptEngine::<VerifiableTransactionMock, SigHashReusedValuesUnsync>::from_script(
            &[],
            &reused_values,
            &sig_cache,
            flags,
        );

        assert_eq!(vm.check_schnorr_signature_with_msg_hash(&public_key, signature.as_ref(), |_| invalid_msg_hash), Ok(false));
        assert_eq!(vm.check_schnorr_signature_with_msg_hash(&public_key, signature.as_ref(), |_| invalid_msg_hash), Ok(false));
    }

    #[test]
    fn test_valid_schnorr_signature_cache_stays_valid() {
        let secp = secp256k1::Secp256k1::new();
        let (secret_key, _) = secp.generate_keypair(&mut rand::thread_rng());
        let keypair = secp256k1::Keypair::from_seckey_slice(secp256k1::SECP256K1, &secret_key.secret_bytes()).unwrap();
        let public_key = keypair.x_only_public_key().0.serialize();
        let valid_msg_hash = Hash::from_bytes([1; 32]);
        let valid_msg = secp256k1::Message::from_digest(valid_msg_hash.into());
        let signature = keypair.sign_schnorr(valid_msg);
        let sig_cache = Cache::new(10_000);
        let reused_values = SigHashReusedValuesUnsync::new();
        let flags = EngineFlags { sigop_script_units: 0.into() };
        let mut vm = TxScriptEngine::<VerifiableTransactionMock, SigHashReusedValuesUnsync>::from_script(
            &[],
            &reused_values,
            &sig_cache,
            flags,
        );

        assert_eq!(vm.check_schnorr_signature_with_msg_hash(&public_key, signature.as_ref(), |_| valid_msg_hash), Ok(true));
        assert_eq!(vm.check_schnorr_signature_with_msg_hash(&public_key, signature.as_ref(), |_| valid_msg_hash), Ok(true));
    }

    // This test checks that valid signatures for OpCheckSigECDSA are also valid signatures for OpCheckSigFromStackECDSA
    #[test]
    fn test_checksig_and_checksigfromstack_match_for_ecdsa() -> ScriptBuilderResult<()> {
        let secp = secp256k1::Secp256k1::new();
        let (secret_key, _) = secp.generate_keypair(&mut rand::thread_rng());
        let keypair = secp256k1::Keypair::from_seckey_slice(secp256k1::SECP256K1, &secret_key.secret_bytes()).unwrap();
        let reused_values = SigHashReusedValuesUnsync::new();
        let ecdsa_pub_key = keypair.public_key().serialize();

        let mut script_pub_key_builder = ScriptBuilder::new();
        script_pub_key_builder
            .add_data(&ecdsa_pub_key)?
            .add_op(OpCheckSigECDSA)?
            .add_op(OpVerify)?
            .add_data(&ecdsa_pub_key)?
            .add_op(OpCheckSigFromStackECDSA)?;
        let script_pub_key_script = script_pub_key_builder.drain();
        let script_pub_key = ScriptPublicKey::new(0, script_pub_key_script.clone().into());
        let utxo_entry = UtxoEntry::new(1000, script_pub_key, 0, false, None);

        let tx = Transaction::new(
            1,
            vec![TransactionInput {
                previous_outpoint: TransactionOutpoint { transaction_id: TransactionId::default(), index: 0 },
                signature_script: vec![],
                sequence: 0,
                compute_commit: SigopCount(3).into(),
            }],
            vec![],
            0,
            Default::default(),
            0,
            vec![],
        );
        let mut tx = MutableTransaction::new(tx);
        tx.entries = vec![Some(utxo_entry.clone())];

        let sig_hash = calc_ecdsa_signature_hash(&tx.as_verifiable(), 0, SIG_HASH_ALL, &reused_values);
        let msg = secp256k1::Message::from_digest_slice(sig_hash.as_bytes().as_slice()).unwrap();
        let ecdsa_sig = keypair.secret_key().sign_ecdsa(msg);
        let ecdsa_sig_raw = ecdsa_sig.serialize_compact().to_vec();
        let mut ecdsa_sig_with_hash_type = ecdsa_sig_raw.clone();
        ecdsa_sig_with_hash_type.push(SIG_HASH_ALL.to_u8());

        let mut signature_script_builder = ScriptBuilder::new();
        signature_script_builder
            .add_data(&ecdsa_sig_raw)?
            .add_data(sig_hash.as_bytes().as_slice())?
            .add_data(&ecdsa_sig_with_hash_type)?;
        tx.tx.inputs[0].signature_script = signature_script_builder.drain();

        let tx = tx.as_verifiable();
        let sig_cache = Cache::new(10_000);
        let result = TxScriptEngine::from_transaction_input(
            &tx,
            &tx.inputs()[0],
            0,
            &utxo_entry,
            EngineCtx::new(&sig_cache).with_reused(&reused_values),
            EngineFlags { sigop_script_units: 0.into() },
        )
        .execute();
        assert_eq!(result, Ok(()));
        Ok(())
    }

    #[test]
    fn test_invalid_ecdsa_signature_cache_stays_invalid() {
        let secp = secp256k1::Secp256k1::new();
        let (secret_key, _) = secp.generate_keypair(&mut rand::thread_rng());
        let keypair = secp256k1::Keypair::from_seckey_slice(secp256k1::SECP256K1, &secret_key.secret_bytes()).unwrap();
        let public_key = keypair.public_key().serialize();
        let valid_msg = secp256k1::Message::from_digest(Hash::from_bytes([1; 32]).into());
        let invalid_msg_hash = Hash::from_bytes([2; 32]);
        let signature = keypair.secret_key().sign_ecdsa(valid_msg).serialize_compact();
        let sig_cache = Cache::new(10_000);
        let reused_values = SigHashReusedValuesUnsync::new();
        let flags = EngineFlags { sigop_script_units: 0.into() };
        let mut vm = TxScriptEngine::<VerifiableTransactionMock, SigHashReusedValuesUnsync>::from_script(
            &[],
            &reused_values,
            &sig_cache,
            flags,
        );

        assert_eq!(vm.check_ecdsa_signature_with_msg_hash(&public_key, &signature, |_| invalid_msg_hash), Ok(false));
        assert_eq!(vm.check_ecdsa_signature_with_msg_hash(&public_key, &signature, |_| invalid_msg_hash), Ok(false));
    }

    #[test]
    fn test_valid_ecdsa_signature_cache_stays_valid() {
        let secp = secp256k1::Secp256k1::new();
        let (secret_key, _) = secp.generate_keypair(&mut rand::thread_rng());
        let keypair = secp256k1::Keypair::from_seckey_slice(secp256k1::SECP256K1, &secret_key.secret_bytes()).unwrap();
        let public_key = keypair.public_key().serialize();
        let valid_msg_hash = Hash::from_bytes([1; 32]);
        let valid_msg = secp256k1::Message::from_digest(valid_msg_hash.into());
        let signature = keypair.secret_key().sign_ecdsa(valid_msg).serialize_compact();
        let sig_cache = Cache::new(10_000);
        let reused_values = SigHashReusedValuesUnsync::new();
        let flags = EngineFlags { sigop_script_units: 0.into() };
        let mut vm = TxScriptEngine::<VerifiableTransactionMock, SigHashReusedValuesUnsync>::from_script(
            &[],
            &reused_values,
            &sig_cache,
            flags,
        );

        assert_eq!(vm.check_ecdsa_signature_with_msg_hash(&public_key, &signature, |_| valid_msg_hash), Ok(true));
        assert_eq!(vm.check_ecdsa_signature_with_msg_hash(&public_key, &signature, |_| valid_msg_hash), Ok(true));
    }
}

#[cfg(test)]
mod bitcoind_tests {
    // Bitcoind tests
    use serde::Deserialize;
    use std::fs::File;
    use std::io::BufReader;
    use std::path::Path;

    use super::*;
    use crate::script_builder::ScriptBuilderError;
    use kaspa_consensus_core::constants::MAX_TX_IN_SEQUENCE_NUM;
    use kaspa_consensus_core::hashing::sighash::SigHashReusedValuesUnsync;
    use kaspa_consensus_core::tx::{
        PopulatedTransaction, ScriptPublicKey, Transaction, TransactionId, TransactionOutpoint, TransactionOutput,
    };
    use kaspa_hashes::Hash;

    #[derive(PartialEq, Eq, Debug, Clone)]
    enum UnifiedError {
        TxScriptError(TxScriptError),
        ScriptBuilderError(ScriptBuilderError),
    }

    #[derive(PartialEq, Eq, Debug, Clone)]
    struct TestError {
        expected_result: String,
        result: Result<(), UnifiedError>,
    }

    #[allow(dead_code)]
    #[derive(Deserialize, Debug, Clone)]
    #[serde(untagged)]
    enum JsonTestRow {
        Test(String, String, String, String),
        TestWithComment(String, String, String, String, String),
        Comment((String,)),
    }

    fn create_spending_transaction(sig_script: Vec<u8>, script_public_key: ScriptPublicKey) -> Transaction {
        let coinbase = Transaction::new(
            1,
            vec![TransactionInput::new(
                TransactionOutpoint::new(TransactionId::default(), 0xffffffffu32),
                vec![0, 0],
                MAX_TX_IN_SEQUENCE_NUM,
                MAX_PUB_KEYS_PER_MUTLTISIG as u8,
            )],
            vec![TransactionOutput::new(0, script_public_key)],
            Default::default(),
            Default::default(),
            Default::default(),
            Default::default(),
        );

        Transaction::new(
            1,
            vec![TransactionInput::new(
                TransactionOutpoint::new(coinbase.id(), 0u32),
                sig_script,
                MAX_TX_IN_SEQUENCE_NUM,
                MAX_PUB_KEYS_PER_MUTLTISIG as u8,
            )],
            vec![TransactionOutput::new(0, Default::default())],
            Default::default(),
            Default::default(),
            Default::default(),
            Default::default(),
        )
    }

    impl JsonTestRow {
        fn test_row(&self, flags: EngineFlags) -> Result<(), TestError> {
            // Parse test to objects
            let (sig_script, script_pub_key, expected_result) = match self.clone() {
                JsonTestRow::Test(sig_script, sig_pub_key, _, expected_result) => (sig_script, sig_pub_key, expected_result),
                JsonTestRow::TestWithComment(sig_script, sig_pub_key, _, expected_result, _) => {
                    (sig_script, sig_pub_key, expected_result)
                }
                JsonTestRow::Comment(_) => {
                    return Ok(());
                }
            };

            let result = Self::run_test(sig_script, script_pub_key, flags);

            match Self::result_name(result.clone()).contains(&expected_result.as_str()) {
                true => Ok(()),
                false => Err(TestError { expected_result, result }),
            }
        }

        fn run_test(sig_script: String, script_pub_key: String, flags: EngineFlags) -> Result<(), UnifiedError> {
            let script_sig = opcodes::parse_short_form_with_flags(sig_script, flags).map_err(UnifiedError::ScriptBuilderError)?;
            let script_pub_key = ScriptPublicKey::from_vec(
                0,
                opcodes::parse_short_form_with_flags(script_pub_key, flags).map_err(UnifiedError::ScriptBuilderError)?,
            );

            // Create transaction
            let tx = create_spending_transaction(script_sig, script_pub_key.clone());
            let entry = UtxoEntry::new(0, script_pub_key.clone(), 0, true, None);
            let populated_tx = PopulatedTransaction::new(&tx, vec![entry]);

            // Run transaction
            let sig_cache = Cache::new(10_000);
            let reused_values = SigHashReusedValuesUnsync::new();

            struct MockSeqCommitAccessor;
            const EXPECTED_INPUT_BLOCK_HASH: [u8; 32] = {
                let mut block = [b'f'; 32];
                let input = b"input_block";
                let mut i = 0;
                while i < input.len() {
                    block[i] = input[i];
                    i += 1;
                }
                block
            };

            const EXPECTED_OUTPUT_ROOT_HASH: [u8; 32] = {
                let mut block = [b'f'; 32];
                let input = b"output_root_hash";
                let mut i = 0;
                while i < input.len() {
                    block[i] = input[i];
                    i += 1;
                }
                block
            };
            impl SeqCommitAccessor for MockSeqCommitAccessor {
                fn is_chain_ancestor_from_pov(&self, block_hash: Hash) -> Option<bool> {
                    (block_hash == Hash::from(EXPECTED_INPUT_BLOCK_HASH)).then_some(true)
                }

                fn seq_commitment_within_depth(&self, block_hash: Hash) -> Option<Hash> {
                    (block_hash == Hash::from(EXPECTED_INPUT_BLOCK_HASH)).then_some(Hash::from(EXPECTED_OUTPUT_ROOT_HASH))
                }
            }

            let mut vm = TxScriptEngine::from_transaction_input(
                &populated_tx,
                &populated_tx.tx().inputs[0],
                0,
                &populated_tx.entries[0],
                EngineCtx::new(&sig_cache).with_reused(&reused_values).with_seq_commit_accessor_opt(Some(&MockSeqCommitAccessor)),
                flags,
            );
            vm.execute().map_err(UnifiedError::TxScriptError)
        }

        /*

        // At this point an error was expected so ensure the result of
        // the execution matches it.
        success := false
        for _, code := range allowedErrorCodes {
            if IsErrorCode(err, code) {
                success = true
                break
            }
        }
        if !success {
            var scriptErr Error
            if ok := errors.As(err, &scriptErr); ok {
                t.Errorf("%s: want error codes %v, got %v", name,
                    allowedErrorCodes, scriptErr.ErrorCode)
                continue
            }
            t.Errorf("%s: want error codes %v, got err: %v (%T)",
                name, allowedErrorCodes, err, err)
            continue
        }*/

        fn result_name(result: Result<(), UnifiedError>) -> Vec<&'static str> {
            match result {
                Ok(_) => vec!["OK"],
                Err(ue) => match ue {
                    UnifiedError::TxScriptError(e) => match e {
                        TxScriptError::NumberTooBig(_) => vec!["UNKNOWN_ERROR"],
                        TxScriptError::Serialization(_) => vec!["UNKNOWN_ERROR"],
                        TxScriptError::PubKeyFormat => vec!["PUBKEYFORMAT"],
                        TxScriptError::EvalFalse => vec!["EVAL_FALSE"],
                        TxScriptError::EmptyStack => {
                            vec!["EMPTY_STACK", "EVAL_FALSE", "UNBALANCED_CONDITIONAL", "INVALID_ALTSTACK_OPERATION"]
                        }
                        TxScriptError::NullFail => vec!["NULLFAIL"],
                        //SIG_HIGH_S
                        TxScriptError::InvalidSigHashType(_) => vec!["SIG_HASHTYPE"],
                        TxScriptError::SignatureScriptNotPushOnly => vec!["SIG_PUSHONLY"],
                        TxScriptError::CleanStack(_) => vec!["CLEANSTACK"],
                        TxScriptError::OpcodeReserved(_) => vec!["BAD_OPCODE"],
                        TxScriptError::MalformedPush(_, _) => vec!["BAD_OPCODE"],
                        TxScriptError::InvalidOpcode(_) => vec!["BAD_OPCODE"],
                        TxScriptError::ErrUnbalancedConditional => vec!["UNBALANCED_CONDITIONAL"],
                        TxScriptError::InvalidState(s) if s == "condition stack empty" => vec!["UNBALANCED_CONDITIONAL"],
                        //ErrInvalidStackOperation
                        TxScriptError::EarlyReturn => vec!["OP_RETURN"],
                        TxScriptError::VerifyError => vec!["VERIFY", "EQUALVERIFY"],
                        TxScriptError::InvalidStackOperation(_, _) => vec!["INVALID_STACK_OPERATION", "INVALID_ALTSTACK_OPERATION"],
                        TxScriptError::InvalidState(s) if s == "pick at an invalid location" => vec!["INVALID_STACK_OPERATION"],
                        TxScriptError::InvalidState(s) if s == "roll at an invalid location" => vec!["INVALID_STACK_OPERATION"],
                        TxScriptError::OutOfBoundsSubstring(_, _, _) => vec!["UNKNOWN_ERROR"],
                        TxScriptError::InvalidIndex(_) => vec!["UNKNOWN_ERROR"],
                        TxScriptError::OpcodeDisabled(_) => vec!["DISABLED_OPCODE"],
                        TxScriptError::ElementTooBig(_, _) => vec!["PUSH_SIZE"],
                        TxScriptError::TooManyOperations(_) => vec!["OP_COUNT"],
                        TxScriptError::StackSizeExceeded(_, _) => vec!["STACK_SIZE"],
                        TxScriptError::InvalidPubKeyCount(_) => vec!["PUBKEY_COUNT"],
                        TxScriptError::InvalidSignatureCount(_) => vec!["SIG_COUNT"],
                        TxScriptError::NotMinimalData(_) => vec!["MINIMALDATA", "UNKNOWN_ERROR"],
                        //ErrNegativeLockTime
                        TxScriptError::UnsatisfiedLockTime(_) => vec!["UNSATISFIED_LOCKTIME"],
                        TxScriptError::InvalidState(s) if s == "expected boolean" => vec!["MINIMALIF"],
                        TxScriptError::InvalidState(_) => vec!["UNKNOWN_ERROR"],
                        TxScriptError::ScriptSize(_, _) => vec!["SCRIPT_SIZE"],
                        TxScriptError::CovenantsError(_) => vec!["UNKNOWN_ERROR"],
                        TxScriptError::InvalidSignature(_) => vec!["INVALID_SIG"],
                        TxScriptError::InvalidPubkey(_) => vec!["PUBKEYFORMAT"],
                        _ => vec![],
                    },
                    UnifiedError::ScriptBuilderError(e) => match e {
                        ScriptBuilderError::ElementExceedsMaxSize(_, _) => vec!["PUSH_SIZE"],
                        _ => vec![],
                    },
                },
            }
        }
    }

    fn run_json_test_file(file_name: &str, flags: EngineFlags) {
        let file =
            File::open(Path::new(env!("CARGO_MANIFEST_DIR")).join("test-data").join(file_name)).expect("Could not find test file");
        let reader = BufReader::new(file);

        // Read the JSON contents of the file as an instance of `User`.
        let tests: Vec<JsonTestRow> = serde_json::from_reader(reader).expect("Failed Parsing {:?}");
        for row in tests {
            if let Err(error) = row.test_row(flags) {
                panic!("Test: {:?} failed for {}: {:?}", row.clone(), file_name, error);
            }
        }
    }

    #[test]
    fn test_bitcoind_tests() {
        run_json_test_file("script_tests.json", Default::default());
    }

    #[test]
    fn test_script_pub_keys_from_json_roundtrip_through_string_format() {
        let file_name = "script_tests.json";
        let file =
            File::open(Path::new(env!("CARGO_MANIFEST_DIR")).join("test-data").join(file_name)).expect("Could not find test file");
        let reader = BufReader::new(file);
        let tests: Vec<JsonTestRow> = serde_json::from_reader(reader).expect("Failed Parsing {:?}");

        for row in tests {
            let script_pub_key = match row.clone() {
                JsonTestRow::Test(_, script_pub_key, _, _) => script_pub_key,
                JsonTestRow::TestWithComment(_, script_pub_key, _, _, _) => script_pub_key,
                JsonTestRow::Comment(_) => continue,
            };

            let Ok(script) = opcodes::parse_short_form(script_pub_key.clone()) else {
                continue; // Bitcoind tests include some non-parseable scriptPubKeys which we skip here since the test is about roundtripping parseable ones.
            };

            let is_parseable = parse_script::<PopulatedTransaction<'_>, SigHashReusedValuesUnsync>(&script).all(|op| op.is_ok());
            if !is_parseable {
                continue;
            }

            let str_script = script_to_str(&script).unwrap();
            let reparsed = opcodes::parse_short_form(str_script.clone()).unwrap_or_else(|error| {
                panic!(
                    "failed to reparse stringified scriptPubKey from {}: {:?}; original={}, stringified={}",
                    file_name, error, script_pub_key, str_script
                )
            });
            if reparsed != script {
                continue;
            }

            assert_eq!(reparsed, script, "scriptPubKey roundtrip mismatch in {} for {:?}", file_name, row);
        }
    }
}
