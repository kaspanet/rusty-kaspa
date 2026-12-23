// Reference tags:
// [HAC n]: "Handbook of Applied Cryptography", item or section n. https://cacr.uwaterloo.ca/hac/
// [SEC1 §n]: "SEC 1: Elliptic Curve Cryptography", version 2.0, section n. https://www.secg.org/sec1-v2.pdf
// [FIPS197 n]: NIST FIPS 197 (2023 update), section or equation n. https://doi.org/10.6028/NIST.FIPS.197-upd1
// Code references are formatted as `owner/repo@commit path:lines`.

use crate::TxScriptError;
use crypto_bigint::{
    Encoding, U64, U128, U192, U256, U320, U384, U448, U512, U576, U640, U768, U896, U1024, U1280, U1536, U1792, U2048, U3072, U3584,
    U4096, Uint,
    modular::runtime_mod::{DynResidue, DynResidueParams},
};

// This crate sets the prices. The unit is the script unit. One signature check costs 100,000 script units.
// Each price is 2 times the measured time of the operation. The time of one signature check gives the rate.
// L is the integer size in 64-bit limbs. A price with the numbers [a, b, c] is a + b * L + c * L^2.

// The price to calculate the Montgomery parameters is this number times L^2.
const DEFINE_UNITS_PER_SQUARE_LIMB: u64 = 6_000;
// The price for each coefficient in the description of a tower.
const COEFFICIENT_UNITS: [u64; 3] = [500, 0, 25];
// An addition or a subtraction: the price for the call, and the price for each base number in the element.
const ADD_CALL_UNITS: u64 = 1_060;
const ADD_NUMBER_UNITS: [u64; 3] = [435, 58, 59];
// A multiplication: the price for the call, for each base number in the element, and for each base multiplication.
const MUL_CALL_UNITS: u64 = 1_020;
const MUL_NUMBER_UNITS: [u64; 3] = [540, 92, 55];
const MUL_PRODUCT_UNITS: [u64; 3] = [72, 23, 25];

#[derive(Clone, Copy)]
pub enum FieldOp {
    Add,
    Sub,
    Mul,
}

pub struct Field(Inner);

fn fail<T>(reason: &str) -> Result<T, TxScriptError> {
    Err(TxScriptError::InvalidState(reason.to_string()))
}

/// [HAC 2.113] Z_p is the set of the integers 0 to p-1 with arithmetic modulo p. The modulus p can be composite.
/// [HAC 14.32], [HAC 14.36] Montgomery arithmetic needs gcd(p, b) = 1, where b is the limb base. The base b is a power
/// of 2 (RustCrypto/crypto-bigint@fde06616bffa src/limb.rs:38-51). Thus, p must be odd.
/// crypto-bigint 0.5.2 does not make sure that the modulus is odd. An even modulus gives incorrect results and no error.
/// Thus, this function rejects an even modulus. It also rejects p = 1, because it wouldnt make sense to have it here.
fn modulus_byte_len(p: &[u8]) -> Option<usize> {
    let len = p.iter().rposition(|b| *b != 0)? + 1; // Compute the byte length of the modulus p
    (p[0] & 1 == 1 && (len > 1 || p[0] > 1)).then_some(len) // p must be odd and greater than 1
}

/// Arithmetic with large numbers needs more time than arithmetic with small numbers.
/// Therefore, the price must increase with the size of the modulus. Given that we operate
/// on limbs, it makes sense to define the price based on the number of limbs of the modulus.
///
/// This function defines a pricing model derived empirically with roughly a 10% error.
fn price(numbers: [u64; 3], limbs: u64) -> u128 {
    let l = limbs as u128;
    numbers[0] as u128 + numbers[1] as u128 * l + numbers[2] as u128 * l * l
}

macro_rules! sizes {
    ($($size:ident: $uint:ty),+) => {
        enum Inner {
            $($size(Box<Tower<Mont<{ <$uint>::LIMBS }>>>),)+
        }

        // The bit sizes for each field, from the smallest to the largest.
        const SIZES: &[usize] = &[$(<$uint>::BITS),+];

        impl Field {
            pub fn define(p: &[u8], levels: &[u8]) -> Result<Self, TxScriptError> {
                // validate the modulus
                let Some(len) = modulus_byte_len(p) else { return fail("field modulus must be odd and 3 or more") };

                // select the appropriate bit size based on the requested field size
                // and optionally allow tower extension levels
                $(if len <= <$uint>::BYTES {
                    return Ok(Self(Inner::$size(Box::new(Tower::new(Mont::new(&p[..len]), levels)?))));
                })+
                fail("field modulus is too large")
            }


            /// Returns the number of units required for the given operation and width.
            pub fn units(&self, op: FieldOp, width: usize) -> Result<u64, TxScriptError> {
                match &self.0 {
                    $(Inner::$size(t) => t.units(op, width),)+
                }
            }

            /// Applies the given operation to the field elements `a` and `b`.
            pub fn apply(&self, op: FieldOp, a: &[u8], b: &[u8]) -> Result<Vec<u8>, TxScriptError> {
                match &self.0 {
                    $(Inner::$size(t) => t.apply(op, a, b),)+
                }
            }

            #[cfg(test)]
            /// Returns the bit size of the field.
            fn size(&self) -> usize {
                match &self.0 {
                    $(Inner::$size(_) => <$uint>::BITS,)+
                }
            }
        }
    };
}

