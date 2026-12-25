pub mod flow_context;
pub mod flow_trait;
pub mod flowcontext;
pub mod ibd;
pub mod service;
pub mod user_agent_rule;
pub mod v10;
pub mod v11;
pub mod v12;

/// Give directly constructed test routes a permit without a practical queue limit.
#[cfg(test)]
pub(crate) fn queued_test_message(message: kaspa_p2p_lib::pb::KaspadMessage) -> kaspa_p2p_lib::QueuedMessage {
    use std::sync::{Arc, LazyLock};
    use tokio::sync::Semaphore;

    static TEST_BUDGET: LazyLock<Arc<Semaphore>> = LazyLock::new(|| Arc::new(Semaphore::new(Semaphore::MAX_PERMITS)));
    let permit = TEST_BUDGET.clone().try_acquire_owned().unwrap();
    kaspa_p2p_lib::QueuedMessage::new(message, permit)
}
