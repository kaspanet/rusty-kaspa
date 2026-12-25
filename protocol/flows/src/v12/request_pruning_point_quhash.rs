use crate::{
    flow_context::FlowContext,
    flow_trait::Flow,
    ibd::IBD_BATCH_SIZE,
    v10::request_pruning_point_utxo_set::LegacyUtxoSetSender,
    v12::{MAX_UTXOS_PER_CHUNK, QUHASH_FLOW_CONTROL_WINDOW},
};
use kaspa_consensus_core::{
    api::QuHashExportMode,
    constants::BLOCK_VERSION_PQ,
    errors::consensus::{ConsensusError, ConsensusResult},
    tx::{TransactionOutpoint, UtxoEntry},
};
use kaspa_hashes::Hash;
use kaspa_p2p_lib::{
    IncomingRoute, Router,
    common::{P2P_MAX_MESSAGE_SIZE, ProtocolError},
    dequeue_with_timeout, make_message,
    pb::{
        DonePruningPointUtxoSetChunksMessage, KaspadMessage, OutpointAndUtxoEntryPair, PruningPointUtxoSetChunkMessage,
        QuHashChunkMessage, QuHashMetadataMessage, UnexpectedPruningPointMessage, kaspad_message::Payload,
    },
};
use std::sync::Arc;
use tokio::{sync::mpsc, task::spawn_blocking};

const EXPORT_CHANNEL_CAPACITY: usize = 2;

enum ExportRequest {
    QuHash((Hash, u64, u64), QuHashExportMode),
    Utxos((Hash, Hash, Option<Hash>)),
}

pub(crate) struct RequestPruningPointQuHashFlow {
    ctx: FlowContext,
    router: Arc<Router>,
    incoming_route: IncomingRoute,
}

#[async_trait::async_trait]
impl Flow for RequestPruningPointQuHashFlow {
    fn router(&self) -> Option<Arc<Router>> {
        Some(self.router.clone())
    }

    async fn start(&mut self) -> Result<(), ProtocolError> {
        loop {
            let message = self.incoming_route.recv().await.ok_or(ProtocolError::ConnectionClosed)?;
            let request = match message.payload {
                Some(Payload::RequestPruningPointQuHash(range)) => {
                    ExportRequest::QuHash(range.try_into()?, QuHashExportMode::Combined)
                }
                Some(Payload::RequestPruningPointQuHashLinks(range)) => {
                    ExportRequest::QuHash(range.try_into()?, QuHashExportMode::Links)
                }
                Some(Payload::RequestPruningPointQuHashEvents(range)) => {
                    ExportRequest::QuHash(range.try_into()?, QuHashExportMode::Events)
                }
                Some(Payload::RequestPruningPointUtxoRange(range)) => ExportRequest::Utxos(range.try_into()?),
                Some(Payload::RequestPruningPointUtxoSet(msg)) => {
                    LegacyUtxoSetSender::new(&self.ctx, &self.router, &mut self.incoming_route)
                        .handle_request(msg.try_into()?)
                        .await?;
                    continue;
                }
                payload => {
                    return Err(ProtocolError::UnexpectedMessage(
                        "a pruning-point QuHash, UTXO range or UTXO set request",
                        payload.as_ref().map(Into::into),
                    ));
                }
            };
            self.serve(request).await?;
        }
    }
}

impl RequestPruningPointQuHashFlow {
    pub(crate) fn new(ctx: FlowContext, router: Arc<Router>, incoming_route: IncomingRoute) -> Self {
        Self { ctx, router, incoming_route }
    }

