use crate::TxScriptError;
use num_bigint::BigUint;

const DEFINE_UNITS_PER_BYTE: u64 = 20;

#[derive(Clone, Copy)]
pub enum FieldOp {
    Add,
    Sub,
    Mul,
    Inv,
}

pub struct Field(Inner);

enum Inner {
    Small(Tower<u64>),
    Big(Tower<BigUint>),
}

fn fail<T>(reason: &str) -> Result<T, TxScriptError> {
    Err(TxScriptError::InvalidState(reason.to_string()))
}

impl Field {
    pub fn define(p: &[u8], levels: &[u8]) -> Result<Self, TxScriptError> {
        let p = BigUint::from_bytes_le(p);
        if p < BigUint::from(2u8) {
            return fail("field modulus must be at least 2");
        }
        Ok(Self(match u64::try_from(&p) {
            Ok(p) => Inner::Small(Tower::new(p, levels)?),
            Err(_) => Inner::Big(Tower::new(p, levels)?),
        }))
    }

    pub fn define_units(p: &[u8], levels: usize) -> u64 {
        let per_byte = match p.split_first() {
            Some((&2, rest)) if rest.iter().all(|b| *b == 0) => 8,
            _ => 1,
        };
        DEFINE_UNITS_PER_BYTE.saturating_mul((p.len() as u64).saturating_add((levels as u64).saturating_mul(per_byte)))
    }

    pub fn units(&self, op: FieldOp, width: usize) -> Result<u64, TxScriptError> {
        match &self.0 {
            Inner::Small(t) => t.units(op, width),
            Inner::Big(t) => t.units(op, width),
        }
    }

    pub fn apply(&self, op: FieldOp, a: &[u8], b: &[u8]) -> Result<Vec<u8>, TxScriptError> {
        match &self.0 {
            Inner::Small(t) => t.apply(op, a, b),
            Inner::Big(t) => t.apply(op, a, b),
        }
    }
}

trait Base {
    type E: Clone + PartialEq;
    fn width(&self) -> usize;
    fn packed(&self) -> bool {
        false
    }
    fn prices(&self) -> (u64, u64, u64);
    fn decode(&self, bytes: &[u8]) -> Option<Self::E>;
    fn encode(&self, e: &Self::E, out: &mut Vec<u8>);
    fn zero(&self) -> Self::E;
    fn one(&self) -> Self::E;
    fn add(&self, a: &Self::E, b: &Self::E) -> Self::E;
    fn sub(&self, a: &Self::E, b: &Self::E) -> Self::E;
    fn mul(&self, a: &Self::E, b: &Self::E) -> Self::E;
    fn inv(&self, a: &Self::E) -> Option<Self::E>;
}

impl Base for u64 {
    type E = u64;
    fn width(&self) -> usize {
        ((64 - (self - 1).leading_zeros()) as usize).div_ceil(8).max(1)
    }
    fn packed(&self) -> bool {
        *self == 2
    }
    fn prices(&self) -> (u64, u64, u64) {
        match *self <= 1 << 32 {
            true => (150, 80, 4500),
            false => (150, 140, 8000),
        }
    }
    fn decode(&self, bytes: &[u8]) -> Option<u64> {
        let mut buf = [0u8; 8];
        buf[..bytes.len()].copy_from_slice(bytes);
        let v = u64::from_le_bytes(buf);
        (v < *self).then_some(v)
    }
    fn encode(&self, e: &u64, out: &mut Vec<u8>) {
        out.extend_from_slice(&e.to_le_bytes()[..self.width()]);
    }
    fn zero(&self) -> u64 {
        0
    }
    fn one(&self) -> u64 {
        1
    }
    fn add(&self, a: &u64, b: &u64) -> u64 {
        let (s, carry) = a.overflowing_add(*b);
        if carry || s >= *self { s.wrapping_sub(*self) } else { s }
    }
    fn sub(&self, a: &u64, b: &u64) -> u64 {
        if a >= b { a - b } else { a + (self - b) }
    }
    fn mul(&self, a: &u64, b: &u64) -> u64 {
        match *self <= 1 << 32 {
            true => a * b % self,
            false => ((*a as u128 * *b as u128) % *self as u128) as u64,
        }
    }
    fn inv(&self, a: &u64) -> Option<u64> {
        let (mut r0, mut r1, mut t0, mut t1) = (*self as i128, *a as i128, 0i128, 1i128);
        while r1 != 0 {
            let q = r0 / r1;
            (r0, r1, t0, t1) = (r1, r0 - q * r1, t1, t0 - q * t1);
        }
        (r0 == 1).then(|| t0.rem_euclid(*self as i128) as u64)
    }
}

