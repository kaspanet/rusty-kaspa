use crate::{MAX_SCRIPT_ELEMENT_SIZE, TxScriptError};
use core::cell::Cell;
use core::fmt::{self, Debug};
use core::iter;
use kaspa_hashes::Hash;
use kaspa_txscript_errors::SerializationError;
use smallvec::SmallVec;
use std::cmp::Ordering;
use std::num::TryFromIntError;
use std::ops::{Deref, Index};

#[derive(PartialEq, Eq, Debug, Default, PartialOrd, Ord)]
pub(crate) struct SizedEncodeInt<const LEN: usize>(pub(crate) i64);

impl<const LEN: usize> From<i64> for SizedEncodeInt<LEN> {
    fn from(value: i64) -> Self {
        SizedEncodeInt(value)
    }
}

impl<const LEN: usize> From<i32> for SizedEncodeInt<LEN> {
    fn from(value: i32) -> Self {
        SizedEncodeInt(value as i64)
    }
}

impl<const LEN: usize> TryFrom<SizedEncodeInt<LEN>> for i32 {
    type Error = TryFromIntError;

    fn try_from(value: SizedEncodeInt<LEN>) -> Result<Self, Self::Error> {
        value.0.try_into()
    }
}

impl<const LEN: usize> PartialEq<i64> for SizedEncodeInt<LEN> {
    fn eq(&self, other: &i64) -> bool {
        self.0 == *other
    }
}

impl<const LEN: usize> PartialOrd<i64> for SizedEncodeInt<LEN> {
    fn partial_cmp(&self, other: &i64) -> Option<Ordering> {
        self.0.partial_cmp(other)
    }
}

impl<const LEN: usize> Deref for SizedEncodeInt<LEN> {
    type Target = i64;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl<const LEN: usize> From<SizedEncodeInt<LEN>> for i64 {
    fn from(value: SizedEncodeInt<LEN>) -> Self {
        value.0
    }
}

#[inline]
fn total_bytes(items: &[StackEntry]) -> usize {
    items.iter().map(|item| item.len()).sum()
}

/// A script stack item with lazily cached boolean conversion.
#[derive(Clone, Default)]
pub struct StackEntry {
    bytes: SmallVec<[u8; 8]>,
    is_truthy: Cell<Option<bool>>,
}

impl StackEntry {
    /// Return the Script boolean value, calculating it on first use.
    #[inline]
    pub fn is_truthy(&self) -> bool {
        if let Some(value) = self.is_truthy.get() {
            return value;
        }

        let value = self.bytes.split_last().is_some_and(|(&last, prefix)| last & 0x7f != 0 || prefix.iter().any(|&byte| byte != 0));
        self.is_truthy.set(Some(value));
        value
    }

    pub fn as_slice(&self) -> &[u8] {
        self.bytes.as_slice()
    }

    /// Consume this entry to allow its bytes to be modified independently of the cache.
    pub fn into_smallvec(self) -> SmallVec<[u8; 8]> {
        self.bytes
    }

    pub fn into_vec(self) -> Vec<u8> {
        self.bytes.into_vec()
    }
}

impl Deref for StackEntry {
    type Target = [u8];

    fn deref(&self) -> &Self::Target {
        self.as_slice()
    }
}

impl AsRef<[u8]> for StackEntry {
    fn as_ref(&self) -> &[u8] {
        self.as_slice()
    }
}

impl Debug for StackEntry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        Debug::fmt(&self.bytes, f)
    }
}

impl PartialEq for StackEntry {
    fn eq(&self, other: &Self) -> bool {
        self.bytes == other.bytes
    }
}

impl Eq for StackEntry {}

impl From<SmallVec<[u8; 8]>> for StackEntry {
    fn from(bytes: SmallVec<[u8; 8]>) -> Self {
        Self { bytes, is_truthy: Cell::new(None) }
    }
}

impl From<&[u8]> for StackEntry {
    fn from(bytes: &[u8]) -> Self {
        SmallVec::from_slice(bytes).into()
    }
}

impl From<Vec<u8>> for StackEntry {
    fn from(bytes: Vec<u8>) -> Self {
        SmallVec::from_vec(bytes).into()
    }
}

impl FromIterator<u8> for StackEntry {
    fn from_iter<I: IntoIterator<Item = u8>>(iter: I) -> Self {
        iter.into_iter().collect::<SmallVec<[u8; 8]>>().into()
    }
}

impl IntoIterator for StackEntry {
    type Item = u8;
    type IntoIter = smallvec::IntoIter<[u8; 8]>;

    fn into_iter(self) -> Self::IntoIter {
        self.into_smallvec().into_iter()
    }
}

#[derive(Clone, Debug)]
pub(crate) struct Stack {
    inner: Vec<StackEntry>,
    pushed_bytes: u64,
}

