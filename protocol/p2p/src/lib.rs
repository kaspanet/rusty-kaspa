pub mod pb {
    // this one includes messages.proto + p2p.proto + rcp.proto
    tonic::include_proto!("protowire");
}

pub mod common;
pub mod convert;
pub mod echo;

mod codec;
mod core;
mod handshake;
mod message_size;

pub use crate::core::adaptor::{Adaptor, ConnectionInitializer};
pub use crate::core::connection_handler::ConnectionError;
pub use crate::core::hub::Hub;
pub use crate::core::payload_type::KaspadMessagePayloadType;
pub use crate::core::peer::{Peer, PeerKey, PeerProperties};
pub use crate::core::router::{BLANK_ROUTE_ID, IncomingRoute, QueuedMessage, Router, SharedIncomingRoute};
pub use handshake::KaspadHandshake;
