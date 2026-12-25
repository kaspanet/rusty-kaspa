//! Arithmetic over towers of polynomial quotient rings.

#![no_std]
#![forbid(unsafe_code)]

extern crate alloc;

use alloc::{vec, vec::Vec};

#[cfg(feature = "residues")]
mod coefficients;
#[cfg(feature = "residues")]
mod residues;
#[cfg(feature = "residues")]
pub use residues::{BACKEND_BYTE_WIDTHS, DefineError, ResidueTower};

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

    /// Returns sum + a * b. Backends can override this to fuse the operations.
    fn add_mul(&self, sum: &Self::E, a: &Self::E, b: &Self::E) -> Self::E {
        self.add(sum, &self.mul(a, b))
    }
}

/// Maximum total degree of a tower over its base ring.
pub const MAX_DEGREE: usize = 256;

/// Errors in a tower descriptor or encoded operands.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TowerError {
    /// The product of the extension degrees exceeds [`MAX_DEGREE`].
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

struct LevelIndex {
    width: usize,
    degree: usize,
    products: u128,
}

/// A tower of polynomial quotient rings over a base ring.
pub struct Tower<B, E> {
    base: B,
    width: usize,
    levels: Vec<(usize, Terms<E>)>,
    index: Vec<LevelIndex>,
    lhs: Vec<E>,
    rhs: Vec<E>,
    result: Vec<E>,
    scratch: Vec<E>,
}

impl<B: Base<E = E>, E: Clone + PartialEq> Tower<B, E> {
    /// Defines a tower from a descriptor. Each level starts with a one-byte degree followed by
    /// the coefficients of its reduction polynomial, in increasing order of power.
    /// The product of the level degrees must be at most [`MAX_DEGREE`].
    pub fn new(base: B, mut desc: &[u8]) -> Result<Self, TowerError> {
        let mut levels = vec![];
        let mut index = vec![];
        let mut lhs = vec![];
        let zero = base.zero();
        let width = base.width();
        let mut degree = 1usize;
        let mut products = 1u128;
        // Each level has 1 byte k and then the k coefficients of r(x).
        // The coefficient r_0 is first. Each coefficient is an element of the previous level.
        // [SEC1 §2.1.2] and [FIPS197 (4.3)] also identify a field by its reduction polynomial.
        while !desc.is_empty() {
            let k = desc[0] as usize;
            let rest = &desc[1..];
            // [HAC 2.207] The degree of the new level over Z_p is `degree` * k.
            // r(x) has the same byte length as an element of the new level.
            let Some(next) = degree.checked_mul(k) else {
                return Err(TowerError::DegreeOverflow);
            };
            if next > MAX_DEGREE {
                return Err(TowerError::DegreeOverflow);
            }
            let len = saturating_width(next, width);
            // [HAC §2.6.3] The degree k must be 2 or more. If k = 1, the new level is equal to the previous level.
            if k < 2 || rest.len() < len {
                return Err(TowerError::MalformedExtension);
            }
            // Decode r(x) and retain each nonzero coefficient with its power.
            let (rule, tail) = rest.split_at(len);
            lhs.resize(next, zero.clone());
            #[allow(clippy::question_mark, reason = "Aeneas fixes the error return of ? to a single Lean universe here")]
            if let Err(error) = Self::decode(&base, width, rule, &mut lhs) {
                return Err(error);
            }
            let terms = Self::sparse_terms(&lhs, degree, &zero);
            // Convolution uses k² products, and reduction uses one per high power and nonzero term.
            products = saturating_products(products, (k * k + (k - 1) * terms.len()) as u128);
            index.push(LevelIndex { width: len, degree: next, products });
            levels.push((k, terms));
            degree = next;
            desc = tail;
        }
        // Reuse the descriptor decoding buffer for the left operand.
        lhs.resize(degree, zero.clone());
        // The high powers at each level occupy degree - stride slots. These sizes
        // sum to the tower degree minus one across all levels.
        let scratch = vec![zero.clone(); degree - 1];
        Ok(Self { base, width, levels, index, lhs, rhs: vec![zero.clone(); degree], result: vec![zero; degree], scratch })
    }

    fn sparse_terms(mut coefficients: &[E], degree: usize, zero: &E) -> Terms<E> {
        let mut terms = Vec::new();
        let mut i = 0;
        while !coefficients.is_empty() {
            let (row, rest) = coefficients.split_at(degree);
            if Self::nonzero_row(row, zero) {
                terms.push((i, row.to_vec()));
            }
            coefficients = rest;
            i += 1;
        }
        terms
    }

    fn nonzero_row(row: &[E], zero: &E) -> bool {
        let mut i = 0;
        while i < row.len() {
            if row[i] != *zero {
                return true;
            }
            i += 1;
        }
        false
    }

