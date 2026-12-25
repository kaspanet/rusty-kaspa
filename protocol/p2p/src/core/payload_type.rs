use crate::pb::kaspad_message::Payload as KaspadMessagePayload;

#[repr(u8)]
#[derive(Debug, Copy, Clone, Eq, Hash, PartialEq)]
pub enum KaspadMessagePayloadType {
    Addresses = 0,
    Block,
    Transaction,
    BlockLocator,
    RequestAddresses,
    RequestRelayBlocks,
    RequestTransactions,
    IbdBlock,
    InvRelayBlock,
    InvTransactions,
    Ping,
    Pong,
    Verack,
    Version,
    TransactionNotFound,
    Reject,
    PruningPointUtxoSetChunk,
    RequestIbdBlocks,
    UnexpectedPruningPoint,
    RequestNextPruningPointUtxoSetChunk,
    DonePruningPointUtxoSetChunks,
    DoneBlocksWithTrustedData,
    RequestPruningPointAndItsAnticone,
    BlockHeaders,
    RequestNextHeaders,
    DoneHeaders,
    RequestPruningPointUtxoSet,
    RequestHeaders,
    RequestBlockLocator,
    PruningPoints,
    RequestPruningPointProof,
    PruningPointProof,
    Ready,
    BlockWithTrustedDataV4,
    TrustedData,
    RequestIbdChainBlockLocator,
    IbdChainBlockLocator,
    RequestAntipast,
    RequestNextPruningPointAndItsAnticoneBlocks,
    BlockBody,
    RequestBlockBodies,
    RequestPruningPointSmtState,
    SmtMetadata,
    SmtLaneChunk,
    RequestNextPruningPointSmtChunk,
    PruningPointProofChunk,
    PruningPointProofChunksEnd,
    TrustedDataChunk,
    TrustedDataChunksEnd,
    RequestPruningPointQuHash,
    RequestPruningPointQuHashLinks,
    RequestPruningPointQuHashEvents,
    QuHashMetadata,
    QuHashChunk,
    RequestNextPruningPointQuHashChunk,
    RequestPruningPointUtxoRange,
}

