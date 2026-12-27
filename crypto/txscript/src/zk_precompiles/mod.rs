mod error;
mod fields;
pub mod groth16;
pub mod risc0;
pub mod tags;
pub mod tests;
#[allow(deprecated)]
use crate::zk_precompiles::risc0::R0SuccinctPrecompile;
use crate::{
    data_stack::Stack,
    opcodes::i32s_to_usizes,
    runtime_resource_meter::RuntimeResourceMeter,
    zk_precompiles::{error::ZkIntegrityError, groth16::Groth16Precompile, tags::ZkTag},
};
use kaspa_consensus_core::mass::ScriptUnits;
use kaspa_txscript_errors::TxScriptError;

trait ZkPrecompile {
    type Error: Into<ZkIntegrityError> + std::fmt::Display;
    fn verify_zk(dstack: &mut Stack, meter: &mut RuntimeResourceMeter) -> Result<(), Self::Error>;
}

pub(crate) fn parse_tag(dstack: &mut Stack) -> Result<ZkTag, TxScriptError> {
    let tag_bytes = dstack.pop()?;
    match tag_bytes.as_slice() {
        [tag_byte] => ZkTag::try_from(*tag_byte).map_err(|e| TxScriptError::ZkIntegrity(e.to_string())),
        [] => Err(TxScriptError::ZkIntegrity("Tag byte is missing".to_string())),
        _ => Err(TxScriptError::ZkIntegrity(format!("Tag byte length {} is invalid", tag_bytes.len()))),
    }
}

/// Consumes a deprecated precompile's arguments without validating its proof.
#[allow(deprecated)]
pub(crate) fn discard_zk_arguments(tag: ZkTag, dstack: &mut Stack) -> Result<(), TxScriptError> {
    match tag {
        ZkTag::Groth16 => {
            // Verifying key, proof, public input count, then the public inputs.
            dstack.drop_items::<2>()?;
            let [n_inputs] = i32s_to_usizes(dstack.pop_items::<1, i32>()?)?;
            for _ in 0..n_inputs {
                dstack.drop_items::<1>()?;
            }
        }
        ZkTag::R0Succinct => dstack.drop_items::<8>()?,
    }
    Ok(())
}

/**
 * Verifies a ZK proof from the data stack.
 * The first byte on the stack indicates the ZK tag (proof type).
 */
#[allow(deprecated)]
pub(crate) fn verify_zk(tag: ZkTag, dstack: &mut Stack, meter: &mut RuntimeResourceMeter) -> Result<(), TxScriptError> {
    // Match the tag and verify the proof accordingly
    match tag {
        ZkTag::Groth16 => Groth16Precompile::verify_zk(dstack, meter).map_err(|e| TxScriptError::ZkIntegrity(e.to_string())),
        ZkTag::R0Succinct => R0SuccinctPrecompile::verify_zk(dstack, meter).map_err(|e| TxScriptError::ZkIntegrity(e.to_string())),
    }
}

/**
 * A helper function to compute the cost (in script units) of a ZK proof based on its tag.
 */
pub fn compute_zk_cost(tag: u8) -> ScriptUnits {
    ZkTag::try_from(tag).map(|t| t.cost()).unwrap_or(ZkTag::max_cost()) // Default to max cost for unknown tags
}
