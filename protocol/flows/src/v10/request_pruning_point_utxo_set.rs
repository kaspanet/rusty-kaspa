use crate::{flow_context::FlowContext, flow_trait::Flow, ibd::IBD_BATCH_SIZE};
use itertools::Itertools;
use kaspa_consensus_core::{constants::BLOCK_VERSION_PQ, errors::consensus::ConsensusError};
use kaspa_core::debug;
use kaspa_hashes::Hash;
use kaspa_p2p_lib::{
    IncomingRoute, Router,
    common::ProtocolError,
    dequeue, make_message,
    pb::{
        DonePruningPointUtxoSetChunksMessage, PruningPointUtxoSetChunkMessage, UnexpectedPruningPointMessage, kaspad_message::Payload,
    },
};
use std::sync::Arc;

pub struct RequestPruningPointUtxoSetFlow {
    ctx: FlowContext,
    router: Arc<Router>,
    incoming_route: IncomingRoute,
}

#[async_trait::async_trait]
impl Flow for RequestPruningPointUtxoSetFlow {
    fn router(&self) -> Option<Arc<Router>> {
        Some(self.router.clone())
    }

    async fn start(&mut self) -> Result<(), ProtocolError> {
        self.start_impl().await
    }
}

impl RequestPruningPointUtxoSetFlow {
    pub fn new(ctx: FlowContext, router: Arc<Router>, incoming_route: IncomingRoute) -> Self {
        Self { ctx, router, incoming_route }
    }

    async fn start_impl(&mut self) -> Result<(), ProtocolError> {
        loop {
            let expected_pp = dequeue!(self.incoming_route, Payload::RequestPruningPointUtxoSet)?.try_into()?;
            LegacyUtxoSetSender::new(&self.ctx, &self.router, &mut self.incoming_route).handle_request(expected_pp).await?;
        }
    }
}

pub(crate) struct LegacyUtxoSetSender<'a> {
    ctx: &'a FlowContext,
    router: &'a Router,
    incoming_route: &'a mut IncomingRoute,
}

impl<'a> LegacyUtxoSetSender<'a> {
    pub(crate) fn new(ctx: &'a FlowContext, router: &'a Router, incoming_route: &'a mut IncomingRoute) -> Self {
        Self { ctx, router, incoming_route }
    }

    pub(crate) async fn handle_request(&mut self, expected_pp: Hash) -> Result<(), ProtocolError> {
        const CHUNK_SIZE: usize = 1000;
        let mut from_outpoint = None;
        let mut chunks_sent = 0;

        if expected_pp == self.ctx.config.genesis.hash {
            return Err(ProtocolError::Other("cannot request the genesis UTXO set"));
        }
        let consensus = self.ctx.consensus();
        let header = consensus.session().await.spawn_blocking(|c| c.get_header(c.pruning_point())).await?;
        if header.hash != expected_pp {
            return self.send_unexpected_pruning_point_message().await;
        }
        if header.version >= BLOCK_VERSION_PQ {
            return Err(ProtocolError::Other("a QuHash pruning point requires a UTXO range request"));
        }

        loop {
            // Use a fresh session for each chunk read, which checks the expected pruning point.
            // Release it before queueing the chunk so a slow peer cannot block pruning.
            let result = consensus
                .session()
                .await
                .async_get_pruning_point_utxos(expected_pp, from_outpoint, CHUNK_SIZE, chunks_sent != 0)
                .await;
            let pruning_point_utxos = match result {
                Err(ConsensusError::UnexpectedPruningPoint) => return self.send_unexpected_pruning_point_message().await,
                res => res,
            }?;
            debug!("Retrieved {} UTXOs for pruning point {}", pruning_point_utxos.len(), expected_pp);

            // Send the chunk
            self.router
                .enqueue(make_message!(
                    Payload::PruningPointUtxoSetChunk,
                    PruningPointUtxoSetChunkMessage {
                        outpoint_and_utxo_entry_pairs: pruning_point_utxos
                            .iter()
                            .map(|(outpoint, entry)| { (outpoint, entry).into() })
                            .collect_vec()
                    }
                ))
                .await?;

            #[allow(clippy::arithmetic_side_effects, reason = "ARITH-SAFETY(COUNTER)")]
            {
                chunks_sent += 1;
            }
            if chunks_sent % IBD_BATCH_SIZE == 0 {
                dequeue!(self.incoming_route, Payload::RequestNextPruningPointUtxoSetChunk)?;
            }

            // This indicates that there are no more entries to query
            if pruning_point_utxos.len() < CHUNK_SIZE {
                return self.send_done_message(expected_pp).await;
            }

            // Mark the beginning of the next chunk
            from_outpoint = Some(pruning_point_utxos.last().expect("not empty by prev condition").0);
        }
    }

    async fn send_unexpected_pruning_point_message(&mut self) -> Result<(), ProtocolError> {
        self.router.enqueue(make_message!(Payload::UnexpectedPruningPoint, UnexpectedPruningPointMessage {})).await?;
        Ok(())
    }

    async fn send_done_message(&mut self, expected_pp: Hash) -> Result<(), ProtocolError> {
        debug!("Finished sending UTXOs for pruning point {}", expected_pp);
        self.router.enqueue(make_message!(Payload::DonePruningPointUtxoSetChunks, DonePruningPointUtxoSetChunksMessage {})).await?;
        Ok(())
    }
}
