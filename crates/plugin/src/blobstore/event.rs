//! One diagnostic per guest call, including a dropped future.
use crate::call_event::{CallContext, Outbound, enabled};
use serde_json::{Map, json};
use std::sync::{Arc, Mutex};
use tokio::time::Instant;
use wamn_authority::EffectOutcome;
use wamn_blobstore::observation::{Observation, Refusal, observe};
use wamn_blobstore::store::{ObjectErrorType, StoreError};
use wamn_engine::invocation_trace::InvocationTrace;
use wamn_log_event::{Body, Severity};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Failure {
    Absent,
    InvalidKey,
    ReadOnly,
    Unsupported,
    Intake,
    ListingTooLarge,
    AlreadyExists,
    Deadline,
    BackendTimeout,
    Transport,
    ResponseLost,
    InvalidAlias,
    AuthorityDenied,
    Incompatible,
    Unbound,
    MissingProbeBinding,
    Disabled,
    Unavailable,
    GenerationChanged,
    AccessDenied,
    Cancelled,
    CancelledAfterDispatch,
}

impl Failure {
    fn diagnostic(self) -> (&'static str, Severity) {
        use Severity::{Critical, Error, Info, Warn};
        match self {
            Self::Absent => ("object_absent", Info),
            Self::InvalidKey => ("invalid_key", Warn),
            Self::ReadOnly => ("read_only", Warn),
            Self::Unsupported => ("unsupported_verb", Warn),
            Self::Intake => ("intake", Warn),
            Self::ListingTooLarge => ("listing_too_large", Warn),
            Self::AlreadyExists => ("already_exists", Warn),
            Self::Deadline => ("deadline", Error),
            Self::BackendTimeout => ("backend_timeout", Error),
            Self::Transport => ("transport", Error),
            Self::ResponseLost => ("response_lost", Error),
            Self::InvalidAlias => ("invalid_alias", Warn),
            Self::AuthorityDenied => ("authority_denied", Critical),
            Self::Incompatible => ("incompatible", Critical),
            Self::MissingProbeBinding => ("unbound", Info),
            Self::Unbound => ("unbound", Critical),
            Self::Disabled => ("disabled", Critical),
            Self::Unavailable => ("unusable", Critical),
            Self::GenerationChanged => ("generation_changed", Critical),
            Self::AccessDenied => ("access_denied", Critical),
            Self::Cancelled => ("cancelled_before_dispatch", Warn),
            Self::CancelledAfterDispatch => ("cancelled_after_dispatch", Error),
        }
    }

    pub(super) fn refused(observed: &Observation, fallback: Self) -> Self {
        match observed.refusal {
            Some(Refusal::Disabled) => Self::Disabled,
            Some(Refusal::GenerationChanged) => Self::GenerationChanged,
            Some(Refusal::Unavailable) => Self::Unavailable,
            Some(Refusal::ReadOnly) => Self::ReadOnly,
            None => fallback,
        }
    }

    fn store(error: &StoreError, observed: &Observation) -> Self {
        match error {
            StoreError::Confinement(_) => Self::InvalidKey,
            StoreError::Refused { .. } => Self::refused(observed, Self::InvalidKey),
            StoreError::NoSuchObject => Self::Absent,
            StoreError::Intake(_) => Self::Intake,
            StoreError::ListingTooLarge => Self::ListingTooLarge,
            StoreError::Deadline => Self::Deadline,
            StoreError::ResponseLost(_) => match observed.lost {
                Some(ObjectErrorType::AccessDenied) => Self::AccessDenied,
                Some(ObjectErrorType::Timeout) => Self::BackendTimeout,
                _ => Self::ResponseLost,
            },
            StoreError::Backend(e) => match e.type_ {
                ObjectErrorType::NotFound => Self::Absent,
                ObjectErrorType::AccessDenied => Self::AccessDenied,
                ObjectErrorType::AlreadyExists => Self::AlreadyExists,
                ObjectErrorType::Timeout => Self::BackendTimeout,
                ObjectErrorType::Other => Self::Transport,
            },
        }
    }
}

#[derive(Clone, Default)]
pub(super) struct Binding {
    pub alias: String,
    pub id: Option<uuid::Uuid>,
    pub integration: Option<String>,
}

pub(crate) struct Event {
    pub(super) method: &'static str,
    pub(super) caller: CallContext,
    pub(super) binding: Arc<Binding>,
    pub(super) trace: InvocationTrace,
    pub(super) progress: Arc<Mutex<Observation>>,
    started: Instant,
    key: Option<String>,
    outcome: EffectOutcome,
    failure: Option<Failure>,
    request: Body<'static>,
    response: Body<'static>,
}