// Define the available width sizes that can be used to define fields.
sizes!(
    B64: U64, B128: U128, B192: U192, B256: U256, B320: U320, B384: U384, B448: U448, B512: U512, B576: U576, B640: U640,
    B768: U768, B896: U896, B1024: U1024, B1280: U1280, B1536: U1536, B1792: U1792, B2048: U2048, B3072: U3072,
    B3584: U3584, B4096: U4096
);

impl Field {
    /// Computes the price for defining a field with the given modulus and tower extension levels.
    pub fn define_units(p: &[u8], levels_len: usize) -> u64 {
        let Some(len) = modulus_byte_len(p) else { return 0 }; // Return 0 if the modulus is invalid.
        let Some(size) = SIZES.iter().find(|size| 8 * len <= **size) else { return 0 }; // Return 0 if no suitable size is found.
        // Compute the number of 64-bit limbs
        let limbs = (size / 64) as u64;

        // because the byte size of a coefficient is equivalent to the bytes size of the modulus
        // we can use it here, and because the levels_len is the full description
        // of the extension tower, this gives us an upper bound on the number of coefficients.
        let coefficients = levels_len.div_ceil(len) as u128;

        // Now we can compute a price based on the number of limbs and coefficients.
        // The first cost is the cost of preparing the modulus in memory, which depends on the number of limbs.
        // The second cost is the cost of handling the coefficients, which depends on both the number of coefficients and the number of limbs.
        // These figures were derived empirically.
        let units = price([0, 0, DEFINE_UNITS_PER_SQUARE_LIMB], limbs) + coefficients * price(COEFFICIENT_UNITS, limbs);
        u64::try_from(units).unwrap_or(u64::MAX)
    }
}

/// Trait for basic field arithmetic operations.
/// this is used by the tower field extensions
trait Base {
    type E: Clone + PartialEq;
    fn width(&self) -> usize;
    // The integer size in 64-bit limbs.
    fn limbs(&self) -> u64;
    fn decode(&self, bytes: &[u8]) -> Option<Self::E>;
    fn encode(&self, e: &Self::E, out: &mut Vec<u8>);
    fn zero(&self) -> Self::E;
    fn add(&self, a: &Self::E, b: &Self::E) -> Self::E;
    fn sub(&self, a: &Self::E, b: &Self::E) -> Self::E;
    fn mul(&self, a: &Self::E, b: &Self::E) -> Self::E;
}

/// The arithmetic in Z_p. `Uint<N>` is the integer size.
/// crypto-bigint does the arithmetic in Montgomery form.
struct Mont<const N: usize> {
    params: DynResidueParams<N>,
    width: usize,
}

impl<const N: usize> Mont<N>
where
    Uint<N>: Encoding,
{
    // `p` is the modulus without zero bytes after its most significant byte. The caller makes sure that p is odd and
    // is not larger than `Uint<N>`.
    fn new(p: &[u8]) -> Self {
        debug_assert!(p[0] & 1 == 1 && p.len() <= Uint::<N>::BYTES);
        // `buf` has the byte size of `Uint<N>`. The first byte is the least significant byte.
        let mut buf = Uint::<N>::ZERO.to_le_bytes();
        buf.as_mut()[..p.len()].copy_from_slice(p);
        // The library calculates the Montgomery parameters from p. R is 2 to the power of the bit size of `Uint<N>`:
        // RustCrypto/crypto-bigint@fde06616bffa src/uint/modular/runtime_mod.rs:36-55.
        // It calculates -p^-1 mod b with a function that needs an odd input:
        // src/uint/modular/runtime_mod.rs:42-44 and src/uint/inv_mod.rs:10-11 of the same commit.
        // [SEC1 §2.3.5] An element has ceil(log2(p) / 8) bytes. For an odd p, this is the byte length of p.
        Self { params: DynResidueParams::new(&Uint::<N>::from_le_bytes(buf)), width: p.len() }
    }
}

