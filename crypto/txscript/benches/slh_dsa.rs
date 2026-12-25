use std::hint::black_box;

use criterion::{BenchmarkGroup, Criterion, Throughput, criterion_group, criterion_main, measurement::WallTime};
use slh_dsa::{
    ParameterSet, Sha2_128f, Sha2_128s, Sha2_192f, Sha2_192s, Sha2_256f, Sha2_256s, Shake128f, Shake128s, Shake192f, Shake192s,
    Shake256f, Shake256s, SigningKey,
    signature::{Signer, Verifier},
};

#[path = "slh_dsa/transaction.rs"]
mod transaction;

fn bench_verify<P: ParameterSet>(group: &mut BenchmarkGroup<'_, WallTime>, seed_len: usize) {
    // Use a fixed 32-byte message and deterministic seeds for a reproducible fixture.
    let message = [0x42; 32];
    let signing_key = SigningKey::<P>::slh_keygen_internal(&[1; 32][..seed_len], &[2; 32][..seed_len], &[3; 32][..seed_len]);
    let verifying_key = signing_key.as_ref();
    let signature = signing_key.sign(&message);
    verifying_key.verify(&message, &signature).expect("benchmark signature must verify");

    group.bench_function(P::NAME, |b| {
        b.iter(|| black_box(verifying_key).verify(black_box(&message), black_box(&signature)).is_ok());
    });
}

fn bench_slh_dsa(c: &mut Criterion) {
    let mut group = c.benchmark_group("slh_dsa_verify");
    group.throughput(Throughput::Elements(1));

    // Parameter sets in OpSphincs tag order.
    bench_verify::<Sha2_128s>(&mut group, 16);
    bench_verify::<Shake128s>(&mut group, 16);
    bench_verify::<Sha2_128f>(&mut group, 16);
    bench_verify::<Shake128f>(&mut group, 16);
    bench_verify::<Sha2_192s>(&mut group, 24);
    bench_verify::<Shake192s>(&mut group, 24);
    bench_verify::<Sha2_192f>(&mut group, 24);
    bench_verify::<Shake192f>(&mut group, 24);
    bench_verify::<Sha2_256s>(&mut group, 32);
    bench_verify::<Shake256s>(&mut group, 32);
    bench_verify::<Sha2_256f>(&mut group, 32);
    bench_verify::<Shake256f>(&mut group, 32);
    group.finish();
}

criterion_group!(benches, bench_slh_dsa, transaction::bench_max_compute_mass);
criterion_main!(benches);