impl Base for BigUint {
    type E = BigUint;
    fn width(&self) -> usize {
        ((self - 1u8).bits() as usize).div_ceil(8).max(1)
    }
    fn prices(&self) -> (u64, u64, u64) {
        let l = self.bits().div_ceil(64) + 1;
        (650 * l - 500, 160 * l * l, 8000 * l * l * l)
    }
    fn decode(&self, bytes: &[u8]) -> Option<BigUint> {
        let v = BigUint::from_bytes_le(bytes);
        (v < *self).then_some(v)
    }
    fn encode(&self, e: &BigUint, out: &mut Vec<u8>) {
        let mut bytes = e.to_bytes_le();
        bytes.resize(self.width(), 0);
        out.extend(bytes);
    }
    fn zero(&self) -> BigUint {
        BigUint::ZERO
    }
    fn one(&self) -> BigUint {
        BigUint::from(1u8)
    }
    fn add(&self, a: &BigUint, b: &BigUint) -> BigUint {
        (a + b) % self
    }
    fn sub(&self, a: &BigUint, b: &BigUint) -> BigUint {
        (a + self - b) % self
    }
    fn mul(&self, a: &BigUint, b: &BigUint) -> BigUint {
        a * b % self
    }
    fn inv(&self, a: &BigUint) -> Option<BigUint> {
        a.modinv(self)
    }
}

type Terms<E> = Vec<(usize, Vec<E>)>;

struct Tower<B: Base> {
    base: B,
    levels: Vec<(usize, Terms<B::E>)>,
}

impl<B: Base> Tower<B> {
    fn new(base: B, mut desc: &[u8]) -> Result<Self, TxScriptError> {
        let mut tower = Self { base, levels: vec![] };
        let mut degree = 1usize;
        while let [k, rest @ ..] = desc {
            let next = degree.checked_mul(*k as usize).ok_or(TxScriptError::InvalidState("field degree overflows".to_string()))?;
            let len = tower.bytes(next);
            if *k < 2 || rest.len() < len {
                return fail("malformed field extension level");
            }
            let r = tower.decode(&rest[..len], next)?;
            let terms = r
                .chunks(degree)
                .enumerate()
                .filter(|(_, c)| c.iter().any(|v| *v != tower.base.zero()))
                .map(|(i, c)| (i, c.to_vec()))
                .collect();
            tower.levels.push((*k as usize, terms));
            degree = next;
            desc = &rest[len..];
        }
        Ok(tower)
    }

    fn bytes(&self, degree: usize) -> usize {
        match self.base.packed() {
            true => degree.div_ceil(8),
            false => degree.saturating_mul(self.base.width()),
        }
    }

    fn level(&self, width: usize) -> Result<(usize, usize), TxScriptError> {
        let (mut degree, mut found) = (1usize, None);
        for t in 0..=self.levels.len() {
            if self.bytes(degree) == width {
                found = Some((t, degree));
            }
            degree = degree.saturating_mul(self.levels.get(t).map_or(0, |l| l.0));
        }
        found.map_or_else(|| fail("operand width does not match the defined field"), Ok)
    }

    fn units(&self, op: FieldOp, width: usize) -> Result<u64, TxScriptError> {
        let (t, d) = self.level(width)?;
        let count = self.levels[..t].iter().fold(1u128, |c, (k, terms)| c.saturating_mul((k * k + (k - 1) * terms.len()) as u128));
        let (add, mul, inv) = self.base.prices();
        let (d, add, mul, inv) = (d as u128, add as u128, mul as u128, inv as u128);
        let units = match op {
            FieldOp::Add | FieldOp::Sub => add.saturating_mul(d),
            FieldOp::Mul => mul.saturating_mul(count),
            FieldOp::Inv => mul
                .saturating_mul(d.saturating_mul(count).saturating_add(d.saturating_mul(d).saturating_mul(d)))
                .saturating_add(inv.saturating_mul(d)),
        };
        Ok(u64::try_from(units).unwrap_or(u64::MAX))
    }

