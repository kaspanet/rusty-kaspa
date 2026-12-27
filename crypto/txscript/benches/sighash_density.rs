#![allow(clippy::arithmetic_side_effects)]
//! How many `OpSigHash` calls can fit within TN14 block mass limits, and how long do they take?
//!
//! The calls live in custom locking scripts stored in earlier UTXOs. Their bytes do not count
//! toward the spending block's transient mass. These scripts are nonstandard, so this benchmark
//! covers transactions a miner can include directly. It varies script size and sighash flags
//! because the densest workload may differ from the slowest one.
//!
//! Only sequential script execution is timed. Each input uses its committed VM budget.
//! For workloads that pass TN14 mempool policy, see `sighash_standard`.
//!
//! `cargo bench -p kaspa-txscript --bench sighash_density -- --samples 11`

use kaspa_consensus_core::{
    config::params::TESTNET14_PARAMS,
    hashing::sighash::SigHashReusedValuesUnsync,
    mass::{ComputeBudget, Gram, MassCalculator, ScriptUnits},
    tx::{
        ComputeCommit, MutableTransaction, ScriptPublicKey, Transaction, TransactionId, TransactionInput, TransactionOutpoint,
        UtxoEntry, VerifiableTransaction,
    },
};
use kaspa_txscript::{EngineCtx, EngineFlags, TxScriptEngine, caches::Cache, opcodes::codes};
use std::{collections::BTreeMap, hint::black_box, time::Instant};

#[derive(Clone, Copy, Debug)]
enum Pattern {
    EqualAll,
    PrimeSix,
    RotateFour,
    RotateSix,
}

fn input(version: u16, budget: u16, nonce: u64) -> TransactionInput {
    let outpoint = TransactionOutpoint::new(TransactionId::from_u64_word(nonce), 0);
    if version == 0 {
        TransactionInput::new(outpoint, vec![], 0, budget.try_into().unwrap())
    } else {
        TransactionInput::new_with_compute_budget(outpoint, vec![], 0, budget)
    }
}

impl Pattern {
    fn script(self, calls: usize) -> Vec<u8> {
        let mut script = Vec::new();
        match self {
            Self::EqualAll => {
                script.push(codes::OpTrue);
                for _ in 0..calls / 2 {
                    // Equal digests yield [1], which is the next ALL flag.
                    script.extend([codes::OpSigHash, codes::OpTrue, codes::OpSigHash, codes::OpEqual]);
                }
                if !calls.is_multiple_of(2) {
                    script.push(codes::OpSigHash);
                }
            }
            Self::PrimeSix => {
                script.extend([
                    codes::Op2,
                    codes::OpSigHash,
                    codes::Op4,
                    codes::OpSigHash,
                    codes::Op1Negate,
                    codes::OpSigHash,
                    codes::OpData1,
                    0x82,
                    codes::OpSigHash,
                    codes::OpData1,
                    0x84,
                    codes::OpSigHash,
                    codes::Op2Drop,
                    codes::Op2Drop,
                    codes::OpDrop,
                ]);
                script.extend(Self::EqualAll.script(calls - 5));
            }
            Self::RotateFour | Self::RotateSix => {
                let count = if matches!(self, Self::RotateFour) { 4 } else { 6 };
                for i in 0..calls {
                    match i % count {
                        0 => script.push(codes::OpTrue),
                        1 => script.push(codes::Op2),
                        2 => script.push(codes::Op4),
                        3 => script.push(codes::Op1Negate),
                        4 => script.extend([codes::OpData1, 0x82]),
                        5 => script.extend([codes::OpData1, 0x84]),
                        _ => unreachable!(),
                    }
                    script.push(codes::OpSigHash);
                    if i % 2 == 1 {
                        script.push(codes::Op2Drop);
                    }
                }
                if calls.is_multiple_of(2) {
                    script.push(codes::OpTrue);
                }
            }
        }
        script
    }
    fn length(self, n: usize) -> usize {
        match self {
            Self::EqualAll => 2 * n + usize::from(n.is_multiple_of(2)),
            Self::PrimeSix => 15 + Self::EqualAll.length(n - 5),
            Self::RotateFour => 2 * n + n / 2 + usize::from(n.is_multiple_of(2)),
            Self::RotateSix => 2 * n + n / 2 + usize::from(n.is_multiple_of(2)) + 2 * (n / 6) + (n % 6).saturating_sub(4),
        }
    }
    fn units(self, calls: usize, len: usize) -> ScriptUnits {
        let equal_bytes = match self {
            Self::EqualAll => calls / 2,
            Self::PrimeSix => (calls - 5) / 2,
            _ => 0,
        };
        ScriptUnits((100 * len.saturating_sub(35) + 32 * calls + equal_bytes) as u64)
    }
    fn max_calls(self, version: u16, budget: u16) -> usize {
        let limit = input(version, budget, 0).compute_commit.allowed_script_units();
        let (mut low, mut high) = (6, TESTNET14_PARAMS.max_script_public_key_len + 1);
        while low + 1 < high {
            let n = (low + high) / 2;
            if self.length(n) <= TESTNET14_PARAMS.max_script_public_key_len && self.units(n, self.length(n)) <= limit {
                low = n;
            } else {
                high = n;
            }
        }
        low
    }
}