#[cfg(test)]
impl PartialEq for Stack {
    fn eq(&self, other: &Self) -> bool {
        self.inner == other.inner
    }
}

#[cfg(test)]
impl Eq for Stack {}

impl Deref for Stack {
    type Target = Vec<StackEntry>;

    fn deref(&self) -> &Self::Target {
        &self.inner
    }
}

impl Index<usize> for Stack {
    type Output = StackEntry;

    fn index(&self, index: usize) -> &Self::Output {
        &self.inner[index]
    }
}

#[cfg(test)]
impl From<Vec<StackEntry>> for Stack {
    fn from(inner: Vec<StackEntry>) -> Self {
        Self { inner, pushed_bytes: 0 }
    }
}

#[cfg(test)]
impl From<Vec<Vec<u8>>> for Stack {
    fn from(inner: Vec<Vec<u8>>) -> Self {
        Self::from(inner.into_iter().map(StackEntry::from).collect::<Vec<_>>())
    }
}

impl From<Stack> for Vec<StackEntry> {
    fn from(stack: Stack) -> Self {
        stack.inner
    }
}

pub(crate) trait OpcodeData<T> {
    fn deserialize(&self) -> Result<T, TxScriptError>;
    fn serialize(from: &T) -> Result<Self, SerializationError>
    where
        Self: Sized;
}

#[inline]
pub fn serialize_i64(from: i64, size: Option<usize>) -> Result<StackEntry, SerializationError> {
    let sign = from.signum();
    let mut positive = from.unsigned_abs();
    let mut last_saturated = false;
    let mut number_vec = SmallVec::<[u8; 8]>::with_capacity(size.unwrap_or(8));
    number_vec.extend(iter::from_fn(move || {
        if positive == 0 {
            if last_saturated {
                last_saturated = false;
                Some(0)
            } else {
                None
            }
        } else {
            let value = positive & 0xff;
            last_saturated = (value & 0x80) != 0;
            positive >>= 8;
            Some(value as u8)
        }
    }));

    if let Some(size) = size {
        if number_vec.len() > size {
            return Err(SerializationError::NumberTooLong(from, size));
        }
        number_vec.resize(size, 0);
    }

    if sign == -1 {
        match number_vec.last_mut() {
            Some(num) => *num |= 0x80,
            _ => unreachable!(),
        }
    }
    Ok(number_vec.into())
}

pub fn deserialize_i64(v: &[u8]) -> Result<i64, TxScriptError> {
    match v.len() {
        l if l > size_of::<i64>() => {
            // Numbers are not required to be minimally encoded, but they are still bounded in width.
            Err(TxScriptError::NotMinimalData(format!("numeric value encoded as {v:x?} is longer than 8 bytes")))
        }
        0 => Ok(0),
        _ => {
            let msb = v[v.len() - 1];
            let sign = 1 - 2 * ((msb >> 7) as i64);
            let first_byte = (msb & 0x7f) as i64;
            Ok(v[..v.len() - 1].iter().rev().map(|v| *v as i64).fold(first_byte, |accum, item| (accum << 8) + item) * sign)
        }
    }
}

impl OpcodeData<i64> for StackEntry {
    #[inline]
    fn deserialize(&self) -> Result<i64, TxScriptError> {
        OpcodeData::<SizedEncodeInt<8>>::deserialize(self).map(i64::from)
    }

    #[inline]
    fn serialize(from: &i64) -> Result<Self, SerializationError> {
        OpcodeData::<SizedEncodeInt<8>>::serialize(&(*from).into())
    }
}

impl OpcodeData<i32> for StackEntry {
    #[inline]
    fn deserialize(&self) -> Result<i32, TxScriptError> {
        OpcodeData::<SizedEncodeInt<8>>::deserialize(self)
            .and_then(|v| v.try_into().map_err(|e: TryFromIntError| TxScriptError::NumberTooBig(e.to_string())))
    }

    #[inline]
    fn serialize(from: &i32) -> Result<Self, SerializationError> {
        OpcodeData::<SizedEncodeInt<4>>::serialize(&(*from).into())
    }
}

impl<const LEN: usize> OpcodeData<SizedEncodeInt<LEN>> for StackEntry {
    #[inline]
    fn deserialize(&self) -> Result<SizedEncodeInt<LEN>, TxScriptError> {
        match self.len() > LEN {
            true => Err(TxScriptError::NumberTooBig(format!(
                "numeric value encoded as {:x?} is {} bytes which exceeds the max allowed of {}",
                self,
                self.len(),
                LEN
            ))),
            false => deserialize_i64(self).map(SizedEncodeInt::<LEN>),
        }
    }