    async fn serve(&mut self, request: ExportRequest) -> Result<(), ProtocolError> {
        let expected_pp = match &request {
            ExportRequest::QuHash((point, ..), _) | ExportRequest::Utxos((point, ..)) => *point,
        };
        if expected_pp == self.ctx.config.genesis.hash {
            return Err(ProtocolError::Other("cannot request the genesis UTXO set"));
        }
        let consensus = self.ctx.consensus();
        let header = consensus.session().await.spawn_blocking(|c| c.get_header(c.pruning_point())).await?;
        if header.hash != expected_pp {
            self.router.enqueue(make_message!(Payload::UnexpectedPruningPoint, UnexpectedPruningPointMessage {})).await?;
            return Ok(());
        }
        if header.version < BLOCK_VERSION_PQ {
            return Err(ProtocolError::Other("a MuHash pruning point requires a UTXO set request"));
        }

        let (sender, mut replies) = mpsc::channel(EXPORT_CHANNEL_CAPACITY);
        let is_quhash = matches!(request, ExportRequest::QuHash(..));

        let worker = spawn_blocking(move || {
            let session = consensus.unguarded_session_blocking();
            let send = |message| sender.blocking_send(message).map_err(|_| ConsensusError::General("QuHash export canceled"));
            let result = match request {
                ExportRequest::QuHash((point, start, end), mode) => session.stream_pruning_point_quhash(
                    point,
                    start,
                    end,
                    mode,
                    &mut |data| send(make_message!(Payload::QuHashMetadata, QuHashMetadataMessage { data: data.to_vec() })),
                    &mut |data| send(make_message!(Payload::QuHashChunk, QuHashChunkMessage { data })),
                ),
                ExportRequest::Utxos((point, start, end)) => session.stream_pruning_point_utxo_range(point, start, end, &mut |rows| {
                    export_utxo_chunks(rows, P2P_MAX_MESSAGE_SIZE, |chunk| {
                        send(make_message!(Payload::PruningPointUtxoSetChunk, chunk))
                    })
                }),
            };
            // Terminal messages follow the same credit rules as the next chunk. In particular, if the
            // point changes after a full window, consume its credit before returning to the request loop.
            match result {
                Ok(()) if !is_quhash => {
                    send(make_message!(Payload::DonePruningPointUtxoSetChunks, DonePruningPointUtxoSetChunksMessage {}))
                }
                Err(ConsensusError::UnexpectedPruningPoint) => {
                    send(make_message!(Payload::UnexpectedPruningPoint, UnexpectedPruningPointMessage {}))
                }
                result => result,
            }
        });

        let sent = if is_quhash { self.send_quhash(&mut replies).await } else { self.send_utxos(&mut replies).await };
        // Unblock a producer waiting for capacity before joining after any send error.
        drop(replies);
        let produced = worker.await;
        sent?;
        produced.map_err(|e| ProtocolError::OtherOwned(format!("pruning-point export worker failed: {e}")))??;
        Ok(())
    }

    async fn send_quhash(&mut self, replies: &mut mpsc::Receiver<KaspadMessage>) -> Result<(), ProtocolError> {
        if let Some(metadata) = replies.recv().await {
            self.router.enqueue(metadata).await?;
        }
        let mut chunks = 0usize;
        while let Some(chunk) = replies.recv().await {
            // Await credit once there is more data beyond the previous full window.
            if chunks == QUHASH_FLOW_CONTROL_WINDOW {
                dequeue_with_timeout!(self.incoming_route, Payload::RequestNextPruningPointQuHashChunk)?;
                chunks = 0;
            }
            self.router.enqueue(chunk).await?;
            chunks = chunks.saturating_add(1);
        }
        Ok(())
    }

    async fn send_utxos(&mut self, replies: &mut mpsc::Receiver<KaspadMessage>) -> Result<(), ProtocolError> {
        let mut chunks = 0usize;
        while let Some(chunk) = replies.recv().await {
            if chunks == IBD_BATCH_SIZE {
                dequeue_with_timeout!(self.incoming_route, Payload::RequestNextPruningPointUtxoSetChunk)?;
                chunks = 0;
            }
            self.router.enqueue(chunk).await?;
            chunks = chunks.saturating_add(1);
        }
        Ok(())
    }
}

