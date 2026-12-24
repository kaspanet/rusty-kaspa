use std::hint::black_box;

use criterion::{BenchmarkGroup, BenchmarkId, Criterion, Throughput, criterion_group, criterion_main, measurement::WallTime};
use kaspa_consensus_core::hashing::sighash::SigHashReusedValuesUnsync;
use kaspa_consensus_core::tx::PopulatedTransaction;
use kaspa_txscript::{
    EngineFlags, TxScriptEngine,
    caches::Cache,
    opcodes::codes::{OpCheckSigFromStack, OpFalse, OpWotsC},
    script_builder::ScriptBuilder,
};
use kaspa_utils::hex::FromHex;
use secp256k1::{Keypair, Message, Secp256k1, SecretKey};
use slh_dsa::{
    Sha2_128s, SigningKey,
    signature::{Signer, Verifier},
};

// Build the production verifier into the benchmark without exposing it as public API.
#[path = "../src/opcodes/wots_c.rs"]
mod wots_c;

fn wots_c_width_fixture<const DIGIT_BITS: usize>(
    msg_hash: &[u8; 32],
    chain_hashers: &[Vec<wots_c::TweakHasher>],
) -> ([u8; wots_c::PUBLIC_KEY_SIZE], Vec<u8>) {
    let chains = wots_c::DigitWidth::<DIGIT_BITS>::CHAINS;
    let target_sum = const { wots_c::DigitWidth::<DIGIT_BITS>::CHAINS * wots_c::DigitWidth::<DIGIT_BITS>::MAX_DIGIT / 2 };
    let seed_label = format!("WOTS+C w={} benchmark public seed", 1usize << DIGIT_BITS);
    let public_seed = *blake3::hash(seed_label.as_bytes()).as_bytes();
    let (counter, digits) = (0u64..)
        .find_map(|value| {
            let mut counter = [0u8; wots_c::COUNTER_SIZE];
            counter[wots_c::COUNTER_SIZE - 8..].copy_from_slice(&value.to_be_bytes());
            let digits = wots_c::digest_digits::<DIGIT_BITS>(wots_c::challenge_digest(&public_seed, msg_hash, &counter));
            (digits.clone().sum::<usize>() == target_sum).then_some((counter, digits))
        })
        .unwrap();

    let mut endpoints = vec![[0; 32]; chains];
    let signature_size = const { wots_c::WORD_SIZE * (1 + wots_c::DigitWidth::<DIGIT_BITS>::CHAINS) + wots_c::COUNTER_SIZE };
    let mut signature = Vec::with_capacity(signature_size);
    signature.extend_from_slice(&public_seed);
    for (index, (endpoint, digit)) in endpoints.iter_mut().zip(digits).enumerate() {
        let chain_index = index as u8;
        let start = *blake3::keyed_hash(&[1u8; 32], &[chain_index]).as_bytes();
        let hashers = &chain_hashers[index];
        *endpoint = wots_c::advance_chain_with_hashers(&public_seed, start, hashers);
        signature.extend_from_slice(&wots_c::advance_chain_with_hashers(&public_seed, start, &hashers[..digit]));
    }
    signature.extend_from_slice(&counter);
    (wots_c::compress_public_key(&public_seed, &endpoints), signature)
}

fn verify_wots_c_width<const DIGIT_BITS: usize>(
    msg_hash: &[u8; 32],
    pubkey: &[u8; wots_c::PUBLIC_KEY_SIZE],
    signature: &[u8],
    chain_hashers: &[Vec<wots_c::TweakHasher>],
) -> bool {
    let chains = wots_c::DigitWidth::<DIGIT_BITS>::CHAINS;
    let target_sum = const { wots_c::DigitWidth::<DIGIT_BITS>::CHAINS * wots_c::DigitWidth::<DIGIT_BITS>::MAX_DIGIT / 2 };
    let (public_seed, signature) = signature.split_first_chunk::<32>().unwrap();
    let (chain_values, counter) = signature.split_last_chunk::<{ wots_c::COUNTER_SIZE }>().unwrap();
    let digits = wots_c::digest_digits::<DIGIT_BITS>(wots_c::challenge_digest(public_seed, msg_hash, counter));
    if digits.clone().sum::<usize>() != target_sum {
        return false;
    }

    let (chain_values, _) = chain_values.as_chunks::<32>();
    let mut endpoints = [[0; 32]; wots_c::DigitWidth::<4>::CHAINS];
    let endpoints = &mut endpoints[..chains];
    for (index, ((endpoint, &chain_value), digit)) in endpoints.iter_mut().zip(chain_values).zip(digits).enumerate() {
        let hashers = &chain_hashers[index][digit..];
        *endpoint = wots_c::advance_chain_with_hashers(public_seed, chain_value, hashers);
    }
    wots_c::compress_public_key(public_seed, endpoints) == *pubkey
}

