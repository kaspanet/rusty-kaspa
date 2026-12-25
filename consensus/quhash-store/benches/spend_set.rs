//! Spend membership on flushed data. Run with `cargo bench -p kaspa-quhash-store --bench spend_set`.
//! Each timed iteration replays the same synthetic trace in batches. The OS file cache can be warm.
//! This measures lookups only, excluding queue traversal, writes and database setup.

#![allow(clippy::arithmetic_side_effects)]

use criterion::{Criterion, SamplingMode, Throughput, black_box, criterion_group, criterion_main};
use kaspa_database::{
    create_temp_db,
    prelude::{BatchDbWriter, CachePolicy, CachedDbAccess, ConnBuilder, DB},
};
use kaspa_quhash::{Hash384, SpendDiff};
use kaspa_quhash_store::{DbSpendSetStore, SpendSetStore};
use kaspa_utils::mem_size::MemSizeEstimator;
use rand::{Rng, RngCore, SeedableRng, rngs::StdRng, seq::SliceRandom};
use rocksdb::{DEFAULT_COLUMN_FAMILY_NAME, WriteBatch};
use serde::Serialize;
use std::sync::Arc;

const MARKERS: usize = 1 << 21;
const CACHE_ENTRIES: usize = 1 << 18;
const PROBES: usize = 1 << 16;
const BATCH: usize = 512;
const PREFIX: u8 = 1;

// A unit struct serializes to the same empty payload as the spend family.
#[derive(Clone, Serialize)]
struct Marker;
impl MemSizeEstimator for Marker {}
type PrefixedStore = CachedDbAccess<[u8; Hash384::SIZE], Marker>;

fn digest(id: usize) -> Hash384 {
    // Randomize key order and keep the ID in the suffix so hits and misses are disjoint.
    let mut bytes = [0; Hash384::SIZE];
    StdRng::seed_from_u64(id as u64).fill_bytes(&mut bytes);
    bytes[Hash384::SIZE - 8..].copy_from_slice(&(id as u64).to_le_bytes());
    Hash384::from_bytes(bytes)
}

fn populate(db: &Arc<DB>, prefix: &PrefixedStore, spends: &mut DbSpendSetStore) {
    // CachedDbAccess::has checks the cache but doesn't populate it. Warm exactly
    // the newest CACHE_ENTRIES on write, without random evictions during setup.
    const CHUNK: usize = 4096;
    for start in (0..MARKERS).step_by(CHUNK) {
        let mut batch = WriteBatch::default();
        let added = (start..start + CHUNK).map(digest).collect::<kaspa_quhash::SpendSet>();
        let mut entries = added.iter().map(|key| (*key.as_bytes(), Marker));
        if start < MARKERS - CACHE_ENTRIES {
            prefix.write_many_without_cache(BatchDbWriter::new(&mut batch), &mut entries).unwrap();
        } else {
            prefix.write_many(BatchDbWriter::new(&mut batch), &mut entries).unwrap();
        }
        spends.apply_spends(&mut batch, SpendDiff { added, removed: vec![] }).unwrap();
        db.write(batch).unwrap();
    }

    // Both stores share the default preset's block cache. Flush and compact both
    // before measuring so RocksDB can consult the spend family's SST filters.
    for name in [DEFAULT_COLUMN_FAMILY_NAME, DbSpendSetStore::CF_NAME] {
        let cf = db.cf_handle(name).unwrap();
        db.flush_cf(&cf).unwrap();
        db.compact_range_cf(&cf, None::<&[u8]>, None::<&[u8]>);
    }
}

