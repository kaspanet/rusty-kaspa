use crate::core::hub::HubEvent;
use crate::pb::RejectMessage;
use crate::pb::{KaspadMessage, kaspad_message::Payload as KaspadMessagePayload};
use crate::{KaspadMessagePayloadType, common::ProtocolError};
use crate::{Peer, make_message};
use kaspa_core::{debug, error, info, trace, warn};
use kaspa_utils::networking::PeerId;
use parking_lot::{Mutex, RwLock};
use seqlock::SeqLock;
use std::fmt::{Debug, Display};
use std::net::SocketAddr;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};
use std::{collections::HashMap, sync::Arc};
use tokio::select;
use tokio::sync::mpsc::error::TrySendError;
use tokio::sync::mpsc::{Receiver as MpscReceiver, Sender as MpscSender, channel as mpsc_channel};
use tokio::sync::oneshot::{Sender as OneshotSender, channel as oneshot_channel};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use tokio::time::{Instant as TokioInstant, sleep_until};
use tonic::Streaming;

use super::peer::{PeerKey, PeerProperties};

/// Maximum estimated Rust storage across one peer's incoming flow queues.
/// Allocator metadata and buffers held by tonic or flows after dequeue are not included.
pub(crate) const MAX_INCOMING_QUEUED_BYTES: usize = 120 * 1024 * 1024;
/// Maximum estimated Rust storage in one peer's outgoing queue.
/// Allocator metadata and buffers held by tonic after dequeue are not included.
pub(crate) const MAX_OUTGOING_QUEUED_BYTES: usize = 120 * 1024 * 1024;
const QUEUE_RETRY_INTERVAL: Duration = Duration::from_secs(1);
const QUEUE_RETRY_TIMEOUT: Duration = Duration::from_secs(30);

/// Holds a message's reservation until it leaves an incoming or outgoing queue.
#[derive(Debug)]
pub struct QueuedMessage {
    message: KaspadMessage,
    _permit: OwnedSemaphorePermit,
}

impl QueuedMessage {
    /// Hold an acquired memory reservation until the message leaves its queue.
    pub fn new(message: KaspadMessage, permit: OwnedSemaphorePermit) -> Self {
        Self { message, _permit: permit }
    }

    pub(crate) fn into_message(self) -> KaspadMessage {
        self.message
    }
}

pub struct IncomingRoute {
    rx: MpscReceiver<QueuedMessage>,
    id: u32,
}

// BLANK_ROUTE_ID is the value that is used in the p2p when no request or response IDs
// are needed. To support backward compatibility, this is set to the default gRPC value
// for uint32.
pub const BLANK_ROUTE_ID: u32 = 0;
static ROUTE_ID: AtomicU32 = AtomicU32::new(BLANK_ROUTE_ID + 1);

impl IncomingRoute {
    pub fn new(rx: MpscReceiver<QueuedMessage>) -> Self {
        let id = ROUTE_ID.fetch_add(1, Ordering::SeqCst);
        Self { rx, id }
    }

    /// Receive a message and release its queue reservation before handing it to the flow.
    pub async fn recv(&mut self) -> Option<KaspadMessage> {
        self.rx.recv().await.map(QueuedMessage::into_message)
    }

    pub fn id(&self) -> u32 {
        self.id
    }
}

#[derive(Clone)]
pub struct SharedIncomingRoute(Arc<tokio::sync::Mutex<IncomingRoute>>);

impl SharedIncomingRoute {
    pub fn new(incoming_route: IncomingRoute) -> Self {
        Self(Arc::new(tokio::sync::Mutex::new(incoming_route)))
    }

    pub async fn recv(&mut self) -> Option<KaspadMessage> {
        self.0.lock().await.recv().await
    }
}

/// The policy for handling the case where route capacity is reached for a specific route type
#[derive(Clone, Copy)]
pub enum IncomingRouteOverflowPolicy {
    /// Drop the incoming message
    Drop,

    /// Disconnect from this peer
    Disconnect,
}

#[derive(Debug)]
enum QueueSendError {
    Closed,
    TimedOut,
}

