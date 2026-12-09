use crate::TxScriptError;

pub const P: u32 = (1 << 31) - 1;

type Limbs = [u32; 4];

fn parse(bytes: &[u8]) -> Result<(Limbs, usize), TxScriptError> {
    if !matches!(bytes.len(), 4 | 8 | 16) {
        return Err(TxScriptError::InvalidState(format!("M31 tower operand must be 4, 8 or 16 bytes, got {}", bytes.len())));
    }
    let mut limbs = [0u32; 4];
    for (limb, chunk) in limbs.iter_mut().zip(bytes.as_chunks::<4>().0) {
        *limb = u32::from_le_bytes(*chunk);
        if *limb >= P {
            return Err(TxScriptError::InvalidState(format!("M31 limb {limb} is not canonical")));
        }
    }
    Ok((limbs, bytes.len()))
}

fn encode(limbs: Limbs, len: usize) -> Vec<u8> {
    limbs.iter().flat_map(|limb| limb.to_le_bytes()).take(len).collect()
}

fn binary(a: &[u8], b: &[u8], op: impl Fn(Limbs, Limbs) -> Limbs) -> Result<Vec<u8>, TxScriptError> {
    let (a, a_len) = parse(a)?;
    let (b, b_len) = parse(b)?;
    Ok(encode(op(a, b), a_len.max(b_len)))
}

const fn add(a: u32, b: u32) -> u32 {
    let r = a + b;
    if r >= P { r - P } else { r }
}

const fn sub(a: u32, b: u32) -> u32 {
    add(a, P - b)
}

const fn mul(a: u32, b: u32) -> u32 {
    ((a as u64 * b as u64) % P as u64) as u32
}

fn cm31_mul([a, b]: [u32; 2], [c, d]: [u32; 2]) -> [u32; 2] {
    [sub(mul(a, c), mul(b, d)), add(mul(a, d), mul(b, c))]
}

pub fn qm31_add(a: &[u8], b: &[u8]) -> Result<Vec<u8>, TxScriptError> {
    binary(a, b, |a, b| std::array::from_fn(|i| add(a[i], b[i])))
}

pub fn qm31_sub(a: &[u8], b: &[u8]) -> Result<Vec<u8>, TxScriptError> {
    binary(a, b, |a, b| std::array::from_fn(|i| sub(a[i], b[i])))
}

pub fn qm31_mul(a: &[u8], b: &[u8]) -> Result<Vec<u8>, TxScriptError> {
    binary(a, b, |[a0, a1, a2, a3], [b0, b1, b2, b3]| {
        let x0y0 = cm31_mul([a0, a1], [b0, b1]);
        let [e, f] = cm31_mul([a2, a3], [b2, b3]);
        let x0y1 = cm31_mul([a0, a1], [b2, b3]);
        let x1y0 = cm31_mul([a2, a3], [b0, b1]);
        let r_x1y1 = [sub(add(e, e), f), add(add(f, f), e)];
        [add(x0y0[0], r_x1y1[0]), add(x0y0[1], r_x1y1[1]), add(x0y1[0], x1y0[0]), add(x0y1[1], x1y0[1])]
    })
}

const fn pow(mut base: u32, mut exp: u32) -> u32 {
    let mut acc = 1;
    while exp > 0 {
        if exp & 1 == 1 {
            acc = mul(acc, base);
        }
        base = mul(base, base);
        exp >>= 1;
    }
    acc
}

fn cm31_inv([a, b]: [u32; 2]) -> [u32; 2] {
    let norm_inv = pow(add(mul(a, a), mul(b, b)), P - 2);
    [mul(a, norm_inv), mul(sub(0, b), norm_inv)]
}