impl<const N: usize> Base for Mont<N>
where
    Uint<N>: Encoding,
{
    type E = DynResidue<N>;
    fn width(&self) -> usize {
        self.width
    }
    fn limbs(&self) -> u64 {
        (Uint::<N>::BITS / 64) as u64
    }
    fn decode(&self, bytes: &[u8]) -> Option<Self::E> {
        // The first byte is the least significant byte. `buf` has the byte size of `Uint<N>` and all its bytes are 0.
        let mut buf = Uint::<N>::ZERO.to_le_bytes();
        buf.as_mut()[..bytes.len()].copy_from_slice(bytes);
        let v = Uint::<N>::from_le_bytes(buf);
        // [SEC1 §2.3.6] action 1: Reject a value that is not in the range 0 to p-1.
        // [HAC §14.3.2] The library keeps x as xR mod p. The Montgomery reduction of x * (R^2 mod p) gives this value:
        // RustCrypto/crypto-bigint@fde06616bffa src/uint/modular/runtime_mod.rs:72-84.
        (&v < self.params.modulus()).then(|| DynResidue::new(&v, self.params))
    }
    fn encode(&self, e: &Self::E, out: &mut Vec<u8>) {
        // [SEC1 §2.3.5] Write `width` bytes. The first byte is the least significant byte.
        // [HAC 14.32] The Montgomery reduction of xR mod p gives x:
        // RustCrypto/crypto-bigint@fde06616bffa src/uint/modular/runtime_mod.rs:87-93.
        out.extend_from_slice(&e.retrieve().to_le_bytes().as_ref()[..self.width]);
    }
    fn zero(&self) -> Self::E {
        // The Montgomery form of 0 is 0: RustCrypto/crypto-bigint@fde06616bffa src/uint/modular/runtime_mod.rs:96-101.
        DynResidue::zero(self.params)
    }
    fn add(&self, a: &Self::E, b: &Self::E) -> Self::E {
        // xR + yR = (x + y)R. Thus, the addition of two Montgomery forms is a modular addition.
        // [HAC 14.27], subsequent paragraph: Subtract p only if the sum is p or more.
        // RustCrypto/crypto-bigint@fde06616bffa src/uint/modular/runtime_mod/runtime_add.rs:9-18 calls
        // src/uint/add_mod.rs:9-22 of the same commit through src/uint/modular/add.rs:3-9.
        // `add_mod` always subtracts p. If the result is negative, it adds p again.
        a.add(b)
    }
    fn sub(&self, a: &Self::E, b: &Self::E) -> Self::E {
        // [HAC 14.27](ii), (iii) If the difference is negative, add p.
        // RustCrypto/crypto-bigint@fde06616bffa src/uint/modular/runtime_mod/runtime_sub.rs:9-18 calls
        // src/uint/sub_mod.rs:9-17 of the same commit through src/uint/modular/sub.rs:3-9.
        a.sub(b)
    }
    fn mul(&self, a: &Self::E, b: &Self::E) -> Self::E {
        // [HAC §14.3.2] The Montgomery reduction of xR * yR is xyR mod p. This is the Montgomery form of xy.
        // RustCrypto/crypto-bigint@fde06616bffa src/uint/modular/runtime_mod/runtime_mul.rs:12-22 calls
        // src/uint/modular/mul.rs:5-13 of the same commit. That function calculates the product.
        // The reduction is [HAC 14.32]: src/uint/modular/reduction.rs:13-55 of the same commit.
        a.mul(b)
    }
}

// [HAC 2.196] Level t of the tower is F[x]/(f(x)). F is level t-1 and f(x) = x^k - r(x).
// [HAC 2.198] If f(x) is irreducible, the level is a field.
// `levels[t - 1]` contains k and `terms`. `terms` contains each non-zero coefficient r_i of r(x) with its index i.
// [HAC §2.6.3] An element is k coefficients from level t-1. The coefficient of the lowest power is first.
// Example: p = 2^31 - 1 with r(x) = -1 and then r(x) = 2 + i gives CM31 and QM31. See
// starkware-libs/stwo@ba9e179f6ed3 crates/stwo/src/core/fields/cm31.rs:13-17 and crates/stwo/src/core/fields/qm31.rs:14-20.
type Terms<E> = Vec<(usize, Vec<E>)>;

struct Tower<B: Base> {
    base: B,
    levels: Vec<(usize, Terms<B::E>)>,
}

