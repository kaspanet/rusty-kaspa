#![allow(clippy::arithmetic_side_effects)]

use kaspa_consensus_core::{
    hashing::sighash::SigHashReusedValuesUnsync,
    mass::{ScriptUnits, units::SCRIPT_UNITS_PER_SIGOP_COUNT_UNIT},
    tx::PopulatedTransaction,
};
use kaspa_txscript::{TxScriptEngine, caches::Cache, opcodes::codes::*};
use secp256k1::{Keypair, Message, Secp256k1, SecretKey};
use std::{hint::black_box, time::Instant};

const LIMIT: u64 = 45_000_000;
const SAMPLES: usize = 7;

fn push(script: &mut Vec<u8>, bytes: &[u8]) {
    match bytes.len() {
        0 => script.push(OpFalse),
        n @ 1..=75 => script.push(n as u8),
        n @ 76..=255 => script.extend([OpPushData1, n as u8]),
        n => {
            script.push(OpPushData2);
            script.extend(u16::try_from(n).unwrap().to_le_bytes());
        }
    }
    script.extend(bytes);
}

struct Random(u64);

impl Random {
    fn bytes(&mut self, width: usize) -> Vec<u8> {
        let mut bytes = Vec::with_capacity(width);
        while bytes.len() < width {
            self.0 = self.0.wrapping_add(0x9e3779b97f4a7c15);
            let mut value = self.0;
            value = (value ^ (value >> 30)).wrapping_mul(0xbf58476d1ce4e5b9);
            value = (value ^ (value >> 27)).wrapping_mul(0x94d049bb133111eb);
            bytes.extend((value ^ (value >> 31)).to_le_bytes());
        }
        bytes.truncate(width);
        bytes
    }

    fn element(&mut self, width: usize, degree: usize, modulus_top: u8) -> Vec<u8> {
        let mut encoded = Vec::with_capacity(width * degree);
        for _ in 0..degree {
            let mut coefficient = self.bytes(width);
            // Every coefficient is nonzero and strictly below the modulus.
            coefficient[width - 1] = 1 + coefficient[width - 1] % (modulus_top - 1);
            encoded.extend(coefficient);
        }
        encoded
    }
}

fn execute(script: &[u8], units: u64) -> u64 {
    let cache = Cache::new(10);
    let reused = SigHashReusedValuesUnsync::new();
    let mut vm = TxScriptEngine::<PopulatedTransaction, SigHashReusedValuesUnsync>::from_script_with_script_units_limit(
        black_box(script),
        &reused,
        &cache,
        ScriptUnits(units),
        Default::default(),
    )
    .with_pq_opcodes(true);
    vm.execute().unwrap();
    vm.used_script_units().0
}

fn measure(mut action: impl FnMut()) -> (usize, f64, u128) {
    let mut timed = |iterations| {
        let start = Instant::now();
        for _ in 0..iterations {
            action();
        }
        start.elapsed().as_nanos()
    };
    let mut iterations = 1;
    let mut elapsed = timed(iterations);
    while elapsed < 1_000_000 {
        iterations *= 2;
        elapsed = timed(iterations);
    }
    iterations = ((iterations as u128 * 8_000_000) / elapsed).max(1) as usize;
    let mut samples: [u128; SAMPLES] = std::array::from_fn(|_| timed(iterations));
    samples.sort_unstable();
    let total = samples.iter().sum();
    (iterations * SAMPLES, samples[SAMPLES / 2] as f64 / iterations as f64, total)
}