impl From<KaspadMessagePayloadType> for IncomingRouteOverflowPolicy {
    fn from(msg_type: KaspadMessagePayloadType) -> Self {
        match msg_type {
            // Inv messages are unique in the sense that no harm is done if some of them are dropped
            KaspadMessagePayloadType::InvTransactions | KaspadMessagePayloadType::InvRelayBlock => IncomingRouteOverflowPolicy::Drop,
            _ => IncomingRouteOverflowPolicy::Disconnect,
        }
    }
}

#[derive(Debug, Default)]
struct RouterMutableState {
    /// Used on router init to signal the router receive loop to start listening
    start_signal: Option<OneshotSender<()>>,

    /// Used on router close to signal the router receive loop to exit
    shutdown_signal: Option<OneshotSender<()>>,

    /// Properties of the peer
    properties: Arc<PeerProperties>,

    /// Duration of the last ping to this peer
    last_ping_duration: u64,
}

impl RouterMutableState {
    fn new(start_signal: Option<OneshotSender<()>>, shutdown_signal: Option<OneshotSender<()>>) -> Self {
        Self { start_signal, shutdown_signal, ..Default::default() }
    }
}

/// A router object for managing the communication to a network peer. It is named a router because it's responsible
/// for internally routing messages to P2P flows based on registration and message types
#[derive(Debug)]
pub struct Router {
    /// Internal identity of this peer
    identity: SeqLock<PeerId>,

    /// The socket address of this peer
    net_address: SocketAddr,

    /// Indicates whether this connection is an outbound connection
    is_outbound: bool,

    /// Time of creation of this object and the connection it holds
    connection_started: Instant,

    /// Routing map for mapping messages to subscribed flows
    routing_map_by_type: RwLock<HashMap<KaspadMessagePayloadType, MpscSender<QueuedMessage>>>,

    routing_map_by_id: RwLock<HashMap<u32, MpscSender<QueuedMessage>>>,

    /// The outgoing route for sending messages to this peer
    outgoing_route: MpscSender<QueuedMessage>,
    /// Shared by all incoming flow routes for this peer.
    incoming_budget: Arc<Semaphore>,
    /// Shared by all outgoing messages for this peer.
    outgoing_budget: Arc<Semaphore>,

    /// A channel sender for internal event management. Used to send information from each router to a central hub object
    hub_sender: MpscSender<HubEvent>,

    /// Used for managing router mutable state
    mutable_state: Mutex<RouterMutableState>,
}

impl Display for Router {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.net_address)
    }
}

impl From<&Router> for PeerKey {
    fn from(value: &Router) -> Self {
        Self::new(value.identity.read(), value.net_address.ip().into())
    }
}

impl From<&Router> for Peer {
    fn from(router: &Router) -> Self {
        Self::new(
            router.identity(),
            router.net_address,
            router.is_outbound,
            router.connection_started,
            router.properties(),
            router.last_ping_duration(),
        )
    }
}

fn message_summary(msg: &KaspadMessage) -> impl Debug {
    // TODO (low priority): display a concise summary of the message. Printing full messages
    // overflows the logs and is hardly useful, hence we currently only return the type
    msg.payload.as_ref().map(std::convert::Into::<KaspadMessagePayloadType>::into)
}

