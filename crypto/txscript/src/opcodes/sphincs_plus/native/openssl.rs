//! OpenSSL verification for the SLH-DSA parameter sets that BoringSSL doesn't handle.
//!
//! EVP is OpenSSL's high-level cryptography API. A provider is a collection of
//! algorithm implementations. We use EVP to import the public key and ask the
//! default provider to check the signature against the message.

use std::{
    ffi::{CStr, c_char, c_int},
    ptr::{NonNull, null, null_mut},
    sync::OnceLock,
};

use openssl_sys as ffi;

use super::{SphincsPlusParameterSet, validate_lengths};
use crate::TxScriptError;

// OpenSSL can have several implementations of the same algorithm. This filter
// tells it to choose the one from the built-in provider named "default".
const DEFAULT_PROVIDER: &CStr = c"provider=default";

// The first caller initializes OpenSSL's library context. OnceLock also caches
// initialization errors so later calls can report them without retrying setup.
static VERIFICATION_CONTEXT: OnceLock<Result<VerificationContext, TxScriptError>> = OnceLock::new();

// The openssl-sys crate (aliased as ffi) supplies Rust declarations for OpenSSL's
// C API. Version 0.9.117 omits these three, so we declare them here using the
// signatures from openssl/evp.h and openssl/err.h.
unsafe extern "C" {
    // Configures the EVP_MD_CTX (ctx) for verification with pkey. The shared
    // library context (libctx) and property filter guide algorithm lookup.
    fn EVP_DigestVerifyInit_ex(
        ctx: *mut ffi::EVP_MD_CTX,
        pctx: *mut *mut ffi::EVP_PKEY_CTX,
        digest_name: *const c_char,
        libctx: *mut ffi::OSSL_LIB_CTX,
        properties: *const c_char,
        pkey: *mut ffi::EVP_PKEY,
        params: *const ffi::OSSL_PARAM,
    ) -> c_int;

    // OpenSSL keeps a queue of errors for each thread. Before verification, we
    // mark the newest error on this thread so we can later remove only newer errors.
    // Returns 1 if it marked an existing error, or 0 if the queue was empty.
    fn ERR_set_mark() -> c_int;

    // Removes errors from newest to oldest until it reaches a marked error.
    // It removes the mark, keeps the marked error and all older errors, and returns 1.
    // If it finds no mark, it empties the queue and returns 0.
    // For example, if verification adds C and D after we mark B, popping restores
    // the original queue [A, B] from [A, B*, C, D], where * denotes the mark.
    fn ERR_pop_to_mark() -> c_int;
}

// OSSL_LIB_CTX is OpenSSL's library context. It keeps track of which providers
// are available when looking up algorithms. All our verification calls share it.
// Each call keeps its own signature verification state in a separate EVP_MD_CTX.
struct VerificationContext(NonNull<ffi::OSSL_LIB_CTX>);

// SAFETY: OpenSSL synchronizes access to the library context. After initialization,
// we use only the built-in provider and create a separate EVP context per call.
unsafe impl Send for VerificationContext {}
// SAFETY: The library context and provider live for the process lifetime, and
// shared access follows the same invariant as Send.
unsafe impl Sync for VerificationContext {}

impl VerificationContext {
    fn new() -> Result<Self, TxScriptError> {
        // SAFETY: A fresh context is private until OnceLock publishes it. The
        // built-in provider is loaded once and kept for the process lifetime.
        unsafe {
            // A private library context keeps our provider selection independent
            // of the application's global OpenSSL settings.
            let libctx = NonNull::new(ffi::OSSL_LIB_CTX_new())
                .ok_or_else(|| TxScriptError::InvalidState("Failed to allocate OpenSSL library context".to_string()))?;

            // Loading "default" makes its algorithms available in this context.
            // On success we keep the provider loaded for as long as the context lives.
            if ffi::OSSL_PROVIDER_load(libctx.as_ptr(), c"default".as_ptr()).is_null() {
                // The context was allocated, but we cannot use it without the provider.
                ffi::OSSL_LIB_CTX_free(libctx.as_ptr());
                return Err(TxScriptError::InvalidState("Failed to load OpenSSL default provider".to_string()));
            }
            Ok(Self(libctx))
        }
    }

