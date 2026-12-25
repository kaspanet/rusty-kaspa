use super::{
    error::ConversionError,
    model::{
        trusted::{TrustedDataEntry, TrustedDataPackage},
        version::{MAX_USER_AGENT_LEN, Version},
    },
    option::TryIntoOptionEx,
};
use crate::pb as protowire;
use kaspa_consensus_core::{
    block::Block,
    header::Header,
    pruning::{PruningPointProof, PruningPointsList},
    tx::{TransactionId, TransactionOutpoint, UtxoEntry},
};
use kaspa_hashes::Hash;
use kaspa_utils::networking::{IpAddress, PeerId};

use std::{collections::HashMap, sync::Arc};

// ----------------------------------------------------------------------------
// consensus_core to protowire
// ----------------------------------------------------------------------------

impl From<Version> for protowire::VersionMessage {
    fn from(item: Version) -> Self {
        Self {
            protocol_version: item.protocol_version,
            services: item.services,
            timestamp: item.timestamp as i64,
            address: item.address.map(|x| x.into()),
            id: item.id.as_bytes().to_vec(),
            user_agent: item.user_agent,
            disable_relay_tx: item.disable_relay_tx,
            subnetwork_id: item.subnetwork_id.map(|x| x.into()),
            network: item.network.clone(),
        }
    }
}

// ----------------------------------------------------------------------------
// protowire to consensus_core
// ----------------------------------------------------------------------------

impl TryFrom<protowire::VersionMessage> for Version {
    type Error = ConversionError;
    fn try_from(msg: protowire::VersionMessage) -> Result<Self, Self::Error> {
        let mut user_agent = msg.user_agent;
        user_agent.truncate(user_agent.floor_char_boundary(MAX_USER_AGENT_LEN));
        user_agent.shrink_to_fit();
        Ok(Self {
            protocol_version: msg.protocol_version,
            services: msg.services,
            timestamp: msg.timestamp as u64,
            address: msg.address.map(TryInto::try_into).transpose()?,
            id: PeerId::from_slice(&msg.id)?,
            user_agent,
            disable_relay_tx: msg.disable_relay_tx,
            subnetwork_id: msg.subnetwork_id.map(TryInto::try_into).transpose()?,
            network: msg.network,
        })
    }
}

impl TryFrom<protowire::RequestHeadersMessage> for (Hash, Hash) {
    type Error = ConversionError;
    fn try_from(msg: protowire::RequestHeadersMessage) -> Result<Self, Self::Error> {
        Ok((msg.high_hash.try_into_ex()?, msg.low_hash.try_into_ex()?))
    }
}

impl TryFrom<protowire::RequestIbdChainBlockLocatorMessage> for (Option<Hash>, Option<Hash>) {
    type Error = ConversionError;
    fn try_from(msg: protowire::RequestIbdChainBlockLocatorMessage) -> Result<Self, Self::Error> {
        let low = match msg.low_hash {
            Some(low) => Some(low.try_into()?),
            None => None,
        };

        let high = match msg.high_hash {
            Some(high) => Some(high.try_into()?),
            None => None,
        };

        Ok((low, high))
    }
}

impl TryFrom<protowire::PruningPointProofMessage> for PruningPointProof {
    type Error = ConversionError;
    fn try_from(msg: protowire::PruningPointProofMessage) -> Result<Self, Self::Error> {
        // The pruning proof can contain many duplicate headers (across levels), so we use a local cache in order
        // to make sure we hold a single Arc per header
        let mut cache: HashMap<Hash, Arc<Header>> = HashMap::with_capacity(4000);
        msg.headers
            .into_iter()
            .map(|level| {
                level
                    .headers
                    .into_iter()
                    .map(|x| {
                        let header: Header = x.try_into()?;
                        // Clone the existing Arc if found
                        Ok(cache.entry(header.hash).or_insert_with(|| Arc::new(header)).clone())
                    })
                    .collect()
            })
            .collect()
    }
}

impl TryFrom<protowire::PruningPointsMessage> for PruningPointsList {
    type Error = ConversionError;
    fn try_from(msg: protowire::PruningPointsMessage) -> Result<Self, Self::Error> {
        msg.headers.into_iter().map(|x| x.try_into().map(Arc::new)).collect()
    }
}

impl TryFrom<protowire::TrustedDataMessage> for TrustedDataPackage {
    type Error = ConversionError;
    fn try_from(msg: protowire::TrustedDataMessage) -> Result<Self, Self::Error> {
        Ok(TrustedDataPackage::new(
            msg.daa_window.into_iter().map(|x| x.try_into()).collect::<Result<Vec<_>, ConversionError>>()?,
            msg.ghostdag_data.into_iter().map(|x| x.try_into()).collect::<Result<Vec<_>, ConversionError>>()?,
        ))
    }
}