impl Router {
    pub(crate) async fn new(
        net_address: SocketAddr,
        is_outbound: bool,
        hub_sender: MpscSender<HubEvent>,
        mut incoming_stream: Streaming<KaspadMessage>,
        outgoing_route: MpscSender<QueuedMessage>,
    ) -> Arc<Self> {
        let (start_sender, start_receiver) = oneshot_channel();
        let (shutdown_sender, mut shutdown_receiver) = oneshot_channel();

        let router = Arc::new(Router {
            identity: Default::default(),
            net_address,
            is_outbound,
            connection_started: Instant::now(),
            routing_map_by_type: RwLock::new(HashMap::new()),
            routing_map_by_id: RwLock::new(HashMap::new()),
            outgoing_route,
            incoming_budget: Arc::new(Semaphore::new(MAX_INCOMING_QUEUED_BYTES)),
            outgoing_budget: Arc::new(Semaphore::new(MAX_OUTGOING_QUEUED_BYTES)),
            hub_sender,
            mutable_state: Mutex::new(RouterMutableState::new(Some(start_sender), Some(shutdown_sender))),
        });

        let router_clone = router.clone();
        // Start the router receive loop
        tokio::spawn(async move {
            // Wait for a start signal before entering the receive loop
            let _ = start_receiver.await;
            loop {
                select! {
                    biased; // We use biased polling so that the shutdown signal is always checked first

                    _ = &mut shutdown_receiver => {
                        debug!("P2P, Router receive loop - shutdown signal received, exiting router receive loop, router-id: {}", router.identity());
                        break;
                    }

                    res = incoming_stream.message() => match res {
                        Ok(Some(msg)) => {
                            trace!("P2P msg: {:?}, router-id: {}, peer: {}", message_summary(&msg), router.identity(), router);
                            let routing_result = select! {
                                biased;
                                _ = &mut shutdown_receiver => break,
                                result = router.route_to_flow(msg) => result,
                            };
                            match routing_result {
                                Ok(()) => {},
                                Err(e) => {
                                    match e {
                                        ProtocolError::IgnorableReject(reason) => {
                                            debug!("P2P, got reject message: {} from peer: {}", reason, router);
                                        }
                                        ProtocolError::Rejected(reason) => {
                                            warn!("P2P, got reject message: {} from peer: {}", reason, router);
                                        }
                                        e => {
                                            warn!("P2P, route error: {} for peer: {}", e, router);
                                        }
                                    }
                                    break;
                                },
                            }
                        }
                        Ok(None) => {
                            info!("P2P, incoming stream ended from peer {}", router);
                            break;
                        }
                        Err(status) => {
                            if let Some(err) = match_for_io_error(&status) {
                                info!("P2P, network error: {} from peer {}", err, router);
                            } else {
                                info!("P2P, network error: {} from peer {}", status, router);
                            }
                            break;
                        }
                    }
                }
            }
            router.close().await;
            debug!("P2P, Router receive loop - exited, router-id: {}, router refs: {}", router.identity(), Arc::strong_count(&router));
        });

        router_clone
    }

    /// Internal identity of this peer
    pub fn identity(&self) -> PeerId {
        self.identity.read()
    }

    pub fn set_identity(&self, identity: PeerId) {
        *self.identity.lock_write() = identity;
    }

    /// The socket address of this peer
    pub fn net_address(&self) -> SocketAddr {
        self.net_address
    }

    pub fn key(&self) -> PeerKey {
        self.into()
    }

    /// Indicates whether this connection is an outbound connection
    pub fn is_outbound(&self) -> bool {
        self.is_outbound
    }

    pub(crate) fn is_closed(&self) -> bool {
        self.mutable_state.lock().shutdown_signal.is_none()
    }

    pub fn connection_started(&self) -> Instant {
        self.connection_started
    }

    pub fn time_connected(&self) -> u64 {
        Instant::now().duration_since(self.connection_started).as_millis() as u64
    }

    pub fn properties(&self) -> Arc<PeerProperties> {
        self.mutable_state.lock().properties.clone()
    }

    pub fn set_properties(&self, properties: Arc<PeerProperties>) {
        self.mutable_state.lock().properties = properties;
    }

    /// Sets the duration of the last ping
    pub fn set_last_ping_duration(&self, last_ping_duration: u64) {
        self.mutable_state.lock().last_ping_duration = last_ping_duration;
    }

    pub fn last_ping_duration(&self) -> u64 {
        self.mutable_state.lock().last_ping_duration
    }

    pub fn incoming_flow_baseline_channel_size() -> usize {
        256
    }

    /// Send a signal to start this router's receive loop
    pub fn start(&self) {
        // Acquire state mutex and send the start signal
        let op = self.mutable_state.lock().start_signal.take();
        if let Some(signal) = op {
            let _ = signal.send(());
        } else {
            debug!("P2P, Router start was called more than once, router-id: {}", self.identity());
        }
    }

    /// Subscribe to specific message types.
    ///
    /// This should be used by `ConnectionInitializer` instances to register application-specific flows
    pub fn subscribe(&self, msg_types: Vec<KaspadMessagePayloadType>) -> IncomingRoute {
        self.subscribe_with_capacity(msg_types, Self::incoming_flow_baseline_channel_size())
    }