    #[inline]
    fn serialize(from: &SizedEncodeInt<LEN>) -> Result<Self, SerializationError> {
        let bytes = serialize_i64(from.0, None)?;
        if bytes.len() > LEN {
            return Err(SerializationError::NumberTooLong(from.0, LEN));
        }
        Ok(bytes)
    }
}

impl OpcodeData<bool> for StackEntry {
    #[inline]
    fn deserialize(&self) -> Result<bool, TxScriptError> {
        Ok(self.is_truthy())
    }

    #[inline]
    fn serialize(from: &bool) -> Result<Self, SerializationError> {
        Ok(match from {
            true => Self::from(&[1][..]),
            false => Self::default(),
        })
    }
}

#[cfg(test)]
impl<T> OpcodeData<T> for Vec<u8>
where
    StackEntry: OpcodeData<T>,
{
    #[inline]
    fn deserialize(&self) -> Result<T, TxScriptError> {
        <StackEntry as OpcodeData<T>>::deserialize(&StackEntry::from(self.as_slice()))
    }

    #[inline]
    fn serialize(from: &T) -> Result<Self, SerializationError> {
        <StackEntry as OpcodeData<T>>::serialize(from).map(|v| v.into_vec())
    }
}

impl OpcodeData<Hash> for StackEntry {
    #[inline]
    fn deserialize(&self) -> Result<Hash, TxScriptError> {
        Hash::try_from_slice(self).map_err(|_| TxScriptError::InvalidLengthOfBlockHash(self.len()))
    }

    #[inline]
    fn serialize(from: &Hash) -> Result<Self, SerializationError> {
        Ok(from.as_bytes().as_slice().into())
    }
}

impl Stack {
    pub(crate) fn new(inner: Vec<StackEntry>) -> Self {
        Self { inner, pushed_bytes: 0 }
    }

    #[inline]
    fn add_pushed_bytes(&mut self, bytes: usize) {
        self.pushed_bytes = self.pushed_bytes.checked_add(bytes as u64).expect("stack pushed-bytes accounting should never overflow");
    }

    /// Returns the bytes pushed since the previous call and resets the counter.
    #[inline]
    pub fn pop_pushed_bytes(&mut self) -> u64 {
        std::mem::take(&mut self.pushed_bytes)
    }

    #[inline]
    pub fn insert(&mut self, index: usize, element: StackEntry) -> Result<(), TxScriptError> {
        if element.len() > MAX_SCRIPT_ELEMENT_SIZE {
            return Err(TxScriptError::ElementTooBig(element.len(), MAX_SCRIPT_ELEMENT_SIZE));
        }
        self.add_pushed_bytes(element.len());
        self.inner.insert(index, element);
        Ok(())
    }

    #[cfg(test)]
    pub(crate) fn inner(&self) -> &[StackEntry] {
        &self.inner
    }

    #[inline]
    pub fn pop_items<const SIZE: usize, T: Debug>(&mut self) -> Result<[T; SIZE], TxScriptError>
    where
        StackEntry: OpcodeData<T>,
    {
        if self.len() < SIZE {
            return Err(TxScriptError::InvalidStackOperation(SIZE, self.len()));
        }
        Ok(<[T; SIZE]>::try_from(
            self.inner.split_off(self.len() - SIZE).iter().map(|v| v.deserialize()).collect::<Result<Vec<T>, _>>()?,
        )
        .expect("Already exact item"))
    }

    #[inline]
    pub fn pop_raw<const SIZE: usize>(&mut self) -> Result<[StackEntry; SIZE], TxScriptError> {
        if self.len() < SIZE {
            return Err(TxScriptError::InvalidStackOperation(SIZE, self.len()));
        }
        Ok(<[StackEntry; SIZE]>::try_from(self.inner.split_off(self.len() - SIZE)).expect("Already exact item"))
    }

    #[inline]
    pub fn pop_raw_bytes<const SIZE: usize>(&mut self) -> Result<[SmallVec<[u8; 8]>; SIZE], TxScriptError> {
        self.pop_raw().map(|entries| entries.map(StackEntry::into_smallvec))
    }

    #[inline]
    pub fn peek_raw<const SIZE: usize>(&self) -> Result<&[StackEntry; SIZE], TxScriptError> {
        self.inner.last_chunk().ok_or_else(|| TxScriptError::InvalidStackOperation(SIZE, self.len()))
    }

    #[inline]
    pub fn push_item<T: Debug>(&mut self, item: T) -> Result<(), TxScriptError>
    where
        StackEntry: OpcodeData<T>,
    {
        let v: StackEntry = OpcodeData::serialize(&item)?;
        self.add_pushed_bytes(v.len());
        Vec::push(&mut self.inner, v);
        Ok(())
    }

    #[inline]
    pub fn push_item_unmetered<T: Debug>(&mut self, item: T) -> Result<(), TxScriptError>
    where
        StackEntry: OpcodeData<T>,
    {
        let v: StackEntry = OpcodeData::serialize(&item)?;
        Vec::push(&mut self.inner, v);
        Ok(())
    }