impl TryFrom<protowire::BlockWithTrustedDataV4Message> for TrustedDataEntry {
    type Error = ConversionError;
    fn try_from(msg: protowire::BlockWithTrustedDataV4Message) -> Result<Self, Self::Error> {
        let block: Block = msg.block.ok_or(ConversionError::NoneValue)?.try_into()?;
        Ok(TrustedDataEntry::new(block, msg.daa_window_indices, msg.ghostdag_data_indices))
    }
}

impl TryFrom<protowire::IbdChainBlockLocatorMessage> for Vec<Hash> {
    type Error = ConversionError;
    fn try_from(msg: protowire::IbdChainBlockLocatorMessage) -> Result<Self, Self::Error> {
        msg.block_locator_hashes.into_iter().map(|v| v.try_into()).collect()
    }
}

impl TryFrom<protowire::BlockHeadersMessage> for Vec<Arc<Header>> {
    type Error = ConversionError;
    fn try_from(msg: protowire::BlockHeadersMessage) -> Result<Self, Self::Error> {
        msg.block_headers.into_iter().map(|v| v.try_into().map(Arc::new)).collect()
    }
}

impl TryFrom<protowire::PruningPointUtxoSetChunkMessage> for Vec<(TransactionOutpoint, UtxoEntry)> {
    type Error = ConversionError;

    fn try_from(msg: protowire::PruningPointUtxoSetChunkMessage) -> Result<Self, Self::Error> {
        msg.outpoint_and_utxo_entry_pairs.into_iter().map(|p| p.try_into()).collect()
    }
}

impl TryFrom<protowire::RequestPruningPointUtxoSetMessage> for Hash {
    type Error = ConversionError;

    fn try_from(msg: protowire::RequestPruningPointUtxoSetMessage) -> Result<Self, Self::Error> {
        msg.pruning_point_hash.try_into_ex()
    }
}

impl TryFrom<protowire::QuHashRange> for (Hash, u64, u64) {
    type Error = ConversionError;

    fn try_from(msg: protowire::QuHashRange) -> Result<Self, Self::Error> {
        Ok((msg.pruning_point_hash.try_into_ex()?, msg.start_frame, msg.end_frame))
    }
}

impl TryFrom<protowire::RequestPruningPointUtxoRangeMessage> for (Hash, Hash, Option<Hash>) {
    type Error = ConversionError;

    fn try_from(msg: protowire::RequestPruningPointUtxoRangeMessage) -> Result<Self, Self::Error> {
        Ok((
            msg.pruning_point_hash.try_into_ex()?,
            msg.start_outpoint_prefix.try_into_ex()?,
            msg.end_outpoint_prefix.map(TryInto::try_into).transpose()?,
        ))
    }
}

impl TryFrom<protowire::RequestPruningPointSmtStateMessage> for Hash {
    type Error = ConversionError;

    fn try_from(msg: protowire::RequestPruningPointSmtStateMessage) -> Result<Self, Self::Error> {
        msg.pruning_point_hash.try_into_ex()
    }
}

impl TryFrom<protowire::InvRelayBlockMessage> for Hash {
    type Error = ConversionError;

    fn try_from(msg: protowire::InvRelayBlockMessage) -> Result<Self, Self::Error> {
        msg.hash.try_into_ex()
    }
}

impl TryFrom<protowire::RequestRelayBlocksMessage> for Vec<Hash> {
    type Error = ConversionError;

    fn try_from(msg: protowire::RequestRelayBlocksMessage) -> Result<Self, Self::Error> {
        msg.hashes.into_iter().map(|v| v.try_into()).collect()
    }
}

impl TryFrom<protowire::RequestIbdBlocksMessage> for Vec<Hash> {
    type Error = ConversionError;

    fn try_from(msg: protowire::RequestIbdBlocksMessage) -> Result<Self, Self::Error> {
        msg.hashes.into_iter().map(|v| v.try_into()).collect()
    }
}
impl TryFrom<protowire::RequestBlockBodiesMessage> for Vec<Hash> {
    type Error = ConversionError;

    fn try_from(msg: protowire::RequestBlockBodiesMessage) -> Result<Self, Self::Error> {
        msg.hashes.into_iter().map(|v| v.try_into()).collect()
    }
}

impl TryFrom<protowire::BlockLocatorMessage> for Vec<Hash> {
    type Error = ConversionError;

    fn try_from(msg: protowire::BlockLocatorMessage) -> Result<Self, Self::Error> {
        msg.hashes.into_iter().map(|v| v.try_into()).collect()
    }
}

impl TryFrom<protowire::AddressesMessage> for Vec<(IpAddress, u16)> {
    type Error = ConversionError;