    /// Subscribe to specific message types with a specific channel capacity.
    ///
    /// This should be used by `ConnectionInitializer` instances to register application-specific flows.
    pub fn subscribe_with_capacity(&self, msg_types: Vec<KaspadMessagePayloadType>, capacity: usize) -> IncomingRoute {
        let (sender, receiver) = mpsc_channel(capacity);
        let incoming_route = IncomingRoute::new(receiver);
        let mut map_by_type = self.routing_map_by_type.write();
        for msg_type in msg_types {
            match map_by_type.insert(msg_type, sender.clone()) {
                Some(_) => {
                    // Overrides an existing route -- panic
                    error!(
                        "P2P, Router::subscribe overrides an existing message type: {:?}, router-id: {}",
                        msg_type,
                        self.identity()
                    );
                    panic!("P2P, Tried to subscribe to an existing route");
                }
                None => {
                    trace!("P2P, Router::subscribe - msg_type: {:?} route is registered, router-id:{:?}", msg_type, self.identity());
                }
            }
        }
        let mut map_by_id = self.routing_map_by_id.write();
        match map_by_id.insert(incoming_route.id, sender.clone()) {
            Some(_) => {
                // Overrides an existing route -- panic
                error!(
                    "P2P, Router::subscribe overrides an existing route id: {:?}, router-id: {}",
                    incoming_route.id,
                    self.identity()
                );
                panic!("P2P, Tried to subscribe to an existing route");
            }
            None => {
                trace!(
                    "P2P, Router::subscribe - route id: {:?} route is registered, router-id:{:?}",
                    incoming_route.id,
                    self.identity()
                );
            }
        }
        incoming_route
    }

    /// Routes a message coming from the network to the corresponding registered flow.
    pub async fn route_to_flow(&self, msg: KaspadMessage) -> Result<(), ProtocolError> {
        if msg.payload.is_none() {
            debug!("P2P, Route to flow got empty payload, peer: {}", self);
            return Err(ProtocolError::Other("received kaspad p2p message with empty payload"));
        }
        let msg_type: KaspadMessagePayloadType = msg.payload.as_ref().expect("payload was just verified").into();
        // Handle the special case of a reject message ending the connection
        if msg_type == KaspadMessagePayloadType::Reject {
            let Some(KaspadMessagePayload::Reject(reject)) = msg.payload else { unreachable!() };
            return Err(ProtocolError::from_reject_message(reject.reason));
        }

        let op = if msg.response_id != BLANK_ROUTE_ID {
            self.routing_map_by_id.read().get(&msg.response_id).cloned()
        } else {
            self.routing_map_by_type.read().get(&msg_type).cloned()
        };

        if let Some(sender) = op {
            let policy = IncomingRouteOverflowPolicy::from(msg_type);
            let bytes = u32::try_from(crate::message_size::message_storage_bytes(&msg))
                .ok()
                .filter(|&bytes| bytes > 0 && bytes as usize <= MAX_INCOMING_QUEUED_BYTES);
            let Some(bytes) = bytes else {
                if matches!(policy, IncomingRouteOverflowPolicy::Drop) {
                    return Ok(());
                }
                return Err(ProtocolError::IncomingRouteCapacityReached(msg_type, self.to_string()));
            };
            match Self::queue_message_with_retry(
                &sender,
                &self.incoming_budget,
                msg,
                bytes,
                policy,
                QUEUE_RETRY_TIMEOUT,
                QUEUE_RETRY_INTERVAL,
            )
            .await
            {
                Ok(()) => Ok(()),
                Err(QueueSendError::Closed) => Err(ProtocolError::ConnectionClosed),
                Err(QueueSendError::TimedOut) => Err(ProtocolError::IncomingRouteCapacityReached(msg_type, self.to_string())),
            }
        } else {
            Err(ProtocolError::NoRouteForMessageType(msg_type))
        }
    }

    /// Retry a full message or byte queue once per interval, retaining no permit while waiting.
    async fn queue_message_with_retry(
        sender: &MpscSender<QueuedMessage>,
        budget: &Arc<Semaphore>,
        msg: KaspadMessage,
        bytes: u32,
        policy: IncomingRouteOverflowPolicy,
        timeout: Duration,
        retry_interval: Duration,
    ) -> Result<(), QueueSendError> {
        let deadline = TokioInstant::now().checked_add(timeout).ok_or(QueueSendError::TimedOut)?;
        loop {
            match sender.try_reserve() {
                Ok(slot) => {
                    if let Ok(permit) = budget.clone().try_acquire_many_owned(bytes) {
                        slot.send(QueuedMessage::new(msg, permit));
                        return Ok(());
                    }
                }
                Err(TrySendError::Closed(_)) => return Err(QueueSendError::Closed),
                Err(TrySendError::Full(_)) => {}
            }

            if matches!(policy, IncomingRouteOverflowPolicy::Drop) {
                return Ok(());
            }
            let now = TokioInstant::now();
            if now >= deadline {
                return Err(QueueSendError::TimedOut);
            }
            sleep_until(now.checked_add(retry_interval).unwrap_or(deadline).min(deadline)).await;
        }
    }