    #[inline]
    pub fn drop_items<const SIZE: usize>(&mut self) -> Result<(), TxScriptError> {
        match self.len() >= SIZE {
            true => {
                self.inner.truncate(self.len() - SIZE);
                Ok(())
            }
            false => Err(TxScriptError::InvalidStackOperation(SIZE, self.len())),
        }
    }

    #[inline]
    pub fn dup_items<const SIZE: usize>(&mut self) -> Result<(), TxScriptError> {
        match self.len() >= SIZE {
            true => {
                let added_bytes = total_bytes(&self.inner[self.len() - SIZE..]);
                self.add_pushed_bytes(added_bytes);
                self.inner.extend_from_within(self.len() - SIZE..);
                Ok(())
            }
            false => Err(TxScriptError::InvalidStackOperation(SIZE, self.len())),
        }
    }

    #[inline]
    pub fn over_items<const SIZE: usize>(&mut self) -> Result<(), TxScriptError> {
        match self.len() >= 2 * SIZE {
            true => {
                let added_bytes = total_bytes(&self.inner[self.len() - 2 * SIZE..self.len() - SIZE]);
                self.add_pushed_bytes(added_bytes);
                self.inner.extend_from_within(self.len() - 2 * SIZE..self.len() - SIZE);
                Ok(())
            }
            false => Err(TxScriptError::InvalidStackOperation(2 * SIZE, self.len())),
        }
    }

    #[inline]
    pub fn rot_items<const SIZE: usize>(&mut self) -> Result<(), TxScriptError> {
        match self.len() >= 3 * SIZE {
            true => {
                // Rotate the trailing `3 * SIZE` frame left by `SIZE`, moving the oldest group to the top.
                //
                // SIZE = 1:
                //   stack: [a, b, c, d, e, f]
                //                   [d, e, f]
                //                    << 1
                //       -> [a, b, c, e, f, d]
                //
                // SIZE = 2:
                //   stack: [a, b, c, d, e, f]
                //          [a, b, c, d, e, f]
                //           << 2
                //       -> [c, d, e, f, a, b]
                let len = self.len();
                self.inner[len - 3 * SIZE..].rotate_left(SIZE);
                Ok(())
            }
            false => Err(TxScriptError::InvalidStackOperation(3 * SIZE, self.len())),
        }
    }

    #[inline]
    pub fn swap_items<const SIZE: usize>(&mut self) -> Result<(), TxScriptError> {
        match self.len() >= 2 * SIZE {
            true => {
                // Rotate the trailing `2 * SIZE` frame left by `SIZE`, swapping the top two groups.
                //
                // SIZE = 1:
                //   stack: [a, b, c, d]
                //                [c, d]
                //                 << 1
                //       -> [a, b, d, c]
                //
                // SIZE = 2:
                //   stack: [a, b, c, d, e, f]
                //                [c, d, e, f]
                //                 << 2
                //       -> [a, b, e, f, c, d]
                let len = self.len();
                self.inner[len - 2 * SIZE..].rotate_left(SIZE);
                Ok(())
            }
            false => Err(TxScriptError::InvalidStackOperation(2 * SIZE, self.len())),
        }
    }

    #[inline]
    pub fn roll(&mut self, loc: usize) -> Result<(), TxScriptError> {
        if loc >= self.len() {
            return Err(TxScriptError::InvalidStackOperation(loc, self.len()));
        }
        if loc == 0 {
            return Ok(());
        }
        let from = self.len() - loc - 1;
        self.inner[from..].rotate_left(1);
        Ok(())
    }

    pub fn clear(&mut self) {
        self.inner.clear()
    }

    pub fn pop(&mut self) -> Result<StackEntry, TxScriptError> {
        self.inner.pop().ok_or(TxScriptError::EmptyStack)
    }

    pub fn split_off(&mut self, at: usize) -> Vec<StackEntry> {
        self.inner.split_off(at)
    }

    pub fn push(&mut self, item: StackEntry) -> Result<(), TxScriptError> {
        if item.len() > MAX_SCRIPT_ELEMENT_SIZE {
            return Err(TxScriptError::ElementTooBig(item.len(), MAX_SCRIPT_ELEMENT_SIZE));
        }
        self.add_pushed_bytes(item.len());
        self.inner.push(item);
        Ok(())
    }

    pub fn push_unmetered(&mut self, item: StackEntry) -> Result<(), TxScriptError> {
        if item.len() > MAX_SCRIPT_ELEMENT_SIZE {
            return Err(TxScriptError::ElementTooBig(item.len(), MAX_SCRIPT_ELEMENT_SIZE));
        }
        self.inner.push(item);
        Ok(())
    }