    fn decode(&self, bytes: &[u8], degree: usize) -> Result<Vec<B::E>, TxScriptError> {
        let coefficients: Option<Vec<B::E>> = match self.base.packed() {
            true => {
                let bit = |i: usize| (bytes[i / 8] >> (i % 8)) & 1 == 1;
                (degree..bytes.len() * 8)
                    .all(|i| !bit(i))
                    .then(|| (0..degree).map(|i| if bit(i) { self.base.one() } else { self.base.zero() }).collect())
            }
            false => bytes.chunks(self.base.width()).map(|c| self.base.decode(c)).collect(),
        };
        coefficients.map_or_else(|| fail("field element is not canonical"), Ok)
    }

    fn encode(&self, e: &[B::E]) -> Vec<u8> {
        let mut bytes = vec![];
        match self.base.packed() {
            true => {
                bytes.resize(e.len().div_ceil(8), 0u8);
                e.iter().enumerate().filter(|(_, v)| **v != self.base.zero()).for_each(|(i, _)| bytes[i / 8] |= 1 << (i % 8));
            }
            false => e.iter().for_each(|v| self.base.encode(v, &mut bytes)),
        }
        bytes
    }

    fn apply(&self, op: FieldOp, a: &[u8], b: &[u8]) -> Result<Vec<u8>, TxScriptError> {
        let (ta, da) = self.level(a.len())?;
        let x = self.decode(a, da)?;
        let out = match op {
            FieldOp::Inv => self.inv(ta, &x).ok_or(TxScriptError::InvalidState("field element has no inverse".to_string()))?,
            _ => {
                let (tb, db) = self.level(b.len())?;
                let (t, n) = (ta.max(tb), da.max(db));
                let (mut x, mut y) = (x, self.decode(b, db)?);
                x.resize(n, self.base.zero());
                y.resize(n, self.base.zero());
                match op {
                    FieldOp::Add => x.iter().zip(&y).map(|(a, b)| self.base.add(a, b)).collect(),
                    FieldOp::Sub => x.iter().zip(&y).map(|(a, b)| self.base.sub(a, b)).collect(),
                    _ => self.mul(t, &x, &y),
                }
            }
        };
        Ok(self.encode(&out))
    }

    fn mul(&self, t: usize, x: &[B::E], y: &[B::E]) -> Vec<B::E> {
        let mut out = vec![self.base.zero(); x.len()];
        self.mul_into(t, x, y, &mut out, &mut vec![self.base.zero(); 4 * x.len()]);
        out
    }

    fn mul_into(&self, t: usize, x: &[B::E], y: &[B::E], out: &mut [B::E], scratch: &mut [B::E]) {
        if t == 0 {
            out[0] = self.base.mul(&x[0], &y[0]);
            return;
        }
        let (k, terms) = &self.levels[t - 1];
        let s = x.len() / k;
        let (r, rest) = scratch.split_at_mut((2 * k - 1) * s);
        let (tmp, rest) = rest.split_at_mut(s);
        r.iter_mut().for_each(|v| *v = self.base.zero());
        for i in 0..*k {
            for j in 0..*k {
                self.mul_into(t - 1, &x[i * s..(i + 1) * s], &y[j * s..(j + 1) * s], tmp, rest);
                r[(i + j) * s..(i + j + 1) * s].iter_mut().zip(tmp.iter()).for_each(|(a, b)| *a = self.base.add(a, b));
            }
        }
        for m in (*k..2 * k - 1).rev() {
            let (low, high) = r.split_at_mut(m * s);
            for (i, c) in terms {
                self.mul_into(t - 1, c, &high[..s], tmp, rest);
                low[(m - k + i) * s..(m - k + i + 1) * s].iter_mut().zip(tmp.iter()).for_each(|(a, b)| *a = self.base.add(a, b));
            }
        }
        out.clone_from_slice(&r[..k * s]);
    }

