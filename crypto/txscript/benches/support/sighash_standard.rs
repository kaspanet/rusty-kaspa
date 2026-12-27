// Shared by the sequential P2SH benchmark and the mining policy test so both use the same transactions.
use kaspa_consensus_core::{
    config::params::TESTNET14_PARAMS,
    hashing::sighash::SigHashReusedValuesUnsync,
    mass::{ComputeBudget, Gram, MassCalculator, ScriptUnits, free_script_units_per_input},
    tx::{MutableTransaction, Transaction, TransactionId, TransactionInput, TransactionOutpoint, UtxoEntry, VerifiableTransaction},
};
use kaspa_txscript::{
    EngineCtx, EngineFlags, TxScriptEngine, caches::Cache, opcodes::codes, p2sh_sig_scanner, pay_to_script_hash_script,
    pay_to_script_hash_signature_script, script_class::ScriptClass,
};
use std::{hint::black_box, time::Instant};
#[derive(Clone, Copy, Debug)]
pub enum Pattern {
    EqualAll,
    PrimeSix,
    FoldSix,
    RotateFour,
    RotateSix,
}

impl Pattern {
    pub fn script(self, calls: usize) -> Vec<u8> {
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
            Self::FoldSix => {
                for i in 0..6 {
                    match i {
                        0 => script.push(codes::OpTrue),
                        1 => script.push(codes::Op2),
                        2 => script.push(codes::Op4),
                        3 => script.push(codes::Op1Negate),
                        4 => script.extend([codes::OpData1, 0x82]),
                        5 => script.extend([codes::OpData1, 0x84]),
                        _ => unreachable!(),
                    }
                    script.push(codes::OpSigHash);
                    if i > 0 {
                        script.push(codes::OpEqual);
                    }
                }
                script.push(codes::OpNot);
                if calls > 6 {
                    script.extend(Self::EqualAll.script(calls - 6).into_iter().skip(1));
                }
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
}

#[derive(Clone, Copy, Debug)]
pub struct Spec {
    pub version: u16,
    pub pattern: Pattern,
    pub calls: usize,
    pub group: usize,
}
impl Spec {
    pub fn label(self) -> String {
        format!("v{}_{}_{:?}_{}", self.version, self.calls, self.pattern, self.group)
    }
}
fn flags() -> EngineFlags {
    EngineFlags { sigop_script_units: Gram(TESTNET14_PARAMS.mass_per_sig_op).into() }
}
fn make_input(version: u16, budget: u16, nonce: u64, script: Vec<u8>) -> TransactionInput {
    let previous = TransactionOutpoint::new(TransactionId::from_u64_word(nonce), 0);
    if version == 0 {
        TransactionInput::new(previous, script, 0, budget.try_into().unwrap())
    } else {
        TransactionInput::new_with_compute_budget(previous, script, 0, budget)
    }
}

pub struct Workload {
    pub name: String,
    pub txs: Vec<MutableTransaction<Transaction>>,
    pub calls: usize,
    pub inputs: usize,
    pub compute: u64,
    pub transient: u64,
    pub budget: u16,
    pub units_per_input: ScriptUnits,
    pub redeem_bytes: usize,
}
impl Workload {
    pub fn build(spec: Spec) -> Self {
        let params = &TESTNET14_PARAMS;
        let calc = MassCalculator::new_with_consensus_params(params);
        let redeem = spec.pattern.script(spec.calls);
        let spk = pay_to_script_hash_script(&redeem);
        let signature = pay_to_script_hash_signature_script(redeem.clone(), vec![]).unwrap();
        assert!(signature.len() <= params.max_signature_script_len);
        assert_eq!(ScriptClass::from_script(&spk), ScriptClass::ScriptHash);
        assert_eq!(p2sh_sig_scanner(&signature, &spk), 0);
        let funding = UtxoEntry::new(100_000_000, spk, 0, false, None);
        let probe = MutableTransaction::with_entries(
            Transaction::new(
                spec.version,
                vec![make_input(spec.version, 0, 1, signature.clone())],
                vec![],
                0,
                Default::default(),
                0,
                vec![],
            ),
            vec![funding.clone()],
        );
        let sig_cache = Cache::new(0);
        let reused = SigHashReusedValuesUnsync::new();
        let verifiable = probe.as_verifiable();
        let (input, entry) = verifiable.populated_input(0);
        let mut vm = TxScriptEngine::from_transaction_input(
            &verifiable,
            input,
            0,
            entry,
            EngineCtx::new(&sig_cache).with_reused(&reused).with_pq_opcodes(true),
            flags(),
        );
        vm.execute().unwrap();
        let required = vm.used_script_units();
        let equality_bytes = match spec.pattern {
            Pattern::EqualAll => spec.calls / 2,
            Pattern::PrimeSix => (spec.calls - 5) / 2,
            Pattern::FoldSix => 1 + (spec.calls - 6) / 2,
            _ => 0,
        };
        assert_eq!(required, ScriptUnits((32 * spec.calls + equality_bytes + 2 * redeem.len() + 33) as u64));
        let budget = if spec.version == 0 {
            required.saturating_sub(free_script_units_per_input()).0.div_ceil(100_000).try_into().unwrap()
        } else {
            ComputeBudget::checked_covering_script_units(required).unwrap().0
        };
        let input_bytes = signature.len() as u64 + if spec.version == 0 { 52 } else { 54 };
        let input_compute = input_bytes + u64::from(budget) * if spec.version == 0 { 1000 } else { 100 };
        let (mut compute, mut transient) = (0u64, 0u64);
        let (mut txs, mut nonce) = (Vec::new(), 0u64);
        loop {
            let max_compute = (params.block_mass_limits.compute - 1).saturating_sub(compute + 94) / input_compute;
            let max_bytes = (params.block_mass_limits.transient / 4).saturating_sub(transient / 4 + 94) / input_bytes;
            let count = spec.group.min(params.max_tx_inputs).min(max_compute as usize).min(max_bytes as usize);
            if count == 0 {
                break;
            }
            let inputs = (0..count)
                .map(|_| {
                    nonce += 1;
                    make_input(spec.version, budget, nonce, signature.clone())
                })
                .collect();
            let mut tx = MutableTransaction::with_entries(
                Transaction::new(spec.version, inputs, vec![], 0, Default::default(), 0, vec![]),
                vec![funding.clone(); count],
            );
            let masses = calc.calc_non_contextual_masses(&tx.tx);
            assert_eq!(masses.compute_mass, 94 + input_compute * count as u64);
            assert_eq!(masses.transient_mass, 4 * (94 + input_bytes * count as u64));
            let contextual = calc.calc_contextual_masses(&tx.as_verifiable()).unwrap();
            assert_eq!(contextual.storage_mass, 0);
            tx.tx.set_storage_mass(contextual.storage_mass);
            tx.calculated_non_contextual_masses = Some(masses);
            tx.calculated_fee = Some(100_000_000 * count as u64);
            // This exceeds the default 100 sompi per normalized gram relay fee.
            assert!(tx.calculated_fee.unwrap() >= 100 * masses.compute_mass.max(masses.transient_mass.div_ceil(2)));
            compute += masses.compute_mass;
            transient += masses.transient_mass;
            txs.push(tx);
        }
        let inputs = nonce as usize;
        assert!(inputs > 0);
        assert!(compute < params.block_mass_limits.compute && transient <= params.block_mass_limits.transient);
        Self {
            name: spec.label(),
            txs,
            calls: inputs * spec.calls,
            inputs,
            compute,
            transient,
            budget,
            units_per_input: required,
            redeem_bytes: redeem.len(),
        }
    }
    pub fn execute(&self) -> f64 {
        let sig_cache = Cache::new(0);
        let contexts: Vec<_> = self.txs.iter().map(|t| (t.as_verifiable(), SigHashReusedValuesUnsync::new())).collect();
        let mut vms = Vec::with_capacity(self.inputs);
        for (tx, reused) in &contexts {
            let context = EngineCtx::new(&sig_cache).with_reused(reused).with_pq_opcodes(true);
            for (index, (input, entry)) in tx.populated_inputs().enumerate() {
                vms.push(TxScriptEngine::from_transaction_input_with_script_units_limit(
                    tx,
                    input,
                    index,
                    entry,
                    context,
                    flags(),
                    input.compute_commit.allowed_script_units(),
                ));
            }
        }
        let start = Instant::now();
        for vm in &mut vms {
            black_box(vm.execute()).unwrap();
        }
        let ms = start.elapsed().as_secs_f64() * 1000.;
        assert!(vms.iter().all(|v| v.used_script_units() == self.units_per_input));
        ms
    }
    pub fn describe(&self) -> String {
        format!(
            "{} txs={} inputs={} calls={} compute={} transient={} budget={} units_per_input={} redeem_bytes={}",
            self.name,
            self.txs.len(),
            self.inputs,
            self.calls,
            self.compute,
            self.transient,
            self.budget,
            self.units_per_input.0,
            self.redeem_bytes
        )
    }
}

pub fn sweep_specs() -> Vec<Spec> {
    let mut specs = Vec::new();
    for version in [0, 1] {
        for pattern in [Pattern::EqualAll, Pattern::PrimeSix, Pattern::RotateFour, Pattern::RotateSix, Pattern::FoldSix] {
            for calls in [
                1, 2, 3, 4, 5, 6, 7, 8, 10, 12, 16, 20, 24, 32, 48, 64, 96, 128, 192, 256, 272, 273, 274, 300, 304, 400, 600, 1000,
                2000, 4000, 8000, 16000, 32000, 64000, 100000, 120000,
            ] {
                if matches!(pattern, Pattern::PrimeSix | Pattern::FoldSix) && calls < 6 {
                    continue;
                }
                if pattern.script(calls).len() > 249_000 {
                    continue;
                }
                for group in [1, 16, 1000] {
                    if calls > 32 && group != 1000 {
                        continue;
                    }
                    specs.push(Spec { version, pattern, calls, group });
                }
            }
        }
    }
    specs
}
pub fn workloads() -> Vec<Workload> {
    [
        Spec { version: 0, pattern: Pattern::FoldSix, calls: 6, group: 1000 },
        Spec { version: 1, pattern: Pattern::FoldSix, calls: 6, group: 1000 },
        Spec { version: 0, pattern: Pattern::FoldSix, calls: 8, group: 1000 },
        Spec { version: 1, pattern: Pattern::FoldSix, calls: 8, group: 1000 },
        Spec { version: 0, pattern: Pattern::PrimeSix, calls: 6, group: 1000 },
        Spec { version: 0, pattern: Pattern::PrimeSix, calls: 7, group: 1000 },
        Spec { version: 0, pattern: Pattern::PrimeSix, calls: 8, group: 1000 },
        Spec { version: 0, pattern: Pattern::PrimeSix, calls: 10, group: 1000 },
        Spec { version: 0, pattern: Pattern::PrimeSix, calls: 12, group: 1000 },
        Spec { version: 0, pattern: Pattern::PrimeSix, calls: 16, group: 1000 },
        Spec { version: 0, pattern: Pattern::PrimeSix, calls: 20, group: 1000 },
        Spec { version: 0, pattern: Pattern::PrimeSix, calls: 8, group: 16 },
        Spec { version: 0, pattern: Pattern::RotateSix, calls: 7, group: 1000 },
        Spec { version: 1, pattern: Pattern::PrimeSix, calls: 6, group: 1000 },
        Spec { version: 1, pattern: Pattern::PrimeSix, calls: 8, group: 1000 },
        Spec { version: 1, pattern: Pattern::PrimeSix, calls: 12, group: 1000 },
        Spec { version: 1, pattern: Pattern::PrimeSix, calls: 600, group: 1000 },
        Spec { version: 0, pattern: Pattern::EqualAll, calls: 273, group: 1000 },
        Spec { version: 1, pattern: Pattern::EqualAll, calls: 273, group: 1000 },
        Spec { version: 0, pattern: Pattern::EqualAll, calls: 124924, group: 1000 },
        Spec { version: 1, pattern: Pattern::EqualAll, calls: 124923, group: 1000 },
        Spec { version: 0, pattern: Pattern::PrimeSix, calls: 124922, group: 1000 },
        Spec { version: 1, pattern: Pattern::PrimeSix, calls: 124920, group: 1000 },
    ]
    .into_iter()
    .map(Workload::build)
    .collect()
}