    fn level(&self, width: usize) -> Result<(usize, usize, u128), TowerError> {
        if width == self.width {
            return Ok((0, 1, 1));
        }
        let mut i = 0;
        while i < self.index.len() {
            let level = &self.index[i];
            if level.width == width {
                return Ok((i + 1, level.degree, level.products));
            }
            i += 1;
        }
        Err(TowerError::InvalidOperandWidth)
    }

    /// Returns the base coefficient count and the scheduled base multiplication count for this operand width.
    /// The multiplication count is for a product at the given level, before mixed-width shortcuts.
    pub fn operation_counts(&self, op: FieldOp, width: usize) -> Result<(usize, u128), TowerError> {
        let (_, degree, products) = self.level(width)?;
        let count = match op {
            FieldOp::Add | FieldOp::Sub => 0,
            FieldOp::Mul => products,
        };
        Ok((degree, count))
    }

    // Write each base coefficient in increasing order of powers.
    fn encode(base: &B, e: &[E], capacity: usize) -> Vec<u8> {
        let mut bytes = Vec::with_capacity(capacity);
        let mut index = 0;
        while index < e.len() {
            base.encode(&e[index], &mut bytes);
            index += 1;
        }
        bytes
    }

    // [HAC §2.6.3] Each coefficient is one base element. The coefficient of the
    // lowest power is first, as in starkware-libs/stwo@ba9e179f6ed3 crates/stwo/src/core/fields/qm31.rs:42-44.
    fn decode(base: &B, width: usize, mut bytes: &[u8], out: &mut [E]) -> Result<(), TowerError> {
        assert!(width != 0, "chunk size must be non-zero");
        let mut index = 0;
        while index < out.len() && width <= bytes.len() {
            let (chunk, rest) = bytes.split_at(width);
            let Some(coefficient) = base.decode(chunk) else {
                return Err(TowerError::NonCanonicalElement);
            };
            out[index] = coefficient;
            bytes = rest;
            index += 1;
        }
        Ok(())
    }

    /// Applies an operation to encoded operands. The result has the higher of the two operand levels.
    pub fn apply(&mut self, op: FieldOp, a: &[u8], b: &[u8]) -> Result<Vec<u8>, TowerError> {
        let (ta, da, _) = self.level(a.len())?;
        let (tb, db, _) = self.level(b.len())?;
        Self::decode(&self.base, self.width, a, &mut self.lhs[..da])?;
        Self::decode(&self.base, self.width, b, &mut self.rhs[..db])?;
        Ok(self.apply_decoded(op, (ta, da), (tb, db), a.len().max(b.len())))
    }

    fn apply_decoded(&mut self, op: FieldOp, (ta, da): (usize, usize), (tb, db): (usize, usize), capacity: usize) -> Vec<u8> {
        let degree = da.max(db);
        let result = &mut self.result[..degree];
        match op {
            FieldOp::Add | FieldOp::Sub => {
                // [HAC 2.210], [HAC 2.211] A lower-level element embeds as a constant polynomial.
                let lhs = &mut self.lhs[..degree];
                let rhs = &mut self.rhs[..degree];
                Self::zero_fill(&self.base, &mut lhs[da..]);
                Self::zero_fill(&self.base, &mut rhs[db..]);
                Self::add_sub(&self.base, matches!(op, FieldOp::Sub), lhs, rhs, result);
            }
            FieldOp::Mul => {
                let lhs = &self.lhs[..da];
                let rhs = &self.rhs[..db];
                if ta <= tb {
                    Self::mul(&self.base, &self.levels, ta, lhs, rhs, result, &mut self.scratch);
                } else {
                    Self::mul(&self.base, &self.levels, tb, rhs, lhs, result, &mut self.scratch);
                }
            }
        }
        Self::encode(&self.base, result, capacity)
    }

    fn zero_fill(base: &B, out: &mut [E]) {
        let mut i = 0;
        while i < out.len() {
            out[i] = base.zero();
            i += 1;
        }
    }

    fn add_sub(base: &B, subtract: bool, x: &[E], y: &[E], out: &mut [E]) {
        let mut i = 0;
        while i < out.len() {
            out[i] = if subtract { base.sub(&x[i], &y[i]) } else { base.add(&x[i], &y[i]) };
            i += 1;
        }
    }

    fn scale(base: &B, scalar: &E, wide: &[E], out: &mut [E]) {
        let mut i = 0;
        while i < out.len() {
            out[i] = base.mul(scalar, &wide[i]);
            i += 1;
        }
    }

