#![allow(clippy::arithmetic_side_effects)]

use super::{Field, FieldOp};
use kaspa_consensus_core::mass::units::SCRIPT_UNITS_PER_SIGOP_COUNT_UNIT;
use num_bigint::BigUint;
use rand::{RngCore, SeedableRng, rngs::StdRng};
use secp256k1::{Keypair, Message, Secp256k1, SecretKey};
use std::{
    hint::black_box,
    time::{Duration, Instant},
};

const WIDTHS: &[usize] = &[
    1, 3, 4, 5, 6, 7, 8, 9, 10, 15, 16, 17, 18, 24, 31, 32, 33, 34, 48, 63, 64, 65, 66, 96, 127, 128, 129, 130, 192, 255, 256, 257,
    258, 384, 511, 512,
];
const TRANSITIONS: &[usize] = &[4, 8, 16, 32, 64, 128, 256];
const FIXTURES: usize = 16;
const CSV_HEADER: &str = "field_pricing,case,profile,bytes,degree,op,units,median_ns";
const OPS: [(FieldOp, &str); 3] = [(FieldOp::Add, "add"), (FieldOp::Sub, "sub"), (FieldOp::Mul, "mul")];

struct Fixture {
    modulus: Vec<u8>,
    levels: Vec<u8>,
    left: Vec<u8>,
    right: Vec<u8>,
    field: Field,
}

fn encode(values: &[BigUint], width: usize) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(values.len() * width);
    for value in values {
        let encoded = value.to_bytes_le();
        assert!(encoded.len() <= width);
        let end = bytes.len() + width;
        bytes.extend(encoded);
        bytes.resize(end, 0);
    }
    bytes
}

// Multiply the two polynomials and substitute the high term using x² = r₀ + r₁x at each level.
fn reference_product(a: &[BigUint], b: &[BigUint], reductions: &[Vec<BigUint>], p: &BigUint) -> Vec<BigUint> {
    let Some((reduction, lower)) = reductions.split_last() else {
        return vec![(&a[0] * &b[0]) % p];
    };
    let stride = a.len() / 2;
    let (a0, a1) = a.split_at(stride);
    let (b0, b1) = b.split_at(stride);
    let (r0, r1) = reduction.split_at(stride);
    let mul = |x: &[BigUint], y: &[BigUint]| reference_product(x, y, lower, p);
    let high = mul(a1, b1);
    let constant = mul(a0, b0).into_iter().zip(mul(&high, r0)).map(|(a, b)| (a + b) % p);
    let linear = mul(a0, b1).into_iter().zip(mul(a1, b0)).zip(mul(&high, r1)).map(|((a, b), c)| (a + b + c) % p);
    constant.chain(linear).collect()
}

fn fixture(width: usize, degree: usize, low: bool, odd: bool, index: usize) -> Fixture {
    // Reuse the random bits across modulus profiles so parity comparisons use adjacent moduli.
    let mut rng = StdRng::seed_from_u64((width * FIXTURES + index) as u64);
    let mut modulus = vec![0u8; width];
    rng.fill_bytes(&mut modulus);
    modulus[width - 1] = if low { 1 } else { modulus[width - 1] | 0x80 };
    modulus[0] = (modulus[0] & !1) | u8::from(odd);
    let p = BigUint::from_bytes_le(&modulus);
    // For a power-of-two modulus, the highest usable bit is one below the modulus's high bit.
    let min = BigUint::from(1u8) << ((&p - 1u8).bits() - 1);
    let span = &p - &min;
    let mut coefficients = |count| {
        (0..count)
            .map(|_| {
                let mut bytes = vec![0; width + 8];
                rng.fill_bytes(&mut bytes);
                // Every operand coefficient reaches the top usable bit, including at low-leading-byte boundaries.
                &min + BigUint::from_bytes_le(&bytes) % &span
            })
            .collect::<Vec<_>>()
    };
    let (a, b) = (coefficients(degree), coefficients(degree));
    let mut levels = vec![];
    let mut reductions = vec![];
    for level in 1..=degree.ilog2() {
        let r = coefficients(1 << level);
        levels.push(2);
        levels.extend(encode(&r, width));
        reductions.push(r);
    }
    let (left, right) = (encode(&a, width), encode(&b, width));
    let mut field = Field::define(&modulus, &levels).unwrap();
    assert!(Field::define_units(&modulus, levels.len()) > 0);
    for (op, name) in OPS {
        assert!(field.units(op, left.len()).unwrap() > 0);
        let expected: Vec<_> = match op {
            FieldOp::Add => a.iter().zip(&b).map(|(a, b)| (a + b) % &p).collect(),
            FieldOp::Sub => a.iter().zip(&b).map(|(a, b)| (a + &p - b) % &p).collect(),
            FieldOp::Mul => reference_product(&a, &b, &reductions, &p),
        };
        assert_eq!(field.apply(op, &left, &right).unwrap(), encode(&expected, width), "{name}, {width} bytes, degree {degree}");
    }
    Fixture { modulus, levels, left, right, field }
}