    fn try_from(msg: protowire::AddressesMessage) -> Result<Self, Self::Error> {
        msg.address_list.into_iter().map(|addr| addr.try_into()).collect::<Result<_, _>>()
    }
}

impl TryFrom<protowire::RequestTransactionsMessage> for Vec<TransactionId> {
    type Error = ConversionError;

    fn try_from(msg: protowire::RequestTransactionsMessage) -> Result<Self, Self::Error> {
        msg.ids.into_iter().map(|v| v.try_into()).collect()
    }
}

impl TryFrom<protowire::InvTransactionsMessage> for Vec<TransactionId> {
    type Error = ConversionError;

    fn try_from(msg: protowire::InvTransactionsMessage) -> Result<Self, Self::Error> {
        msg.ids.into_iter().map(|v| v.try_into()).collect()
    }
}

impl TryFrom<protowire::TransactionNotFoundMessage> for TransactionId {
    type Error = ConversionError;

    fn try_from(msg: protowire::TransactionNotFoundMessage) -> Result<Self, Self::Error> {
        msg.id.try_into_ex()
    }
}

impl TryFrom<protowire::RequestBlockLocatorMessage> for (Hash, u32) {
    type Error = ConversionError;
    fn try_from(msg: protowire::RequestBlockLocatorMessage) -> Result<Self, Self::Error> {
        Ok((msg.high_hash.try_into_ex()?, msg.limit))
    }
}

impl TryFrom<protowire::RequestAntipastMessage> for (Hash, Hash) {
    type Error = ConversionError;
    fn try_from(msg: protowire::RequestAntipastMessage) -> Result<Self, Self::Error> {
        Ok((msg.block_hash.try_into_ex()?, msg.context_hash.try_into_ex()?))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use prost::Message;

    #[test]
    fn utxo_range_requires_a_start_and_accepts_an_unbounded_end() {
        let point = Hash::from_bytes([1; 32]);
        let start = Hash::default();
        let mut msg = protowire::RequestPruningPointUtxoRangeMessage { pruning_point_hash: Some(point.into()), ..Default::default() };
        let decode = <(Hash, Hash, Option<Hash>)>::try_from;
        assert!(decode(msg.clone()).is_err());
        msg.start_outpoint_prefix = Some(start.into());
        assert_eq!(decode(msg.clone()).unwrap(), (point, start, None));
        msg.end_outpoint_prefix = Some(protowire::Hash { bytes: vec![0xff; 31] });
        assert!(decode(msg.clone()).is_err());
        let end = Hash::from_bytes([0xff; 32]);
        msg.end_outpoint_prefix = Some(end.into());
        assert_eq!(decode(msg).unwrap(), (point, start, Some(end)));
    }

    #[test]
    fn test_block_with_trusted_data_v4_oversized_block_rejected() {
        let tx = protowire::TransactionMessage { payload: vec![0u8; 800 * 1024], ..Default::default() };
        let block = protowire::BlockMessage { header: None, transactions: vec![tx.clone(), tx.clone(), tx] };
        assert!(block.encoded_len() > 2 * 1024 * 1024);

        let msg =
            protowire::BlockWithTrustedDataV4Message { block: Some(block), daa_window_indices: vec![], ghostdag_data_indices: vec![] };
        assert!(matches!(TrustedDataEntry::try_from(msg), Err(ConversionError::Size)));
    }

    #[test]
    fn test_block_with_trusted_data_v4_valid() {
        let header = Header::new_finalized(
            2,
            vec![vec![1.into()]].try_into().unwrap(),
            Default::default(),
            Default::default(),
            Default::default(),
            1,
            2,
            3,
            4,
            5.into(),
            6,
            Default::default(),
        );
        let block = Block::new(header, vec![]);
        let wire_block: protowire::BlockMessage = (&block).into();
        let msg = protowire::BlockWithTrustedDataV4Message {
            block: Some(wire_block),
            daa_window_indices: vec![1, 2],
            ghostdag_data_indices: vec![3, 4],
        };
        let entry = TrustedDataEntry::try_from(msg).unwrap();
        assert_eq!(entry.block.header.hash, block.header.hash);
        assert_eq!(entry.daa_window_indices, vec![1, 2]);
        assert_eq!(entry.ghostdag_window_indices, vec![3, 4]);
    }

    #[test]
    fn test_block_with_trusted_data_v4_missing_block_returns_none_value() {
        let msg = protowire::BlockWithTrustedDataV4Message { block: None, daa_window_indices: vec![], ghostdag_data_indices: vec![] };
        assert!(matches!(TrustedDataEntry::try_from(msg), Err(ConversionError::NoneValue)));
    }
}
