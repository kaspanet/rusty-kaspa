//! Tweakable WOTS+C verification with w = 32 (SPHINCS+C paper, §5, Algorithm 6).
//!
//! At build time BLAKE3 derives keys using separate WOTS+C contexts for chain
//! steps, the message challenge, and public-key compression. A chain key takes
//! the zero-based chain index and step index as its two-byte derivation input.
//! The keyed hash input always starts with the public seed.
//!
//! As in SPHINCS+C's WOTS public-key compression, verification reconstructs
//! the endpoints and hashes them with the public seed. The signature supplies
//! the 32-byte public seed, the ordered chain values, and the 32-byte
//! big-endian counter, in that order.
//! The challenge uses five-bit digits, read most significant bit first. Its
//! final digit contains the last digest bit followed by four zero bits.
//! <https://eprint.iacr.org/2022/778>

#[path = "wots_c_params.rs"]
mod params;
pub(super) use params::{CHAINS, DIGIT_BITS, DigitWidth, MAX_DIGIT, WORD_SIZE};

pub(super) const TARGET_SUM: usize = CHAINS * MAX_DIGIT / 2;
pub(super) const COUNTER_SIZE: usize = 32;
const CHAIN_BYTES: usize = CHAINS * WORD_SIZE;
pub(super) const PUBLIC_KEY_SIZE: usize = WORD_SIZE;
pub(super) const SIGNATURE_SIZE: usize = WORD_SIZE + CHAIN_BYTES + COUNTER_SIZE;

/// A fixed-key BLAKE3 hasher for a single tweak.
pub(super) struct TweakHasher([u8; blake3::KEY_LEN]);

impl TweakHasher {
    #[allow(dead_code, reason = "Used to build tables for other digit widths in the benchmark")]
    pub(super) fn derive_chain(tweak: [u8; 2]) -> Self {
        Self(blake3::derive_key(params::CHAIN_KEY_CONTEXT, &tweak))
    }

    fn hash(&self, input: &[u8]) -> [u8; WORD_SIZE] {
        *blake3::keyed_hash(&self.0, input).as_bytes()
    }

    fn start(&self) -> blake3::Hasher {
        blake3::Hasher::new_keyed(&self.0)
    }
}

include!(concat!(env!("OUT_DIR"), "/wots_c_hashers.rs"));

pub(super) fn challenge_digest(
    public_seed: &[u8; WORD_SIZE],
    msg_hash: &[u8; WORD_SIZE],
    counter: &[u8; COUNTER_SIZE],
) -> [u8; WORD_SIZE] {
    *MESSAGE_HASHER.start().update(public_seed).update(msg_hash).update(counter).finalize().as_bytes()
}

pub(super) fn challenge_digits(
    public_seed: &[u8; WORD_SIZE],
    msg_hash: &[u8; WORD_SIZE],
    counter: &[u8; COUNTER_SIZE],
) -> impl Iterator<Item = usize> + Clone + use<> {
    digest_digits::<DIGIT_BITS>(challenge_digest(public_seed, msg_hash, counter))
}

#[allow(clippy::arithmetic_side_effects, reason = "The digest length and supported digit widths bound the offsets and shifts")]
pub(super) fn digest_digits<const BITS: usize>(digest: [u8; WORD_SIZE]) -> impl Iterator<Item = usize> + Clone {
    (0..DigitWidth::<BITS>::CHAINS).map(move |index| {
        let bit_offset = index * BITS;
        let byte_index = bit_offset / 8;
        let window = u16::from_be_bytes([digest[byte_index], digest.get(byte_index + 1).copied().unwrap_or_default()]);
        usize::from(window >> (16 - BITS - bit_offset % 8)) & DigitWidth::<BITS>::MAX_DIGIT
    })
}

pub(super) fn advance_chain(
    public_seed: &[u8; WORD_SIZE],
    word: [u8; WORD_SIZE],
    chain_index: usize,
    steps: std::ops::Range<usize>,
) -> [u8; WORD_SIZE] {
    let hashers = &CHAIN_HASHERS[chain_index][steps];
    advance_chain_with_hashers(public_seed, word, hashers)
}

pub(super) fn advance_chain_with_hashers(
    public_seed: &[u8; WORD_SIZE],
    mut word: [u8; WORD_SIZE],
    hashers: &[TweakHasher],
) -> [u8; WORD_SIZE] {
    let mut input = [0; 2 * WORD_SIZE];
    input[..WORD_SIZE].copy_from_slice(public_seed);
    for hasher in hashers {
        input[WORD_SIZE..].copy_from_slice(&word);
        word = hasher.hash(&input);
    }
    word
}

pub(super) fn compress_public_key(public_seed: &[u8; WORD_SIZE], endpoints: &[[u8; WORD_SIZE]]) -> [u8; PUBLIC_KEY_SIZE] {
    *COMPRESSION_HASHER.start().update(public_seed).update(endpoints.as_flattened()).finalize().as_bytes()
}

pub(super) fn verify(msg_hash: &[u8; WORD_SIZE], pubkey: &[u8; PUBLIC_KEY_SIZE], signature: &[u8; SIGNATURE_SIZE]) -> bool {
    let (public_seed, signature) = signature.split_first_chunk::<WORD_SIZE>().expect("signature includes the seed");
    let (chain_values, counter) = signature.split_last_chunk::<COUNTER_SIZE>().expect("signature includes the counter");
    let digits = challenge_digits(public_seed, msg_hash, counter);
    if digits.clone().sum::<usize>() != TARGET_SUM {
        return false;
    }

    let (chain_values, _) = chain_values.as_chunks::<WORD_SIZE>();
    let mut endpoints = [[0; WORD_SIZE]; CHAINS];
    for (index, ((endpoint, &chain_value), digit)) in endpoints.iter_mut().zip(chain_values).zip(digits).enumerate() {
        *endpoint = advance_chain(public_seed, chain_value, index, digit..MAX_DIGIT);
    }
    compress_public_key(public_seed, &endpoints) == *pubkey
}