fn median_ns(mut batch: impl FnMut()) -> f64 {
    let mut timed = |batches| {
        let start = Instant::now();
        for _ in 0..batches {
            batch();
        }
        start.elapsed()
    };

    // Warm up and choose a batch count large enough to amortize the clock reads.
    let mut batches = 1;
    let mut elapsed = timed(batches);
    while elapsed < Duration::from_millis(1) {
        batches *= 4;
        elapsed = timed(batches);
    }
    let batches = ((batches as u128 * Duration::from_millis(8).as_nanos()) / elapsed.as_nanos()).max(1) as usize;
    let mut samples: [f64; 5] = std::array::from_fn(|_| timed(batches).as_secs_f64() * 1e9 / (batches * FIXTURES) as f64);
    samples.sort_by(f64::total_cmp);
    samples[2]
}

fn benchmark_case(width: usize, degree: usize, profile: &str, low: bool, odd: bool, preflight: bool) {
    let mut fixtures: Vec<_> = (0..FIXTURES).map(|index| fixture(width, degree, low, odd, index)).collect();
    if preflight {
        return;
    }
    let units = Field::define_units(&fixtures[0].modulus, fixtures[0].levels.len());
    let ns = median_ns(|| {
        for fixture in &fixtures {
            black_box(Field::define(black_box(&fixture.modulus), black_box(&fixture.levels)).unwrap());
        }
    });
    println!("field_pricing,field,{profile},{width},{degree},define,{units},{ns:.2}");
    for operation in OPS {
        benchmark_apply(&mut fixtures, width, degree, profile, operation);
    }
}

fn benchmark_apply(fixtures: &mut [Fixture], width: usize, degree: usize, profile: &str, (op, name): (FieldOp, &str)) {
    let units = fixtures[0].field.units(op, width * degree).unwrap();
    let ns = median_ns(|| {
        for fixture in fixtures.iter_mut() {
            black_box(fixture.field.apply(op, black_box(&fixture.left), black_box(&fixture.right)).unwrap());
        }
    });
    println!("field_pricing,field,{profile},{width},{degree},{name},{units},{ns:.2}");
}

fn benchmark_schnorr(preflight: bool) {
    let secp = Secp256k1::new();
    let signatures: Vec<_> = (1..=FIXTURES as u8)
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
    let ns = median_ns(|| {
        for (signature, message, key) in &signatures {
            let _ = black_box(secp.verify_schnorr(black_box(signature), black_box(message), black_box(key)));
        }
    });
    println!("field_pricing,schnorr,secp256k1,32,0,verify,{SCRIPT_UNITS_PER_SIGOP_COUNT_UNIT},{ns:.2}");
}

// Set FIELD_PRICING_PREFLIGHT=1 to validate fixtures without timing.
// Set FIELD_PRICING_REVERSE=1 to reverse case order on a second run.
#[test]
#[ignore = "timing benchmark; run in release mode with --ignored --nocapture --test-threads=1"]
fn field_opcode_pricing() {
    let mut cases = vec![];
    for &width in WIDTHS {
        let low_boundary = TRANSITIONS.iter().any(|&edge| width == edge + 1);
        let quadratic = TRANSITIONS.contains(&width) || low_boundary;
        for (profile, low, odd) in
            [("full_odd", false, true), ("full_even", false, false), ("low_odd", true, true), ("low_even", true, false)]
        {
            if !low || low_boundary {
                cases.push((width, 1, profile, low, odd));
                if quadratic {
                    cases.push((width, 2, profile, low, odd));
                }
            }
        }
    }

    let reverse = std::env::var("FIELD_PRICING_REVERSE").is_ok_and(|v| v == "1");
    let preflight = std::env::var("FIELD_PRICING_PREFLIGHT").is_ok_and(|v| v == "1");
    let case_count = cases.len();
    if !preflight {
        println!("\n{CSV_HEADER}");
    }
    if reverse {
        cases.reverse();
    } else {
        benchmark_schnorr(preflight);
    }
    for (width, degree, profile, low, odd) in cases {
        benchmark_case(width, degree, profile, low, odd, preflight);
    }
    if reverse {
        benchmark_schnorr(preflight);
    }
    if preflight {
        println!("Validated {case_count} field cases of {FIXTURES} fixtures each and {FIXTURES} Schnorr signatures");
    }
}

#[test]
#[ignore = "timing benchmark; run in release mode with --ignored --nocapture --test-threads=1"]
fn tower_multiplication_pricing() {
    let mut cases = vec![];
    for width in TRANSITIONS.iter().flat_map(|&edge| [edge, edge + 1]) {
        for degree in [4, 8, 16] {
            for (profile, odd) in [("full_odd", true), ("full_even", false)] {
                cases.push((width, degree, profile, odd));
            }
        }
    }

    let reverse = std::env::var("FIELD_PRICING_REVERSE").is_ok_and(|v| v == "1");
    let preflight = std::env::var("FIELD_PRICING_PREFLIGHT").is_ok_and(|v| v == "1");
    let case_count = cases.len();
    if !preflight {
        println!("\n{CSV_HEADER}");
    }
    if reverse {
        cases.reverse();
    } else {
        benchmark_schnorr(preflight);
    }
    for (width, degree, profile, odd) in cases {
        let mut fixtures: Vec<_> = (0..FIXTURES).map(|index| fixture(width, degree, false, odd, index)).collect();
        if !preflight {
            benchmark_apply(&mut fixtures, width, degree, profile, (FieldOp::Mul, "mul"));
        }
    }
    if reverse {
        benchmark_schnorr(preflight);
    }
    if preflight {
        println!("Validated {case_count} field cases of {FIXTURES} fixtures each and {FIXTURES} Schnorr signatures");
    }
}