pub fn qm31_inv(a: &[u8]) -> Result<Vec<u8>, TxScriptError> {
    let ([a0, a1, a2, a3], len) = parse(a)?;
    if [a0, a1, a2, a3] == [0; 4] {
        return Err(TxScriptError::InvalidState("M31 tower inverse of zero".to_string()));
    }
    let [x2r, x2i] = cm31_mul([a0, a1], [a0, a1]);
    let [y2r, y2i] = cm31_mul([a2, a3], [a2, a3]);
    let denom = [sub(x2r, sub(add(y2r, y2r), y2i)), sub(x2i, add(add(y2i, y2i), y2r))];
    let denom_inv = cm31_inv(denom);
    let [r0, r1] = cm31_mul([a0, a1], denom_inv);
    let [r2, r3] = cm31_mul([sub(0, a2), sub(0, a3)], denom_inv);
    Ok(encode([r0, r1, r2, r3], len))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn enc(limbs: &[u32]) -> Vec<u8> {
        limbs.iter().flat_map(|l| l.to_le_bytes()).collect()
    }

    #[test]
    fn tower_arithmetic() {
        assert_eq!(qm31_mul(&enc(&[0, 0, 1, 0]), &enc(&[0, 0, 1, 0])).unwrap(), enc(&[2, 1, 0, 0]));
        assert_eq!(qm31_mul(&enc(&[0, 1]), &enc(&[0, 1])).unwrap(), enc(&[P - 1, 0]));
        assert_eq!(qm31_add(&enc(&[P - 1]), &enc(&[2])).unwrap(), enc(&[1]));
        assert_eq!(qm31_sub(&enc(&[1]), &enc(&[2])).unwrap(), enc(&[P - 1]));
        assert_eq!(qm31_mul(&enc(&[3]), &enc(&[1, 2, 3, 4])).unwrap(), enc(&[3, 6, 9, 12]));
        let x = enc(&[1, 2, 3, 4]);
        let mut acc = enc(&[1, 0, 0, 0]);
        let mut e: u128 = (P as u128).pow(4) - 1;
        let mut base = x.clone();
        while e > 0 {
            if e & 1 == 1 {
                acc = qm31_mul(&acc, &base).unwrap();
            }
            base = qm31_mul(&base, &base).unwrap();
            e >>= 1;
        }
        assert_eq!(acc, enc(&[1, 0, 0, 0]));
    }

    #[test]
    fn tower_is_a_field() {
        assert_eq!(pow(P - 1, (P - 1) / 2), P - 1);
        assert_eq!(pow(5, (P - 1) / 2), P - 1);
    }

    #[test]
    fn inverse_round_trips_at_every_width() {
        for x in [enc(&[1]), enc(&[2]), enc(&[P - 1]), enc(&[0, 1]), enc(&[3, P - 7]), enc(&[0, 0, 1, 0]), enc(&[5, 6, 7, 8])] {
            let inv = qm31_inv(&x).unwrap();
            assert_eq!(inv.len(), x.len());
            let mut one = enc(&[1, 0, 0, 0]);
            one.truncate(x.len());
            assert_eq!(qm31_mul(&x, &inv).unwrap(), one, "x * x^-1 for {x:?}");
        }
        assert!(qm31_inv(&enc(&[0, 0, 0, 0])).is_err());
        assert!(qm31_inv(&enc(&[0])).is_err());
    }

    #[test]
    fn matches_stwo_field_arithmetic() {
        let vectors: serde_json::Value = serde_json::from_str(include_str!("../test-data/stwo/qm31_vectors.json")).unwrap();
        let bytes = |v: &serde_json::Value| crate::hex::decode(v.as_str().unwrap()).unwrap();
        for v in vectors.as_array().unwrap() {
            let (a, b) = (bytes(&v["a"]), bytes(&v["b"]));
            assert_eq!(qm31_add(&a, &b).unwrap(), bytes(&v["add"]), "add {v}");
            assert_eq!(qm31_sub(&a, &b).unwrap(), bytes(&v["sub"]), "sub {v}");
            assert_eq!(qm31_mul(&a, &b).unwrap(), bytes(&v["mul"]), "mul {v}");
            match v["inv"].is_null() {
                true => assert!(qm31_inv(&a).is_err(), "inverse of zero {v}"),
                false => assert_eq!(qm31_inv(&a).unwrap(), bytes(&v["inv"]), "inv {v}"),
            }
        }
        assert_eq!(vectors.as_array().unwrap().len(), 480);
    }

    #[test]
    fn rejects_bad_operands() {
        assert!(qm31_add(&enc(&[P]), &enc(&[1])).is_err());
        assert!(qm31_add(&[0u8; 12], &enc(&[1])).is_err());
        assert!(qm31_mul(&[], &enc(&[1])).is_err());
    }
}
