//! Canonical residues use ordinary unsigned integers. Products of native residues
//! use a double-width integer, and larger residues use ruint's modular multiplication.

use crate::Base;
use alloc::vec::Vec;
use ruint::Uint;

pub(super) struct Residues<E> {
    modulus: E,
    width: usize,
}

/// Check the minimal little-endian representation before selecting a backend.
pub(super) fn valid_modulus(p: &[u8]) -> bool {
    !p.is_empty() && p[p.len() - 1] != 0 && (p.len() != 1 || p[0] != 1)
}

fn word(bytes: &[u8]) -> u64 {
    match bytes.len() {
        4 => u64::from(u32::from_le_bytes(bytes.try_into().unwrap())),
        8 => u64::from_le_bytes(bytes.try_into().unwrap()),
        _ => {
            let mut data = [0; 8];
            data[..bytes.len()].copy_from_slice(bytes);
            u64::from_le_bytes(data)
        }
    }
}

impl Residues<u64> {
    pub(super) fn new(modulus: &[u8]) -> Self {
        Self { modulus: word(modulus), width: modulus.len() }
    }
}

impl Base for Residues<u64> {
    type E = u64;

    fn width(&self) -> usize {
        self.width
    }

    fn decode(&self, bytes: &[u8]) -> Option<u64> {
        let x = word(bytes);
        if x < self.modulus { Some(x) } else { None }
    }

    fn encode(&self, value: &u64, bytes: &mut Vec<u8>) {
        bytes.extend_from_slice(&value.to_le_bytes()[..self.width]);
    }

    fn zero(&self) -> u64 {
        0
    }

    fn add(&self, a: &u64, b: &u64) -> u64 {
        // Compare before adding so the sum fits even for a 64-bit modulus.
        let gap = self.modulus - *b;
        if *a >= gap { *a - gap } else { *a + *b }
    }

    fn sub(&self, a: &u64, b: &u64) -> u64 {
        if *a >= *b { *a - *b } else { self.modulus - (*b - *a) }
    }

    fn mul(&self, a: &u64, b: &u64) -> u64 {
        self.add_mul(&0, a, b)
    }

    fn add_mul(&self, sum: &u64, a: &u64, b: &u64) -> u64 {
        // For canonical inputs, a*b + sum <= (p-1)*p, which fits in twice the modulus width.
        if self.modulus <= u64::from(u32::MAX) {
            return (*a * *b + *sum) % self.modulus;
        }
        let product = u128::from(*a) * u128::from(*b);
        ((product + u128::from(*sum)) % u128::from(self.modulus)) as u64
    }
}

impl<const BITS: usize, const LIMBS: usize> Residues<Uint<BITS, LIMBS>> {
    pub(super) fn new(modulus: &[u8]) -> Self {
        Self { modulus: Uint::from_le_slice(modulus), width: modulus.len() }
    }
}

impl<const BITS: usize, const LIMBS: usize> Base for Residues<Uint<BITS, LIMBS>> {
    type E = Uint<BITS, LIMBS>;

    fn width(&self) -> usize {
        self.width
    }

    fn decode(&self, bytes: &[u8]) -> Option<Self::E> {
        let x = Uint::from_le_slice(bytes);
        if x < self.modulus { Some(x) } else { None }
    }

    fn encode(&self, value: &Self::E, bytes: &mut Vec<u8>) {
        bytes.extend_from_slice(&value.as_le_bytes()[..self.width]);
    }

    fn zero(&self) -> Self::E {
        Uint::ZERO
    }

    fn add(&self, a: &Self::E, b: &Self::E) -> Self::E {
        let (sum, carry) = a.overflowing_add(*b);
        if carry || sum >= self.modulus { sum.wrapping_sub(self.modulus) } else { sum }
    }

    fn sub(&self, a: &Self::E, b: &Self::E) -> Self::E {
        let (diff, borrow) = a.overflowing_sub(*b);
        if borrow { diff.wrapping_add(self.modulus) } else { diff }
    }

    fn mul(&self, a: &Self::E, b: &Self::E) -> Self::E {
        a.mul_mod(*b, self.modulus)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec;

    #[test]
    fn native_encoding_uses_the_modulus_width() {
        for (modulus, width) in [(3u64, 1), (257, 2), (0x12_3457, 3), (u64::from(u32::MAX), 4), ((1 << 32) + 1, 5), (u64::MAX, 8)] {
            let bytes = &modulus.to_le_bytes()[..width];
            let base = Residues::<u64>::new(bytes);
            assert_eq!(base.width(), width);
            assert_eq!(base.decode(bytes), None);
            for value in [0, 1, modulus - 1] {
                let mut encoded = vec![0xab];
                base.encode(&value, &mut encoded);
                assert_eq!(encoded.len(), width + 1);
                assert_eq!(encoded[0], 0xab);
                assert_eq!(&encoded[1..], &value.to_le_bytes()[..width]);
                assert_eq!(base.decode(&encoded[1..]), Some(value));
            }
        }
    }

    #[test]
    fn native_arithmetic_matches_double_width_reference_at_boundaries() {
        for modulus in [2u64, 3, u64::from(u32::MAX), 1 << 32, (1 << 32) + 1, u64::MAX - 1, u64::MAX] {
            let bytes = modulus.to_le_bytes();
            let width = modulus.ilog2() as usize / 8 + 1;
            let base = Residues::<u64>::new(&bytes[..width]);
            let p = u128::from(modulus);
            let edges = [0, 1, modulus - 2, modulus - 1];
            for a in edges {
                for b in edges {
                    let (wide_a, wide_b) = (u128::from(a), u128::from(b));
                    assert_eq!(base.add(&a, &b), ((wide_a + wide_b) % p) as u64);
                    assert_eq!(base.sub(&a, &b), ((wide_a + p - wide_b) % p) as u64);
                    let product = wide_a * wide_b % p;
                    assert_eq!(base.mul(&a, &b), product as u64);
                    for sum in edges {
                        assert_eq!(base.add_mul(&sum, &a, &b), ((product + u128::from(sum)) % p) as u64);
                    }
                }
            }
        }
    }
}
