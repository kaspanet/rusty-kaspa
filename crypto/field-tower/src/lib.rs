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
        while let [k, rest @ ..] = desc {
            // [HAC 2.207] The degree of the new level over Z_p is `degree` * k.
            // r(x) has the same byte length as an element of the new level.
            let k = *k as usize;
            let next = degree.checked_mul(k).filter(|&degree| degree <= MAX_DEGREE).ok_or(TowerError::DegreeOverflow)?;
            let len = next.saturating_mul(width);
            // [HAC §2.6.3] The degree k must be 2 or more. If k = 1, the new level is equal to the previous level.
            if k < 2 || rest.len() < len {
                return Err(TowerError::MalformedExtension);
            }
            // Decode r(x) and retain each nonzero coefficient with its power.
            lhs.resize(next, zero.clone());
            Self::decode(&base, width, &rest[..len], &mut lhs)?;
            let terms: Terms<E> = lhs
                .chunks_exact(degree)
                .enumerate()
                .filter(|(_, c)| c.iter().any(|v| *v != zero))
                .map(|(i, c)| (i, c.to_vec()))
                .collect();
            // Convolution uses k² products, and reduction uses one per high power and nonzero term.
            products = products.saturating_mul((k * k + (k - 1) * terms.len()) as u128);
            index.push(LevelIndex { width: len, degree: next, products });
            levels.push((k, terms));
            degree = next;
            desc = &rest[len..];
        }
        // Reuse the descriptor decoding buffer for the left operand.
        lhs.resize(degree, zero.clone());
        // The high powers at each level occupy degree - stride slots. These sizes
        // sum to the tower degree minus one across all levels.
        let scratch = vec![zero.clone(); degree - 1];
        Ok(Self { base, width, levels, index, lhs, rhs: vec![zero.clone(); degree], result: vec![zero; degree], scratch })
    }

    fn level(&self, width: usize) -> Result<(usize, usize, u128), TowerError> {
        if width == self.width {
            return Ok((0, 1, 1));
        }
        self.index
            .iter()
            .enumerate()
            .find_map(|(i, level)| (level.width == width).then_some((i + 1, level.degree, level.products)))
            .ok_or(TowerError::InvalidOperandWidth)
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

    // [HAC §2.6.3] Each coefficient is one base element. The coefficient of the
    // lowest power is first, as in starkware-libs/stwo@ba9e179f6ed3 crates/stwo/src/core/fields/qm31.rs:42-44.
    fn decode(base: &B, width: usize, bytes: &[u8], out: &mut [E]) -> Result<(), TowerError> {
        for (bytes, coefficient) in bytes.chunks_exact(width).zip(out) {
            *coefficient = base.decode(bytes).ok_or(TowerError::NonCanonicalElement)?;
        }
        Ok(())
    }

    /// Applies an operation to encoded operands. The result has the higher of the two operand levels.
    pub fn apply(&mut self, op: FieldOp, a: &[u8], b: &[u8]) -> Result<Vec<u8>, TowerError> {
        let ((ta, da, _), (tb, db, _)) = (self.level(a.len())?, self.level(b.len())?);
        let degree = da.max(db);
        let lhs = &mut self.lhs[..degree];
        let rhs = &mut self.rhs[..degree];
        let result = &mut self.result[..degree];
        Self::decode(&self.base, self.width, a, &mut lhs[..da])?;
        Self::decode(&self.base, self.width, b, &mut rhs[..db])?;
        match op {
            FieldOp::Add | FieldOp::Sub => {
                // [HAC 2.210], [HAC 2.211] A lower-level element embeds as a constant polynomial.
                lhs[da..].fill_with(|| self.base.zero());
                rhs[db..].fill_with(|| self.base.zero());
                for ((x, y), out) in lhs.iter().zip(rhs.iter()).zip(result.iter_mut()) {
                    *out = if matches!(op, FieldOp::Add) { self.base.add(x, y) } else { self.base.sub(x, y) };
                }
            }
            FieldOp::Mul => {
                // A lower-level element scales every coefficient of the wider one.
                let (short, wide) = if ta <= tb { (&lhs[..da], &rhs[..db]) } else { (&rhs[..db], &lhs[..da]) };
                let stride = short.len();
                if stride == 1 {
                    for (value, out) in wide.iter().zip(result.iter_mut()) {
                        *out = self.base.mul(&short[0], value);
                    }
                } else {
                    let depth = ta.min(tb);
                    let scratch = &mut self.scratch[..stride - 1];
                    result.fill_with(|| self.base.zero());
                    for (value, out) in wide.chunks_exact(stride).zip(result.chunks_exact_mut(stride)) {
                        Self::add_product(&self.base, &self.levels, depth, short, value, out, scratch);
                    }
                }
            }
        }

        let mut bytes = Vec::with_capacity(a.len().max(b.len()));
        for value in result {
            self.base.encode(value, &mut bytes);
        }
        Ok(bytes)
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

        let (k, terms) = &levels[t - 1];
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

// For i < k <= m, the reduction target is strictly below m and will be processed later if it is at least k.
#[inline]
fn reduction_index(m: usize, k: usize, i: usize) -> usize {
    m - k + i
}
