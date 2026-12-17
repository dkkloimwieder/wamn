//! Progress of a single guest call. Concurrent calls may share a container.
use std::sync::{Arc, Mutex};
use wamn_connection::connection_facts::ConnectionAnswer;
use wamn_connection::connection_memory::ConnectionStatus;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refusal {
    Disabled,
    GenerationChanged,
    Unavailable,
    ReadOnly,
}

#[derive(Default, Debug)]
pub struct Observation {
    pub answer: Option<Arc<ConnectionAnswer>>,
    pub refusal: Option<Refusal>,
    pub dispatched: bool,
    pub absent: bool,
    pub requested: Option<usize>,
    pub completed: usize,
    pub lost: Option<crate::store::ObjectErrorType>,
}

tokio::task_local! {
    static CALL: Arc<Mutex<Observation>>;
}

/// Only observe the future being polled, including its repeated authority checks.
/// Keep store work inside this future or pass the observation to the task that runs it.
pub async fn observe<T>(state: &Arc<Mutex<Observation>>, effect: impl Future<Output = T>) -> T {
    CALL.scope(Arc::clone(state), effect).await
}

/// Update the current guest call when observation is active.
pub fn record(update: impl FnOnce(&mut Observation)) {
    let _ = CALL.try_with(|state| {
        update(
            &mut state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        );
    });
}

pub(crate) fn authorized(answer: Option<&Arc<ConnectionAnswer>>, generation: Option<i64>) -> bool {
    let refusal = match answer {
        None => Some(Refusal::Unavailable),
        Some(a) if a.fact.status != ConnectionStatus::Active => Some(Refusal::Disabled),
        Some(a) if generation.is_some_and(|g| g != a.fact.active_generation) => {
            Some(Refusal::GenerationChanged)
        }
        Some(_) => None,
    };
    record(|call| {
        call.answer = answer.map(Arc::clone);
        call.refusal = refusal;
    });
    refusal.is_none()
}