    // A lower-level element scales every coefficient of the wider one.
    fn mul(base: &B, levels: &[(usize, Terms<E>)], depth: usize, short: &[E], wide: &[E], out: &mut [E], scratch: &mut [E]) {
        let stride = short.len();
        if stride == 1 {
            Self::scale(base, &short[0], wide, out);
            return;
        }
        let scratch = &mut scratch[..stride - 1];
        Self::zero_fill(base, out);
        let mut start = 0;
        while start < wide.len() {
            let end = start + stride;
            Self::add_product(base, levels, depth, short, &wide[start..end], &mut out[start..end], scratch);
            start = end;
        }
    }

    // Accumulate a product of two elements from the same level directly into out.
    // Explicit loops and slice accesses keep the kernel available to verification tooling.
    // Pass the depth separately so Anneal can capture the recursion without slicing nested level descriptors.
    #[inline]
    fn add_product(base: &B, levels: &[(usize, Terms<E>)], t: usize, x: &[E], y: &[E], out: &mut [E], scratch: &mut [E]) {
        if t == 0 {
            let entry = &mut out[0];
            *entry = base.add_mul(entry, &x[0], &y[0]);
            return;
        }

        let level = &levels[t - 1];
        let (k, terms) = level;
        let k = *k;
        if t == 1 && k == 2 {
            // [HAC 2.196] (a + bx)(c + dx) = ac + (ad + bc)x + bd r(x).
            let high = base.mul(&x[1], &y[1]);
            let low = &mut out[0];
            *low = base.add_mul(low, &x[0], &y[0]);
            let cross = &mut out[1];
            *cross = base.add_mul(&base.add_mul(cross, &x[0], &y[1]), &x[1], &y[0]);
            let mut term = 0;
            while term < terms.len() {
                let (i, coefficient) = &terms[term];
                let entry = &mut out[reduction_index(2, 2, *i)];
                *entry = base.add_mul(entry, &coefficient[0], &high);
                term += 1;
            }
            return;
        }

        Self::add_product_generic(base, levels, t, x, y, out, scratch, level);
    }

    #[inline]
    fn add_product_generic(
        base: &B,
        levels: &[(usize, Terms<E>)],
        t: usize,
        x: &[E],
        y: &[E],
        out: &mut [E],
        scratch: &mut [E],
        level: &(usize, Terms<E>),
    ) {
        let (k, terms) = level;
        let k = *k;
        let stride = x.len() / k;
        let (high, rest) = scratch.split_at_mut((k - 1) * stride);
        let mut index = 0;
        while index < high.len() {
            high[index] = base.zero();
            index += 1;
        }

        // [HAC 2.188] Accumulate low powers directly into out and high powers into scratch.
        let mut i = 0;
        while i < k {
            let mut j = 0;
            while j < k {
                let target = Self::coefficient(out, high, stride, i + j);
                Self::add_product(
                    base,
                    levels,
                    t - 1,
                    &x[i * stride..(i + 1) * stride],
                    &y[j * stride..(j + 1) * stride],
                    target,
                    rest,
                );
                j += 1;
            }
            i += 1;
        }

        // [HAC 2.191] Reduce high powers in descending order using x^m = x^(m-k) * r(x).
        // Each replacement may contribute to out or to a high power still pending.
        let mut m = 2 * k - 1;
        while m > k {
            m -= 1;
            let (pending, leading) = high.split_at_mut((m - k) * stride);
            let mut term = 0;
            while term < terms.len() {
                let (i, coefficient) = &terms[term];
                let target = Self::coefficient(out, pending, stride, reduction_index(m, k, *i));
                Self::add_product(base, levels, t - 1, coefficient, &leading[0..stride], target, rest);
                term += 1;
            }
        }
    }

    fn coefficient<'a>(low: &'a mut [E], high: &'a mut [E], stride: usize, power: usize) -> &'a mut [E] {
        let offset = power * stride;
        let split = low.len();
        if offset < split { &mut low[offset..offset + stride] } else { &mut high[offset - split..offset - split + stride] }
    }
}

#[inline]
#[allow(clippy::manual_saturating_arithmetic, reason = "Aeneas models checked_mul but leaves saturating_mul opaque")]
fn saturating_width(a: usize, b: usize) -> usize {
    a.checked_mul(b).unwrap_or(usize::MAX)
}

#[inline]
#[allow(clippy::manual_saturating_arithmetic, reason = "Aeneas models checked_mul but leaves saturating_mul opaque")]
fn saturating_products(a: u128, b: u128) -> u128 {
    a.checked_mul(b).unwrap_or(u128::MAX)
}

// For i < k <= m, the reduction target is strictly below m and will be processed later if it is at least k.
#[inline]
fn reduction_index(m: usize, k: usize, i: usize) -> usize {
    m - k + i
}