fn bench_wots_c_width<const DIGIT_BITS: usize>(group: &mut BenchmarkGroup<'_, WallTime>, msg_hash: &[u8; 32]) {
    let chain_hashers: Vec<Vec<_>> = (0..wots_c::DigitWidth::<DIGIT_BITS>::CHAINS)
        .map(|chain| {
            (0..wots_c::DigitWidth::<DIGIT_BITS>::MAX_DIGIT)
                .map(|step| wots_c::TweakHasher::derive_chain([chain as u8, step as u8]))
                .collect()
        })
        .collect();
    let (pubkey, signature) = wots_c_width_fixture::<DIGIT_BITS>(msg_hash, &chain_hashers);
    assert!(verify_wots_c_width::<DIGIT_BITS>(msg_hash, &pubkey, &signature, &chain_hashers));
    let label = format!("w={}", 1usize << DIGIT_BITS);
    group.bench_function(BenchmarkId::new("WOTS+C", label), |b| {
        b.iter(|| verify_wots_c_width::<DIGIT_BITS>(black_box(msg_hash), black_box(&pubkey), black_box(&signature), &chain_hashers));
    });
}

fn signature_script(opcodes: &[u8], signature: &[u8], msg_hash: &[u8; 32], pubkey: &[u8]) -> Vec<u8> {
    ScriptBuilder::new()
        .add_data(signature)
        .unwrap()
        .add_data(msg_hash)
        .unwrap()
        .add_data(pubkey)
        .unwrap()
        .add_ops(opcodes)
        .unwrap()
        .drain()
}

fn benchmark_signature_opcodes(c: &mut Criterion) {
    let msg_hash = std::array::from_fn(|i| 0x20 | i as u8);
    let decode = |hex: &str| Vec::from_hex(&hex.lines().collect::<String>()).unwrap();
    let wots_c_signature: [u8; wots_c::SIGNATURE_SIZE] =
        decode(include_str!("../src/opcodes/test-data/wots-c-valid.hex")).try_into().unwrap();
    let wots_c_pubkey: [u8; wots_c::PUBLIC_KEY_SIZE] =
        decode(include_str!("../src/opcodes/test-data/wots-c-public-key.hex")).try_into().unwrap();
    let wots_c_script = signature_script(&[OpFalse, OpWotsC], &wots_c_signature, &msg_hash, &wots_c_pubkey);

    let secp = Secp256k1::new();
    let secret_key = SecretKey::from_slice(&[1; 32]).unwrap();
    let keypair = Keypair::from_secret_key(&secp, &secret_key);
    let schnorr_msg = Message::from_digest(msg_hash);
    let schnorr_signature = secp.sign_schnorr_no_aux_rand(&schnorr_msg, &keypair);
    let schnorr_pubkey = keypair.x_only_public_key().0;
    let schnorr_script = signature_script(&[OpCheckSigFromStack], schnorr_signature.as_ref(), &msg_hash, &schnorr_pubkey.serialize());

    let slh_signing_key = SigningKey::<Sha2_128s>::slh_keygen_internal(&[1; 16], &[2; 16], &[3; 16]);
    let slh_signature = slh_signing_key.sign(&msg_hash);
    let slh_pubkey = slh_signing_key.as_ref();

    assert!(wots_c::verify(&msg_hash, &wots_c_pubkey, &wots_c_signature));
    schnorr_signature.verify(&schnorr_msg, &schnorr_pubkey).unwrap();
    slh_pubkey.verify(&msg_hash, &slh_signature).unwrap();

    let mut group = c.benchmark_group("signature_verifiers");
    group.throughput(Throughput::Elements(1));
    bench_wots_c_width::<4>(&mut group, &msg_hash);
    let opcode_width = format!("w={}", 1usize << wots_c::DIGIT_BITS);
    group.bench_function(BenchmarkId::new("WOTS+C", opcode_width), |b| {
        b.iter(|| wots_c::verify(black_box(&msg_hash), black_box(&wots_c_pubkey), black_box(&wots_c_signature)));
    });
    bench_wots_c_width::<6>(&mut group, &msg_hash);
    bench_wots_c_width::<7>(&mut group, &msg_hash);
    bench_wots_c_width::<8>(&mut group, &msg_hash);
    group.bench_function("Schnorr", |b| {
        b.iter(|| black_box(&schnorr_signature).verify(black_box(&schnorr_msg), black_box(&schnorr_pubkey)).is_ok());
    });
    group.bench_function("SLH-DSA-SHA2-128s", |b| {
        b.iter(|| black_box(slh_pubkey).verify(black_box(&msg_hash), black_box(&slh_signature)).is_ok());
    });
    group.finish();

    let reused_values = SigHashReusedValuesUnsync::new();
    let uncached = Cache::new(0);
    let cached = Cache::new(1);
    let mut group = c.benchmark_group("signature_opcodes");
    group.throughput(Throughput::Elements(1));

    for (name, script, cache) in [
        ("OpWotsC", wots_c_script.as_slice(), &uncached),
        ("OpCheckSigFromStack", schnorr_script.as_slice(), &uncached),
        ("OpCheckSigFromStack_cache_hit", schnorr_script.as_slice(), &cached),
    ] {
        let new_engine = || {
            TxScriptEngine::<PopulatedTransaction<'_>, _>::from_script(
                black_box(script),
                &reused_values,
                black_box(cache),
                EngineFlags::default(),
            )
            .with_pq_opcodes(true)
        };
        // Check the fixture and populate the cache for the cache-hit case before timing.
        let mut vm = new_engine();
        vm.execute().unwrap();
        eprintln!("{name}: {} script bytes, {} script units", script.len(), vm.used_script_units().0);

        group.bench_function(name, |b| {
            b.iter(|| new_engine().execute().unwrap());
        });
    }
    group.finish();
}

criterion_group!(benches, benchmark_signature_opcodes);
criterion_main!(benches);