    pub fn remove(&mut self, index: usize) -> StackEntry {
        self.inner.remove(index)
    }
}

#[cfg(test)]
mod tests {
    use super::{OpcodeData, StackEntry};
    use crate::data_stack::{SizedEncodeInt, serialize_i64};
    use kaspa_txscript_errors::{SerializationError, TxScriptError};
    use kaspa_utils::hex::FromHex;

    #[test]
    fn truthiness_is_cached_lazily() {
        for (bytes, expected) in [(&[][..], false), (&[0, 0, 0], false), (&[0, 0x80], false), (&[0x80, 0], true), (&[1], true)] {
            let entry = StackEntry::from(bytes);
            let uncached = entry.clone();
            assert_eq!(entry.is_truthy.get(), None);
            assert_eq!(OpcodeData::<bool>::deserialize(&entry).unwrap(), expected);
            assert_eq!(entry.is_truthy.get(), Some(expected));
            assert_eq!(entry.is_truthy(), expected);
            assert_eq!(entry.clone().is_truthy.get(), Some(expected));
            assert_eq!(uncached.is_truthy.get(), None);
            assert_eq!(entry, uncached);
        }
    }

    // TestScriptNumBytes
    #[test]
    fn test_serialize() {
        struct TestCase {
            num: i64,
            serialized: Vec<u8>,
        }

        let tests = vec![
            TestCase { num: 0, serialized: vec![] },
            TestCase { num: 1, serialized: Vec::from_hex("01").expect("failed parsing hex") },
            TestCase { num: -1, serialized: Vec::from_hex("81").expect("failed parsing hex") },
            TestCase { num: 127, serialized: Vec::from_hex("7f").expect("failed parsing hex") },
            TestCase { num: -127, serialized: Vec::from_hex("ff").expect("failed parsing hex") },
            TestCase { num: 128, serialized: Vec::from_hex("8000").expect("failed parsing hex") },
            TestCase { num: -128, serialized: Vec::from_hex("8080").expect("failed parsing hex") },
            TestCase { num: 129, serialized: Vec::from_hex("8100").expect("failed parsing hex") },
            TestCase { num: -129, serialized: Vec::from_hex("8180").expect("failed parsing hex") },
            TestCase { num: 256, serialized: Vec::from_hex("0001").expect("failed parsing hex") },
            TestCase { num: -256, serialized: Vec::from_hex("0081").expect("failed parsing hex") },
            TestCase { num: 32767, serialized: Vec::from_hex("ff7f").expect("failed parsing hex") },
            TestCase { num: -32767, serialized: Vec::from_hex("ffff").expect("failed parsing hex") },
            TestCase { num: 32768, serialized: Vec::from_hex("008000").expect("failed parsing hex") },
            TestCase { num: -32768, serialized: Vec::from_hex("008080").expect("failed parsing hex") },
            TestCase { num: 65535, serialized: Vec::from_hex("ffff00").expect("failed parsing hex") },
            TestCase { num: -65535, serialized: Vec::from_hex("ffff80").expect("failed parsing hex") },
            TestCase { num: 524288, serialized: Vec::from_hex("000008").expect("failed parsing hex") },
            TestCase { num: -524288, serialized: Vec::from_hex("000088").expect("failed parsing hex") },
            TestCase { num: 7340032, serialized: Vec::from_hex("000070").expect("failed parsing hex") },
            TestCase { num: -7340032, serialized: Vec::from_hex("0000f0").expect("failed parsing hex") },
            TestCase { num: 8388608, serialized: Vec::from_hex("00008000").expect("failed parsing hex") },
            TestCase { num: -8388608, serialized: Vec::from_hex("00008080").expect("failed parsing hex") },
            TestCase { num: 2147483647, serialized: Vec::from_hex("ffffff7f").expect("failed parsing hex") },
            TestCase { num: -2147483647, serialized: Vec::from_hex("ffffffff").expect("failed parsing hex") },
            // Values that are out of range for data that is interpreted as
            // numbers before KIP-10 enabled, but are allowed as the result of numeric operations.
            TestCase { num: 2147483648, serialized: Vec::from_hex("0000008000").expect("failed parsing hex") },
            TestCase { num: -2147483648, serialized: Vec::from_hex("0000008080").expect("failed parsing hex") },
            TestCase { num: 2415919104, serialized: Vec::from_hex("0000009000").expect("failed parsing hex") },
            TestCase { num: -2415919104, serialized: Vec::from_hex("0000009080").expect("failed parsing hex") },
            TestCase { num: 4294967295, serialized: Vec::from_hex("ffffffff00").expect("failed parsing hex") },
            TestCase { num: -4294967295, serialized: Vec::from_hex("ffffffff80").expect("failed parsing hex") },
            TestCase { num: 4294967296, serialized: Vec::from_hex("0000000001").expect("failed parsing hex") },
            TestCase { num: -4294967296, serialized: Vec::from_hex("0000000081").expect("failed parsing hex") },
            TestCase { num: 281474976710655, serialized: Vec::from_hex("ffffffffffff00").expect("failed parsing hex") },
            TestCase { num: -281474976710655, serialized: Vec::from_hex("ffffffffffff80").expect("failed parsing hex") },
            TestCase { num: 72057594037927935, serialized: Vec::from_hex("ffffffffffffff00").expect("failed parsing hex") },
            TestCase { num: -72057594037927935, serialized: Vec::from_hex("ffffffffffffff80").expect("failed parsing hex") },
            TestCase { num: 9223372036854775807, serialized: Vec::from_hex("ffffffffffffff7f").expect("failed parsing hex") },
            TestCase { num: -9223372036854775807, serialized: Vec::from_hex("ffffffffffffffff").expect("failed parsing hex") },
        ];

        for test in tests {
            let serialized: Vec<u8> = OpcodeData::<i64>::serialize(&test.num).unwrap();
            assert_eq!(serialized, test.serialized);
            assert_eq!(serialize_i64(test.num, Some(test.serialized.len())).unwrap().into_vec(), test.serialized);
            if !test.serialized.is_empty() {
                serialize_i64(test.num, Some(test.serialized.len() - 1)).unwrap_err();
                // The default i64 serialization is minimal and cannot be encoded with less bytes.
            }
        }

        // special case 9-byte i64
        let r: Result<Vec<u8>, _> = OpcodeData::<i64>::serialize(&-9223372036854775808);
        assert_eq!(r, Err(SerializationError::NumberTooLong(-9223372036854775808, 8)));
    }

