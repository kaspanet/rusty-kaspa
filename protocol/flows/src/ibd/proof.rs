use kaspa_consensus_core::{BlockLevel, header::Header, pruning::PruningPointProof};
use kaspa_hashes::Hash;
use kaspa_p2p_lib::{
    IncomingRoute,
    common::{DEFAULT_TIMEOUT, ProtocolError},
    pb::kaspad_message::Payload,
};
use kaspa_utils::mem_size::MemSizeEstimator;
use log::info;
use std::{
    collections::HashMap,
    mem::size_of,
    sync::Arc,
    time::{Duration, Instant},
};

const MAX_PRUNING_POINT_PROOF_SIZE: usize = 1024 * 1024 * 1024;
const MAX_PRUNING_POINT_PROOF_RECEIVE_TIME: Duration = Duration::from_secs(900);

fn add_pruning_point_proof_header_size(cumulative_size: &mut usize, header: &Header) -> Result<(), ProtocolError> {
    // Include a proof vector slot and a cache key/value alongside the header itself.
    let header_size =
        header.estimate_mem_bytes().saturating_add(size_of::<Arc<Header>>().saturating_mul(2)).saturating_add(size_of::<Hash>());
    let new_size = cumulative_size
        .checked_add(header_size)
        .filter(|size| *size < MAX_PRUNING_POINT_PROOF_SIZE)
        .ok_or(ProtocolError::Other("Cumulative pruning point proof header memory estimate must be less than 1 GiB"))?;
    *cumulative_size = new_size;
    Ok(())
}

pub(super) async fn receive_pruning_point_proof(incoming_route: &mut IncomingRoute) -> Result<PruningPointProof, ProtocolError> {
    let mut proof: PruningPointProof = Vec::new();
    let mut current_level: Option<BlockLevel> = None;
    let mut current_headers: Vec<Arc<Header>> = Vec::new();
    // Pruning proof headers can repeat across levels, so keep one Arc per distinct header.
    let mut cache: HashMap<Hash, Arc<Header>> = HashMap::with_capacity(4000);
    let mut cumulative_size = 0;
    let started_at = Instant::now();
    // Proof generation can take several minutes, so we start with a long timeout and reset it to the default after the first chunk is received.
    let mut timeout = Duration::from_secs(600);
    for chunk_count in 1u64.. {
        let msg = tokio::time::timeout(timeout, incoming_route.recv())
            .await
            .map_err(|_| ProtocolError::Timeout(timeout))?
            .ok_or(ProtocolError::ConnectionClosed)?;
        match msg.payload {
            Some(Payload::PruningPointProofChunk(chunk)) => {
                timeout = DEFAULT_TIMEOUT;

                if started_at.elapsed() > MAX_PRUNING_POINT_PROOF_RECEIVE_TIME {
                    return Err(ProtocolError::Timeout(MAX_PRUNING_POINT_PROOF_RECEIVE_TIME));
                }

                if chunk.chunk.is_empty() {
                    return Err(ProtocolError::Other("Received an empty pruning point proof chunk"));
                }
                let level =
                    BlockLevel::try_from(chunk.level).map_err(|_| ProtocolError::Other("Invalid pruning point proof chunk level"))?;
                if let Some(current_level) = current_level {
                    if level > current_level || level < current_level.saturating_sub(1) {
                        return Err(ProtocolError::Other(
                            "Pruning point proof chunk levels must be weakly monotone and decrease by at most one",
                        ));
                    }
                    if level < current_level {
                        proof.push(std::mem::take(&mut current_headers));
                    }
                }
                current_level = Some(level);
                for wire_header in chunk.chunk {
                    let header: Header = wire_header.try_into()?;
                    add_pruning_point_proof_header_size(&mut cumulative_size, &header)?;
                    current_headers.push(cache.entry(header.hash).or_insert_with(|| Arc::new(header)).clone());
                }
                info!("Received pruning point proof chunk #{}: level {}", chunk_count, level);
            }
            Some(Payload::PruningPointProofChunksEnd(_)) => {
                proof.push(current_headers);
                // Chunks arrive from highest to lowest to allow on-the-fly proof validation in the future;
                // until then, restore the proof's canonical lowest-to-highest level order before returning it.
                proof.reverse();
                return Ok(proof);
            }
            payload => {
                return Err(ProtocolError::UnexpectedMessage(
                    "PruningPointProofChunk | PruningPointProofChunksEnd",
                    payload.as_ref().map(Into::into),
                ));
            }
        }
    }
    unreachable!()
}