    fn verify(&self, algorithm: &CStr, public_key: &[u8], message: &[u8], signature: &[u8]) -> c_int {
        // SAFETY: The shared library context stays live throughout verification.
        // CStr supplies NUL-terminated names. For binary data we pass each slice's
        // pointer and length together, and the slices stay live through the calls.
        unsafe {
            let libctx = self.0.as_ptr();
            let properties = DEFAULT_PROVIDER.as_ptr();

            // EVP_PKEY is OpenSSL's key object. Import the script's raw public
            // key bytes along with the algorithm name so EVP knows how to use them.
            let pkey =
                ffi::EVP_PKEY_new_raw_public_key_ex(libctx, algorithm.as_ptr(), properties, public_key.as_ptr(), public_key.len());

            // MD stands for message digest. EVP also uses this type for the
            // mutable state of a signature check. EVP_MD_CTX_new allocates an
            // empty object for this call and returns null if allocation fails.
            let ctx = ffi::EVP_MD_CTX_new();

            // EVP_DigestVerifyInit_ex sets up ctx with the public key and the
            // selected algorithm. Only a return value of 1 lets us use ctx below.
            // We pass null for three arguments, each for a different reason.
            // - pctx would expose the EVP_PKEY_CTX that OpenSSL creates and
            //   attaches to ctx for the key-specific part of verification.
            // - digest_name must be null because SLH-DSA handles hashing internally.
            // - params defaults to pure SLH-DSA with an empty context string. This
            //   string is optional data bound to the signature, separate from libctx and ctx.
            let result = if !pkey.is_null()
                && !ctx.is_null()
                && EVP_DigestVerifyInit_ex(ctx, null_mut(), null(), libctx, properties, pkey, null()) == 1
            {
                // EVP_DigestVerify uses the state in ctx to check the entire
                // message and its detached signature in one call.
                ffi::EVP_DigestVerify(ctx, signature.as_ptr(), signature.len(), message.as_ptr(), message.len())
            } else {
                // Reserve 0 for a signature that failed verification. Use -1 when
                // setup failed and we could not perform the check.
                -1
            };

            // Free the operation state, including its internal EVP_PKEY_CTX,
            // then release the public key we imported. Both frees accept null,
            // so the same cleanup works if allocation or initialization failed.
            ffi::EVP_MD_CTX_free(ctx);
            ffi::EVP_PKEY_free(pkey);
            result
        }
    }
}

pub(super) fn verify(
    parameter_set: SphincsPlusParameterSet,
    public_key: &[u8],
    message: &[u8],
    signature: &[u8],
) -> Result<bool, TxScriptError> {
    use SphincsPlusParameterSet::*;

    // Report incorrect key or signature lengths as script errors before calling OpenSSL.
    validate_lengths(parameter_set, public_key, signature)?;

    // The key bytes alone cannot distinguish variants of the same size. Use the
    // parameter set selected by the script to supply OpenSSL's exact algorithm name.
    let algorithm = match parameter_set {
        Sha2_128s => c"SLH-DSA-SHA2-128s",
        Sha2_128f => c"SLH-DSA-SHA2-128f",
        Sha2_192s => c"SLH-DSA-SHA2-192s",
        Sha2_192f => c"SLH-DSA-SHA2-192f",
        Sha2_256s => c"SLH-DSA-SHA2-256s",
        Sha2_256f => c"SLH-DSA-SHA2-256f",
        Shake128s => c"SLH-DSA-SHAKE-128s",
        Shake128f => c"SLH-DSA-SHAKE-128f",
        Shake192s => c"SLH-DSA-SHAKE-192s",
        Shake192f => c"SLH-DSA-SHAKE-192f",
        Shake256s => c"SLH-DSA-SHAKE-256s",
        Shake256f => c"SLH-DSA-SHAKE-256f",
    };

    // OpenSSL records diagnostic messages in a queue shared by all OpenSSL calls
    // on this thread. Even a bad signature can leave entries there. Mark the last
    // existing entry so we can discard our diagnostics and preserve earlier ones.
    //
    // SAFETY: The mark, verification and cleanup all run on the same thread.
    let result = unsafe {
        let marked = ERR_set_mark() == 1;
        // A failed initialization can leave errors in the thread's queue.
        // An early return would skip cleanup and leave those errors and any mark
        // in place. Save the result so we can clean up before returning.
        let result = VERIFICATION_CONTEXT
            .get_or_init(VerificationContext::new)
            .as_ref()
            .map(|ctx| ctx.verify(algorithm, public_key, message, signature));

        // Cleanup the new errors from the error queue.
        if marked {
            ERR_pop_to_mark();
        } else {
            // The queue was empty on entry, so every error in it came from this call.
            ffi::ERR_clear_error();
        }
        result
    };

    // Only 1 and 0 are signature verdicts. Other values (including our -1 for
    // setup failure) mean we could not complete verification.
    match result.map_err(TxScriptError::clone)? {
        1 => Ok(true),
        0 => Ok(false),
        _ => Err(TxScriptError::InvalidState(format!("OpenSSL SLH-DSA verification error for {algorithm:?}"))),
    }
}