    // TestMakeScriptNum
    #[test]
    fn test_deserialize() {
        struct TestCase<T> {
            serialized: Vec<u8>,
            result: Result<T, TxScriptError>,
        }

        let tests = vec![
            // Negative zero decodes as zero.
            TestCase::<i64> { serialized: Vec::from_hex("80").expect("failed parsing hex"), result: Ok(0) },
            // Minimally encoded valid values. Should not error and return expected integral number.
            TestCase::<i64> { serialized: vec![], result: Ok(0) },
            TestCase::<i64> { serialized: Vec::from_hex("01").expect("failed parsing hex"), result: Ok(1) },
            TestCase::<i64> { serialized: Vec::from_hex("81").expect("failed parsing hex"), result: Ok(-1) },
            TestCase::<i64> { serialized: Vec::from_hex("7f").expect("failed parsing hex"), result: Ok(127) },
            TestCase::<i64> { serialized: Vec::from_hex("ff").expect("failed parsing hex"), result: Ok(-127) },
            TestCase::<i64> { serialized: Vec::from_hex("8000").expect("failed parsing hex"), result: Ok(128) },
            TestCase::<i64> { serialized: Vec::from_hex("8080").expect("failed parsing hex"), result: Ok(-128) },
            TestCase::<i64> { serialized: Vec::from_hex("8100").expect("failed parsing hex"), result: Ok(129) },
            TestCase::<i64> { serialized: Vec::from_hex("8180").expect("failed parsing hex"), result: Ok(-129) },
            TestCase::<i64> { serialized: Vec::from_hex("0001").expect("failed parsing hex"), result: Ok(256) },
            TestCase::<i64> { serialized: Vec::from_hex("0081").expect("failed parsing hex"), result: Ok(-256) },
            TestCase::<i64> { serialized: Vec::from_hex("ff7f").expect("failed parsing hex"), result: Ok(32767) },
            TestCase::<i64> { serialized: Vec::from_hex("ffff").expect("failed parsing hex"), result: Ok(-32767) },
            TestCase::<i64> { serialized: Vec::from_hex("008000").expect("failed parsing hex"), result: Ok(32768) },
            TestCase::<i64> { serialized: Vec::from_hex("008080").expect("failed parsing hex"), result: Ok(-32768) },
            TestCase::<i64> { serialized: Vec::from_hex("ffff00").expect("failed parsing hex"), result: Ok(65535) },
            TestCase::<i64> { serialized: Vec::from_hex("ffff80").expect("failed parsing hex"), result: Ok(-65535) },
            TestCase::<i64> { serialized: Vec::from_hex("000008").expect("failed parsing hex"), result: Ok(524288) },
            TestCase::<i64> { serialized: Vec::from_hex("000088").expect("failed parsing hex"), result: Ok(-524288) },
            TestCase::<i64> { serialized: Vec::from_hex("000070").expect("failed parsing hex"), result: Ok(7340032) },
            TestCase::<i64> { serialized: Vec::from_hex("0000f0").expect("failed parsing hex"), result: Ok(-7340032) },
            TestCase::<i64> { serialized: Vec::from_hex("00008000").expect("failed parsing hex"), result: Ok(8388608) },
            TestCase::<i64> { serialized: Vec::from_hex("00008080").expect("failed parsing hex"), result: Ok(-8388608) },
            TestCase::<i64> { serialized: Vec::from_hex("ffffff7f").expect("failed parsing hex"), result: Ok(2147483647) },
            TestCase::<i64> { serialized: Vec::from_hex("ffffffff").expect("failed parsing hex"), result: Ok(-2147483647) },
            // Non-minimally encoded, but otherwise valid values. Decode to the number they encode.
            TestCase::<i64> { serialized: Vec::from_hex("00").expect("failed parsing hex"), result: Ok(0) },
            TestCase::<i64> { serialized: Vec::from_hex("0100").expect("failed parsing hex"), result: Ok(1) },
            TestCase::<i64> { serialized: Vec::from_hex("7f00").expect("failed parsing hex"), result: Ok(127) },
            TestCase::<i64> { serialized: Vec::from_hex("800000").expect("failed parsing hex"), result: Ok(128) },
            TestCase::<i64> { serialized: Vec::from_hex("810000").expect("failed parsing hex"), result: Ok(129) },
            TestCase::<i64> { serialized: Vec::from_hex("000100").expect("failed parsing hex"), result: Ok(256) },
            TestCase::<i64> { serialized: Vec::from_hex("ff7f00").expect("failed parsing hex"), result: Ok(32767) },
            TestCase::<i64> { serialized: Vec::from_hex("00800000").expect("failed parsing hex"), result: Ok(32768) },
            TestCase::<i64> { serialized: Vec::from_hex("ffff0000").expect("failed parsing hex"), result: Ok(65535) },
            TestCase::<i64> { serialized: Vec::from_hex("00000800").expect("failed parsing hex"), result: Ok(524288) },
            TestCase::<i64> { serialized: Vec::from_hex("00007000").expect("failed parsing hex"), result: Ok(7340032) },
            // Values above 8 bytes should always return error
        ];
        let kip10_tests = vec![
            TestCase::<i64> { serialized: Vec::from_hex("0000008000").expect("failed parsing hex"), result: Ok(2147483648i64) },
            TestCase::<i64> { serialized: Vec::from_hex("0000008080").expect("failed parsing hex"), result: Ok(-2147483648i64) },
            TestCase::<i64> { serialized: Vec::from_hex("0000009000").expect("failed parsing hex"), result: Ok(2415919104i64) },
            TestCase::<i64> { serialized: Vec::from_hex("0000009080").expect("failed parsing hex"), result: Ok(-2415919104i64) },
            TestCase::<i64> { serialized: Vec::from_hex("ffffffff00").expect("failed parsing hex"), result: Ok(4294967295i64) },
            TestCase::<i64> { serialized: Vec::from_hex("ffffffff80").expect("failed parsing hex"), result: Ok(-4294967295i64) },
            TestCase::<i64> { serialized: Vec::from_hex("0000000001").expect("failed parsing hex"), result: Ok(4294967296i64) },
            TestCase::<i64> { serialized: Vec::from_hex("0000000081").expect("failed parsing hex"), result: Ok(-4294967296i64) },
            TestCase::<i64> {
                serialized: Vec::from_hex("ffffffffffff00").expect("failed parsing hex"),
                result: Ok(281474976710655i64),
            },
            TestCase::<i64> {
                serialized: Vec::from_hex("ffffffffffff80").expect("failed parsing hex"),
                result: Ok(-281474976710655i64),
            },
            TestCase::<i64> {
                serialized: Vec::from_hex("ffffffffffffff00").expect("failed parsing hex"),
                result: Ok(72057594037927935i64),
            },
            TestCase::<i64> {
                serialized: Vec::from_hex("ffffffffffffff80").expect("failed parsing hex"),
                result: Ok(-72057594037927935i64),
            },
            TestCase::<i64> {
                serialized: Vec::from_hex("ffffffffffffff7f").expect("failed parsing hex"),
                result: Ok(9223372036854775807i64),
            },
            TestCase::<i64> {
                serialized: Vec::from_hex("ffffffffffffffff").expect("failed parsing hex"),
                result: Ok(-9223372036854775807i64),
            },
            // Values that are out of range for data that is interpreted as script numbers.
            // Should error and return 0.
            TestCase::<i64> {
                serialized: Vec::from_hex("000000000000008080").expect("failed parsing hex"),
                result: Err(TxScriptError::NumberTooBig(
                    "numeric value encoded as [0, 0, 0, 0, 0, 0, 0, 80, 80] is 9 bytes which exceeds the max allowed of 8".to_string(),
                )),
            },
        ];
        let test_of_size_5 = vec![
            TestCase::<SizedEncodeInt<5>> {
                serialized: Vec::from_hex("ffffffff7f").expect("failed parsing hex"),
                result: Ok(SizedEncodeInt::<5>(549755813887)),
            },
            TestCase::<SizedEncodeInt<5>> {
                serialized: Vec::from_hex("ffffffffff").expect("failed parsing hex"),
                result: Ok(SizedEncodeInt::<5>(-549755813887)),
            },
            TestCase::<SizedEncodeInt<5>> {
                serialized: Vec::from_hex("0009000100").expect("failed parsing hex"),
                result: Ok(SizedEncodeInt::<5>(16779520)),
            },
        ];

        let test_of_size_8 = vec![
            TestCase::<SizedEncodeInt<8>> {
                serialized: Vec::from_hex("ffffffffffffff7f").expect("failed parsing hex"),
                result: Ok(SizedEncodeInt::<8>(i64::MAX)),
            },
            TestCase::<SizedEncodeInt<8>> {
                serialized: Vec::from_hex("ffffffffffffffff").expect("failed parsing hex"),
                result: Ok(SizedEncodeInt::<8>(i64::MIN + 1)),
            },
        ];

        let test_of_size_9 = vec![
            TestCase::<SizedEncodeInt<9>> {
                serialized: Vec::from_hex("ffffffffffffffffff").expect("failed parsing hex"),
                result: Err(TxScriptError::NotMinimalData(
                    "numeric value encoded as [ff, ff, ff, ff, ff, ff, ff, ff, ff] is longer than 8 bytes".to_string(),
                )),
            },
            TestCase::<SizedEncodeInt<9>> {
                serialized: Vec::from_hex("ffffffffffffffff").expect("failed parsing hex"),
                result: Ok(SizedEncodeInt::<9>(i64::MIN + 1)),
            },
        ];

        let test_of_size_10 = vec![TestCase::<SizedEncodeInt<10>> {
            serialized: Vec::from_hex("00000000000000000000").expect("failed parsing hex"),
            result: Err(TxScriptError::NotMinimalData(
                "numeric value encoded as [0, 0, 0, 0, 0, 0, 0, 0, 0, 0] is longer than 8 bytes".to_string(),
            )),
        }];

        let test_bool = vec![
            TestCase::<bool> { serialized: Vec::from_hex("").expect("failed parsing hex"), result: Ok(false) },
            TestCase::<bool> { serialized: Vec::from_hex("00").expect("failed parsing hex"), result: Ok(false) },
            TestCase::<bool> { serialized: Vec::from_hex("0000").expect("failed parsing hex"), result: Ok(false) },
            TestCase::<bool> { serialized: Vec::from_hex("0011").expect("failed parsing hex"), result: Ok(true) },
            TestCase::<bool> { serialized: Vec::from_hex("80").expect("failed parsing hex"), result: Ok(false) }, // Negative zero
            TestCase::<bool> { serialized: Vec::from_hex("8011").expect("failed parsing hex"), result: Ok(true) }, // MSB by itself is negative zero, but the whole number isn't
            TestCase::<bool> { serialized: Vec::from_hex("8080").expect("failed parsing hex"), result: Ok(true) }, // All bytes are negative zeroes by themselves, but the whole number isn't
            TestCase::<bool> { serialized: Vec::from_hex("1234").expect("failed parsing hex"), result: Ok(true) },
            TestCase::<bool> { serialized: Vec::from_hex("ffffffff").expect("failed parsing hex"), result: Ok(true) },
        ];

        for test in tests {
            // Ensure the error code is of the expected type and the error
            // code matches the value specified in the test instance.
            assert_eq!(test.serialized.deserialize(), test.result);
        }

        for test in test_of_size_5 {
            // Ensure the error code is of the expected type and the error
            // code matches the value specified in the test instance.
            assert_eq!(test.serialized.deserialize(), test.result);
        }

        for test in test_of_size_8 {
            // Ensure the error code is of the expected type and the error
            // code matches the value specified in the test instance.
            assert_eq!(test.serialized.deserialize(), test.result);
        }

        for test in test_of_size_9 {
            // Ensure the error code is of the expected type and the error
            // code matches the value specified in the test instance.
            assert_eq!(test.serialized.deserialize(), test.result);
        }

        for test in test_of_size_10 {
            // Ensure the error code is of the expected type and the error
            // code matches the value specified in the test instance.
            assert_eq!(test.serialized.deserialize(), test.result);
        }

        for test in test_bool {
            // Ensure the error code is of the expected type and the error
            // code matches the value specified in the test instance.
            assert_eq!(test.serialized.deserialize(), test.result);
        }
        for test in kip10_tests {
            // Ensure the error code is of the expected type and the error
            // code matches the value specified in the test instance.
            assert_eq!(test.serialized.deserialize(), test.result);
        }
    }
}
