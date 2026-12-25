//! Towers over ordinary residues, using the smallest supported integer that holds the modulus.

use crate::{
    FieldOp, Tower, TowerError,
    coefficients::{self, Residues},
};
use alloc::{boxed::Box, vec::Vec};
use ruint::aliases::{U128, U256, U512, U1024, U2048, U4096};

/// A tower over the integers modulo a fixed modulus. Even and composite
/// moduli are supported. Each coefficient occupies the full byte width of
/// the modulus and is encoded little-endian, with its value below the modulus.
pub struct ResidueTower(Inner);

/// Failure to construct a [`ResidueTower`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DefineError {
    /// The modulus is outside the supported range or has redundant high zeros.
    InvalidModulus,
    /// The modulus is valid but the descriptor failed validation.
    Tower(TowerError),
}

macro_rules! sizes {
    ($($size:ident: $uint:ty),+) => {
        /// Supported backend capacities in increasing order, in bytes.
        pub const BACKEND_BYTE_WIDTHS: &[usize] = &[$((<$uint>::BITS as usize) / 8),+];

        enum Inner {
            $($size(Box<Tower<Residues<$uint>, $uint>>),)+
        }

        impl ResidueTower {
            /// Read a minimal little-endian modulus from 2 through 2^4096 − 1,
            /// then parse the descriptor in the format of [`Tower::new`].
            pub fn define(p: &[u8], levels: &[u8]) -> Result<Self, DefineError> {
                if !coefficients::valid_modulus(p) {
                    return Err(DefineError::InvalidModulus);
                }
                $(if p.len() <= (<$uint>::BITS as usize) / 8 {
                    return match Tower::new(Residues::<$uint>::new(p), levels) {
                        Ok(tower) => Ok(Self(Inner::$size(Box::new(tower)))),
                        Err(error) => Err(DefineError::Tower(error)),
                    };
                })+
                Err(DefineError::InvalidModulus)
            }

            /// Report the degree and scheduled product count for the operand width.
            pub fn operation_counts(&self, op: FieldOp, width: usize) -> Result<(usize, u128), TowerError> {
                match &self.0 {
                    $(Inner::$size(t) => t.operation_counts(op, width),)+
                }
            }

            /// Apply an operation to two canonically encoded tower elements.
            pub fn apply(&mut self, op: FieldOp, a: &[u8], b: &[u8]) -> Result<Vec<u8>, TowerError> {
                match &mut self.0 {
                    $(Inner::$size(t) => t.apply(op, a, b),)+
                }
            }
        }
    }
}

sizes!(B64: u64, B128: U128, B256: U256, B512: U512, B1024: U1024, B2048: U2048, B4096: U4096);
