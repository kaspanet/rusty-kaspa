//! Deterministic WOTS+C signing fixtures for the pricing benchmark.

#[path = "../../src/opcodes/wots_c.rs"]
#[allow(dead_code, reason = "This benchmark uses the shared format and validates through the opcode")]
mod format;
use format::{
    CHAINS, COUNTER_SIZE, MAX_DIGIT, PUBLIC_KEY_SIZE, SIGNATURE_SIZE, TARGET_SUM, WORD_SIZE, advance_chain, challenge_digits,
    compress_public_key,
};

type Word = [u8; WORD_SIZE];

pub(super) struct WotsKey {
    starts: [Word; CHAINS],
    public_seed: Word,
    pub(super) public_key: [u8; PUBLIC_KEY_SIZE],
}

impl WotsKey {
    pub(super) fn new(nonce: u32, input_index: u8) -> Self {
        let mut seed = [0; WORD_SIZE];
        seed[..4].copy_from_slice(&nonce.to_le_bytes());
        seed[4] = input_index;
        let starts = std::array::from_fn(|i| {
            *blake3::Hasher::new_keyed(&seed).update(b"WotsCBenchmarkChainStart").update(&[i as u8]).finalize().as_bytes()
        });
        let public_seed = *blake3::keyed_hash(&seed, b"WotsCBenchmarkPublicSeed").as_bytes();
        let endpoints: [Word; CHAINS] = std::array::from_fn(|index| advance_chain(&public_seed, starts[index], index, 0..MAX_DIGIT));
        let public_key = compress_public_key(&public_seed, &endpoints);
        Self { starts, public_seed, public_key }
    }

    pub(super) fn sign(self, msg_hash: &Word) -> Vec<u8> {
        let mut counter = [0u8; COUNTER_SIZE];
        loop {
            let digits = challenge_digits(&self.public_seed, msg_hash, &counter);
            if digits.clone().sum::<usize>() == TARGET_SUM {
                let mut signature = Vec::with_capacity(SIGNATURE_SIZE);
                signature.extend_from_slice(&self.public_seed);
                for (index, (start, digit)) in self.starts.into_iter().zip(digits).enumerate() {
                    signature.extend_from_slice(&advance_chain(&self.public_seed, start, index, 0..digit));
                }
                signature.extend_from_slice(&counter);
                return signature;
            }
            // The counter is a 32-byte unsigned integer in big-endian order.
            let incremented = counter.iter_mut().rev().any(|byte| {
                *byte = byte.wrapping_add(1);
                *byte != 0
            });
            assert!(incremented, "WOTS+C counter space exhausted");
        }
    }
}
