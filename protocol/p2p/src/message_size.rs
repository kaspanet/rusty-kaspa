// Generated from the same protobuf schema as the P2P message types. This walks
// already-built Rust values in either queue; encoded_len() would miss the storage of empty messages.
include!(concat!(env!("OUT_DIR"), "/p2p_message_storage.rs"));

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pb::{BlockHeader, BlockHeadersMessage, kaspad_message::Payload};

    #[test]
    fn empty_nested_messages_charge_their_rust_storage() {
        let headers = vec![BlockHeader::default(), BlockHeader::default()];
        let capacity = headers.capacity();
        let message = crate::pb::KaspadMessage {
            payload: Some(Payload::BlockHeaders(BlockHeadersMessage { block_headers: headers })),
            ..Default::default()
        };
        assert_eq!(
            message_storage_bytes(&message),
            std::mem::size_of::<crate::pb::KaspadMessage>() + capacity * std::mem::size_of::<BlockHeader>()
        );
    }
}
