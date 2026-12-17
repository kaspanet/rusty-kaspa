pub const WORD_SIZE: usize = 32;
pub const DIGIT_BITS: usize = 5;
pub const CHAINS: usize = DigitWidth::<DIGIT_BITS>::CHAINS;
pub const MAX_DIGIT: usize = DigitWidth::<DIGIT_BITS>::MAX_DIGIT;
pub const CHAIN_KEY_CONTEXT: &str = "Kaspa WOTS+C BLAKE3 chain key v1";

pub struct DigitWidth<const BITS: usize>;

impl<const BITS: usize> DigitWidth<BITS> {
    pub const CHAINS: usize = (WORD_SIZE * 8).div_ceil(BITS);
    pub const MAX_DIGIT: usize = (1 << BITS) - 1;
}
