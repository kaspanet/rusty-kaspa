#![allow(clippy::arithmetic_side_effects)]

use std::hint::black_box;

use criterion::{BenchmarkGroup, BenchmarkId, Criterion, Throughput, measurement::WallTime};
use kaspa_consensus_core::{
    config::params::MAINNET_PARAMS,
    constants::SOMPI_PER_KASPA,
    hashing::sighash::SigHashReusedValuesUnsync,
    mass::{ComputeBudget, GRAMS_PER_COMPUTE_BUDGET_UNIT, MassCalculator, SCRIPT_UNITS_PER_GRAM, ScriptUnits},
    tx::{
        PopulatedTransaction, ScriptPublicKey, ScriptPublicKeyVersion, Transaction, TransactionId, TransactionInput,
        TransactionOutpoint, TransactionOutput, UtxoEntry, VerifiableTransaction,
    },
};
use kaspa_txscript::{
    EngineCtx, MAX_SCRIPT_PUBLIC_KEY_VERSION, SigCacheKey, TxScriptEngine,
    caches::Cache,
    opcodes::{
        SphincsPlusParameterSet,
        codes::{Op3Dup, OpCat, OpSphincs, OpTrue, OpTxInputSpkSubstr, OpTxPayloadSubstr, OpVerify},
    },
    pay_to_script_hash_script,
    script_builder::{ScriptBuilder, ScriptBuilderResult},
};
use slh_dsa::{ParameterSet, SigningKey, signature::Signer};

struct Workload {
    tx: Transaction,
    entries: Vec<UtxoEntry>,
    checks: usize,
    expected_units: ScriptUnits,
}

fn input(index: usize, script: Vec<u8>, budget: ComputeBudget) -> TransactionInput {
    // Large shared signatures can require several funding transactions.
    let outpoint = TransactionOutpoint::new(TransactionId::from_u64_word(index as u64 + 1), 0);
    TransactionInput::new_with_compute_budget(outpoint, script, 0, budget.value())
}

fn transaction(inputs: Vec<TransactionInput>, payload: Vec<u8>) -> Transaction {
    let output = TransactionOutput::new(10 * SOMPI_PER_KASPA, pay_to_script_hash_script(&[OpTrue]));
    Transaction::new_non_finalized(1, inputs, vec![output], 0, Default::default(), 0, payload)
}

// Keep all checks on one thread, even when consensus could verify separate inputs in parallel.
fn execute(tx: &PopulatedTransaction<'_>, cache: &Cache<SigCacheKey, bool>) -> ScriptUnits {
    let reused = SigHashReusedValuesUnsync::new();
    let ctx = EngineCtx::new(cache).with_reused(&reused).with_pq_opcodes(true);
    let mut used = ScriptUnits(0);
    for (idx, (input, entry)) in tx.populated_inputs().enumerate() {
        let limit = input.compute_commit.allowed_script_units();
        let mut vm =
            TxScriptEngine::from_transaction_input_with_script_units_limit(tx, input, idx, entry, ctx, Default::default(), limit);
        vm.execute().expect("the SLH-DSA transaction script must verify");
        used = used + vm.used_script_units();
    }
    used
}

// All verifications in one redeem script must run serially, even on a parallel node.
fn single_input(tag: i64, operands: [&[u8]; 3], calculator: &MassCalculator) -> Workload {
    let make_transaction = |checks: usize| {
        let mut redeem = ScriptBuilder::new();
        for _ in 1..checks {
            redeem.add_op(Op3Dup).unwrap().add_i64(tag).unwrap().add_op(OpSphincs).unwrap().add_op(OpVerify).unwrap();
        }
        let redeem = redeem.add_i64(tag).unwrap().add_op(OpSphincs).unwrap().drain();
        let mut script = ScriptBuilder::new();
        for operand in operands {
            script.add_data(operand).unwrap();
        }
        let script = script.add_data(&redeem).unwrap().drain();
        let tx = transaction(vec![input(0, script, ComputeBudget(u16::MAX))], vec![]);
        let entry = UtxoEntry::new(20 * SOMPI_PER_KASPA, pay_to_script_hash_script(&redeem), 0, false, None);
        (tx, entry)
    };
    let measure_units = |checks| {
        let (tx, entry) = make_transaction(checks);
        execute(&PopulatedTransaction::new(&tx, vec![entry]), &Cache::new(0)).0
    };
    let first_check = measure_units(1);
    let each_additional_check = measure_units(2) - first_check;
    let max_mass = MAINNET_PARAMS.block_mass_limits.compute;
    let upper_bound = 1 + (max_mass * SCRIPT_UNITS_PER_GRAM / each_additional_check) as usize;
    (1..=upper_bound)
        .rev()
        .find_map(|checks| {
            let (mut tx, entry) = make_transaction(checks);
            let expected_units = ScriptUnits(first_check + (checks as u64 - 1) * each_additional_check);
            tx.inputs[0].compute_commit = ComputeBudget::checked_covering_script_units(expected_units)?.into();
            (calculator.calc_non_contextual_masses(&tx).compute_mass <= max_mass).then_some(Workload {
                tx,
                entries: vec![entry],
                checks,
                expected_units,
            })
        })
        .expect("at least one SLH-DSA check should fit in a transaction")
}