impl<B: Base> Tower<B> {
    fn new(base: B, mut desc: &[u8]) -> Result<Self, TxScriptError> {
        let mut tower = Self { base, levels: vec![] };
        let mut degree = 1usize;
        // This crate sets the descriptor format. Each level has 1 byte k and then the k coefficients of r(x).
        // The coefficient r_0 is first. Each coefficient is an element of the previous level.
        // [SEC1 §2.1.2] and [FIPS197 (4.3)] also identify a field by its reduction polynomial.
        while let [k, rest @ ..] = desc {
            // [HAC 2.207] The degree of the new level over Z_p is `degree` * k.
            // r(x) has the same byte length as an element of the new level.
            let next = degree.checked_mul(*k as usize).ok_or(TxScriptError::InvalidState("field degree overflows".to_string()))?;
            let len = tower.bytes(next);
            // [HAC §2.6.3] The degree k must be 2 or more. If k = 1, the new level is equal to the previous level.
            if *k < 2 || rest.len() < len {
                return fail("malformed field extension level");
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
    // gives the highest level. This crate sets this rule.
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

    // This crate sets the prices. A price has a part for the call and a part for each base number in the element.
    // The code converts each base number to Montgomery form and back. A multiplication also has a part for each
    // base multiplication. `count` is the number of base multiplications in `mul_into`.
    // Each level multiplies `count` by k^2 + (k - 1) * n, where n is the number of terms in r(x).
    fn units(&self, op: FieldOp, width: usize) -> Result<u64, TxScriptError> {
        let (t, d) = self.level(width)?;
        let (d, limbs) = (d as u128, self.base.limbs());
        let units = match op {
            FieldOp::Add | FieldOp::Sub => (ADD_CALL_UNITS as u128).saturating_add(d.saturating_mul(price(ADD_NUMBER_UNITS, limbs))),
            FieldOp::Mul => {
                let count =
                    self.levels[..t].iter().fold(1u128, |c, (k, terms)| c.saturating_mul((k * k + (k - 1) * terms.len()) as u128));
                (MUL_CALL_UNITS as u128)
                    .saturating_add(d.saturating_mul(price(MUL_NUMBER_UNITS, limbs)))
                    .saturating_add(count.saturating_mul(price(MUL_PRODUCT_UNITS, limbs)))
            }
        };
        Ok(u64::try_from(units).unwrap_or(u64::MAX))
    }

    // [HAC §2.6.3] Each coefficient is one base element. The `decode` function of the base rejects a coefficient
    // that is not canonical. The coefficient of the lowest power is first. Stwo uses the same order:
    // starkware-libs/stwo@ba9e179f6ed3 crates/stwo/src/core/fields/qm31.rs:42-44.
    fn decode(&self, bytes: &[u8]) -> Result<Vec<B::E>, TxScriptError> {
        let coefficients: Option<Vec<B::E>> = bytes.chunks(self.base.width()).map(|c| self.base.decode(c)).collect();
        coefficients.map_or_else(|| fail("field element is not canonical"), Ok)
    }

    // Write each coefficient as one base element. The coefficient of the lowest power is first.
    fn encode(&self, e: &[B::E]) -> Vec<u8> {
        let mut bytes = vec![];
        e.iter().for_each(|v| self.base.encode(v, &mut bytes));
        bytes
    }

    fn apply(&self, op: FieldOp, a: &[u8], b: &[u8]) -> Result<Vec<u8>, TxScriptError> {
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

    fn mul(&self, t: usize, x: &[B::E], y: &[B::E]) -> Vec<B::E> {
        let mut out = vec![self.base.zero(); x.len()];
        // `mul_into` needs temporary memory. Level t uses 2 * x.len() base elements. Each lower level uses a maximum
        // of half the quantity of the next higher level. Thus, the total is less than 4 * x.len().
        self.mul_into(t, x, y, &mut out, &mut vec![self.base.zero(); 4 * x.len()]);
        out
    }

    // This function writes x * y at level t to `out`.
    // [HAC §2.6.3], [HAC 2.196] Step 1: multiply the two polynomials. Step 2: calculate the remainder modulo f(x).
    // [HAC 2.196] is applicable to each field F. Thus, each level uses the same two steps. [FIPS197 §4.2] shows an example.
    fn mul_into(&self, t: usize, x: &[B::E], y: &[B::E], out: &mut [B::E], scratch: &mut [B::E]) {
        // [HAC 2.113] Level 0 is Z_p. Do one multiplication modulo p.
        // Stwo, for p = 2^31 - 1: starkware-libs/stwo@ba9e179f6ed3 crates/stwo/src/core/fields/m31.rs:102-108.
        if t == 0 {
            out[0] = self.base.mul(&x[0], &y[0]);
            return;
        }
        // f(x) = x^k - r(x). `terms` contains the non-zero coefficients r_i.
        // x is a_0..a_{k-1} and y is b_0..b_{k-1}. Each coefficient has s base elements.
        let (k, terms) = &self.levels[t - 1];
        if t == 1 && *k == 2 {
            // Reduce the quadratic term directly using x^2 = r_0 + r_1*x.
            let high = self.base.mul(&x[1], &y[1]);
            out[0] = self.base.mul(&x[0], &y[0]);
            out[1] = self.base.add(&self.base.mul(&x[0], &y[1]), &self.base.mul(&x[1], &y[0]));
            for (i, coefficient) in terms {
                let reduced = self.base.mul(&coefficient[0], &high);
                out[*i] = self.base.add(&out[*i], &reduced);
            }
            return;
        }
        let s = x.len() / k;
        // `r` gets the product c_0..c_{2k-2}. `tmp` gets one product from level t-1. Set `r` to 0.
        let (r, rest) = scratch.split_at_mut((2 * k - 1) * s);
        let (tmp, rest) = rest.split_at_mut(s);
        r.iter_mut().for_each(|v| *v = self.base.zero());
        // Step 1 [HAC 2.188]: c_m is the sum of all a_i * b_j with i + j = m.
        // Stwo, for k = 2: starkware-libs/stwo@ba9e179f6ed3 crates/stwo/src/core/fields/cm31.rs:48-49 and
        // crates/stwo/src/core/fields/qm31.rs:79-80.
        for i in 0..*k {
            for j in 0..*k {
                // tmp = a_i * b_j at level t-1.
                self.mul_into(t - 1, &x[i * s..(i + 1) * s], &y[j * s..(j + 1) * s], tmp, rest);
                // c_{i+j} = c_{i+j} + tmp.
                r[(i + j) * s..(i + j + 1) * s].iter_mut().zip(tmp.iter()).for_each(|(a, b)| *a = self.base.add(a, b));
            }
        }
        // Step 2 [HAC 2.191]: divide by f(x). Start with the highest term. Because x^k = r(x) modulo f(x), replace
        // c_m * x^m with c_m * x^(m-k) * r(x). Thus, add r_i * c_m to c_{m-k+i} for each term r_i.
        // The index m-k+i is less than m. If it is k or more, a subsequent iteration reduces it.
        for m in (*k..2 * k - 1).rev() {
            // `high[..s]` is c_m. `low` contains the coefficients with a lower index.
            let (low, high) = r.split_at_mut(m * s);
            for (i, c) in terms {
                // tmp = r_i * c_m at level t-1. `c` is r_i.
                self.mul_into(t - 1, c, &high[..s], tmp, rest);
                // c_{m-k+i} = c_{m-k+i} + tmp.
                // Example for k = 2: the only iteration is m = 2. It adds r_0 * c_2 to c_0, and c_2 = bd.
                // If r_0 = -1 (p - 1 in Z_p), this is the term `- bd` in
                // starkware-libs/stwo@ba9e179f6ed3 crates/stwo/src/core/fields/cm31.rs:48-49.
                // If r_0 = 2 + i, this is the term `+ rbd` in crates/stwo/src/core/fields/qm31.rs:79-80 of the same commit.
                // Line 14 of that file gives r.
                low[(m - k + i) * s..(m - k + i + 1) * s].iter_mut().zip(tmp.iter()).for_each(|(a, b)| *a = self.base.add(a, b));
            }
        }
        // The remainder is c_0..c_{k-1}.
        // Example for k = 3 and r(x) = r_0:
        //   c_0 = a_0*b_0 + r_0*(a_1*b_2 + a_2*b_1)
        //   c_1 = a_0*b_1 + a_1*b_0 + r_0*a_2*b_2
        //   c_2 = a_0*b_2 + a_1*b_1 + a_2*b_0
        // arkworks-rs/algebra@d168323a6c7a ff/src/fields/models/cubic_extension.rs:565-575 calculates the same result.
        out.clone_from_slice(&r[..k * s]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use num_bigint::BigUint;
    use rand::{Rng, SeedableRng, rngs::StdRng};

    /// The reference for these tests: Z_p with `num-bigint` arithmetic and without Montgomery form.
    impl Base for BigUint {
        type E = BigUint;
        fn width(&self) -> usize {
            width_of(self)
        }
        fn limbs(&self) -> u64 {
            (*SIZES.iter().find(|size| self.bits() as usize <= **size).unwrap() / 64) as u64
        }
        fn decode(&self, bytes: &[u8]) -> Option<BigUint> {
            let v = BigUint::from_bytes_le(bytes);
            (v < *self).then_some(v)
        }
        fn encode(&self, e: &BigUint, out: &mut Vec<u8>) {
            out.extend(limb(e, width_of(self)));
        }
        fn zero(&self) -> BigUint {
            BigUint::ZERO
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
    }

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
            if !v["inv"].is_null() {
                assert_eq!(
                    f.apply(FieldOp::Mul, &a, &bytes(&v["inv"])).unwrap(),
                    [enc(&[1]), vec![0; a.len() - 4]].concat(),
                    "inv {v}"
                );
            }
        }
        assert_eq!(vectors.as_array().unwrap().len(), 480);
    }

    #[test]
    fn widths_follow_the_tower() {
        let f = m31_tower();
        assert_eq!(f.apply(FieldOp::Mul, &enc(&[0, 1]), &enc(&[0, 1])).unwrap(), enc(&[P - 1, 0]));
        assert_eq!(f.apply(FieldOp::Mul, &enc(&[3]), &enc(&[1, 2, 3, 4])).unwrap(), enc(&[3, 6, 9, 12]));
        assert_eq!(f.apply(FieldOp::Mul, &enc(&[2]), &enc(&[1 << 30])).unwrap(), enc(&[1]));
        assert!(f.apply(FieldOp::Add, &enc(&[P]), &enc(&[1])).is_err());
        assert!(f.apply(FieldOp::Add, &[0u8; 12], &enc(&[1])).is_err());
        assert!(Field::define(&[1], &[]).is_err());
        assert!(Field::define(&P.to_le_bytes(), &[2, 1, 2]).is_err());
    }

    #[test]
    fn mixed_scalar_mul_matches_padded_operands() {
        let f = m31_tower();
        let mul = |a: &[u8], b: &[u8]| f.apply(FieldOp::Mul, a, b).unwrap();
        let coefficients = [1 << 30, P - 1, 0, 2];
        for degree in [2, 4] {
            let extension = enc(&coefficients[..degree]);
            for value in [0, 1, 3, P - 1] {
                let scalar = enc(&[value]);
                let mut padded = scalar.clone();
                padded.resize(extension.len(), 0);
                assert_eq!(mul(&scalar, &extension), mul(&padded, &extension));
                assert_eq!(mul(&extension, &scalar), mul(&extension, &padded));
            }
        }
    }

    #[test]
    fn mixed_scalar_mul_rejects_invalid_operands() {
        let f = m31_tower();
        for (scalar, extension, reason) in [
            (enc(&[P]), enc(&[1, 2]), "field element is not canonical"),
            (enc(&[0]), enc(&[1, 2, 3, P]), "field element is not canonical"),
            (enc(&[P]), enc(&[1, 2, 3]), "operand width does not match the defined field"),
        ] {
            let expected = Err(TxScriptError::InvalidState(reason.to_string()));
            assert_eq!(f.apply(FieldOp::Mul, &scalar, &extension), expected);
            assert_eq!(f.apply(FieldOp::Mul, &extension, &scalar), expected);
        }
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
        let moduli: Vec<BigUint> = [3u64, 15, 251, 65537, (1 << 31) - 1, 15 * (1 << 27) + 1, 0xffff_ffff_0000_0001, u64::MAX - 58]
            .into_iter()
            .map(BigUint::from)
            .chain([two.pow(64) + 1u8, two.pow(127) - 1u8, two.pow(255) - 19u8, two.pow(100) + 277u32, two.pow(521) - 1u8])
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
        use ark_ff::{BigInteger, Fp2Config, Fp6Config, Fp12Config, PrimeField, UniformRand, Zero};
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
            assert_eq!(f.apply(FieldOp::Mul, &fq6(&a.c0), &fq6(&b.c1)).unwrap(), fq6(&(a.c0 * b.c1)));
            assert_eq!(f.apply(FieldOp::Mul, &fq2(&a.c0.c2), &fq2(&b.c1.c1)).unwrap(), fq2(&(a.c0.c2 * b.c1.c1)));
            let lifted = Fq12::new(Fq6::new(Fq2::new(s, Fq::zero()), Fq2::zero(), Fq2::zero()), Fq6::zero());
            assert_eq!(f.apply(FieldOp::Mul, &fq(&s), &fq12(&a)).unwrap(), fq12(&(lifted * a)));
        }
    }

    #[test]
    fn matches_risc0_baby_bear_extension() {
        use risc0_core::field::baby_bear::{Elem, ExtElem, P as BP};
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
        }
    }

    // The modulus of the base field of BLS12-381 in hexadecimal. See RFC 9380, section 8.8.1.
    const BLS12_381_P: &[u8] = b"1a0111ea397fe69a4b1ba7b6434bacd764774b84f38512bf6730d2a0f6b0f6241eabfffeb153ffffb9feffffffffaaab";

    #[test]
    fn every_size_agrees_with_the_biguint_reference() {
        let (one, two) = (BigUint::from(1u8), BigUint::from(2u8));
        let mut rng = StdRng::seed_from_u64(13);
        let mut moduli: Vec<BigUint> =
            [3, P as u64, 15 * (1 << 27) + 1, 0xffff_ffff_0000_0001].into_iter().map(BigUint::from).collect();
        moduli.extend([two.pow(255) - 19u8, BigUint::parse_bytes(BLS12_381_P, 16).unwrap()]);
        // For each size: the smallest modulus that uses it, and the modulus with all bits set.
        let mut previous = 1u32;
        for &size in SIZES {
            moduli.extend([two.pow(previous) + 1u8, two.pow(size as u32) - 1u8]);
            previous = size as u32;
        }
        for bits in [65u32, 100, 191, 254, 321, 383, 500, 700, 1000] {
            let v = BigUint::from_bytes_le(&(0..128).map(|_| rng.r#gen::<u8>()).collect::<Vec<_>>());
            moduli.push((v % two.pow(bits - 1)) | two.pow(bits - 1) | &one);
        }
        for p in &moduli {
            // A debug build is slow for a large modulus. Thus, a large modulus gets a smaller tower and fewer rounds.
            let small = p.bits() <= 512;
            let mut levels = [vec![2u8], random_element(&mut rng, p, 2)].concat();
            if small {
                levels.extend([vec![3u8], random_element(&mut rng, p, 6)].concat());
            }
            let bytes = p.to_bytes_le();
            let (field, big) = (Field::define(&bytes, &levels).unwrap(), Tower::new(p.clone(), &levels).unwrap());
            // The modulus uses the first size that is not smaller than the modulus. The price to define Z_p uses this size.
            let size = *SIZES.iter().find(|size| p.bits() as usize <= **size).unwrap();
            assert_eq!(field.size(), size, "p {p}");
            let limbs = (size / 64) as u64;
            assert_eq!(Field::define_units(&bytes, 0), DEFINE_UNITS_PER_SQUARE_LIMB * limbs * limbs, "p {p}");
            let edges = [BigUint::ZERO, one.clone(), p - 1u8];
            let pairs: &[(usize, usize)] = if small { &[(1, 1), (2, 2), (6, 6), (1, 6), (6, 2)] } else { &[(1, 1), (2, 2), (1, 2)] };
            for i in 0..if small { 60 } else { 12 } {
                for &(da, db) in pairs {
                    let mut pick = |k: usize, d: usize| match i < 9 {
                        true => encode(p, &vec![edges[k % 3].clone(); d]),
                        false => random_element(&mut rng, p, d),
                    };
                    let (a, b) = (pick(i / 3, da), pick(i, db));
                    for op in [FieldOp::Add, FieldOp::Sub, FieldOp::Mul] {
                        assert_eq!(field.apply(op, &a, &b).unwrap(), big.apply(op, &a, &b).unwrap(), "p {p}");
                        assert_eq!(field.units(op, a.len()).unwrap(), big.units(op, a.len()).unwrap(), "p {p}");
                    }
                }
            }
            let w = width_of(p);
            for not_canonical in [limb(p, w), vec![0xff; w]] {
                assert!(field.apply(FieldOp::Add, &not_canonical, &limb(&one, w)).is_err(), "p {p}");
                assert!(big.apply(FieldOp::Add, &not_canonical, &limb(&one, w)).is_err(), "p {p}");
            }
        }
        assert!(SIZES.windows(2).all(|pair| pair[0] < pair[1]) && SIZES.iter().all(|size| size % 64 == 0));
        assert_eq!((SIZES[0], SIZES[SIZES.len() - 1]), (64, 4096));
    }

    #[test]
    fn rejects_an_unsupported_modulus() {
        let two = BigUint::from(2u8);
        let rejected = [
            BigUint::ZERO,
            BigUint::from(1u8),
            two.clone(),
            BigUint::from(4u8),
            BigUint::from(1u64 << 32),
            two.pow(64),
            two.pow(80) * 3u8,
            two.pow(300) * 6u8,
            two.pow(4096) + 1u8,
            two.pow(8192) - 1u8,
        ];
        for p in &rejected {
            assert!(Field::define(&p.to_bytes_le(), &[]).is_err(), "p {p}");
            assert_eq!(Field::define_units(&p.to_bytes_le(), 26), 0, "p {p}");
        }
        assert!(Field::define(&[], &[]).is_err());
        // Zero bytes after the most significant byte do not change the modulus.
        let padded = Field::define(&[3, 0, 0], &[]).unwrap();
        assert_eq!(padded.apply(FieldOp::Add, &[2], &[2]).unwrap(), [1]);
        assert_eq!(Field::define_units(&[3, 0, 0], 0), Field::define_units(&[3], 0));
    }

    #[test]
    fn prices_follow_the_size_of_the_modulus() {
        let two = BigUint::from(2u8);
        // The modulus, then the prices of an addition, of a multiplication and of the definition of Z_p.
        let cases = [
            (BigUint::from(3u8), 1_612, 1_827, 6_000),
            (BigUint::from(P), 1_612, 1_827, 6_000),
            (two.pow(64) - 1u8, 1_612, 1_827, 6_000),
            (two.pow(64) + 1u8, 1_847, 2_182, 24_000),
            (two.pow(255) - 19u8, 2_671, 3_372, 96_000),
            (BigUint::parse_bytes(BLS12_381_P, 16).unwrap(), 3_967, 5_202, 216_000),
            (two.pow(385) + 1u8, 4_792, 6_357, 294_000),
            (two.pow(4096) - 1u8, 246_871, 336_672, 24_576_000),
        ];
        for (p, add, mul, define) in cases {
            let (bytes, width) = (p.to_bytes_le(), width_of(&p));
            let field = Field::define(&bytes, &[]).unwrap();
            assert_eq!(field.units(FieldOp::Add, width).unwrap(), add, "p {p}");
            assert_eq!(field.units(FieldOp::Sub, width).unwrap(), add, "p {p}");
            assert_eq!(field.units(FieldOp::Mul, width).unwrap(), mul, "p {p}");
            assert_eq!(Field::define_units(&bytes, 0), define, "p {p}");
        }
        // A tower element has more than one base number. An element with 2 base numbers needs 5 base multiplications.
        // A QM31 element has 4 base numbers and needs 25 base multiplications.
        let qm31 = m31_tower();
        assert_eq!(qm31.units(FieldOp::Add, 8).unwrap(), 1_060 + 2 * 552);
        assert_eq!(qm31.units(FieldOp::Mul, 8).unwrap(), 1_020 + 2 * 687 + 5 * 120);
        assert_eq!(qm31.units(FieldOp::Sub, 16).unwrap(), 1_060 + 4 * 552);
        assert_eq!(qm31.units(FieldOp::Mul, 16).unwrap(), 1_020 + 4 * 687 + 25 * 120);
        // The description of the QM31 tower has 7 coefficients.
        assert_eq!(Field::define_units(&P.to_le_bytes(), m31_levels().len()), 6_000 + 7 * 525);
    }

    /// This benchmark measures BN254 tower operations on each base-field backend and on the Arkworks `Fq12` type.
    #[test]
    #[ignore = "benchmark: cargo test --release -p kaspa-txscript --lib bn254_backend_speed -- --ignored --nocapture"]
    fn bn254_backend_speed() {
        use ark_bn254::{Fq, Fq12};
        use ark_ff::{BigInt, BigInteger, Field as _, PrimeField};
        struct Ark;
        impl Base for Ark {
            type E = Fq;
            fn width(&self) -> usize {
                32
            }
            fn limbs(&self) -> u64 {
                4
            }
            fn decode(&self, bytes: &[u8]) -> Option<Fq> {
                let mut limbs = [0u64; 4];
                limbs.iter_mut().zip(bytes.chunks(8)).for_each(|(l, c)| *l = u64::from_le_bytes(c.try_into().unwrap()));
                Fq::from_bigint(BigInt(limbs))
            }
            fn encode(&self, e: &Fq, out: &mut Vec<u8>) {
                out.extend(e.into_bigint().0.iter().flat_map(|l| l.to_le_bytes()));
            }
            fn zero(&self) -> Fq {
                Fq::from(0u8)
            }
            fn add(&self, a: &Fq, b: &Fq) -> Fq {
                *a + *b
            }
            fn sub(&self, a: &Fq, b: &Fq) -> Fq {
                *a - *b
            }
            fn mul(&self, a: &Fq, b: &Fq) -> Fq {
                *a * *b
            }
        }

        let p = BigUint::from_bytes_le(&Fq::MODULUS.to_bytes_le());
        let small =
            |v: &[u32], d: usize| encode(&p, &(0..d).map(|i| BigUint::from(v.get(i).copied().unwrap_or(0))).collect::<Vec<_>>());
        // u^2 = -1, v^3 = 9 + u, w^2 = v
        let levels =
            [vec![2], encode(&p, &[&p - 1u8, BigUint::ZERO]), vec![3], small(&[9, 1], 6), vec![2], small(&[0, 0, 1], 12)].concat();
        let big = Tower::new(p.clone(), &levels).unwrap();
        let mont = Tower::new(Mont::<{ U256::LIMBS }>::new(&p.to_bytes_le()), &levels).unwrap();
        let ark = Tower::new(Ark, &levels).unwrap();
        let native = |op: FieldOp, a: &[u8], b: &[u8]| {
            let dec = |x: &[u8]| Fq12::from_base_prime_field_elems(x.chunks(32).map(|c| Ark.decode(c).unwrap())).unwrap();
            let (a, b) = (dec(a), dec(b));
            let r = match op {
                FieldOp::Add => a + b,
                FieldOp::Sub => a - b,
                FieldOp::Mul => a * b,
            };
            let mut out = vec![];
            r.to_base_prime_field_elements().for_each(|c| Ark.encode(&c, &mut out));
            out
        };

        let mut rng = StdRng::seed_from_u64(1);
        for (name, op, d) in
            [("Fq12 mul", FieldOp::Mul, 12), ("Fq12 add", FieldOp::Add, 12), ("Fq2 mul", FieldOp::Mul, 2), ("Fq mul", FieldOp::Mul, 1)]
        {
            let pairs: Vec<_> = (0..64).map(|_| (random_element(&mut rng, &p, d), random_element(&mut rng, &p, d))).collect();
            for (a, b) in &pairs {
                let expected = big.apply(op, a, b).unwrap();
                assert_eq!(mont.apply(op, a, b).unwrap(), expected);
                assert_eq!(ark.apply(op, a, b).unwrap(), expected);
                assert!(d != 12 || native(op, a, b) == expected);
            }
            type Apply<'a> = &'a dyn Fn(&[u8], &[u8]) -> Vec<u8>;
            let time = |f: Apply| {
                let (start, mut rounds) = (std::time::Instant::now(), 0u32);
                while start.elapsed().as_millis() < 300 {
                    pairs.iter().for_each(|(a, b)| drop(std::hint::black_box(f(std::hint::black_box(a), b))));
                    rounds += 1;
                }
                start.elapsed().as_nanos() as f64 / (rounds as f64 * pairs.len() as f64)
            };
            let b = time(&|a, b| big.apply(op, a, b).unwrap());
            let m = time(&|a, b| mont.apply(op, a, b).unwrap());
            let a = time(&|a, b| ark.apply(op, a, b).unwrap());
            let n = (d == 12).then(|| time(&|a, b| native(op, a, b)));
            println!(
                "{name:8}  BigUint {b:8.0} ns | Montgomery {m:7.0} ns ({:5.1}x) | Arkworks base {a:7.0} ns ({:5.1}x) | native Arkworks {}",
                b / m,
                b / a,
                n.map_or("-".to_string(), |n| format!("{n:7.0} ns ({:5.1}x)", b / n)),
            );
        }
    }

    #[test]
    fn quadratic_mul_handles_sparse_reduction_terms() {
        // (1 + 2*x)(3 + 4*x) = 3 + 10*x + 8*x^2 before reduction modulo 17.
        for (constant, linear, expected) in [(0, 0, [3u8, 10]), (5, 0, [9, 10]), (0, 7, [3, 15]), (5, 7, [9, 15])] {
            let f = Field::define(&[17], &[2, constant, linear]).unwrap();
            assert_eq!(f.apply(FieldOp::Mul, &[1, 2], &[3, 4]).unwrap(), expected, "reduction coefficients [{constant}, {linear}]");
        }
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
        }
    }
}