fn case(width: usize, degree: usize, odd: bool, preflight: bool) {
    let mut random = Random(0xf48a_9f42_2e81_f215 ^ ((width as u64) << 8) ^ (degree as u64));
    let mut modulus = random.bytes(width);
    modulus[width - 1] |= 0x80;
    modulus[0] = (modulus[0] & !1) | u8::from(odd);
    let top = modulus[width - 1];
    let left = random.element(width, degree, top);
    let right = random.element(width, degree, top);
    let mut descriptor = Vec::new();
    for level in 1..=degree.ilog2() {
        descriptor.push(2);
        descriptor.extend(random.element(width, 1 << level, top));
    }

    let limbs = width.div_ceil(8).next_power_of_two() as u64;
    let square = limbs * limbs;
    let definition = 6_000 * square + descriptor.len().div_ceil(width) as u64 * (500 + 25 * square);
    // Each dense quadratic level schedules 4 convolution and 2 reduction products.
    let products = 6u64.pow(degree.ilog2());
    // The 25% surcharge rounds up per base product on the 2- and 4-limb backends.
    let product_units = match limbs {
        2 => 273,
        4 => 705,
        _ => 72 + 23 * limbs + 25 * square,
    };
    let multiplication = 1_020 + degree as u64 * (540 + 92 * limbs + 55 * square) + products * product_units;
    let output_bytes = (width * degree) as u64;
    // Over-budget rows are single-multiplication VM diagnostics with their full measured units in the CSV.
    let remaining = (LIMIT - 1).saturating_sub(definition);
    let iterations = (remaining / (multiplication + output_bytes)).clamp(1, 2_048);
    let push_units = output_bytes * iterations;
    let total_units = definition + multiplication * iterations + push_units;
    let mut script = Vec::new();
    push(&mut script, &modulus);
    push(&mut script, &descriptor);
    script.push(OpFieldDefine);
    push(&mut script, &left);
    for _ in 0..iterations {
        push(&mut script, &right);
        script.push(OpFieldMul);
    }

    let actual_units = execute(&script, total_units);
    assert_eq!(actual_units, total_units, "{width} bytes, degree {degree}, odd={odd}");
    if preflight {
        return;
    }
    let (runs, median, total_time) = measure(|| {
        black_box(execute(&script, total_units));
    });
    let parity = if odd { "full_odd" } else { "full_even" };
    let rate = actual_units as f64 / median;
    let per_mul = median / iterations as f64;
    println!(
        "field_mul,{parity},{width},{degree},{iterations},{},{actual_units},{push_units},{runs},{median:.2},{total_time},{per_mul:.2},{rate:.6}",
        script.len(),
    );
}

fn schnorr(preflight: bool) {
    let secp = Secp256k1::new();
    let fixtures: Vec<_> = (1..=16)
        .map(|index| {
            let secret = SecretKey::from_slice(&[index; 32]).unwrap();
            let keypair = Keypair::from_secret_key(&secp, &secret);
            let message = Message::from_digest([index; 32]);
            let signature = secp.sign_schnorr_no_aux_rand(&message, &keypair);
            let key = keypair.x_only_public_key().0;
            secp.verify_schnorr(&signature, &message, &key).unwrap();
            (signature, message, key)
        })
        .collect();
    if preflight {
        return;
    }
    let mut index = 0;
    let (runs, median, total_time) = measure(|| {
        let (sig, msg, key) = &fixtures[index];
        black_box(secp.verify_schnorr(black_box(sig), black_box(msg), black_box(key))).unwrap();
        index = (index + 1) % fixtures.len();
    });
    let units = SCRIPT_UNITS_PER_SIGOP_COUNT_UNIT;
    let rate = units as f64 / median;
    println!("verify_schnorr,prebuilt,32,0,1,0,{units},0,{runs},{median:.2},{total_time},{median:.2},{rate:.6}");
}

fn main() {
    let args: Vec<_> = std::env::args().skip(1).collect();
    // Cargo bench passes --bench. Cargo test can run this executable without it.
    let preflight = !args.iter().any(|arg| arg == "--bench") || args.iter().any(|arg| arg == "--preflight" || arg == "--test");
    let reverse = args.iter().any(|arg| arg == "--reverse");
    let mut cases = Vec::new();
    for width in [4, 5, 8, 9, 16, 17, 32, 33, 64, 65, 128, 129, 256, 257] {
        let max_degree = match width {
            ..=33 => 64,
            34..=65 => 32,
            _ => 16,
        };
        for degree in [1, 2, 4, 8, 16, 32, 64].into_iter().take_while(|&degree| degree <= max_degree) {
            for odd in [true, false] {
                cases.push((width, degree, odd));
            }
        }
    }
    let case_count = cases.len();
    if !preflight {
        println!(
            "operation,profile,modulus_bytes,degree,iterations,script_bytes,script_units,push_units,timed_runs,script_median_ns,full_timed_ns,ns_per_op,script_units_per_ns"
        );
    }
    if reverse {
        cases.reverse();
    } else {
        schnorr(preflight);
    }
    for (width, degree, odd) in cases {
        case(width, degree, odd, preflight);
    }
    if reverse {
        schnorr(preflight);
    }
    if preflight {
        eprintln!("Validated {case_count} field chains and 16 signatures");
    }
}