// Exact knapsack over all budgets that can increase the call count below the SPK limit.
fn allocate_budgets(pattern: Pattern, version: u16, inputs: usize, total: usize) -> Vec<u16> {
    let ceiling = if version == 0 { 255 } else { u16::MAX };
    let max_calls = pattern.max_calls(version, ceiling);
    let max_budget = (0..=ceiling).find(|&b| pattern.max_calls(version, b) == max_calls).unwrap() as usize;
    let capacity: Vec<_> = (0..=max_budget).map(|b| pattern.max_calls(version, b as u16) as u32).collect();
    let width = total + 1;
    let mut choices = vec![0u8; inputs * width];
    let mut prev = vec![u32::MAX; width];
    prev[0] = 0;
    for i in 0..inputs {
        let mut next = vec![u32::MAX; width];
        for sum in 0..=total.min((i + 1) * max_budget) {
            for budget in 0..=sum.min(max_budget) {
                if prev[sum - budget] != u32::MAX {
                    let n = prev[sum - budget] + capacity[budget];
                    if next[sum] == u32::MAX || n > next[sum] {
                        next[sum] = n;
                        choices[i * width + sum] = budget as u8;
                    }
                }
            }
        }
        prev = next;
    }
    assert_ne!(prev[total], u32::MAX);
    let mut sum = total;
    let mut result = vec![0; inputs];
    for i in (0..inputs).rev() {
        result[i] = u16::from(choices[i * width + sum]);
        sum -= usize::from(result[i]);
    }
    assert_eq!(sum, 0);
    result
}

