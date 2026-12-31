#![allow(clippy::arithmetic_side_effects)]

use kaspa_consensus_core::{hashing::sighash::SigHashReusedValuesUnsync, mass::ScriptUnits, tx::PopulatedTransaction};
use kaspa_txscript::{TxScriptEngine, caches::Cache, opcodes::codes::*};
use kaspa_txscript_errors::TxScriptError;
use num_bigint::BigUint;
use rand::{Rng, SeedableRng, rngs::StdRng};

fn push(s: &mut Vec<u8>, d: &[u8]) {
    match d.len() {
        0 => s.push(OpFalse),
        n @ 1..=75 => s.push(n as u8),
        n @ 76..=255 => s.extend([OpPushData1, n as u8]),
        n => {
            s.push(OpPushData2);
            s.extend((n as u16).to_le_bytes())
        }
    }
    s.extend_from_slice(d);
}

fn bytes(rng: &mut StdRng, n: usize) -> Vec<u8> {
    (0..n).map(|_| rng.r#gen::<u8>()).collect()
}

struct Defined {
    p: BigUint,
    w: usize,
    degrees: Vec<usize>,
}

fn element(rng: &mut StdRng, f: &Defined, d: usize) -> Vec<u8> {
    (0..d)
        .flat_map(|_| {
            let mut b = (BigUint::from_bytes_le(&bytes(rng, f.w + 8)) % &f.p).to_bytes_le();
            b.resize(f.w, 0);
            b
        })
        .collect()
}

fn define(rng: &mut StdRng, s: &mut Vec<u8>) -> Option<Defined> {
    let two = BigUint::from(2u8);
    let p = match rng.gen_range(0..13) {
        0 => BigUint::from((1u64 << 31) - 1),
        1 => BigUint::from(15u64 * (1 << 27) + 1),
        2 => BigUint::from(0xffff_ffff_0000_0001u64),
        3 => BigUint::from(rng.gen_range(2u64..300)),
        4 => two.pow(127) - 1u8,
        5 => two.pow(255) - 19u8,
        6 => two.pow(64) + rng.gen_range(0u8..5),
        7 => BigUint::from(rng.gen_range(2u64..u64::MAX)),
        8 => {
            let n = rng.gen_range(9..70);
            BigUint::from_bytes_le(&bytes(rng, n))
        }
        9 => two.pow(rng.gen_range(1..=65)),
        10 => BigUint::from(u64::MAX),
        11 => two.pow(4096) + 1u8,
        _ => {
            let n = rng.gen_range(0..3);
            BigUint::from_bytes_le(&bytes(rng, n))
        }
    };
    let mut modulus = p.to_bytes_le();
    let padded = rng.gen_bool(0.1);
    if padded {
        modulus.push(0);
    }
    push(s, &modulus);
    if padded || p < two || p.bits() > 4096 {
        push(s, &[]);
        s.push(OpFieldDefine);
        return None;
    }
    let w = modulus.len();
    let mut f = Defined { p, w, degrees: vec![1] };
    let mut levels = vec![];
    while rng.gen_bool(0.5) {
        let d = *f.degrees.last().unwrap();
        let k = rng.gen_range(2..=4usize);
        if d * k > 16 {
            break;
        }
        levels.push(k as u8);
        levels.extend(element(rng, &f, d * k));
        f.degrees.push(d * k);
    }
    if rng.gen_bool(0.1) {
        let cut = rng.gen_range(0..=levels.len());
        levels.truncate(cut);
        levels.push(rng.r#gen());
    }
    push(s, &levels);
    s.push(OpFieldDefine);
    Some(f)
}

fn structured_script(rng: &mut StdRng) -> Vec<u8> {
    let mut s = vec![];
    let Some(f) = define(rng, &mut s) else { return s };
    for _ in 0..rng.gen_range(1..30) {
        if rng.gen_bool(0.15) {
            let n = rng.gen_range(1..=32);
            let steps = rng.gen_range(0..30usize);
            let tree = rng.gen_bool(0.5);
            let (tag, key_len) = match rng.gen_range(0..4) {
                0 => (OpFalse, rng.gen_range(1..=64)),
                1 => (Op1, rng.gen_range(1..=32)),
                2 => (Op2, 32),
                _ => (Op3, rng.gen_range(1..=128)),
            };
            let domain_key = if rng.gen_bool(0.5) { bytes(rng, key_len) } else { vec![] };
            let x = bytes(rng, n);
            let data = if tree { bytes(rng, steps * n) } else { vec![] };
            push(&mut s, &domain_key);
            push(&mut s, &x);
            push(&mut s, &data);
            let index: u16 = rng.r#gen();
            push(&mut s, &index.to_le_bytes());
            push(&mut s, &(steps as u16).to_le_bytes());
            s.push(tag);
            s.extend([OpMerkleFold, OpDrop]);
            continue;
        }
        for _ in 0..2 {
            let d = f.degrees[rng.gen_range(0..f.degrees.len())];
            push(&mut s, &element(rng, &f, d));
        }
        s.push([OpFieldAdd, OpFieldSub, OpFieldMul][rng.gen_range(0..3)]);
        if rng.gen_bool(0.3) {
            s.extend([OpDup, OpFieldMul]);
        }
        s.push(OpDrop);
    }
    s.push(OpTrue);
    s
}

fn random_script(rng: &mut StdRng) -> Vec<u8> {
    if rng.gen_bool(0.5) {
        return structured_script(rng);
    }
    let mut s = vec![];
    let mut field: Option<Defined> = None;
    for _ in 0..rng.gen_range(1..40) {
        match rng.gen_range(0..14) {
            0 => field = define(rng, &mut s),
            1..=3 => match (&field, rng.gen_bool(0.8)) {
                (Some(f), true) => {
                    let d = f.degrees[rng.gen_range(0..f.degrees.len())];
                    let e = element(rng, f, d);
                    push(&mut s, &e);
                }
                _ => {
                    let n = [0, 1, 2, 3, 4, 5, 8, 9, 12, 16, 24, 32, 33, 48, 64, 128, 200][rng.gen_range(0..17)];
                    let b = bytes(rng, n);
                    push(&mut s, &b);
                }
            },
            4 => s.push([OpFalse, Op1, Op2, Op3, Op4, Op5, Op16, Op1Negate][rng.gen_range(0..8)]),
            5 => {
                let n: u32 = rng.gen_range(0..1 << 24);
                push(&mut s, &n.to_le_bytes()[..3]);
            }
            6..=8 => s.push([OpFieldAdd, OpFieldSub, OpFieldMul][rng.gen_range(0..3)]),
            9 => {
                let n = rng.gen_range(0..36);
                let key_len = [0, 1, 31, 32, 33, 55, 56, 64, 65, 200][rng.gen_range(0..10)];
                let domain_key = bytes(rng, key_len);
                let x = bytes(rng, n);
                let steps = rng.gen_range(0..40usize);
                let data = match rng.gen_range(0..3) {
                    0 => vec![],
                    1 => bytes(rng, steps * n),
                    _ => {
                        let n = rng.gen_range(0..100);
                        bytes(rng, n)
                    }
                };
                push(&mut s, &domain_key);
                push(&mut s, &x);
                push(&mut s, &data);
                let index: u32 = rng.r#gen();
                push(&mut s, &index.to_le_bytes()[..rng.gen_range(0..5)]);
                if rng.gen_bool(0.9) {
                    push(&mut s, &(steps as u32).to_le_bytes()[..2])
                } else {
                    push(&mut s, &[0xff, 0xff, 0x0f])
                }
                s.push([OpFalse, Op1, Op2, Op3, Op4, Op1Negate][rng.gen_range(0..6)]);
                s.push(OpMerkleFold);
            }
            10 => s.push(OpBlake2s),
            11 => s.push([OpDup, OpOver, OpSwap, OpDrop, OpRot, Op2Dup, OpNip][rng.gen_range(0..7)]),
            12 => s.push([OpIf, OpElse, OpEndIf, OpNotIf][rng.gen_range(0..4)]),
            _ => s.push(OpMerkleFold),
        }
    }
    s
}

fn run(script: &[u8], limit: u64) -> (Result<(), TxScriptError>, u64) {
    let cache = Cache::new(10);
    let reused = SigHashReusedValuesUnsync::new();
    let mut vm = TxScriptEngine::<PopulatedTransaction, SigHashReusedValuesUnsync>::from_script_with_script_units_limit(
        script,
        &reused,
        &cache,
        ScriptUnits(limit),
        Default::default(),
    )
    .with_pq_opcodes(true);
    let result = vm.execute();
    (result, vm.used_script_units().0)
}

#[test]
fn merkle_fold_charges_domain_separation_before_hashing() {
    for (tag, key_len, width, branch, units) in [
        (OpFalse, 0, 32, false, 2 * 1200),
        (OpFalse, 64, 32, true, 2 * 2400),
        (Op1, 0, 32, true, 2 * 900),
        (Op1, 32, 32, false, 2 * 1800),
        (Op2, 0, 32, false, 2 * 800),
        (Op2, 32, 32, true, 2 * 800),
        (Op3, 0, 32, true, 2 * 2200),
        // The 32-byte domain digest leaves room for 23 message bytes plus SHA-256 padding.
        (Op3, 55, 23, false, 1100 + 2 * 1100),
        (Op3, 55, 24, false, 1100 + 2 * 2200),
        // A 56-byte domain key needs a second block during setup.
        (Op3, 56, 32, true, 2200 + 2 * 2200),
    ] {
        let mut script = vec![];
        push(&mut script, &vec![7; key_len]);
        push(&mut script, &[8; 32][..width]);
        push(&mut script, if branch { &[9; 64][..2 * width] } else { &[] });
        script.extend([Op1, Op2, tag, OpMerkleFold]);

        let expected = units + width as u64; // The VM also charges for pushing the result.
        assert_eq!(run(&script, expected), (Ok(()), expected), "tag {tag}, key length {key_len}");
        assert_eq!(
            run(&script, units - 1).0,
            Err(TxScriptError::ExceededCommittedScriptUnits { used: units, limit: units - 1 }),
            "tag {tag}, key length {key_len}"
        );
    }
}

#[test]
fn merkle_fold_zero_steps_validates_key_without_hashing() {
    let mut script = vec![];
    push(&mut script, &[7; 65]);
    push(&mut script, &[8; 16]);
    script.extend([OpFalse, OpFalse, OpFalse, Op3, OpMerkleFold]);
    assert_eq!(run(&script, 16), (Ok(()), 16));

    let tag = script.len() - 2;
    script[tag] = OpFalse;
    assert!(matches!(run(&script, 16).0, Err(TxScriptError::InvalidState(_))));
}

#[test]
fn field_definition_charges_before_validation() {
    let mut padded = vec![0; 17];
    padded[0] = 3;
    for (modulus, expected) in
        [(vec![], 5 * 500), (vec![3, 0], 6_000 + 3 * 525), (padded, 96_000 + 900), (vec![0xff; 513], 25_350_000 + 106_125)]
    {
        let mut script = vec![];
        push(&mut script, &modulus);
        push(&mut script, &[2, 0, 0, 0, 0]);
        script.push(OpFieldDefine);

        let (result, used) = run(&script, expected);
        assert!(matches!(result, Err(TxScriptError::InvalidState(_))), "width {}", modulus.len());
        assert_eq!(used, expected, "width {}", modulus.len());
        assert_eq!(
            run(&script, expected - 1).0,
            Err(TxScriptError::ExceededCommittedScriptUnits { used: expected, limit: expected - 1 })
        );
    }
}

#[test]
fn field_arithmetic_charges_backend_limbs_at_width_boundaries() {
    for (min_width, max_width, define_units, mul_units) in [
        (1, 8, 6_000, 1_827),
        (9, 16, 24_000, 2_237),
        (17, 32, 96_000, 3_513),
        (33, 64, 384_000, 7_672),
        (65, 128, 1_536_000, 23_952),
        (129, 256, 6_144_000, 87_232),
        (257, 512, 24_576_000, 336_672),
    ] {
        for width in [min_width, max_width] {
            let mut modulus = vec![0; width];
            modulus[width - 1] = 2;
            let mut largest = vec![0xff; width];
            largest[width - 1] = 1;
            let mut script = vec![];
            push(&mut script, &modulus);
            push(&mut script, &[]);
            script.push(OpFieldDefine);
            push(&mut script, &largest);
            push(&mut script, &largest);
            script.push(OpFieldMul);

            // The VM separately charges for the output using the encoded coefficient width.
            let expected = define_units + mul_units + width as u64;
            assert_eq!(run(&script, expected), (Ok(()), expected), "width {width}");
            assert_eq!(
                run(&script, expected - 1).0,
                Err(TxScriptError::ExceededCommittedScriptUnits { used: expected, limit: expected - 1 }),
                "width {width}"
            );
        }
    }
}

#[test]
fn dense_field_multiplication_rounds_each_product_price_up() {
    for (width, define_units, coefficient_units, product_units) in
        [(9, 24_000 + 7 * 600, 944, 273), (17, 96_000 + 7 * 900, 1_788, 705)]
    {
        let mut modulus = vec![0; width];
        modulus[width - 1] = 1;
        let mut one = vec![0; width];
        one[0] = 1;
        let mut levels = vec![2];
        levels.extend(one.repeat(2));
        levels.push(2);
        levels.extend(one.repeat(4));
        let operand = one.repeat(4);
        let mut script = vec![];
        push(&mut script, &modulus);
        push(&mut script, &levels);
        script.push(OpFieldDefine);
        push(&mut script, &operand);
        push(&mut script, &operand);
        script.push(OpFieldMul);

        // Each dense quadratic level schedules four convolution products and two reduction products.
        let expected = define_units + 1_020 + 4 * coefficient_units + 36 * product_units + operand.len() as u64;
        assert_eq!(run(&script, expected), (Ok(()), expected), "width {width}");
        assert_eq!(
            run(&script, expected - 1).0,
            Err(TxScriptError::ExceededCommittedScriptUnits { used: expected, limit: expected - 1 }),
            "width {width}"
        );
    }
}

#[test]
fn field_definition_caps_total_degree() {
    let script = |degree| {
        let mut levels = vec![2, 0, 0, degree];
        levels.resize(4 + 2 * usize::from(degree), 0);
        let mut script = vec![];
        push(&mut script, &[2]);
        push(&mut script, &levels);
        script.extend([OpFieldDefine, OpTrue]);
        script
    };

    assert!(run(&script(128), 200_000_000).0.is_ok());
    assert_eq!(run(&script(129), 200_000_000).0, Err(TxScriptError::InvalidState("field extension degree exceeds 256".to_string())));
}

#[test]
fn random_field_and_hash_chain_scripts_never_panic_and_are_deterministic() {
    let iterations = std::env::var("FUZZ_ITERATIONS").ok().and_then(|v| v.parse().ok()).unwrap_or(20_000);
    let mut rng = StdRng::seed_from_u64(std::env::var("FUZZ_SEED").ok().and_then(|v| v.parse().ok()).unwrap_or(1));
    let mut outcomes = std::collections::BTreeMap::<String, usize>::new();
    for _ in 0..iterations {
        let script = random_script(&mut rng);
        let first = std::panic::catch_unwind(|| run(&script, 200_000_000))
            .unwrap_or_else(|_| panic!("panic on script {}", faster_hex::hex_string(&script)));
        assert_eq!(first, run(&script, 200_000_000), "non-deterministic script {}", faster_hex::hex_string(&script));
        let kind = format!("{:?}", first.0).chars().take(60).collect::<String>();
        *outcomes.entry(kind).or_default() += 1;
    }
    println!("{iterations} scripts: {outcomes:?}");
}
