use crate::TxScriptError;
use kaspa_consensus_core::mass::ScriptUnits;

#[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
mod native;
#[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
mod rustcrypto;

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
        // SHA2-128s targets 10 ms for a single-threaded 500,000-compute-mass
        // transaction. The other prices scale by the Rust verifier benchmark ratios.
        ScriptUnits(match self {
            Self::Sha2_128s => 385_000,
            Self::Shake128s => 1_436_054,
            Self::Sha2_128f => 1_084_805,
            Self::Shake128f => 4_361_910,
            Self::Sha2_192s => 673_808,
            Self::Shake192s => 2_153_558,
            Self::Sha2_192f => 1_771_307,
            Self::Shake192f => 6_653_744,
            Self::Sha2_256s => 947_239,
            Self::Shake256s => 3_160_142,
            Self::Sha2_256f => 1_898_231,
            Self::Shake256f => 6_575_013,
        })
    }

    /// Verify a pure SLH-DSA signature over a 32-byte message with an empty context.
    pub fn verify(self, pubkey: &[u8], msg_hash: &[u8; 32], signature: &[u8]) -> Result<bool, TxScriptError> {
        cfg_if::cfg_if! {
            if #[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))] {
                native::verify(self, pubkey, msg_hash, signature)
            } else {
                rustcrypto::verify(self, pubkey, msg_hash, signature)
            }
        }
    }
}