struct Workload {
    name: &'static str,
    txs: Vec<MutableTransaction<Transaction>>,
    units: Vec<ScriptUnits>,
    calls: usize,
}
impl Workload {
    fn new(name: &'static str, pattern: Pattern, version: u16, budgets: Vec<u16>, pad: bool, seed_limit: usize) -> Self {
        let calc = MassCalculator::new_with_consensus_params(&TESTNET14_PARAMS);
        let mut seed_remaining = seed_limit;
        let (mut txs, mut units, mut calls, mut nonce) = (Vec::new(), Vec::new(), 0, 0u64);
        for chunk in budgets.chunks(TESTNET14_PARAMS.max_tx_inputs) {
            let (mut inputs, mut entries) = (Vec::new(), Vec::new());
            for &budget in chunk {
                let mut n = pattern.max_calls(version, budget);
                let allowed = input(version, budget, 0).compute_commit.allowed_script_units();
                let seeded = seed_remaining > 0
                    && matches!(pattern, Pattern::EqualAll | Pattern::PrimeSix)
                    && pattern.length(n + 1) - 1 <= TESTNET14_PARAMS.max_script_public_key_len
                    && pattern.units(n + 1, pattern.length(n + 1) - 1) <= allowed;
                if seeded {
                    n += 1;
                    seed_remaining -= 1;
                }
                let mut script = pattern.script(n);
                assert_eq!(script.len(), pattern.length(n));
                assert_eq!(script.iter().filter(|&&b| b == codes::OpSigHash).count(), n);
                nonce += 1;
                let mut tx_input = input(version, budget, nonce);
                if seeded {
                    tx_input.signature_script.push(codes::OpTrue);
                    script.remove(if matches!(pattern, Pattern::PrimeSix) { 15 } else { 0 });
                }
                if pad {
                    while script.len() < TESTNET14_PARAMS.max_script_public_key_len && pattern.units(n, script.len() + 1) <= allowed {
                        script.push(codes::OpNop);
                    }
                }
                let required = pattern.units(n, script.len());
                assert!(required <= allowed);
                if version > 0 {
                    assert_eq!(ComputeBudget::checked_covering_script_units(required).unwrap().0, budget);
                }
                units.push(required);
                calls += n;
                inputs.push(tx_input);
                entries.push(UtxoEntry::new(100_000_000, ScriptPublicKey::new(0, script.into()), 0, false, None));
            }
            // Zero outputs are permitted by consensus. Synthetic input value becomes fees.
            let tx = Transaction::new(version, inputs, vec![], 0, Default::default(), 0, vec![]);
            txs.push(MutableTransaction::with_entries(tx, entries));
        }
        assert_eq!(seed_remaining, 0);
        let (mut compute, mut transient, mut storage) = (0, 0, 0);
        let mut histogram = BTreeMap::new();
        let (mut min_len, mut max_len) = (usize::MAX, 0);
        for t in &txs {
            let m = calc.calc_non_contextual_masses(&t.tx);
            let s = calc.calc_contextual_masses(&t.as_verifiable()).unwrap().storage_mass;
            eprintln!("tx {name} inputs={} compute={} transient={} storage={s}", t.tx.inputs.len(), m.compute_mass, m.transient_mass);
            compute += m.compute_mass;
            transient += m.transient_mass;
            storage += s;
            for (input, entry) in t.as_verifiable().populated_inputs() {
                let budget = match input.compute_commit {
                    ComputeCommit::ComputeBudget(b) => u16::from(b),
                    ComputeCommit::SigopCount(b) => u16::from(u8::from(b)),
                };
                *histogram.entry(budget).or_insert(0usize) += 1;
                min_len = min_len.min(entry.script_public_key.script().len());
                max_len = max_len.max(entry.script_public_key.script().len());
            }
        }
        assert!(compute < TESTNET14_PARAMS.block_mass_limits.compute);
        assert!(transient <= TESTNET14_PARAMS.block_mass_limits.transient);
        assert!(storage <= TESTNET14_PARAMS.block_mass_limits.storage);
        eprintln!(
            "workload {name} version={version} txs={} inputs={} calls={calls} compute={compute} transient={transient} storage={storage} spk_bytes={min_len}..{max_len} budgets={histogram:?} signature_seeds={seed_limit}",
            txs.len(),
            budgets.len()
        );
        Self { name, txs, units, calls }
    }
    fn execute(&self) -> f64 {
        let sig_cache = Cache::new(0);
        let txs: Vec<_> = self.txs.iter().map(|t| (t.as_verifiable(), SigHashReusedValuesUnsync::new())).collect();
        let mut vms = Vec::with_capacity(self.units.len());
        for (tx, reused) in &txs {
            let ctx = EngineCtx::new(&sig_cache).with_reused(reused).with_pq_opcodes(true);
            for (index, (input, entry)) in tx.populated_inputs().enumerate() {
                vms.push(TxScriptEngine::from_transaction_input_with_script_units_limit(
                    tx,
                    input,
                    index,
                    entry,
                    ctx,
                    EngineFlags { sigop_script_units: Gram(TESTNET14_PARAMS.mass_per_sig_op).into() },
                    input.compute_commit.allowed_script_units(),
                ));
            }
        }
        let start = Instant::now();
        for vm in &mut vms {
            black_box(vm.execute()).unwrap();
        }
        let elapsed = start.elapsed().as_secs_f64() * 1000.;
        for (vm, expected) in vms.iter().zip(&self.units) {
            assert_eq!(vm.used_script_units(), *expected);
        }
        elapsed
    }
}
fn main() {
    let args: Vec<_> = std::env::args().collect();
    let samples = args.iter().position(|s| s == "--samples").map(|i| args[i + 1].parse::<usize>().unwrap()).unwrap_or(11);
    assert!(samples > 0);
    let budgets = allocate_budgets(Pattern::EqualAll, 1, 1000, 4459);
    assert_eq!(budgets.iter().map(|&b| Pattern::EqualAll.max_calls(1, b)).sum::<usize>(), 249_776);
    let mut block_budgets = vec![1; 2500];
    block_budgets.extend(vec![0; 2120]);
    let mut large_budgets = vec![115; 43];
    large_budgets.push(29);
    let mut large_six_budgets = vec![110; 45];
    large_six_budgets.push(24);
    let legacy = allocate_budgets(Pattern::EqualAll, 0, 4798, 250);
    let workloads = [
        Workload::new("single_tx_max_calls", Pattern::EqualAll, 1, budgets, false, 0),
        Workload::new("block_max_calls", Pattern::EqualAll, 1, block_budgets.clone(), false, 49),
        Workload::new("block_four_flags", Pattern::RotateFour, 1, block_budgets.clone(), false, 0),
        Workload::new("block_six_flags", Pattern::RotateSix, 1, block_budgets.clone(), false, 0),
        Workload::new("large_spk_fixed", Pattern::EqualAll, 1, large_budgets.clone(), true, 0),
        Workload::new("large_spk_six_flags", Pattern::RotateSix, 1, large_six_budgets, true, 0),
        Workload::new("legacy_block_max_calls", Pattern::EqualAll, 0, legacy.clone(), false, 33),
        Workload::new("block_prime_six", Pattern::PrimeSix, 1, block_budgets, false, 49),
        Workload::new("legacy_prime_six", Pattern::PrimeSix, 0, legacy.clone(), false, 33),
        Workload::new("legacy_six_flags", Pattern::RotateSix, 0, legacy, false, 0),
    ];
    assert_eq!(workloads[1].calls, 373_389);
    println!("workload,sample,execution_ms");
    for w in &workloads {
        w.execute();
    }
    for w in &workloads {
        let mut results: Vec<_> = (0..samples)
            .map(|i| {
                let ms = w.execute();
                println!("{},{},{ms:.6}", w.name, i + 1);
                ms
            })
            .collect();
        results.sort_by(f64::total_cmp);
        eprintln!(
            "result {} median_ms={:.6} min_ms={:.6} max_ms={:.6}",
            w.name,
            results[samples / 2],
            results[0],
            results[samples - 1]
        );
    }
}