#[cfg(test)]
#[allow(clippy::arithmetic_side_effects)]
mod tests {
    use super::*;
    use crate::queued_test_message;
    use kaspa_consensus_core::header::Header;
    use kaspa_p2p_lib::{
        make_message,
        pb::{BlockHeader, PruningPointProofChunkMessage, PruningPointProofChunksEndMessage, PruningPointProofMessage},
    };
    use std::sync::Arc;
    use tokio::sync::mpsc;

    fn proof_with_levels(level_sizes: &[usize]) -> PruningPointProof {
        let mut nonce = 0;
        level_sizes
            .iter()
            .map(|&size| {
                (0..size)
                    .map(|_| {
                        let mut header = Header::from_precomputed_hash(Default::default(), vec![]);
                        header.nonce = nonce;
                        nonce += 1;
                        header.finalize();
                        Arc::new(header)
                    })
                    .collect()
            })
            .collect()
    }

    fn proof_chunks(proof: &PruningPointProof) -> impl Iterator<Item = PruningPointProofChunkMessage> + '_ {
        const TEST_CHUNK_SIZE: usize = 3;
        proof.iter().enumerate().rev().flat_map(|(level, headers)| {
            headers.chunks(TEST_CHUNK_SIZE).map(move |headers| PruningPointProofChunkMessage {
                chunk: headers.iter().map(|header| header.as_ref().into()).collect(),
                level: level as u32,
            })
        })
    }

    #[tokio::test]
    async fn proof_roundtrip_preserves_levels_and_header_order() {
        for sizes in [&[1][..], &[1, 101, 1], &[99], &[100], &[101], &[200], &[73, 4, 134, 2, 5]] {
            let proof = proof_with_levels(sizes);
            let chunks: Vec<_> = proof_chunks(&proof).collect();

            // A bounded channel exercises incremental receipt without buffering
            // the entire proof before the receiver runs.
            let (tx, rx) = mpsc::channel(1);
            let mut route = IncomingRoute::new(rx);
            let send = async move {
                for chunk in chunks {
                    tx.send(queued_test_message(make_message!(Payload::PruningPointProofChunk, chunk))).await.unwrap();
                }
                tx.send(queued_test_message(make_message!(Payload::PruningPointProofChunksEnd, PruningPointProofChunksEndMessage {})))
                    .await
                    .unwrap();
            };
            let (_, received) = tokio::join!(send, receive_pruning_point_proof(&mut route));
            let received = received.unwrap();
            let as_wire = |proof: &PruningPointProof| PruningPointProofMessage { headers: proof.iter().map(Into::into).collect() };
            assert_eq!(as_wire(&received), as_wire(&proof));
        }
    }

    #[tokio::test]
    async fn proof_rejects_unchunked_message() {
        let proof = proof_with_levels(&[1]);
        let legacy =
            make_message!(Payload::PruningPointProof, PruningPointProofMessage { headers: proof.iter().map(Into::into).collect() });
        let (tx, rx) = mpsc::channel(1);
        let mut route = IncomingRoute::new(rx);
        tx.send(queued_test_message(legacy)).await.unwrap();
        assert!(matches!(receive_pruning_point_proof(&mut route).await, Err(ProtocolError::UnexpectedMessage(..))));
    }

    #[tokio::test]
    async fn proof_waits_for_end_message() {
        let proof = proof_with_levels(&[3]);
        let (tx, rx) = mpsc::channel(1);
        let mut route = IncomingRoute::new(rx);
        tx.send(queued_test_message(make_message!(Payload::PruningPointProofChunk, proof_chunks(&proof).next().unwrap())))
            .await
            .unwrap();
        let receive = receive_pruning_point_proof(&mut route);
        tokio::pin!(receive);
        assert!(futures::poll!(&mut receive).is_pending());
        tx.send(queued_test_message(make_message!(Payload::PruningPointProofChunksEnd, PruningPointProofChunksEndMessage {})))
            .await
            .unwrap();
        assert_eq!(receive.await.unwrap()[0].len(), 3);
    }

    #[tokio::test]
    async fn proof_rejects_disconnect_before_end() {
        let proof = proof_with_levels(&[1]);
        let (tx, rx) = mpsc::channel(1);
        let mut route = IncomingRoute::new(rx);
        tx.send(queued_test_message(make_message!(Payload::PruningPointProofChunk, proof_chunks(&proof).next().unwrap())))
            .await
            .unwrap();
        drop(tx);
        assert!(matches!(receive_pruning_point_proof(&mut route).await, Err(ProtocolError::ConnectionClosed)));
    }

    #[tokio::test]
    async fn proof_rejects_invalid_header_before_end() {
        let (tx, rx) = mpsc::channel(1);
        let mut route = IncomingRoute::new(rx);
        tx.send(queued_test_message(make_message!(
            Payload::PruningPointProofChunk,
            PruningPointProofChunkMessage { chunk: vec![BlockHeader::default()], level: 0 }
        )))
        .await
        .unwrap();
        assert!(matches!(receive_pruning_point_proof(&mut route).await, Err(ProtocolError::ConversionError(_))));
    }

    #[tokio::test]
    async fn proof_reuses_header_arc_across_chunks() {
        let header = proof_with_levels(&[1])[0][0].clone();
        let wire_header: BlockHeader = header.as_ref().into();
        let (tx, rx) = mpsc::channel(3);
        let mut route = IncomingRoute::new(rx);
        for _ in 0..2 {
            tx.send(queued_test_message(make_message!(
                Payload::PruningPointProofChunk,
                PruningPointProofChunkMessage { chunk: vec![wire_header.clone()], level: 0 }
            )))
            .await
            .unwrap();
        }
        tx.send(queued_test_message(make_message!(Payload::PruningPointProofChunksEnd, PruningPointProofChunksEndMessage {})))
            .await
            .unwrap();
        let proof = receive_pruning_point_proof(&mut route).await.unwrap();
        assert_eq!(proof[0].len(), 2);
        assert!(Arc::ptr_eq(&proof[0][0], &proof[0][1]));
    }

    #[tokio::test]
    async fn proof_rejects_invalid_chunks() {
        let proof = proof_with_levels(&[1]);
        let chunk = proof_chunks(&proof).next().unwrap();
        let level_one = PruningPointProofChunkMessage { level: 1, ..chunk.clone() };
        let level_two = PruningPointProofChunkMessage { level: 2, ..chunk.clone() };
        for chunks in [
            vec![PruningPointProofChunkMessage { chunk: vec![], level: 0 }],
            vec![level_two.clone(), chunk.clone()],
            vec![level_two, level_one, chunk.clone(), PruningPointProofChunkMessage { level: 1, ..chunk.clone() }],
            vec![PruningPointProofChunkMessage { level: u32::MAX, ..chunk.clone() }],
        ] {
            let (tx, rx) = mpsc::channel(chunks.len());
            let mut route = IncomingRoute::new(rx);
            for chunk in chunks {
                tx.send(queued_test_message(make_message!(Payload::PruningPointProofChunk, chunk))).await.unwrap();
            }
            assert!(matches!(receive_pruning_point_proof(&mut route).await, Err(ProtocolError::Other(_))));
        }
    }

    #[test]
    fn proof_rejects_cumulative_header_memory_of_one_gib() {
        let header = Header::from_precomputed_hash(Default::default(), vec![]);
        let header_size = header.estimate_mem_bytes() + size_of::<Arc<Header>>() * 2 + size_of::<Hash>();
        let mut cumulative_size = MAX_PRUNING_POINT_PROOF_SIZE - header_size - 1;
        add_pruning_point_proof_header_size(&mut cumulative_size, &header).unwrap();
        assert_eq!(cumulative_size, MAX_PRUNING_POINT_PROOF_SIZE - 1);
        assert!(add_pruning_point_proof_header_size(&mut cumulative_size, &header).is_err());
    }
}