#[derive(Clone, Copy)]
enum SharedData {
    Payload,
    SpentOutput,
}

// The shared data spans consecutive spent outputs. Join only the pieces of this operand.
fn push_spent_operand(script: &mut ScriptBuilder, start: usize, end: usize) -> ScriptBuilderResult<()> {
    let chunk_size = MAINNET_PARAMS.max_script_public_key_len;
    let first = start / chunk_size;
    let past_last = end.div_ceil(chunk_size);
    if past_last > first + 1 {
        // OpCat charges for the full result. Join balanced halves to minimize repeated copies.
        let split = first.midpoint(past_last) * chunk_size;
        push_spent_operand(script, start, split)?;
        push_spent_operand(script, split, end)?;
        script.add_op(OpCat)?;
    } else {
        // OpTxInputSpkSubstr includes each output's version prefix in its offsets.
        let prefix = size_of::<ScriptPublicKeyVersion>();
        let base = first * chunk_size;
        script
            .add_i64(first as i64)?
            .add_i64((prefix + start - base) as i64)?
            .add_i64((prefix + end - base) as i64)?
            .add_op(OpTxInputSpkSubstr)?;
    }
    Ok(())
}

// Store the operands once and use each input's free script allowance toward copying them.
fn many_inputs(tag: i64, operands: [&[u8]; 3], source: SharedData, calculator: &MassCalculator) -> Workload {
    let data = operands.concat();
    let mut entries = vec![];
    let mut tx = transaction(vec![], vec![]);
    match source {
        SharedData::Payload => tx.payload = data,
        SharedData::SpentOutput => {
            // The VM accepts unknown script versions without executing the data as script.
            // Each 10,000-byte output funded with 250 KAS fits the storage mass limit at creation.
            for (index, chunk) in data.chunks(MAINNET_PARAMS.max_script_public_key_len).enumerate() {
                let spk = ScriptPublicKey::from_vec(MAX_SCRIPT_PUBLIC_KEY_VERSION + 1, chunk.to_vec());
                entries.push(UtxoEntry::new(250 * SOMPI_PER_KASPA, spk, 0, false, None));
                tx.inputs.push(input(index, vec![], ComputeBudget(0)));
            }
        }
    }
    let mut script = ScriptBuilder::new();
    let mut start = 0;
    for operand in operands {
        let end = start + operand.len();
        match source {
            SharedData::Payload => {
                script.add_i64(start as i64).unwrap().add_i64(end as i64).unwrap().add_op(OpTxPayloadSubstr).unwrap();
            }
            SharedData::SpentOutput => push_spent_operand(&mut script, start, end).unwrap(),
        }
        start = end;
    }
    let script = script.add_i64(tag).unwrap().add_op(OpSphincs).unwrap().drain();
    let entry = UtxoEntry::new(20 * SOMPI_PER_KASPA, ScriptPublicKey::from_vec(0, script), 0, false, None);

    // Measure a single check with the VM, then use the minimum budget on every checking input.
    let first = tx.inputs.len();
    tx.inputs.push(input(first, vec![], ComputeBudget(u16::MAX)));
    entries.push(entry.clone());
    let per_check = execute(&PopulatedTransaction::new(&tx, entries.clone()), &Cache::new(0));
    let budget = ComputeBudget::checked_covering_script_units(per_check).unwrap();
    tx.inputs[first].compute_commit = budget.into();
    assert!(calculator.calc_non_contextual_masses(&tx).compute_mass <= MAINNET_PARAMS.block_mass_limits.compute);
    while tx.inputs.len() < MAINNET_PARAMS.max_tx_inputs {
        tx.inputs.push(input(tx.inputs.len(), vec![], budget));
        if calculator.calc_non_contextual_masses(&tx).compute_mass > MAINNET_PARAMS.block_mass_limits.compute {
            tx.inputs.pop();
            break;
        }
        entries.push(entry.clone());
    }
    let checks = tx.inputs.len() - first;
    Workload { tx, entries, checks, expected_units: ScriptUnits(checks as u64 * per_check.0) }
}

