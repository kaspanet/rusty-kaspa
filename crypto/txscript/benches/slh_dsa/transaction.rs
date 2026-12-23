#![allow(clippy::arithmetic_side_effects)]

use std::hint::black_box;

use criterion::{BenchmarkId, Criterion, Throughput};
use kaspa_consensus_core::{
    config::params::MAINNET_PARAMS,
    hashing::sighash::SigHashReusedValuesUnsync,
    mass::{ComputeBudget, GRAMS_PER_COMPUTE_BUDGET_UNIT, MassCalculator, SCRIPT_UNITS_PER_GRAM, ScriptUnits},
    tx::{
        PopulatedTransaction, Transaction, TransactionId, TransactionInput, TransactionOutpoint, TransactionOutput, UtxoEntry,
        VerifiableTransaction,
    },
};
use kaspa_txscript::{
    EngineCtx, TxScriptEngine,
    caches::Cache,
    opcodes::{
        SphincsPlusParameterSet,
        codes::{Op3Dup, OpSphincs, OpTrue, OpVerify},
    },
    pay_to_script_hash_script,
    script_builder::ScriptBuilder,
};
use slh_dsa::{Sha2_128s, SigningKey, signature::Signer};

pub(super) fn bench_max_compute_mass(c: &mut Criterion) {
    let message = [0x42; 32];
    let key = SigningKey::<Sha2_128s>::slh_keygen_internal(&[1; 16], &[2; 16], &[3; 16]);
    let signature = key.sign(&message).to_bytes();
    let public_key = key.as_ref().to_bytes();
    let tag = SphincsPlusParameterSet::Sha2_128s as i64;
    let make_transaction = |checks: usize| {
        let mut redeem = ScriptBuilder::new();
        // Keep the three operands on the stack until the final verification.
        for _ in 1..checks {
            redeem.add_op(Op3Dup).unwrap().add_i64(tag).unwrap().add_op(OpSphincs).unwrap().add_op(OpVerify).unwrap();
        }
        let redeem = redeem.add_i64(tag).unwrap().add_op(OpSphincs).unwrap().drain();
        let signature_script = ScriptBuilder::new()
            .add_data(&signature)
            .unwrap()
            .add_data(&message)
            .unwrap()
            .add_data(&public_key)
            .unwrap()
            .add_data(&redeem)
            .unwrap()
            .drain();
        let input = TransactionInput::new_with_compute_budget(
            TransactionOutpoint::new(TransactionId::from_bytes([1; 32]), 0),
            signature_script,
            0,
            0,
        );
        let output = TransactionOutput::new(1_000_000_000, pay_to_script_hash_script(&[OpTrue]));
        let tx = Transaction::new(1, vec![input], vec![output], 0, Default::default(), 0, vec![]);
        let entry = UtxoEntry::new(2_000_000_000, pay_to_script_hash_script(&redeem), 0, false, None);
        (tx, entry)
    };

    let cache = Cache::new(0);
    let execute = |tx: &PopulatedTransaction<'_>, limit: ScriptUnits| {
        let reused = SigHashReusedValuesUnsync::new();
        let ctx = EngineCtx::new(&cache).with_reused(&reused).with_pq_opcodes(true);
        let (input, entry) = tx.populated_input(0);
        let mut vm =
            TxScriptEngine::from_transaction_input_with_script_units_limit(tx, input, 0, entry, ctx, Default::default(), limit);
        vm.execute().expect("the SHA2-128s transaction script must verify");
        vm.used_script_units()
    };
    let measure_units = |checks| {
        let (tx, entry) = make_transaction(checks);
        execute(&PopulatedTransaction::new(&tx, vec![entry]), ScriptUnits(u64::MAX)).0
    };
    let first_check = measure_units(1);
    let each_additional_check = measure_units(2) - first_check;
    let max_mass = MAINNET_PARAMS.block_mass_limits.compute;
    let calculator = MassCalculator::new_with_consensus_params(&MAINNET_PARAMS);
    let upper_bound = 1 + (max_mass * SCRIPT_UNITS_PER_GRAM / each_additional_check) as usize;
    let (mut tx, entry, checks, expected_units) = (1..=upper_bound)
        .rev()
        .find_map(|checks| {
            let (mut tx, entry) = make_transaction(checks);
            let mass_without_budget = calculator.calc_non_contextual_masses(&tx).compute_mass;
            let remaining_mass = max_mass.checked_sub(mass_without_budget)?;
            let budget = ComputeBudget(u16::try_from(remaining_mass / GRAMS_PER_COMPUTE_BUDGET_UNIT).unwrap());
            tx.inputs[0].compute_commit = budget.into();
            let required = first_check + (checks as u64 - 1) * each_additional_check;
            (required <= tx.inputs[0].compute_commit.allowed_script_units().0).then_some((tx, entry, checks, required))
        })
        .expect("at least one SHA2-128s check should fit in a transaction");

    // Fill the remainder below one compute-budget increment with payload bytes.
    let remaining_mass = max_mass - calculator.calc_non_contextual_masses(&tx).compute_mass;
    tx.payload.resize((remaining_mass / MAINNET_PARAMS.mass_per_tx_byte) as usize, 0);
    tx.finalize();
    let masses = calculator.calc_non_contextual_masses(&tx);
    assert_eq!(masses.compute_mass, max_mass);
    assert!(masses.transient_mass <= MAINNET_PARAMS.block_mass_limits.transient);

    let limit = tx.inputs[0].compute_commit.allowed_script_units();
    let populated = PopulatedTransaction::new(&tx, vec![entry]);
    let used = execute(&populated, limit);
    assert_eq!(used, ScriptUnits(expected_units));
    eprintln!("{checks} SHA2-128s checks in one transaction with {max_mass} compute mass and {} script units used", used.0);

    let mut group = c.benchmark_group("slh_dsa_transaction");
    group.throughput(Throughput::Elements(1));
    group.bench_function(BenchmarkId::new("max_compute_mass_sha2_128s", checks), |b| {
        b.iter(|| execute(black_box(&populated), limit));
    });
    group.finish();
}
