//! Arithmetic over towers of polynomial quotient rings.

#![no_std]
#![forbid(unsafe_code)]

extern crate alloc;

use alloc::{vec, vec::Vec};

// Reference tags:
// [HAC n]: "Handbook of Applied Cryptography", item or section n. https://cacr.uwaterloo.ca/hac/
// [SEC1 §n]: "SEC 1: Elliptic Curve Cryptography", version 2.0, section n. https://www.secg.org/sec1-v2.pdf
// [FIPS197 n]: NIST FIPS 197 (2023 update), section or equation n. https://doi.org/10.6028/NIST.FIPS.197-upd1
// Code references are formatted as `owner/repo@commit path:lines`.

#[derive(Clone, Copy)]
pub enum FieldOp {
    Add,
    Sub,
    Mul,
}

/// Coefficient operations over a commutative base ring.
pub trait Base {
    type E: Clone + PartialEq;

    /// Returns the fixed, nonzero byte width of an encoded coefficient.
    fn width(&self) -> usize;

    /// Decodes a coefficient, rejecting noncanonical encodings.
    fn decode(&self, bytes: &[u8]) -> Option<Self::E>;

    /// Appends the canonical encoding of a coefficient.
    fn encode(&self, e: &Self::E, out: &mut Vec<u8>);
    fn zero(&self) -> Self::E;
    fn add(&self, a: &Self::E, b: &Self::E) -> Self::E;
    fn sub(&self, a: &Self::E, b: &Self::E) -> Self::E;
    fn mul(&self, a: &Self::E, b: &Self::E) -> Self::E;
}

/// Errors in a tower descriptor or encoded operands.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TowerError {
    DegreeOverflow,
    MalformedExtension,
    NonCanonicalElement,
    InvalidOperandWidth,
}

// [HAC 2.196] Level t of the tower is F[x]/(f(x)). F is level t-1 and f(x) = x^k - r(x).
// [HAC 2.198] If F is a field and f(x) is irreducible, the level is a field.
// `levels[t - 1]` contains k and `terms`. `terms` contains each non-zero coefficient r_i of r(x) with its index i.
// [HAC §2.6.3] An element is k coefficients from level t-1. The coefficient of the lowest power is first.
// Example: p = 2^31 - 1 with r(x) = -1 and then r(x) = 2 + i gives CM31 and QM31. See
// starkware-libs/stwo@ba9e179f6ed3 crates/stwo/src/core/fields/cm31.rs:13-17 and crates/stwo/src/core/fields/qm31.rs:14-20.
type Terms<E> = Vec<(usize, Vec<E>)>;

/// A tower of polynomial quotient rings over a base ring.
pub struct Tower<B, E> {
    base: B,
    levels: Vec<(usize, Terms<E>)>,
}