    /// Enqueues a locally-originated message to be sent to the network peer
    pub async fn enqueue(&self, msg: KaspadMessage) -> Result<(), ProtocolError> {
        self.enqueue_with_timeout(msg, QUEUE_RETRY_TIMEOUT).await
    }

    /// Enqueues a locally-originated message, waiting at most `timeout` for queue capacity.
    /// A zero timeout makes a single attempt without waiting.
    async fn enqueue_with_timeout(&self, msg: KaspadMessage, timeout: Duration) -> Result<(), ProtocolError> {
        assert!(msg.payload.is_some(), "Kaspad P2P message should always have a value");
        let msg_type: KaspadMessagePayloadType = msg.payload.as_ref().unwrap().into();
        let policy = IncomingRouteOverflowPolicy::from(msg_type);
        let bytes = u32::try_from(crate::message_size::message_storage_bytes(&msg))
            .ok()
            .filter(|&bytes| bytes > 0 && bytes as usize <= MAX_OUTGOING_QUEUED_BYTES);
        let Some(bytes) = bytes else {
            if matches!(policy, IncomingRouteOverflowPolicy::Drop) {
                return Ok(());
            }
            return Err(ProtocolError::OutgoingRouteCapacityReached(self.to_string()));
        };
        match Self::queue_message_with_retry(
            &self.outgoing_route,
            &self.outgoing_budget,
            msg,
            bytes,
            policy,
            timeout,
            QUEUE_RETRY_INTERVAL,
        )
        .await
        {
            Ok(()) => Ok(()),
            Err(QueueSendError::Closed) => Err(ProtocolError::ConnectionClosed),
            Err(QueueSendError::TimedOut) => Err(ProtocolError::OutgoingRouteCapacityReached(self.to_string())),
        }
    }

    /// Based on the type of the protocol error, tries sending a reject message before shutting down the connection
    pub async fn try_sending_reject_message(&self, err: &ProtocolError) {
        if err.can_send_outgoing_message() {
            // Send an explicit reject message for easier tracing of logical bugs causing protocol errors.
            // No need to handle errors since we are closing anyway. Make a single attempt without waiting:
            // if the peer is not draining its queue, closing must not be delayed until the queue timeout.
            let reject = make_message!(KaspadMessagePayload::Reject, RejectMessage { reason: err.to_reject_message() });
            let _ = self.enqueue_with_timeout(reject, Duration::ZERO).await;
        }
    }

    /// Closes the router, signals exit, and cleans up all resources so that underlying connections will be aborted correctly.
    /// Returns true of this is the first call to close
    pub async fn close(self: &Arc<Router>) -> bool {
        // Acquire state mutex and send the shutdown signal
        // NOTE: Using a block to drop the lock asap
        {
            let mut state = self.mutable_state.lock();

            // Make sure start signal was fired, just in case `self.start()` was never called
            if let Some(signal) = state.start_signal.take() {
                let _ = signal.send(());
            }

            if let Some(signal) = state.shutdown_signal.take() {
                let _ = signal.send(());
            } else {
                // This means the router was already closed
                trace!("P2P, Router close was called more than once, router-id: {}", self.identity());
                return false;
            }
        }

        // Drop all flow senders
        self.routing_map_by_type.write().clear();
        self.routing_map_by_id.write().clear();

        // Send a close notification to the central Hub
        self.hub_sender.send(HubEvent::PeerClosing(self.clone())).await.expect("hub receiver should never drop before senders");

        true
    }
}

