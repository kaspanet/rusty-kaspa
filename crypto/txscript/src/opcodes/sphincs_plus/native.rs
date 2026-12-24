use std::{ffi::c_int, ptr};

use rama_boring_sys as _;

use super::SphincsPlusParameterSet;
use crate::TxScriptError;

mod openssl;

// C function pointer for detached verification with a fixed-size public key.
// Returns 1 for a valid signature and 0 otherwise.
type BoringVerifier = unsafe extern "C" fn(
    signature: *const u8,
    signature_len: usize,
    // The caller must supply a buffer of the selected verifier's public-key length.
    public_key: *const u8, // C: const uint8_t public_key[32] (SHA2-128s) or const uint8_t public_key[64] (SHAKE-256f).
    message: *const u8,
    message_len: usize,
    context: *const u8,
    context_len: usize,
) -> c_int;

// The pinned rama-boring-sys build prefixes the upstream C symbols so that
// BoringSSL and OpenSSL can link into the same binary.
unsafe extern "C" {
    #[link_name = "rama_boring_0_9_0_SLHDSA_SHA2_128S_verify"]
    fn boring_sha2_128s_verify(
        signature: *const u8,
        signature_len: usize,
        public_key: *const u8,
        message: *const u8,
        message_len: usize,
        context: *const u8,
        context_len: usize,
    ) -> c_int;
    #[link_name = "rama_boring_0_9_0_SLHDSA_SHAKE_256F_verify"]
    fn boring_shake_256f_verify(
        signature: *const u8,
        signature_len: usize,
        public_key: *const u8,
        message: *const u8,
        message_len: usize,
        context: *const u8,
        context_len: usize,
    ) -> c_int;

}

pub(super) fn verify(
    parameter_set: SphincsPlusParameterSet,
    public_key: &[u8],
    message: &[u8],
    signature: &[u8],
) -> Result<bool, TxScriptError> {
    boring_verify(parameter_set, public_key, message, signature)
        .unwrap_or_else(|| openssl::verify(parameter_set, public_key, message, signature))
}

fn validate_lengths(parameter_set: SphincsPlusParameterSet, public_key: &[u8], signature: &[u8]) -> Result<(), TxScriptError> {
    use SphincsPlusParameterSet::*;

    let (pubkey_len, signature_len) = match parameter_set {
        Sha2_128s | Shake128s => (32, 7_856),
        Sha2_128f | Shake128f => (32, 17_088),
        Sha2_192s | Shake192s => (48, 16_224),
        Sha2_192f | Shake192f => (48, 35_664),
        Sha2_256s | Shake256s => (64, 29_792),
        Sha2_256f | Shake256f => (64, 49_856),
    };
    if public_key.len() != pubkey_len {
        return Err(TxScriptError::InvalidSphincsPlusPublicKey);
    }
    if signature.len() != signature_len {
        return Err(TxScriptError::InvalidSphincsPlusSignature);
    }
    Ok(())
}

fn boring_verify(
    parameter_set: SphincsPlusParameterSet,
    public_key: &[u8],
    message: &[u8],
    signature: &[u8],
) -> Option<Result<bool, TxScriptError>> {
    let verify: BoringVerifier = match parameter_set {
        SphincsPlusParameterSet::Sha2_128s => boring_sha2_128s_verify,
        SphincsPlusParameterSet::Shake256f => boring_shake_256f_verify,
        _ => return None,
    };

    Some(validate_lengths(parameter_set, public_key, signature).map(|()| {
        // SAFETY: The selected verifier and the checked lengths are for the same
        // parameter set.
        let result = unsafe {
            verify(signature.as_ptr(), signature.len(), public_key.as_ptr(), message.as_ptr(), message.len(), ptr::null(), 0)
        };
        result == 1
    }))
}