impl From<&KaspadMessagePayload> for KaspadMessagePayloadType {
    fn from(payload: &KaspadMessagePayload) -> Self {
        match payload {
            KaspadMessagePayload::Addresses(_) => KaspadMessagePayloadType::Addresses,
            KaspadMessagePayload::Block(_) => KaspadMessagePayloadType::Block,
            KaspadMessagePayload::Transaction(_) => KaspadMessagePayloadType::Transaction,
            KaspadMessagePayload::BlockLocator(_) => KaspadMessagePayloadType::BlockLocator,
            KaspadMessagePayload::RequestAddresses(_) => KaspadMessagePayloadType::RequestAddresses,
            KaspadMessagePayload::RequestRelayBlocks(_) => KaspadMessagePayloadType::RequestRelayBlocks,
            KaspadMessagePayload::RequestTransactions(_) => KaspadMessagePayloadType::RequestTransactions,
            KaspadMessagePayload::IbdBlock(_) => KaspadMessagePayloadType::IbdBlock,
            KaspadMessagePayload::InvRelayBlock(_) => KaspadMessagePayloadType::InvRelayBlock,
            KaspadMessagePayload::InvTransactions(_) => KaspadMessagePayloadType::InvTransactions,
            KaspadMessagePayload::Ping(_) => KaspadMessagePayloadType::Ping,
            KaspadMessagePayload::Pong(_) => KaspadMessagePayloadType::Pong,
            KaspadMessagePayload::Verack(_) => KaspadMessagePayloadType::Verack,
            KaspadMessagePayload::Version(_) => KaspadMessagePayloadType::Version,
            KaspadMessagePayload::TransactionNotFound(_) => KaspadMessagePayloadType::TransactionNotFound,
            KaspadMessagePayload::Reject(_) => KaspadMessagePayloadType::Reject,
            KaspadMessagePayload::PruningPointUtxoSetChunk(_) => KaspadMessagePayloadType::PruningPointUtxoSetChunk,
            KaspadMessagePayload::RequestIbdBlocks(_) => KaspadMessagePayloadType::RequestIbdBlocks,
            KaspadMessagePayload::UnexpectedPruningPoint(_) => KaspadMessagePayloadType::UnexpectedPruningPoint,
            KaspadMessagePayload::RequestNextPruningPointUtxoSetChunk(_) => {
                KaspadMessagePayloadType::RequestNextPruningPointUtxoSetChunk
            }
            KaspadMessagePayload::DonePruningPointUtxoSetChunks(_) => KaspadMessagePayloadType::DonePruningPointUtxoSetChunks,
            KaspadMessagePayload::DoneBlocksWithTrustedData(_) => KaspadMessagePayloadType::DoneBlocksWithTrustedData,
            KaspadMessagePayload::RequestPruningPointAndItsAnticone(_) => KaspadMessagePayloadType::RequestPruningPointAndItsAnticone,
            KaspadMessagePayload::BlockHeaders(_) => KaspadMessagePayloadType::BlockHeaders,
            KaspadMessagePayload::RequestNextHeaders(_) => KaspadMessagePayloadType::RequestNextHeaders,
            KaspadMessagePayload::DoneHeaders(_) => KaspadMessagePayloadType::DoneHeaders,
            KaspadMessagePayload::RequestPruningPointUtxoSet(_) => KaspadMessagePayloadType::RequestPruningPointUtxoSet,
            KaspadMessagePayload::RequestHeaders(_) => KaspadMessagePayloadType::RequestHeaders,
            KaspadMessagePayload::RequestBlockLocator(_) => KaspadMessagePayloadType::RequestBlockLocator,
            KaspadMessagePayload::PruningPoints(_) => KaspadMessagePayloadType::PruningPoints,
            KaspadMessagePayload::RequestPruningPointProof(_) => KaspadMessagePayloadType::RequestPruningPointProof,
            KaspadMessagePayload::PruningPointProof(_) => KaspadMessagePayloadType::PruningPointProof,
            KaspadMessagePayload::Ready(_) => KaspadMessagePayloadType::Ready,
            KaspadMessagePayload::BlockWithTrustedDataV4(_) => KaspadMessagePayloadType::BlockWithTrustedDataV4,
            KaspadMessagePayload::TrustedData(_) => KaspadMessagePayloadType::TrustedData,
            KaspadMessagePayload::RequestIbdChainBlockLocator(_) => KaspadMessagePayloadType::RequestIbdChainBlockLocator,
            KaspadMessagePayload::IbdChainBlockLocator(_) => KaspadMessagePayloadType::IbdChainBlockLocator,
            KaspadMessagePayload::RequestAntipast(_) => KaspadMessagePayloadType::RequestAntipast,
            KaspadMessagePayload::RequestNextPruningPointAndItsAnticoneBlocks(_) => {
                KaspadMessagePayloadType::RequestNextPruningPointAndItsAnticoneBlocks
            }
            KaspadMessagePayload::BlockBody(_) => KaspadMessagePayloadType::BlockBody,
            KaspadMessagePayload::RequestBlockBodies(_) => KaspadMessagePayloadType::RequestBlockBodies,
            KaspadMessagePayload::RequestPruningPointSmtState(_) => KaspadMessagePayloadType::RequestPruningPointSmtState,
            KaspadMessagePayload::SmtMetadata(_) => KaspadMessagePayloadType::SmtMetadata,
            KaspadMessagePayload::SmtLaneChunk(_) => KaspadMessagePayloadType::SmtLaneChunk,
            KaspadMessagePayload::RequestNextPruningPointSmtChunk(_) => KaspadMessagePayloadType::RequestNextPruningPointSmtChunk,
            KaspadMessagePayload::PruningPointProofChunk(_) => KaspadMessagePayloadType::PruningPointProofChunk,
            KaspadMessagePayload::PruningPointProofChunksEnd(_) => KaspadMessagePayloadType::PruningPointProofChunksEnd,
            KaspadMessagePayload::TrustedDataChunk(_) => KaspadMessagePayloadType::TrustedDataChunk,
            KaspadMessagePayload::TrustedDataChunksEnd(_) => KaspadMessagePayloadType::TrustedDataChunksEnd,
            KaspadMessagePayload::RequestPruningPointQuHash(_) => KaspadMessagePayloadType::RequestPruningPointQuHash,
            KaspadMessagePayload::RequestPruningPointQuHashLinks(_) => KaspadMessagePayloadType::RequestPruningPointQuHashLinks,
            KaspadMessagePayload::RequestPruningPointQuHashEvents(_) => KaspadMessagePayloadType::RequestPruningPointQuHashEvents,
            KaspadMessagePayload::QuHashMetadata(_) => KaspadMessagePayloadType::QuHashMetadata,
            KaspadMessagePayload::QuHashChunk(_) => KaspadMessagePayloadType::QuHashChunk,
            KaspadMessagePayload::RequestNextPruningPointQuHashChunk(_) => {
                KaspadMessagePayloadType::RequestNextPruningPointQuHashChunk
            }
            KaspadMessagePayload::RequestPruningPointUtxoRange(_) => KaspadMessagePayloadType::RequestPruningPointUtxoRange,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{KaspadMessagePayload as Payload, KaspadMessagePayloadType as PayloadType};
    use crate::pb::KaspadMessage;
    use prost::{Message, encoding::decode_key};

    #[test]
    fn quhash_payload_tags_and_routes() {
        let cases = [
            (68, Payload::RequestPruningPointQuHash(Default::default()), PayloadType::RequestPruningPointQuHash),
            (69, Payload::RequestPruningPointQuHashLinks(Default::default()), PayloadType::RequestPruningPointQuHashLinks),
            (70, Payload::RequestPruningPointQuHashEvents(Default::default()), PayloadType::RequestPruningPointQuHashEvents),
            (71, Payload::QuHashMetadata(Default::default()), PayloadType::QuHashMetadata),
            (72, Payload::QuHashChunk(Default::default()), PayloadType::QuHashChunk),
            (73, Payload::RequestNextPruningPointQuHashChunk(Default::default()), PayloadType::RequestNextPruningPointQuHashChunk),
            (74, Payload::RequestPruningPointUtxoRange(Default::default()), PayloadType::RequestPruningPointUtxoRange),
        ];

        for (tag, payload, route) in cases {
            let message = KaspadMessage { payload: Some(payload), ..Default::default() };
            let encoded = message.encode_to_vec();
            assert_eq!(decode_key(&mut encoded.as_slice()).unwrap().0, tag);

            let decoded = KaspadMessage::decode(encoded.as_slice()).unwrap();
            assert_eq!(decoded, message);
            assert_eq!(PayloadType::from(decoded.payload.as_ref().unwrap()), route);
        }
    }
}