fn match_for_io_error(err_status: &tonic::Status) -> Option<&std::io::Error> {
    let mut err: &(dyn std::error::Error + 'static) = err_status;

    loop {
        if let Some(io_err) = err.downcast_ref::<std::io::Error>() {
            return Some(io_err);
        }

        // h2::Error do not expose std::io::Error with `source()`
        // https://github.com/hyperium/h2/pull/462
        if let Some(h2_err) = err.downcast_ref::<h2::Error>()
            && let Some(io_err) = h2_err.get_io()
        {
            return Some(io_err);
        }

        err = err.source()?;
    }
}

#[cfg(test)]
mod message_budget_tests {
    use super::*;
    use crate::pb::{BlockHeadersMessage, BlockMessage, InvTransactionsMessage, TransactionMessage};

    fn transaction(payload_bytes: usize) -> KaspadMessage {
        KaspadMessage {
            payload: Some(KaspadMessagePayload::Transaction(TransactionMessage {
                payload: vec![0; payload_bytes],
                ..Default::default()
            })),
            ..Default::default()
        }
    }

    fn router_with_budgets(incoming_bytes: usize, outgoing_bytes: usize, messages: usize) -> (Router, MpscReceiver<QueuedMessage>) {
        let (outgoing_route, receiver) = mpsc_channel(messages);
        let (hub_sender, _) = mpsc_channel(1);
        let router = Router {
            identity: Default::default(),
            net_address: "127.0.0.1:12345".parse().unwrap(),
            is_outbound: false,
            connection_started: Instant::now(),
            routing_map_by_type: RwLock::default(),
            routing_map_by_id: RwLock::default(),
            outgoing_route,
            incoming_budget: Arc::new(Semaphore::new(incoming_bytes)),
            outgoing_budget: Arc::new(Semaphore::new(outgoing_bytes)),
            hub_sender,
            mutable_state: Mutex::new(RouterMutableState::default()),
        };
        (router, receiver)
    }

    #[tokio::test]
    async fn queued_memory_is_bounded_and_released_on_consume() {
        let message = transaction(64);
        let size = crate::message_size::message_storage_bytes(&message);
        assert!(size >= 64 + std::mem::size_of::<KaspadMessage>());
        let (router, mut receiver) = router_with_budgets(MAX_INCOMING_QUEUED_BYTES, size * 2 - 1, 4);

        router.enqueue(message.clone()).await.unwrap();
        assert_eq!(router.outgoing_budget.available_permits(), size - 1);

        receiver.recv().await.unwrap().into_message();
        assert_eq!(router.outgoing_budget.available_permits(), size * 2 - 1);
        router.enqueue(message).await.unwrap();
    }

    #[tokio::test]
    async fn reject_message_does_not_wait_for_full_queue() {
        let message = transaction(64);
        let size = crate::message_size::message_storage_bytes(&message);
        let (router, mut receiver) = router_with_budgets(MAX_INCOMING_QUEUED_BYTES, size, 4);
        router.enqueue(message).await.unwrap();
        assert_eq!(router.outgoing_budget.available_permits(), 0);

        // The outgoing byte budget is exhausted, so the reject cannot be queued. It must be dropped
        // immediately rather than retried until QUEUE_RETRY_TIMEOUT.
        // Bound the call well below QUEUE_RETRY_INTERVAL: a single retry would already exceed it.
        tokio::time::timeout(QUEUE_RETRY_INTERVAL / 2, router.try_sending_reject_message(&ProtocolError::Other("test")))
            .await
            .expect("reject must not wait for queue capacity");

        receiver.recv().await.unwrap().into_message();
        assert!(receiver.try_recv().is_err());
    }

    #[tokio::test]
    async fn disconnect_releases_queued_memory() {
        let message = transaction(64);
        let (router, receiver) = router_with_budgets(MAX_INCOMING_QUEUED_BYTES, MAX_OUTGOING_QUEUED_BYTES, 4);
        router.enqueue(message).await.unwrap();
        assert!(router.outgoing_budget.available_permits() < MAX_OUTGOING_QUEUED_BYTES);
        drop(receiver);
        assert_eq!(router.outgoing_budget.available_permits(), MAX_OUTGOING_QUEUED_BYTES);
    }

    #[tokio::test]
    async fn normal_batch_drains_within_budget() {
        let (router, mut receiver) = router_with_budgets(MAX_INCOMING_QUEUED_BYTES, MAX_OUTGOING_QUEUED_BYTES, 4);
        for _ in 0..99 {
            router.enqueue(transaction(100_000)).await.unwrap();
            receiver.recv().await.unwrap().into_message();
        }
        assert_eq!(router.outgoing_budget.available_permits(), MAX_OUTGOING_QUEUED_BYTES);
    }

    #[tokio::test]
    async fn incoming_queue_is_bounded_and_released_on_receive() {
        let message = transaction(64);
        let size = crate::message_size::message_storage_bytes(&message);
        let (router, _receiver) = router_with_budgets(size * 2 - 1, MAX_OUTGOING_QUEUED_BYTES, 4);
        let mut incoming = router.subscribe(vec![KaspadMessagePayloadType::Transaction]);

        router.route_to_flow(message.clone()).await.unwrap();
        assert_eq!(router.incoming_budget.available_permits(), size - 1);

        incoming.recv().await.unwrap();
        assert_eq!(router.incoming_budget.available_permits(), size * 2 - 1);
        router.route_to_flow(message).await.unwrap();
        drop(incoming);
        assert_eq!(router.incoming_budget.available_permits(), size * 2 - 1);
    }

    #[tokio::test]
    async fn incoming_and_outgoing_queues_have_independent_budgets() {
        let message = transaction(64);
        let size = crate::message_size::message_storage_bytes(&message);
        let (router, mut receiver) = router_with_budgets(size, size, 4);
        let mut incoming = router.subscribe(vec![KaspadMessagePayloadType::Transaction]);

        router.enqueue(message.clone()).await.unwrap();
        router.route_to_flow(message).await.unwrap();
        assert_eq!(router.incoming_budget.available_permits(), 0);
        assert_eq!(router.outgoing_budget.available_permits(), 0);

        receiver.recv().await.unwrap().into_message();
        assert_eq!(router.outgoing_budget.available_permits(), size);
        assert_eq!(router.incoming_budget.available_permits(), 0);
        incoming.recv().await.unwrap();
        assert_eq!(router.incoming_budget.available_permits(), size);
    }

    #[tokio::test]
    async fn incoming_routes_share_one_budget() {
        let transaction = transaction(64);
        let headers =
            KaspadMessage { payload: Some(KaspadMessagePayload::BlockHeaders(BlockHeadersMessage::default())), ..Default::default() };
        let transaction_size = crate::message_size::message_storage_bytes(&transaction);
        let headers_size = crate::message_size::message_storage_bytes(&headers);
        let total = transaction_size + headers_size - 1;
        let (router, _receiver) = router_with_budgets(total, MAX_OUTGOING_QUEUED_BYTES, 4);
        let mut transactions = router.subscribe(vec![KaspadMessagePayloadType::Transaction]);
        let mut block_headers = router.subscribe(vec![KaspadMessagePayloadType::BlockHeaders]);

        router.route_to_flow(transaction).await.unwrap();
        assert_eq!(router.incoming_budget.available_permits(), headers_size - 1);
        transactions.recv().await.unwrap();
        router.route_to_flow(headers).await.unwrap();
        block_headers.recv().await.unwrap();
        assert_eq!(router.incoming_budget.available_permits(), total);
    }

    #[tokio::test]
    async fn repeated_block_responses_hit_byte_limit_before_message_limit() {
        let block = KaspadMessage {
            payload: Some(KaspadMessagePayload::IbdBlock(BlockMessage {
                transactions: vec![TransactionMessage { payload: vec![0; 100_059], ..Default::default() }],
                ..Default::default()
            })),
            ..Default::default()
        };
        let block_bytes = crate::message_size::message_storage_bytes(&block);
        let (router, receiver) = router_with_budgets(MAX_INCOMING_QUEUED_BYTES, MAX_OUTGOING_QUEUED_BYTES, 131_328);
        let mut accepted = 0;
        while router.outgoing_budget.available_permits() >= block_bytes {
            router.enqueue(block.clone()).await.unwrap();
            accepted += 1;
        }
        assert!(accepted > 0 && accepted < 2_000);
        assert!(router.outgoing_budget.available_permits() < block_bytes);
        drop(receiver);
        assert_eq!(router.outgoing_budget.available_permits(), MAX_OUTGOING_QUEUED_BYTES);
    }

    #[tokio::test]
    async fn drop_policy_discards_messages_when_count_or_bytes_are_full() {
        let message = transaction(64);
        let bytes = crate::message_size::message_storage_bytes(&message) as u32;
        let (router, mut receiver) = router_with_budgets(MAX_INCOMING_QUEUED_BYTES, bytes as usize, 1);

        Router::queue_message_with_retry(
            &router.outgoing_route,
            &router.outgoing_budget,
            message.clone(),
            bytes,
            IncomingRouteOverflowPolicy::Drop,
            Duration::from_millis(80),
            Duration::from_millis(10),
        )
        .await
        .unwrap();
        assert_eq!(router.outgoing_budget.available_permits(), 0);

        // Both the message slot and byte budget are full; Drop does not wait.
        Router::queue_message_with_retry(
            &router.outgoing_route,
            &router.outgoing_budget,
            message.clone(),
            bytes,
            IncomingRouteOverflowPolicy::Drop,
            Duration::ZERO,
            Duration::from_millis(10),
        )
        .await
        .unwrap();
        assert_eq!(router.outgoing_budget.available_permits(), 0);

        let queued = receiver.recv().await.unwrap();
        // The message slot is free, but the byte budget remains held by the queued message.
        Router::queue_message_with_retry(
            &router.outgoing_route,
            &router.outgoing_budget,
            message,
            bytes,
            IncomingRouteOverflowPolicy::Drop,
            Duration::ZERO,
            Duration::from_millis(10),
        )
        .await
        .unwrap();
        assert!(receiver.try_recv().is_err());
        drop(queued);
    }

    #[tokio::test]
    async fn inventory_messages_are_dropped_from_full_incoming_and_outgoing_routes() {
        let message = KaspadMessage {
            payload: Some(KaspadMessagePayload::InvTransactions(InvTransactionsMessage::default())),
            ..Default::default()
        };
        let bytes = crate::message_size::message_storage_bytes(&message);
        let (router, mut outgoing) = router_with_budgets(bytes, bytes, 1);
        let mut incoming = router.subscribe_with_capacity(vec![KaspadMessagePayloadType::InvTransactions], 1);

        router.route_to_flow(message.clone()).await.unwrap();
        router.route_to_flow(message.clone()).await.unwrap();
        assert_eq!(router.incoming_budget.available_permits(), 0);
        incoming.recv().await.unwrap();
        assert!(incoming.rx.try_recv().is_err());

        router.enqueue(message.clone()).await.unwrap();
        router.enqueue(message).await.unwrap();
        assert_eq!(router.outgoing_budget.available_permits(), 0);
        outgoing.recv().await.unwrap().into_message();
        assert!(outgoing.try_recv().is_err());
    }

    #[tokio::test]
    async fn full_queue_retries_after_message_slot_and_bytes_are_released() {
        let message = transaction(64);
        let bytes = crate::message_size::message_storage_bytes(&message) as u32;
        let (router, mut receiver) = router_with_budgets(MAX_INCOMING_QUEUED_BYTES, bytes as usize, 1);
        router.enqueue(message.clone()).await.unwrap();

        let release = async {
            tokio::time::sleep(Duration::from_millis(25)).await;
            receiver.recv().await.unwrap().into_message();
        };
        let retry = Router::queue_message_with_retry(
            &router.outgoing_route,
            &router.outgoing_budget,
            message,
            bytes,
            IncomingRouteOverflowPolicy::Disconnect,
            Duration::from_millis(200),
            Duration::from_millis(10),
        );
        let (result, ()) = tokio::join!(retry, release);
        result.unwrap();
        assert!(receiver.try_recv().is_ok());
    }

    #[tokio::test]
    async fn full_queue_returns_timeout_for_byte_or_message_limit() {
        let message = transaction(64);
        let bytes = crate::message_size::message_storage_bytes(&message) as u32;
        for (budget_bytes, message_slots) in [(bytes as usize, 2), (bytes as usize * 2, 1)] {
            let (router, _receiver) = router_with_budgets(MAX_INCOMING_QUEUED_BYTES, budget_bytes, message_slots);
            router.enqueue(message.clone()).await.unwrap();

            let result = Router::queue_message_with_retry(
                &router.outgoing_route,
                &router.outgoing_budget,
                message.clone(),
                bytes,
                IncomingRouteOverflowPolicy::Disconnect,
                Duration::from_millis(80),
                Duration::from_millis(10),
            )
            .await;
            assert!(matches!(result, Err(QueueSendError::TimedOut)));
        }
    }
}