fn export_utxo_chunks(
    rows: impl IntoIterator<Item = (TransactionOutpoint, UtxoEntry)>,
    max_message_size: usize,
    mut send: impl FnMut(PruningPointUtxoSetChunkMessage) -> ConsensusResult<()>,
) -> ConsensusResult<()> {
    let mut pairs = Vec::with_capacity(MAX_UTXOS_PER_CHUNK);
    let mut payload_len = 0usize;
    for (outpoint, entry) in rows {
        let pair: OutpointAndUtxoEntryPair = (&outpoint, &entry).into();
        let pair_len = prost::encoding::message::encoded_len(1, &pair);
        if utxo_chunk_message_len(pair_len) > max_message_size {
            return Err(ConsensusError::General("UTXO exceeds the P2P message size limit"));
        }
        if pairs.len() == MAX_UTXOS_PER_CHUNK || utxo_chunk_message_len(payload_len.saturating_add(pair_len)) > max_message_size {
            send(PruningPointUtxoSetChunkMessage { outpoint_and_utxo_entry_pairs: std::mem::take(&mut pairs) })?;
            pairs.reserve_exact(MAX_UTXOS_PER_CHUNK);
            payload_len = 0;
        }
        pairs.push(pair);
        payload_len = payload_len.saturating_add(pair_len);
    }
    if !pairs.is_empty() {
        send(PruningPointUtxoSetChunkMessage { outpoint_and_utxo_entry_pairs: pairs })?;
    }
    Ok(())
}

fn utxo_chunk_message_len(payload_len: usize) -> usize {
    // PruningPointUtxoSetChunk has field number 25 in KaspadMessage. Route IDs are zero.
    prost::encoding::key_len(25).saturating_add(prost::length_delimiter_len(payload_len)).saturating_add(payload_len)
}

#[cfg(test)]
mod tests {
    use super::*;
    use kaspa_consensus_core::tx::ScriptPublicKey;
    use prost::Message;

    #[test]
    fn utxo_chunks_fit_the_protobuf_envelope_and_preserve_order() {
        let entry = UtxoEntry {
            script_public_key: ScriptPublicKey::from_vec(0, vec![0x51; 100]),
            covenant_id: Some(Hash::from_bytes([0x12; 32])),
            ..Default::default()
        };
        let hash = Hash::from_bytes([0x10; 32]);
        let rows = [256, 1, 2].map(|index| (TransactionOutpoint::new(hash, index), entry.clone()));
        let pairs: Vec<_> = rows.iter().map(|(outpoint, entry)| (outpoint, entry).into()).collect();
        let first_chunk = PruningPointUtxoSetChunkMessage { outpoint_and_utxo_entry_pairs: pairs[..2].to_vec() };
        let max_size = make_message!(Payload::PruningPointUtxoSetChunk, first_chunk).encoded_len();
        let mut chunks = Vec::new();
        export_utxo_chunks(rows.clone(), max_size, |chunk| {
            let len = make_message!(Payload::PruningPointUtxoSetChunk, chunk.clone()).encoded_len();
            assert!(len <= max_size);
            chunks.push(chunk);
            Ok(())
        })
        .unwrap();
        assert_eq!(chunks.iter().map(|chunk| chunk.outpoint_and_utxo_entry_pairs.len()).collect::<Vec<_>>(), [2, 1]);
        assert_eq!(chunks.into_iter().flat_map(|chunk| chunk.outpoint_and_utxo_entry_pairs).collect::<Vec<_>>(), pairs);

        assert!(export_utxo_chunks(rows, 1, |_| panic!("oversized record reached the peer")).is_err());
    }

    #[test]
    fn utxo_chunks_cap_the_record_count() {
        let end = u32::try_from(MAX_UTXOS_PER_CHUNK).unwrap();
        let rows = (0..=end).map(|index| (TransactionOutpoint::new(Hash::default(), index), UtxoEntry::default()));
        let mut sizes = Vec::new();
        export_utxo_chunks(rows, P2P_MAX_MESSAGE_SIZE, |chunk| {
            sizes.push(chunk.outpoint_and_utxo_entry_pairs.len());
            Ok(())
        })
        .unwrap();
        assert_eq!(sizes, [MAX_UTXOS_PER_CHUNK, 1]);
    }
}