impl Event {
    pub(crate) fn new(method: &'static str, key: Option<&str>) -> Self {
        Self {
            started: Instant::now(),
            method,
            caller: CallContext::default(),
            trace: InvocationTrace::capture(),
            binding: Arc::default(),
            progress: Arc::default(),
            key: key.map(bounded),
            outcome: EffectOutcome::Cancelled,
            failure: None,
            request: Body::None,
            response: Body::None,
        }
    }

    pub(super) fn refuse(&mut self, failure: Failure) {
        self.failure = Some(failure);
        self.outcome = EffectOutcome::RefusedBeforeDispatch;
    }

    pub(super) fn response_lost(&mut self) {
        self.failure = Some(Failure::ResponseLost);
        self.outcome = EffectOutcome::ResponseLost;
    }

    pub(super) fn resolved(&mut self, failure: Option<Failure>) {
        match failure {
            None => self.outcome = EffectOutcome::Responded,
            Some(Failure::Unbound) if self.method == "container-exists" => {
                self.failure = Some(Failure::MissingProbeBinding);
                self.outcome = EffectOutcome::Responded;
            }
            Some(failure) => self.refuse(failure),
        }
    }

    pub(super) fn state(&self) -> std::sync::MutexGuard<'_, Observation> {
        self.progress
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    pub(super) async fn run<R>(
        &mut self,
        effect: impl Future<Output = wash_runtime::wasmtime::Result<Result<R, StoreError>>>,
    ) -> wash_runtime::wasmtime::Result<Result<R, StoreError>> {
        let result = observe(&self.progress, effect).await?;
        self.outcome = super::host::store_outcome(result.as_ref().err());
        let state = self.state();
        let failure = match &result {
            Err(error) => Some(Failure::store(error, &state)),
            Ok(_) if state.absent => Some(Failure::Absent),
            Ok(_) => None,
        };
        drop(state);
        self.failure = failure;
        Ok(result)
    }

    pub(super) fn write_body(&mut self, size: Option<usize>) {
        self.request = Body::ObjectContent(size);
    }

    pub(super) fn read(&mut self, size: usize) {
        self.response = Body::ObjectContent(Some(size));
    }

    fn write(&self) {
        let state = self.state();
        let cancelled = matches!(
            self.outcome,
            EffectOutcome::Cancelled | EffectOutcome::Timeout
        );
        let failure = if self.outcome == EffectOutcome::Cancelled {
            Some(if state.dispatched {
                Failure::CancelledAfterDispatch
            } else {
                Failure::Cancelled
            })
        } else {
            self.failure
        };
        let level = failure.map_or(Severity::Info, |f| f.diagnostic().1);
        let answer = state.answer.as_deref();
        if !enabled(answer, level) {
            return;
        }
        let mut fields = Map::new();
        fields.insert(
            "target".into(),
            json!(self.key.as_ref().unwrap_or(&self.binding.alias)),
        );
        if let Some(failure) = failure {
            fields.insert("failure".into(), json!(failure.diagnostic().0));
        }
        if matches!(self.method, "clear" | "delete-objects") {
            if let Some(n) = state.requested {
                fields.insert("requested".into(), json!(n));
            }
            fields.insert("completed".into(), json!(state.completed));
        }
        let outcome = match self.outcome {
            EffectOutcome::RefusedBeforeDispatch if state.completed > 0 => "partial",
            EffectOutcome::RefusedBeforeDispatch if state.dispatched => "refused_after_dispatch",
            outcome => outcome.label(),
        };
        let uncertain =
            self.outcome == EffectOutcome::EffectUncertain || (state.dispatched && cancelled);
        self.caller.emit(
            level,
            &Outbound {
                started: self.started,
                method: self.method,
                requirement: &self.binding.alias,
                integration: self.binding.integration.as_deref(),
                outcome,
                answer,
                cancelled,
                uncertain,
                fields_cut: false,
                workload: None,
                connection_id: self.binding.id,
                request_body: self.request,
                response_body: self.response,
            },
            fields,
        );
    }
}

impl Drop for Event {
    fn drop(&mut self) {
        self.trace.in_scope(|| self.write());
    }
}

pub(super) fn bounded(value: &str) -> String {
    use wamn_blobstore::confinement::MAX_KEY_BYTES;
    value[..value.floor_char_boundary(MAX_KEY_BYTES)].to_owned()
}
