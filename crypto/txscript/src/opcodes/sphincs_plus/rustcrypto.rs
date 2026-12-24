use slh_dsa::{
    ParameterSet, Sha2_128f, Sha2_128s, Sha2_192f, Sha2_192s, Sha2_256f, Sha2_256s, Shake128f, Shake128s, Shake192f, Shake192s,
    Shake256f, Shake256s, Signature, VerifyingKey, signature::Verifier,
};

use super::SphincsPlusParameterSet;
use crate::TxScriptError;

pub(super) fn verify(
    parameter_set: SphincsPlusParameterSet,
    pubkey: &[u8],
    msg_hash: &[u8; 32],
    signature: &[u8],
) -> Result<bool, TxScriptError> {
    match parameter_set {
        SphincsPlusParameterSet::Sha2_128s => verify_for::<Sha2_128s>(pubkey, msg_hash, signature),
        SphincsPlusParameterSet::Shake128s => verify_for::<Shake128s>(pubkey, msg_hash, signature),
        SphincsPlusParameterSet::Sha2_128f => verify_for::<Sha2_128f>(pubkey, msg_hash, signature),
        SphincsPlusParameterSet::Shake128f => verify_for::<Shake128f>(pubkey, msg_hash, signature),
        SphincsPlusParameterSet::Sha2_192s => verify_for::<Sha2_192s>(pubkey, msg_hash, signature),
        SphincsPlusParameterSet::Shake192s => verify_for::<Shake192s>(pubkey, msg_hash, signature),
        SphincsPlusParameterSet::Sha2_192f => verify_for::<Sha2_192f>(pubkey, msg_hash, signature),
        SphincsPlusParameterSet::Shake192f => verify_for::<Shake192f>(pubkey, msg_hash, signature),
        SphincsPlusParameterSet::Sha2_256s => verify_for::<Sha2_256s>(pubkey, msg_hash, signature),
        SphincsPlusParameterSet::Shake256s => verify_for::<Shake256s>(pubkey, msg_hash, signature),
        SphincsPlusParameterSet::Sha2_256f => verify_for::<Sha2_256f>(pubkey, msg_hash, signature),
        SphincsPlusParameterSet::Shake256f => verify_for::<Shake256f>(pubkey, msg_hash, signature),
    }
}

fn verify_for<P: ParameterSet>(pubkey: &[u8], msg_hash: &[u8; 32], signature: &[u8]) -> Result<bool, TxScriptError> {
    let pubkey = VerifyingKey::<P>::try_from(pubkey).map_err(|_| TxScriptError::InvalidSphincsPlusPublicKey)?;
    let signature = Signature::<P>::try_from(signature).map_err(|_| TxScriptError::InvalidSphincsPlusSignature)?;
    Ok(pubkey.verify(msg_hash, &signature).is_ok())
}
