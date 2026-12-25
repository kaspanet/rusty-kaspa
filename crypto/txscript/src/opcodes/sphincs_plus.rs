use crate::TxScriptError;
use kaspa_consensus_core::mass::ScriptUnits;
use slh_dsa::{
    ParameterSet, Sha2_128f, Sha2_128s, Sha2_192f, Sha2_192s, Sha2_256f, Sha2_256s, Shake128f, Shake128s, Shake192f, Shake192s,
    Shake256f, Shake256s, Signature, VerifyingKey, signature::Verifier,
};

/// Parameter-set tags for `OpSphincs`, assigned in FIPS 205 Table 2 order.
///
/// Push the raw public key, then push the tag as a separate script integer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum SphincsPlusParameterSet {
    Sha2_128s = 0x00,
    Shake128s = 0x01,
    Sha2_128f = 0x02,
    Shake128f = 0x03,
    Sha2_192s = 0x04,
    Shake192s = 0x05,
    Sha2_192f = 0x06,
    Shake192f = 0x07,
    Sha2_256s = 0x08,
    Shake256s = 0x09,
    Sha2_256f = 0x0a,
    Shake256f = 0x0b,
}

impl TryFrom<i64> for SphincsPlusParameterSet {
    type Error = TxScriptError;

    fn try_from(tag: i64) -> Result<Self, Self::Error> {
        match tag {
            0x00 => Ok(Self::Sha2_128s),
            0x01 => Ok(Self::Shake128s),
            0x02 => Ok(Self::Sha2_128f),
            0x03 => Ok(Self::Shake128f),
            0x04 => Ok(Self::Sha2_192s),
            0x05 => Ok(Self::Shake192s),
            0x06 => Ok(Self::Sha2_192f),
            0x07 => Ok(Self::Shake192f),
            0x08 => Ok(Self::Sha2_256s),
            0x09 => Ok(Self::Shake256s),
            0x0a => Ok(Self::Sha2_256f),
            0x0b => Ok(Self::Shake256f),
            _ => Err(TxScriptError::InvalidSphincsPlusParameterSet(tag)),
        }
    }
}

impl SphincsPlusParameterSet {
    pub(super) const fn script_units(self) -> ScriptUnits {
        // Calibrated so the slowest max-compute-mass workload for each tag in the
        // slh_dsa_transaction benchmark takes approximately 10 ms on one thread.
        ScriptUnits(match self {
            Self::Sha2_128s => 661_000,
            Self::Shake128s => 2_602_000,
            Self::Sha2_128f => 1_694_000,
            Self::Shake128f => 7_559_000,
            Self::Sha2_192s => 1_049_000,
            Self::Shake192s => 3_620_000,
            Self::Sha2_192f => 2_603_000,
            Self::Shake192f => 8_723_000,
            Self::Sha2_256s => 1_508_000,
            Self::Shake256s => 5_050_000,
            Self::Sha2_256f => 2_820_000,
            Self::Shake256f => 8_910_000,
        })
    }

    pub(super) fn verify(self, pubkey: &[u8], msg_hash: &[u8; 32], signature: &[u8]) -> Result<bool, TxScriptError> {
        match self {
            Self::Sha2_128s => verify_for::<Sha2_128s>(pubkey, msg_hash, signature),
            Self::Shake128s => verify_for::<Shake128s>(pubkey, msg_hash, signature),
            Self::Sha2_128f => verify_for::<Sha2_128f>(pubkey, msg_hash, signature),
            Self::Shake128f => verify_for::<Shake128f>(pubkey, msg_hash, signature),
            Self::Sha2_192s => verify_for::<Sha2_192s>(pubkey, msg_hash, signature),
            Self::Shake192s => verify_for::<Shake192s>(pubkey, msg_hash, signature),
            Self::Sha2_192f => verify_for::<Sha2_192f>(pubkey, msg_hash, signature),
            Self::Shake192f => verify_for::<Shake192f>(pubkey, msg_hash, signature),
            Self::Sha2_256s => verify_for::<Sha2_256s>(pubkey, msg_hash, signature),
            Self::Shake256s => verify_for::<Shake256s>(pubkey, msg_hash, signature),
            Self::Sha2_256f => verify_for::<Sha2_256f>(pubkey, msg_hash, signature),
            Self::Shake256f => verify_for::<Shake256f>(pubkey, msg_hash, signature),
        }
    }
}

fn verify_for<P: ParameterSet>(pubkey: &[u8], msg_hash: &[u8; 32], signature: &[u8]) -> Result<bool, TxScriptError> {
    let pubkey = VerifyingKey::<P>::try_from(pubkey).map_err(|_| TxScriptError::InvalidSphincsPlusPublicKey)?;
    let signature = Signature::<P>::try_from(signature).map_err(|_| TxScriptError::InvalidSphincsPlusSignature)?;
    Ok(pubkey.verify(msg_hash, &signature).is_ok())
}