fn bench_parameter_set<P: ParameterSet>(
    group: &mut BenchmarkGroup<'_, WallTime>,
    tag: SphincsPlusParameterSet,
    seed_len: usize,
    message_byte: u8,
) {
    let message = [message_byte; 32];
    let key = SigningKey::<P>::slh_keygen_internal(&[1; 32][..seed_len], &[2; 32][..seed_len], &[3; 32][..seed_len]);
    let signature = key.sign(&message).to_bytes();
    let public_key = key.as_ref().to_bytes();
    let operands = [signature.as_slice(), &message, public_key.as_slice()];
    let calculator = MassCalculator::new_with_consensus_params(&MAINNET_PARAMS);
    let limits = MAINNET_PARAMS.block_mass_limits;
    let cache = Cache::new(0);
    let benchmark = format!("max_compute_mass_{tag:?}").to_ascii_lowercase();
    let tag = tag as i64;
    // One transaction can use the entire block's compute mass. Coinbase adds no mass.
    for (name, workload) in [
        ("single_input", single_input(tag, operands, &calculator)),
        ("shared_payload", many_inputs(tag, operands, SharedData::Payload, &calculator)),
        ("shared_spent_output", many_inputs(tag, operands, SharedData::SpentOutput, &calculator)),
    ] {
        let Workload { mut tx, entries, checks, expected_units } = workload;
        // Commit any remaining whole budget units after maximizing the number of checks.
        let remaining = limits.compute - calculator.calc_non_contextual_masses(&tx).compute_mass;
        let last = tx.inputs.last_mut().unwrap();
        let extra = u16::try_from(remaining / GRAMS_PER_COMPUTE_BUDGET_UNIT).unwrap();
        last.compute_commit = ComputeBudget(last.compute_commit.compute_budget().unwrap() + extra).into();
        tx.finalize();
        let masses = calculator.calc_non_contextual_masses(&tx);
        assert!(masses.compute_mass <= limits.compute && limits.compute - masses.compute_mass < GRAMS_PER_COMPUTE_BUDGET_UNIT);
        assert!(masses.transient_mass <= limits.transient);
        let populated = PopulatedTransaction::new(&tx, entries);
        let storage = calculator.calc_contextual_masses(&populated).unwrap().storage_mass;
        assert!(storage <= limits.storage);
        tx.set_storage_mass(storage);
        let used = execute(&populated, &cache);
        assert_eq!(used, expected_units);
        eprintln!(
            "{} | {name} | {checks} checks | inputs={} | compute mass={} | script units={}",
            P::NAME,
            tx.inputs.len(),
            masses.compute_mass,
            used.0
        );
        group.bench_function(BenchmarkId::new(format!("{benchmark}/{name}"), checks), |b| {
            b.iter(|| execute(black_box(&populated), &cache));
        });
    }
}

pub(super) fn bench_max_compute_mass(c: &mut Criterion) {
    let mut group = c.benchmark_group("slh_dsa_transaction");
    group.throughput(Throughput::Elements(1));

    // Pair the signing type with the matching OpSphincs tag.
    macro_rules! bench_tag {
        ($set:ident, $seed_len:literal, $byte:literal) => {
            bench_parameter_set::<slh_dsa::$set>(&mut group, SphincsPlusParameterSet::$set, $seed_len, $byte)
        };
    }

    // For each tag, sign [byte; 32] for all 256 bytes with the seeds above. The last
    // argument is the lowest byte maximizing the total WOTS+ chain steps during
    // verification. These were counted offline so each benchmark signs only once.
    bench_tag!(Sha2_128s, 16, 0x00); // 2,160 steps
    bench_tag!(Shake128s, 16, 0x39); // 2,070 steps
    bench_tag!(Sha2_128f, 16, 0x91); // 6,210 steps
    bench_tag!(Shake128f, 16, 0xbf); // 6,360 steps
    bench_tag!(Sha2_192s, 24, 0xcc); // 3,015 steps
    bench_tag!(Shake192s, 24, 0xfa); // 2,955 steps
    bench_tag!(Sha2_192f, 24, 0x87); // 9,030 steps
    bench_tag!(Shake192f, 24, 0x90); // 8,970 steps
    bench_tag!(Sha2_256s, 32, 0x72); // 4,350 steps
    bench_tag!(Shake256s, 32, 0x5f); // 4,425 steps
    bench_tag!(Sha2_256f, 32, 0x0a); // 9,135 steps
    bench_tag!(Shake256f, 32, 0x34); // 9,030 steps
    group.finish();
}