    fn inv(&self, t: usize, x: &[B::E]) -> Option<Vec<B::E>> {
        let d = x.len();
        let unit = |j: usize| (0..d).map(|i| if i == j { self.base.one() } else { self.base.zero() }).collect::<Vec<_>>();
        let columns: Vec<Vec<B::E>> = (0..d).map(|j| self.mul(t, x, &unit(j))).collect();
        let mut rows: Vec<Vec<B::E>> =
            (0..d).map(|i| columns.iter().map(|c| c[i].clone()).chain([unit(0)[i].clone()]).collect()).collect();
        for col in 0..d {
            let pivot = (col..d).find(|&r| rows[r][col] != self.base.zero())?;
            rows.swap(col, pivot);
            let inv = self.base.inv(&rows[col][col])?;
            rows[col] = rows[col].iter().map(|v| self.base.mul(v, &inv)).collect();
            for r in 0..d {
                if r != col && rows[r][col] != self.base.zero() {
                    let f = rows[r][col].clone();
                    rows[r] = rows[r].iter().zip(&rows[col]).map(|(a, b)| self.base.sub(a, &self.base.mul(&f, b))).collect();
                }
            }
        }
        Some(rows.into_iter().map(|row| row[d].clone()).collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rand::{Rng, SeedableRng, rngs::StdRng};

    const P: u32 = (1 << 31) - 1;

    fn m31_levels() -> Vec<u8> {
        [&[2u8][..], &enc(&[P - 1, 0]), &[2], &enc(&[2, 1, 0, 0])].concat()
    }

    fn m31_tower() -> Field {
        Field::define(&P.to_le_bytes(), &m31_levels()).unwrap()
    }

    fn enc(limbs: &[u32]) -> Vec<u8> {
        limbs.iter().flat_map(|l| l.to_le_bytes()).collect()
    }

    #[test]
    fn matches_stwo_field_arithmetic() {
        let f = m31_tower();
        let vectors: serde_json::Value = serde_json::from_str(include_str!("../test-data/stwo/qm31_vectors.json")).unwrap();
        let bytes = |v: &serde_json::Value| crate::hex::decode(v.as_str().unwrap()).unwrap();
        for v in vectors.as_array().unwrap() {
            let (a, b) = (bytes(&v["a"]), bytes(&v["b"]));
            assert_eq!(f.apply(FieldOp::Add, &a, &b).unwrap(), bytes(&v["add"]), "add {v}");
            assert_eq!(f.apply(FieldOp::Sub, &a, &b).unwrap(), bytes(&v["sub"]), "sub {v}");
            assert_eq!(f.apply(FieldOp::Mul, &a, &b).unwrap(), bytes(&v["mul"]), "mul {v}");
            match v["inv"].is_null() {
                true => assert!(f.apply(FieldOp::Inv, &a, &[]).is_err(), "inverse of zero {v}"),
                false => assert_eq!(f.apply(FieldOp::Inv, &a, &[]).unwrap(), bytes(&v["inv"]), "inv {v}"),
            }
        }
        assert_eq!(vectors.as_array().unwrap().len(), 480);
    }

    #[test]
    fn widths_follow_the_tower() {
        let f = m31_tower();
        assert_eq!(f.apply(FieldOp::Mul, &enc(&[0, 1]), &enc(&[0, 1])).unwrap(), enc(&[P - 1, 0]));
        assert_eq!(f.apply(FieldOp::Mul, &enc(&[3]), &enc(&[1, 2, 3, 4])).unwrap(), enc(&[3, 6, 9, 12]));
        for x in [enc(&[2]), enc(&[3, P - 7]), enc(&[5, 6, 7, 8])] {
            let inv = f.apply(FieldOp::Inv, &x, &[]).unwrap();
            let one = [enc(&[1]), vec![0; x.len() - 4]].concat();
            assert_eq!(f.apply(FieldOp::Mul, &x, &inv).unwrap(), one);
        }
        assert!(f.apply(FieldOp::Add, &enc(&[P]), &enc(&[1])).is_err());
        assert!(f.apply(FieldOp::Add, &[0u8; 12], &enc(&[1])).is_err());
        assert!(f.apply(FieldOp::Inv, &enc(&[0, 0]), &[]).is_err());
        assert!(Field::define(&[1], &[]).is_err());
        assert!(Field::define(&P.to_le_bytes(), &[2, 1, 2]).is_err());
    }

    fn width_of(p: &BigUint) -> usize {
        ((p - 1u8).bits() as usize).div_ceil(8).max(1)
    }

    fn limb(v: &BigUint, w: usize) -> Vec<u8> {
        let mut b = v.to_bytes_le();
        b.resize(w, 0);
        b
    }

    fn encode(p: &BigUint, coefficients: &[BigUint]) -> Vec<u8> {
        if p == &BigUint::from(2u8) {
            let mut b = vec![0u8; coefficients.len().div_ceil(8)];
            for (i, c) in coefficients.iter().enumerate() {
                b[i / 8] |= u8::from(c.bit(0)) << (i % 8);
            }
            return b;
        }
        coefficients.iter().flat_map(|c| limb(c, width_of(p))).collect()
    }

    fn random_coefficients(rng: &mut StdRng, p: &BigUint, d: usize) -> Vec<BigUint> {
        (0..d).map(|_| BigUint::from_bytes_le(&(0..width_of(p) + 8).map(|_| rng.r#gen::<u8>()).collect::<Vec<_>>()) % p).collect()
    }

    fn random_element(rng: &mut StdRng, p: &BigUint, d: usize) -> Vec<u8> {
        encode(p, &random_coefficients(rng, p, d))
    }

    #[test]
    fn random_towers_obey_ring_laws() {
        let two = BigUint::from(2u8);
        let moduli: Vec<BigUint> =
            [2u64, 3, 4, 15, 251, 256, 65537, (1 << 31) - 1, 15 * (1 << 27) + 1, 1 << 32, 0xffff_ffff_0000_0001, u64::MAX - 58]
                .into_iter()
                .map(BigUint::from)
                .chain([
                    two.pow(64),
                    two.pow(64) + 1u8,
                    two.pow(127) - 1u8,
                    two.pow(255) - 19u8,
                    two.pow(100) + 277u32,
                    two.pow(80) * 3u8,
                ])
                .collect();
        let mut rng = StdRng::seed_from_u64(42);
        for p in &moduli {
            for _ in 0..12 {
                let mut levels = vec![];
                let mut degrees = vec![1usize];
                while rng.gen_bool(0.6) {
                    let (s, k) = (*degrees.last().unwrap(), rng.gen_range(2..=3usize));
                    if s * k > 12 {
                        break;
                    }
                    let mut r = random_coefficients(&mut rng, p, s * k);
                    if rng.gen_bool(0.5) {
                        r[s..].iter_mut().for_each(|c| *c = BigUint::ZERO);
                    }
                    levels.push(k as u8);
                    levels.extend(encode(p, &r));
                    degrees.push(s * k);
                }
                let f = Field::define(&p.to_bytes_le(), &levels).unwrap();
                let op = |op: FieldOp, a: &[u8], b: &[u8]| f.apply(op, a, b).unwrap();
                for &d in &degrees {
                    let (a, b, c) = (random_element(&mut rng, p, d), random_element(&mut rng, p, d), random_element(&mut rng, p, d));
                    let lift = |c0: BigUint| encode(p, &[vec![c0], vec![BigUint::ZERO; d - 1]].concat());
                    let one = lift(BigUint::from(1u8));
                    let (add, sub, mul) = (FieldOp::Add, FieldOp::Sub, FieldOp::Mul);
                    assert_eq!(op(add, &a, &b), op(add, &b, &a), "p {p} levels {levels:?}");
                    assert_eq!(op(mul, &a, &b), op(mul, &b, &a), "p {p} levels {levels:?}");
                    assert_eq!(op(add, &op(add, &a, &b), &c), op(add, &a, &op(add, &b, &c)), "p {p} levels {levels:?}");
                    assert_eq!(op(mul, &op(mul, &a, &b), &c), op(mul, &a, &op(mul, &b, &c)), "p {p} levels {levels:?}");
                    assert_eq!(op(mul, &a, &op(add, &b, &c)), op(add, &op(mul, &a, &b), &op(mul, &a, &c)), "p {p} levels {levels:?}");
                    assert_eq!(op(add, &op(sub, &a, &b), &b), a, "p {p} levels {levels:?}");
                    assert_eq!(op(mul, &a, &one), a, "p {p} levels {levels:?}");
                    assert_eq!(op(mul, &a, &b), op(mul, &a, &b), "p {p} levels {levels:?}");
                    if let Ok(inv) = f.apply(FieldOp::Inv, &a, &[]) {
                        assert_eq!(op(mul, &a, &inv), one, "p {p} levels {levels:?}");
                    }
                    let s = random_coefficients(&mut rng, p, 1).remove(0);
                    let (s, padded) = (encode(p, std::slice::from_ref(&s)), lift(s));
                    assert_eq!(op(mul, &s, &a), op(mul, &padded, &a), "p {p} levels {levels:?}");
                    assert_eq!(op(sub, &a, &s), op(sub, &a, &padded), "p {p} levels {levels:?}");
                }
            }
        }
    }

    #[test]
    fn matches_arkworks_bn254_towers() {
        use ark_bn254::{Fq, Fq2, Fq2Config, Fq6, Fq6Config, Fq12, Fq12Config};
        use ark_ff::{BigInteger, Field as _, Fp2Config, Fp6Config, Fp12Config, PrimeField, UniformRand, Zero};
        let fq = |x: &Fq| {
            let mut b = x.into_bigint().to_bytes_le();
            b.resize(32, 0);
            b
        };
        let fq2 = |x: &Fq2| [fq(&x.c0), fq(&x.c1)].concat();
        let fq6 = |x: &Fq6| [fq2(&x.c0), fq2(&x.c1), fq2(&x.c2)].concat();
        let fq12 = |x: &Fq12| [fq6(&x.c0), fq6(&x.c1)].concat();
        let levels = [
            vec![2],
            fq(&Fq2Config::NONRESIDUE),
            vec![0; 32],
            vec![3],
            fq2(&Fq6Config::NONRESIDUE),
            vec![0; 128],
            vec![2],
            fq6(&Fq12Config::NONRESIDUE),
            vec![0; 192],
        ]
        .concat();
        let f = Field::define(&Fq::MODULUS.to_bytes_le(), &levels).unwrap();
        let mut rng = StdRng::seed_from_u64(7);
        for _ in 0..20 {
            let (a, b, s) = (Fq12::rand(&mut rng), Fq12::rand(&mut rng), Fq::rand(&mut rng));
            assert_eq!(f.apply(FieldOp::Add, &fq12(&a), &fq12(&b)).unwrap(), fq12(&(a + b)));
            assert_eq!(f.apply(FieldOp::Sub, &fq12(&a), &fq12(&b)).unwrap(), fq12(&(a - b)));
            assert_eq!(f.apply(FieldOp::Mul, &fq12(&a), &fq12(&b)).unwrap(), fq12(&(a * b)));
            assert_eq!(f.apply(FieldOp::Inv, &fq12(&a), &[]).unwrap(), fq12(&a.inverse().unwrap()));
            assert_eq!(f.apply(FieldOp::Mul, &fq6(&a.c0), &fq6(&b.c1)).unwrap(), fq6(&(a.c0 * b.c1)));
            assert_eq!(f.apply(FieldOp::Inv, &fq6(&a.c1), &[]).unwrap(), fq6(&a.c1.inverse().unwrap()));
            assert_eq!(f.apply(FieldOp::Mul, &fq2(&a.c0.c2), &fq2(&b.c1.c1)).unwrap(), fq2(&(a.c0.c2 * b.c1.c1)));
            assert_eq!(f.apply(FieldOp::Inv, &fq2(&a.c1.c0), &[]).unwrap(), fq2(&a.c1.c0.inverse().unwrap()));
            assert_eq!(f.apply(FieldOp::Inv, &fq(&s), &[]).unwrap(), fq(&s.inverse().unwrap()));
            let lifted = Fq12::new(Fq6::new(Fq2::new(s, Fq::zero()), Fq2::zero(), Fq2::zero()), Fq6::zero());
            assert_eq!(f.apply(FieldOp::Mul, &fq(&s), &fq12(&a)).unwrap(), fq12(&(lifted * a)));
        }
        assert!(f.apply(FieldOp::Inv, &fq12(&Fq12::zero()), &[]).is_err());
    }

    #[test]
    fn matches_risc0_baby_bear_extension() {
        use risc0_core::field::{
            Elem as _,
            baby_bear::{Elem, ExtElem, P as BP},
        };
        let enc = |x: &ExtElem| x.elems().iter().flat_map(|e| e.as_u32().to_le_bytes()).collect::<Vec<u8>>();
        let f = Field::define(&BP.to_le_bytes(), &[vec![4u8], (BP - 11).to_le_bytes().to_vec(), vec![0; 12]].concat()).unwrap();
        let mut rng = StdRng::seed_from_u64(9);
        let mut random = || {
            ExtElem::new(
                Elem::new(rng.gen_range(0..BP)),
                Elem::new(rng.gen_range(0..BP)),
                Elem::new(rng.gen_range(0..BP)),
                Elem::new(rng.gen_range(0..BP)),
            )
        };
        for _ in 0..200 {
            let (a, b) = (random(), random());
            assert_eq!(f.apply(FieldOp::Add, &enc(&a), &enc(&b)).unwrap(), enc(&(a + b)));
            assert_eq!(f.apply(FieldOp::Sub, &enc(&a), &enc(&b)).unwrap(), enc(&(a - b)));
            assert_eq!(f.apply(FieldOp::Mul, &enc(&a), &enc(&b)).unwrap(), enc(&(a * b)));
            assert_eq!(f.apply(FieldOp::Inv, &enc(&a), &[]).unwrap(), enc(&a.inv()));
        }
    }

    #[test]
    fn big_moduli_agree_with_small_ones() {
        let desc = m31_levels();
        let small = Tower::new(P as u64, &desc).unwrap();
        let big = Tower::new(BigUint::from(P), &desc).unwrap();
        let mut seed = 7u64;
        let mut next = || {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            enc(&[(seed >> 33) as u32 % P, (seed >> 2) as u32 % P, (seed >> 17) as u32 % P, (seed >> 40) as u32 % P])
        };
        for _ in 0..200 {
            let (a, b) = (next(), next());
            for op in [FieldOp::Add, FieldOp::Sub, FieldOp::Mul, FieldOp::Inv] {
                assert_eq!(small.apply(op, &a, &b).unwrap(), big.apply(op, &a, &b).unwrap());
            }
        }
        let p = (BigUint::from(1u8) << 255u32) - 19u8;
        let f = Field::define(&p.to_bytes_le(), &[&[2u8][..], &[2u8; 1], &[0; 63]].concat()).unwrap();
        let x = [vec![9u8; 31], vec![0], vec![5u8; 31], vec![0]].concat();
        let inv = f.apply(FieldOp::Inv, &x, &[]).unwrap();
        assert_eq!(f.apply(FieldOp::Mul, &x, &inv).unwrap(), [vec![1u8], vec![0; 63]].concat());
    }

    #[test]
    fn goldilocks_extension_matches_winterfell_formula() {
        const G: u64 = 0xffff_ffff_0000_0001;
        let f = Field::define(&G.to_le_bytes(), &[&[2u8][..], &(G - 2).to_le_bytes(), &1u64.to_le_bytes()].concat()).unwrap();
        let mul = |a: u64, b: u64| (a as u128 * b as u128 % G as u128) as u64;
        let add = |a: u64, b: u64| ((a as u128 + b as u128) % G as u128) as u64;
        let enc = |a: [u64; 2]| [a[0].to_le_bytes(), a[1].to_le_bytes()].concat();
        let mut rng = StdRng::seed_from_u64(5);
        for _ in 0..200 {
            let (a, b) = ([rng.gen_range(0..G), rng.gen_range(0..G)], [rng.gen_range(0..G), rng.gen_range(0..G)]);
            let high = mul(a[1], b[1]);
            let expected = [add(mul(a[0], b[0]), G - mul(2, high)), add(add(mul(a[0], b[1]), mul(a[1], b[0])), high)];
            assert_eq!(f.apply(FieldOp::Mul, &enc(a), &enc(b)).unwrap(), enc(expected));
            let inv = f.apply(FieldOp::Inv, &enc(a), &[]).unwrap();
            assert_eq!(f.apply(FieldOp::Mul, &enc(a), &inv).unwrap(), enc([1, 0]));
        }
    }

    fn binius_mul(a: u128, b: u128, level: u32) -> u128 {
        if level == 0 {
            return a & b;
        }
        let half = 1 << (level - 1);
        let mask = (1u128 << half) - 1;
        let (a0, a1, b0, b1) = (a & mask, a >> half, b & mask, b >> half);
        let high = binius_mul(a1, b1, level - 1);
        let low = binius_mul(a0, b0, level - 1) ^ high;
        let mid = binius_mul(a0, b1, level - 1) ^ binius_mul(a1, b0, level - 1) ^ binius_mul(high, 1 << (half / 2), level - 1);
        low | (mid << half)
    }

    #[test]
    fn binary_fields_match_direct_formulas() {
        let aes = Field::define(&[2], &[8, 0x1b]).unwrap();
        let aes_mul = |mut a: u8, mut b: u8| {
            let mut r = 0;
            while b != 0 {
                if b & 1 == 1 {
                    r ^= a;
                }
                a = (a << 1) ^ if a & 0x80 == 0 { 0 } else { 0x1b };
                b >>= 1;
            }
            r
        };
        for a in 0..=255u8 {
            for b in 0..=255u8 {
                assert_eq!(aes.apply(FieldOp::Mul, &[a], &[b]).unwrap(), [aes_mul(a, b)]);
            }
            assert_eq!(aes.apply(FieldOp::Sub, &[a], &[0x5c]).unwrap(), [a ^ 0x5c]);
            if a != 0 {
                assert_eq!(aes_mul(a, aes.apply(FieldOp::Inv, &[a], &[]).unwrap()[0]), 1);
            }
        }
        assert_eq!(aes.apply(FieldOp::Mul, &[0x57], &[0x83]).unwrap(), [0xc1]);
        assert_eq!(aes.apply(FieldOp::Inv, &[0x53], &[]).unwrap(), [0xca]);
        assert!(aes.apply(FieldOp::Inv, &[0], &[]).is_err());
        assert!(Field::define(&[2], &[4, 0x13]).is_err());
        assert!(Field::define(&[2], &[4, 0x03]).unwrap().apply(FieldOp::Add, &[0x10], &[1]).is_err());

        let gf128 = Field::define(&[2], &[&[128u8, 0x87][..], &[0; 15]].concat()).unwrap();
        let gf128_mul = |mut a: u128, b: u128| {
            let mut r = 0;
            for i in 0..128 {
                if (b >> i) & 1 == 1 {
                    r ^= a;
                }
                a = (a << 1) ^ if a >> 127 == 0 { 0 } else { 0x87 };
            }
            r
        };
        let mut rng = StdRng::seed_from_u64(11);
        for _ in 0..20 {
            let (a, b) = (rng.r#gen::<u128>(), rng.r#gen::<u128>());
            assert_eq!(gf128.apply(FieldOp::Mul, &a.to_le_bytes(), &b.to_le_bytes()).unwrap(), gf128_mul(a, b).to_le_bytes());
        }
        let a = rng.r#gen::<u128>();
        let inv = gf128.apply(FieldOp::Inv, &a.to_le_bytes(), &[]).unwrap();
        assert_eq!(gf128_mul(a, u128::from_le_bytes(inv.try_into().unwrap())), 1);

        let mut levels = vec![];
        for i in 0..7 {
            let half = 1usize << i;
            levels.push(2);
            levels.extend(&(1u128 | (1 << (half + half / 2))).to_le_bytes()[..(2 * half).div_ceil(8)]);
        }
        let binius = Field::define(&[2], &levels).unwrap();
        for _ in 0..5 {
            let (a, b, s) = (rng.r#gen::<u128>(), rng.r#gen::<u128>(), rng.r#gen::<u8>());
            assert_eq!(binius.apply(FieldOp::Mul, &a.to_le_bytes(), &b.to_le_bytes()).unwrap(), binius_mul(a, b, 7).to_le_bytes());
            assert_eq!(binius.apply(FieldOp::Mul, &[s], &b.to_le_bytes()).unwrap(), binius_mul(s as u128, b, 7).to_le_bytes());
        }
        for a in 1..=255u8 {
            let inv = binius.apply(FieldOp::Inv, &[a], &[]).unwrap();
            assert_eq!(binius_mul(a as u128, inv[0] as u128, 3), 1);
        }
    }
}
