use crate::errors::StoreResult;
use serde::{Serialize, de::DeserializeOwned};

/// Encodes a value for `CachedDbAccess`. Serde values keep their bincode layout.
/// Use a store-local newtype for a different encoding of a Serde value.
pub trait DbEncode {
    fn encode(&self) -> StoreResult<Vec<u8>>;
}

/// Returns an owned value that can outlive the pinned database bytes.
pub trait DbDecode: Sized {
    fn decode(bytes: &[u8]) -> StoreResult<Self>;
}

impl<T: Serialize> DbEncode for T {
    fn encode(&self) -> StoreResult<Vec<u8>> {
        Ok(bincode::serialize(self)?)
    }
}

impl<T: DeserializeOwned> DbDecode for T {
    fn decode(bytes: &[u8]) -> StoreResult<Self> {
        Ok(bincode::deserialize(bytes)?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        create_temp_db,
        prelude::{CachePolicy, CachedDbAccess, ConnBuilder, DirectDbWriter, StoreError},
    };
    use kaspa_utils::mem_size::MemSizeEstimator;

    #[derive(Clone, Debug, PartialEq, Eq)]
    struct TaggedByte(u8);

    impl MemSizeEstimator for TaggedByte {}

    impl DbEncode for TaggedByte {
        fn encode(&self) -> StoreResult<Vec<u8>> {
            Ok(vec![0xff, self.0])
        }
    }

    impl DbDecode for TaggedByte {
        fn decode(bytes: &[u8]) -> StoreResult<Self> {
            match bytes {
                [0xff, byte] => Ok(Self(*byte)),
                _ => Err(StoreError::DataInconsistency("Invalid tagged byte".into())),
            }
        }
    }

    #[test]
    fn serde_rows_keep_bincode_layout_and_reject_invalid_data() {
        let (_lifetime, db) = create_temp_db!(ConnBuilder::default().with_files_limit(10));
        let access = CachedDbAccess::<&str, u64>::new(db.clone(), CachePolicy::Empty, vec![1]);
        let value = 0x0102_0304_0506_0708u64;
        access.write(DirectDbWriter::new(&db), "a", value).unwrap();
        assert_eq!(db.get([1, b'a']).unwrap().unwrap(), value.to_le_bytes());
        assert_eq!(access.read("a").unwrap(), value);

        db.put([1, b'a'], []).unwrap();
        assert!(matches!(access.read("a"), Err(StoreError::DeserializationError(_))));
        assert!(access.iterator().next().unwrap().is_err());
        assert!(access.seek_iterator(None, None, None, 1, false).next().unwrap().is_err());
    }

    #[test]
    fn decode_before_caching() {
        let (_lifetime, db) = create_temp_db!(ConnBuilder::default().with_files_limit(10));
        let access = CachedDbAccess::<&str, TaggedByte>::new(db.clone(), CachePolicy::Count(2), vec![1]);
        db.put([1, b'a'], [0x00, 42]).unwrap();
        assert!(matches!(access.read("a"), Err(StoreError::DataInconsistency(_))));
        assert_eq!(access.read_from_cache("a"), None);

        db.put([1, b'a'], [0xff, 42]).unwrap();
        assert_eq!(access.read("a").unwrap(), TaggedByte(42));
        assert_eq!(access.read_from_cache("a"), Some(TaggedByte(42)));
    }

    #[test]
    fn custom_codec_versioned_and_fallback_reads() {
        let (_lifetime, db) = create_temp_db!(ConnBuilder::default().with_files_limit(10));
        let access = CachedDbAccess::<&str, TaggedByte>::new_with_version_suffix(db.clone(), CachePolicy::Empty, vec![1], 3);
        access.write(DirectDbWriter::new(&db), "a", TaggedByte(42)).unwrap();
        assert_eq!(db.get([1, b'a', 3]).unwrap().unwrap(), [0xff, 42]);
        assert_eq!(access.read("a").unwrap(), TaggedByte(42));

        db.put([1, b'b'], [0xff, 43]).unwrap();
        assert_eq!(access.read("b").unwrap(), TaggedByte(43));

        let access = CachedDbAccess::<&str, TaggedByte>::new(db.clone(), CachePolicy::Empty, vec![2]);
        access.write(DirectDbWriter::new(&db), "a", TaggedByte(42)).unwrap();
        assert_eq!(access.read_with_fallback::<TaggedByte>(&[1], "a").unwrap(), TaggedByte(42));
        assert_eq!(access.read_with_fallback::<TaggedByte>(&[1], "b").unwrap(), TaggedByte(43));
    }

    #[test]
    fn custom_codec_bulk_writes_and_iterators() {
        let (_lifetime, db) = create_temp_db!(ConnBuilder::default().with_files_limit(10));
        let access = CachedDbAccess::<&str, TaggedByte>::new(db.clone(), CachePolicy::Empty, vec![1, 2]);
        access.write_many(DirectDbWriter::new(&db), &mut [("a", TaggedByte(42))].into_iter()).unwrap();
        access.write_many_without_cache(DirectDbWriter::new(&db), &mut [("b", TaggedByte(43))].into_iter()).unwrap();

        let expected = vec![(Box::from(&b"a"[..]), TaggedByte(42)), (Box::from(&b"b"[..]), TaggedByte(43))];
        assert_eq!(access.iterator().collect::<Result<Vec<_>, _>>().unwrap(), expected);
        let range = access.multi_range_seek_iterator(std::iter::once("a"..="b"));
        assert_eq!(range.collect::<Result<Vec<_>, _>>().unwrap(), expected);

        let parent = CachedDbAccess::<&str, TaggedByte>::new(db, CachePolicy::Empty, vec![1]);
        let bucket = parent.seek_iterator(Some(&[2]), None, None, 2, false);
        assert_eq!(bucket.collect::<Result<Vec<_>, _>>().unwrap(), expected);
    }
}