fn spend_set(c: &mut Criterion) {
    // Leave room in RocksDB's sharded table cache. A low file limit can cause
    // repeated opens even when the total file count is below the limit.
    let builder = ConnBuilder::default()
        .with_files_limit(512)
        .with_column_family(DbSpendSetStore::CF_NAME, DbSpendSetStore::configure_cf)
        .with_create_missing_column_families(true);
    let (_lifetime, db) = create_temp_db!(builder);
    let prefix = PrefixedStore::new(db.clone(), CachePolicy::Count(CACHE_ENTRIES), vec![PREFIX]);
    let mut spends = DbSpendSetStore::new(db.clone());
    populate(&db, &prefix, &mut spends);

    // Sample positive probes uniformly across all markers. With one eighth cached,
    // only 1/4 * 1/8 of mixed probes should hit RK's typed cache. The all-cached
    // control is an artificial upper bound on locality, not a model of queue reads.
    for (name, hits, first) in
        [("mixed_75pct_miss", PROBES / 4, 0), ("miss", 0, 0), ("control_cached_hit", PROBES, MARKERS - CACHE_ENTRIES)]
    {
        let mut rng = StdRng::seed_from_u64(42);
        let mut ids = (0..hits).map(|_| rng.gen_range(first..MARKERS)).collect::<Vec<_>>();
        ids.extend(MARKERS..MARKERS + PROBES - hits);
        ids.shuffle(&mut rng);
        let keys = ids.iter().copied().map(digest).collect::<Vec<_>>();

        // Give the batched prefix control pre-encoded keys to isolate the cost of
        // probing the same default-family rows without per-key cache lookups.
        let encoded = keys
            .iter()
            .map(|key| {
                let mut bytes = [PREFIX; Hash384::SIZE + 1];
                bytes[1..].copy_from_slice(key.as_bytes());
                bytes
            })
            .collect::<Vec<_>>();
        let prefixed_batch = |keys: &[[u8; Hash384::SIZE + 1]]| {
            let cf = db.cf_handle(DEFAULT_COLUMN_FAMILY_NAME).unwrap();
            db.batched_multi_get_cf(&cf, keys, false).into_iter().map(|r| r.unwrap().is_some())
        };

        // Check the exact membership sequence before timing any implementation.
        let mut cache_hits = 0;
        for ((keys, encoded), ids) in keys.chunks(BATCH).zip(encoded.chunks(BATCH)).zip(ids.chunks(BATCH)) {
            for (key, id) in keys.iter().zip(ids) {
                let cached = prefix.read_from_cache(*key.as_bytes()).is_some();
                assert_eq!(cached, (MARKERS - CACHE_ENTRIES..MARKERS).contains(id));
                cache_hits += usize::from(cached);
            }
            let expected = ids.iter().map(|&i| i < MARKERS);
            assert!(keys.iter().map(|k| prefix.has(*k.as_bytes()).unwrap()).eq(expected.clone()));
            assert!(prefixed_batch(encoded).eq(expected.clone()));
            assert!(keys.iter().map(|k| spends.is_spent(k).unwrap()).eq(expected.clone()));
            assert!(spends.is_spent_batch(keys).map(Result::unwrap).eq(expected));
        }

        eprintln!("{name}: {hits}/{PROBES} markers present, {cache_hits}/{PROBES} typed cache hits");
        let mut group = c.benchmark_group(format!("spend_set/{name}"));
        group.sample_size(10).sampling_mode(SamplingMode::Flat).throughput(Throughput::Elements(PROBES as u64));
        group.bench_function("prefix_cached", |b| {
            b.iter(|| black_box(&keys).iter().filter(|k| prefix.has(*k.as_bytes()).unwrap()).count())
        });
        group.bench_function("prefix_batch", |b| {
            b.iter(|| black_box(&encoded).chunks(BATCH).flat_map(prefixed_batch).filter(|&hit| hit).count())
        });
        group.bench_function("cf_point", |b| b.iter(|| black_box(&keys).iter().filter(|k| spends.is_spent(k).unwrap()).count()));
        group.bench_function("cf_batch", |b| {
            b.iter(|| {
                black_box(&keys)
                    .chunks(BATCH)
                    .flat_map(|keys| spends.is_spent_batch(keys))
                    .map(Result::unwrap)
                    .filter(|&hit| hit)
                    .count()
            })
        });
        group.finish();
    }
}

criterion_group!(benches, spend_set);
criterion_main!(benches);
