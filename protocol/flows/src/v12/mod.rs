use crate::{flow_context::FlowContext, flow_trait::Flow, v10};
use kaspa_p2p_lib::Router;
use std::sync::Arc;

pub(crate) mod request_pruning_point_quhash;

pub(crate) const QUHASH_FLOW_CONTROL_WINDOW: usize = 10;
pub(crate) const MAX_UTXOS_PER_CHUNK: usize = 1000;

pub fn register(ctx: FlowContext, router: Arc<Router>) -> Vec<Box<dyn Flow>> {
    v10::register_flows(ctx, router, 12)
}