impl<B: Base<E = E>, E: Clone + PartialEq> Tower<B, E> {
    /// Defines a tower from a descriptor. Each level starts with a one-byte degree followed by
    /// the coefficients of its reduction polynomial, in increasing order of power.
    pub fn new(base: B, mut desc: &[u8]) -> Result<Self, TowerError> {
        let mut tower = Self { base, levels: vec![] };
        let mut degree = 1usize;
        // Each level has 1 byte k and then the k coefficients of r(x).
        // The coefficient r_0 is first. Each coefficient is an element of the previous level.
        // [SEC1 §2.1.2] and [FIPS197 (4.3)] also identify a field by its reduction polynomial.
        while let [k, rest @ ..] = desc {
            // [HAC 2.207] The degree of the new level over Z_p is `degree` * k.
            // r(x) has the same byte length as an element of the new level.
            let next = degree.checked_mul(*k as usize).ok_or(TowerError::DegreeOverflow)?;
            let len = tower.bytes(next);
            // [HAC §2.6.3] The degree k must be 2 or more. If k = 1, the new level is equal to the previous level.
            if *k < 2 || rest.len() < len {
                return Err(TowerError::MalformedExtension);
            }
            // Decode r(x) as an element of the new level. Thus, `decode` rejects a coefficient that is not canonical.
            let r = tower.decode(&rest[..len])?;
            // Divide r(x) into k coefficients. Keep each non-zero coefficient with its index i.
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

    // This function gives the byte length of an element that has `degree` coefficients in Z_p.
    // Each coefficient is one base element of `width` bytes.
    fn bytes(&self, degree: usize) -> usize {
        degree.saturating_mul(self.base.width())
    }

    // This function finds the level of an operand from its byte length. If more than one level has this length, it
    // gives the highest level.
    fn level(&self, width: usize) -> Result<(usize, usize), TowerError> {
        let (mut degree, mut found) = (1usize, None);
        for t in 0..=self.levels.len() {
            if self.bytes(degree) == width {
                found = Some((t, degree));
            }
            degree = degree.saturating_mul(self.levels.get(t).map_or(0, |l| l.0));
        }
        found.ok_or(TowerError::InvalidOperandWidth)
    }

    /// Returns the base coefficient count and the scheduled base multiplication count for this operand width.
    /// The multiplication count is for a product at the given level, before the mixed scalar shortcut.
    pub fn operation_counts(&self, op: FieldOp, width: usize) -> Result<(usize, u128), TowerError> {
        let (t, degree) = self.level(width)?;
        // Each level multiplies the count by k^2 + (k - 1) * n, where n is the number of terms in r(x).
        let count = match op {
            FieldOp::Add | FieldOp::Sub => 0,
            FieldOp::Mul => {
                self.levels[..t].iter().fold(1u128, |c, (k, terms)| c.saturating_mul((k * k + (k - 1) * terms.len()) as u128))
            }
        };
        Ok((degree, count))
    }

    // [HAC §2.6.3] Each coefficient is one base element. The `decode` function of the base rejects a coefficient
    // that is not canonical. The coefficient of the lowest power is first. Stwo uses the same order:
    // starkware-libs/stwo@ba9e179f6ed3 crates/stwo/src/core/fields/qm31.rs:42-44.
    fn decode(&self, bytes: &[u8]) -> Result<Vec<E>, TowerError> {
        let coefficients: Option<Vec<E>> = bytes.chunks(self.base.width()).map(|c| self.base.decode(c)).collect();
        coefficients.ok_or(TowerError::NonCanonicalElement)
    }

    // Write each coefficient as one base element. The coefficient of the lowest power is first.
    fn encode(&self, e: &[E]) -> Vec<u8> {
        let mut bytes = vec![];
        e.iter().for_each(|v| self.base.encode(v, &mut bytes));
        bytes
    }

    /// Applies an operation to encoded operands. The result has the higher of the two operand levels.
    pub fn apply(&self, op: FieldOp, a: &[u8], b: &[u8]) -> Result<Vec<u8>, TowerError> {
        // Find the level and the degree of each operand from its byte length. The result has the higher level.
        let ((ta, da), (tb, db)) = (self.level(a.len())?, self.level(b.len())?);
        let (t, n) = (ta.max(tb), da.max(db));
        let (mut x, mut y) = (self.decode(a)?, self.decode(b)?);
        if matches!(op, FieldOp::Mul) && t != 0 && ta.min(tb) == 0 {
            // A base scalar multiplies each coefficient without polynomial reduction.
            let (scalar, extension) = if ta == 0 { (&x[0], &mut y) } else { (&y[0], &mut x) };
            for coefficient in extension.iter_mut() {
                *coefficient = self.base.mul(coefficient, scalar);
            }
            return Ok(self.encode(extension));
        }
        // [HAC 2.210], [HAC 2.211] The higher level contains the lower level. An element of the lower level is a
        // constant polynomial. Thus, set its other coefficients to 0. Stwo does the same for M31:
        // starkware-libs/stwo@ba9e179f6ed3 crates/stwo/src/core/fields/mod.rs:404-408.
        x.resize(n, self.base.zero());
        y.resize(n, self.base.zero());
        let out = match op {
            // [HAC §2.6.3] Add each pair of coefficients in Z_p.
            // starkware-libs/stwo@ba9e179f6ed3 crates/stwo/src/core/fields/mod.rs:293-299.
            FieldOp::Add => x.iter().zip(&y).map(|(a, b)| self.base.add(a, b)).collect(),
            // Subtract each pair of coefficients in Z_p.
            // starkware-libs/stwo@ba9e179f6ed3 crates/stwo/src/core/fields/mod.rs:309-315.
            FieldOp::Sub => x.iter().zip(&y).map(|(a, b)| self.base.sub(a, b)).collect(),
            FieldOp::Mul => self.mul(t, &x, &y),
        };
        Ok(self.encode(&out))
    }

    fn mul(&self, t: usize, x: &[E], y: &[E]) -> Vec<E> {
        let mut out = vec![self.base.zero(); x.len()];
        // `mul_into` needs temporary memory. Level t uses 2 * x.len() base elements. Each lower level uses a maximum
        // of half the quantity of the next higher level. Thus, the total is less than 4 * x.len().
        self.mul_into(t, x, y, &mut out, &mut vec![self.base.zero(); 4 * x.len()]);
        out
    }

    // This function writes x * y at level t to `out`.
    // [HAC §2.6.3], [HAC 2.196] Step 1: multiply the two polynomials. Step 2: calculate the remainder modulo f(x).
    // [HAC 2.196] is applicable to each field F. Thus, each level uses the same two steps. [FIPS197 §4.2] shows an example.
    // Explicit loops let Anneal capture this same generic kernel for a concrete coefficient type.
    fn mul_into(&self, t: usize, x: &[E], y: &[E], out: &mut [E], scratch: &mut [E]) {
        // [HAC 2.113] Level 0 is Z_p. Do one multiplication modulo p.
        // Stwo, for p = 2^31 - 1: starkware-libs/stwo@ba9e179f6ed3 crates/stwo/src/core/fields/m31.rs:102-108.
        if t == 0 {
            out[0] = self.base.mul(&x[0], &y[0]);
            return;
        }
        // f(x) = x^k - r(x). `terms` contains the non-zero coefficients r_i.
        // x is a_0..a_{k-1} and y is b_0..b_{k-1}. Each coefficient has s base elements.
        let (k, terms) = &self.levels[t - 1];
        let k = *k;
        if t == 1 && k == 2 {
            // Reduce the quadratic term directly using x^2 = r_0 + r_1*x.
            let high = self.base.mul(&x[1], &y[1]);
            out[0] = self.base.mul(&x[0], &y[0]);
            out[1] = self.base.add(&self.base.mul(&x[0], &y[1]), &self.base.mul(&x[1], &y[0]));
            let mut term = 0;
            while term < terms.len() {
                let (i, coefficient) = &terms[term];
                let reduced = self.base.mul(&coefficient[0], &high);
                out[*i] = self.base.add(&out[*i], &reduced);
                term += 1;
            }
            return;
        }
        let s = x.len() / k;
        // `r` gets the product c_0..c_{2k-2}. `tmp` gets one product from level t-1. Set `r` to 0.
        let (r, rest) = scratch.split_at_mut((2 * k - 1) * s);
        let (tmp, rest) = rest.split_at_mut(s);
        let mut index = 0;
        while index < r.len() {
            r[index] = self.base.zero();
            index += 1;
        }
        // Step 1 [HAC 2.188]: c_m is the sum of all a_i * b_j with i + j = m.
        // Stwo, for k = 2: starkware-libs/stwo@ba9e179f6ed3 crates/stwo/src/core/fields/cm31.rs:48-49 and
        // crates/stwo/src/core/fields/qm31.rs:79-80.
        let mut i = 0;
        while i < k {
            let mut j = 0;
            while j < k {
                // tmp = a_i * b_j at level t-1.
                self.mul_into(t - 1, &x[i * s..(i + 1) * s], &y[j * s..(j + 1) * s], tmp, rest);
                // c_{i+j} = c_{i+j} + tmp.
                let mut index = 0;
                while index < s {
                    let dest = (i + j) * s + index;
                    r[dest] = self.base.add(&r[dest], &tmp[index]);
                    index += 1;
                }
                j += 1;
            }
            i += 1;
        }
        // Step 2 [HAC 2.191]: divide by f(x). Start with the highest term. Because x^k = r(x) modulo f(x), replace
        // c_m * x^m with c_m * x^(m-k) * r(x). Thus, add r_i * c_m to c_{m-k+i} for each term r_i.
        // The index m-k+i is less than m. If it is k or more, a subsequent iteration reduces it.
        let mut m = 2 * k - 1;
        while m > k {
            m -= 1;
            // `high[..s]` is c_m. `low` contains the coefficients with a lower index.
            let (low, high) = r.split_at_mut(m * s);
            let mut term = 0;
            while term < terms.len() {
                let (i, c) = &terms[term];
                // tmp = r_i * c_m at level t-1. `c` is r_i.
                self.mul_into(t - 1, c, &high[0..s], tmp, rest);
                // c_{m-k+i} = c_{m-k+i} + tmp.
                // Example for k = 2: the only iteration is m = 2. It adds r_0 * c_2 to c_0, and c_2 = bd.
                // If r_0 = -1 (p - 1 in Z_p), this is the term `- bd` in
                // starkware-libs/stwo@ba9e179f6ed3 crates/stwo/src/core/fields/cm31.rs:48-49.
                // If r_0 = 2 + i, this is the term `+ rbd` in crates/stwo/src/core/fields/qm31.rs:79-80 of the same commit.
                // Line 14 of that file gives r.
                let index = reduction_index(m, k, *i);
                let mut component = 0;
                while component < s {
                    let dest = index * s + component;
                    low[dest] = self.base.add(&low[dest], &tmp[component]);
                    component += 1;
                }
                term += 1;
            }
        }
        // The remainder is c_0..c_{k-1}.
        // Example for k = 3 and r(x) = r_0:
        //   c_0 = a_0*b_0 + r_0*(a_1*b_2 + a_2*b_1)
        //   c_1 = a_0*b_1 + a_1*b_0 + r_0*a_2*b_2
        //   c_2 = a_0*b_2 + a_1*b_1 + a_2*b_0
        // arkworks-rs/algebra@d168323a6c7a ff/src/fields/models/cubic_extension.rs:565-575 calculates the same result.
        assert!(out.len() == k * s);
        let mut index = 0;
        while index < k * s {
            out[index] = r[index].clone();
            index += 1;
        }
    }
}

// For i < k <= m, the reduction target is strictly below m and will be processed later if it is at least k.
#[inline]
fn reduction_index(m: usize, k: usize, i: usize) -> usize {
    m - k + i
}
