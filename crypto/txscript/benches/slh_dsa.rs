//! Compare verification on the same deterministic SLH-DSA fixtures.
//!
//! Set `SLH_DSA_BORINGSSL_LIBCRYPTO` and/or `SLH_DSA_OPENSSL_LIBCRYPTO` to
//! the paths of the shared libraries to measure. OpenSSL requires 3.5 or later.

use std::hint::black_box;

use criterion::{BenchmarkGroup, BenchmarkId, Criterion, Throughput, criterion_group, criterion_main, measurement::WallTime};
use kaspa_txscript::opcodes::SphincsPlusParameterSet;
use slh_dsa::{
    ParameterSet, Sha2_128f, Sha2_128s, Sha2_192f, Sha2_192s, Sha2_256f, Sha2_256s, Shake128f, Shake128s, Shake192f, Shake192s,
    Shake256f, Shake256s, SigningKey,
    signature::{Signer, Verifier},
};

#[path = "slh_dsa/transaction.rs"]
mod transaction;

#[cfg(any(unix, windows))]
#[path = "slh_dsa/providers.rs"]
mod providers;

fn bench_verify<P: ParameterSet>(group: &mut BenchmarkGroup<'_, WallTime>, parameter_set: SphincsPlusParameterSet, seed_len: usize) {
    // Use a fixed 32-byte message and deterministic seeds for a reproducible fixture.
    let message = [0x42; 32];
    let signing_key = SigningKey::<P>::slh_keygen_internal(&[1; 32][..seed_len], &[2; 32][..seed_len], &[3; 32][..seed_len]);
    let verifying_key = signing_key.as_ref();
    let signature = signing_key.sign(&message);
    verifying_key.verify(&message, &signature).expect("benchmark signature must verify");

    let pubkey_bytes = verifying_key.to_bytes();
    let signature_bytes = signature.to_bytes();
    assert_eq!(parameter_set.verify(&pubkey_bytes, &message, &signature_bytes), Ok(true));
    assert_eq!(parameter_set.verify(&pubkey_bytes, &[0x43; 32], &signature_bytes), Ok(false));

    group.bench_function(BenchmarkId::new(P::NAME, "rust"), |b| {
        b.iter(|| black_box(verifying_key).verify(black_box(&message), black_box(&signature)).is_ok());
    });
    group.bench_function(BenchmarkId::new(P::NAME, "opsphincs"), |b| {
        b.iter(|| parameter_set.verify(black_box(&pubkey_bytes), black_box(&message), black_box(&signature_bytes)));
    });

    #[cfg(any(unix, windows))]
    providers::bench_verify(group, P::NAME, &pubkey_bytes, &message, &signature_bytes);
}

fn bench_slh_dsa(c: &mut Criterion) {
    use SphincsPlusParameterSet as Set;

    let mut group = c.benchmark_group("slh_dsa_verify");
    group.throughput(Throughput::Elements(1));

    // Parameter sets in OpSphincs tag order.
    bench_verify::<Sha2_128s>(&mut group, Set::Sha2_128s, 16);
    bench_verify::<Shake128s>(&mut group, Set::Shake128s, 16);
    bench_verify::<Sha2_128f>(&mut group, Set::Sha2_128f, 16);
    bench_verify::<Shake128f>(&mut group, Set::Shake128f, 16);
    bench_verify::<Sha2_192s>(&mut group, Set::Sha2_192s, 24);
    bench_verify::<Shake192s>(&mut group, Set::Shake192s, 24);
    bench_verify::<Sha2_192f>(&mut group, Set::Sha2_192f, 24);
    bench_verify::<Shake192f>(&mut group, Set::Shake192f, 24);
    bench_verify::<Sha2_256s>(&mut group, Set::Sha2_256s, 32);
    bench_verify::<Shake256s>(&mut group, Set::Shake256s, 32);
    bench_verify::<Sha2_256f>(&mut group, Set::Sha2_256f, 32);
    bench_verify::<Shake256f>(&mut group, Set::Shake256f, 32);
    group.finish();
}

criterion_group!(benches, bench_slh_dsa, transaction::bench_max_compute_mass);
criterion_main!(benches);
