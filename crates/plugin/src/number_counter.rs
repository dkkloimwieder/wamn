//! Change counters and patterns in the caller's operation transaction.

use std::collections::BTreeMap;

use serde::Serialize;
use serde_json::Value;
use wamn_app::ingress::AuthenticatedCaller;
use wamn_number_pattern::{Counter, Pattern, Policy};
use wamn_package::registered_operation::RegisteredOperation;
use wamn_postgres::{SessionIdentity, SqlError};
use wamn_registry::{AppName, ProjectEnvKey, ProjectId};
use wamn_routes::host_operations::{NUMBER_COUNTER_SET, NUMBER_SEQUENCE_SET};
use wamn_routes::host_wire::{
    NumberCounterSetRequest, NumberCounterSetResult, NumberSequenceSetRequest,
    NumberSequenceSetResult,
};

use crate::invocation::{AuthorizedInvocation, InvocationRequest};
use crate::operation_sql::{Claim, ClaimRequest, NumberSequenceLock};
use crate::types::into_guest_error;
use crate::{OperationHost, OperationTransaction};

/// A change to the counter or pattern of an application's number sequence.
#[derive(Debug, Serialize)]
#[serde(untagged)]
pub enum NumberSet<'a> {
    Counter(&'a NumberCounterSetRequest),
    Pattern(&'a NumberSequenceSetRequest),
}

impl NumberSet<'_> {
    fn sequence(&self) -> (&AppName, &str) {
        match self {
            Self::Counter(set) => (&set.app, &set.sequence),
            Self::Pattern(set) => (&set.app, &set.sequence),
        }
    }

    fn answer(&self) -> serde_json::Result<Value> {
        match self {
            Self::Counter(set) => NUMBER_COUNTER_SET.answer(NumberCounterSetResult {
                value: set.value,
            }),
            Self::Pattern(set) => serde_json::to_value(NumberSequenceSetResult {
                pattern: set.pattern.as_str(),
            }),
        }
    }
}

/// Why a set was refused. The route answers each with its declared literal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NumberSetRefusal {
    InvalidInput { field: &'static str },
    RequestIdContainsNul,
    SequenceNotFound,
    CounterNotFound,
    AssignedPerKey,
    PatternCounterChanged,
    PatternFieldsAdded,
    PatternRequiresBareCounter,
    IdempotencyConflict,
    PermissionDenied { operation: String },
}

/// Why a set did not commit.
#[derive(Debug)]
pub struct NumberSetError {
    type_: NumberSetErrorType,
    source: Option<anyhow::Error>,
}

#[derive(Debug)]
pub(crate) enum NumberSetErrorType {
    Refused(NumberSetRefusal),
    BeginTransaction,
    ClaimRequest,
    Failed(String),
}

impl NumberSetError {
    /// The refusal that the host route translates to its declared literal.
    pub fn refusal(&self) -> Option<&NumberSetRefusal> {
        match &self.type_ {
            NumberSetErrorType::Refused(refusal) => Some(refusal),
            _ => None,
        }
    }

    #[cfg(test)]
    pub(crate) fn error_type(&self) -> &NumberSetErrorType {
        &self.type_
    }
}

impl std::fmt::Display for NumberSetError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match &self.type_ {
            NumberSetErrorType::Refused(refusal) => {
                write!(formatter, "the number set was refused: {refusal:?}")
            }
            NumberSetErrorType::BeginTransaction => {
                formatter.write_str("begin the set's transaction")
            }
            NumberSetErrorType::ClaimRequest => {
                formatter.write_str("claim the request id in the write log")
            }
            NumberSetErrorType::Failed(context) => formatter.write_str(context),
        }?;
        if let Some(source) = &self.source {
            write!(formatter, ": {source:?}")?;
        }
        Ok(())
    }
}

impl std::error::Error for NumberSetError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        self.source.as_deref().map(|source| source as _)
    }
}

fn refused(refusal: NumberSetRefusal) -> NumberSetError {
    NumberSetError {
        type_: NumberSetErrorType::Refused(refusal),
        source: None,
    }
}

fn failed(context: impl Into<String>, source: Option<anyhow::Error>) -> NumberSetError {
    NumberSetError {
        type_: NumberSetErrorType::Failed(context.into()),
        source,
    }
}

/// Change a counter or pattern in one operation transaction under the caller.
/// A retry of a committed request returns its stored result.
///
/// # Errors
///
/// [`NumberSetError::refusal`] identifies a refused set. Other errors retain
/// the cause of a failed statement or transaction.
pub async fn set_number(
    postgres: &OperationHost,
    project: &ProjectId,
    project_env_key: &ProjectEnvKey,
    caller: AuthenticatedCaller,
    operation: &RegisteredOperation,
    request_id: &str,
    set: NumberSet<'_>,
) -> Result<Value, NumberSetError> {
    if matches!(&set, NumberSet::Counter(counter) if counter.value < 1) {
        return Err(refused(NumberSetRefusal::InvalidInput { field: "value" }));
    }
    if request_id.is_empty() {
        return Err(refused(NumberSetRefusal::InvalidInput { field: "request_id" }));
    }
    if request_id.contains('\0') {
        return Err(refused(NumberSetRefusal::RequestIdContainsNul));
    }

    let scope = format!("wamn:number-set:{}", uuid::Uuid::new_v4());
    let identity = SessionIdentity {
        project_env_key: Some(project_env_key.to_owned()),
        project: Some(project.to_owned()),
        user_id: Some(*caller.principal_id()),
        role: caller.active_role().map(String::from),
        operation: Some(operation.clone().into()),
        app: Some(set.sequence().0.clone()),
        ..SessionIdentity::default()
    };
    let invocation = AuthorizedInvocation::enter(
        &postgres.scopes,
        InvocationRequest {
            scope,
            identity,
            app: None,
            context: None,
            caller: Some(caller),
            registered_operation: Some(operation),
            workflow_run: None,
            depth: 0,
            invocation: None,
            read: false,
        },
    )
    .map_err(|error| failed("bind the set's authenticated caller", Some(error)))?;
    set_in_transaction(postgres, invocation.id(), operation, request_id, &set).await
}

async fn set_in_transaction(
    postgres: &OperationHost,
    scope: &str,
    operation: &RegisteredOperation,
    request_id: &str,
    set: &NumberSet<'_>,
) -> Result<Value, NumberSetError> {
    let with_source = |context, error| failed(context, Some(error));
    let answer = set
        .answer()
        .map_err(|error| with_source("encode the number set result", error.into()))?;
    let request = wamn_digest::bytes_sha256(
        &serde_json::to_vec(set).expect("a number set serializes to JSON"),
    );
    let mut claim_started = false;
    let (transaction, begun) = postgres
        .begin_claimed_transaction(
            scope,
            ClaimRequest {
                operation: &operation.clone().into(),
                key: request_id,
                bytes: request.as_bytes(),
            },
            Some(answer.to_string()),
            &mut claim_started,
        )
        .await
        .map_err(|error| NumberSetError {
            type_: if claim_started {
                NumberSetErrorType::ClaimRequest
            } else {
                NumberSetErrorType::BeginTransaction
            },
            source: Some(into_guest_error(error).into()),
        })?;
    match begun {
        Claim::New => {}
        Claim::Finished(result) => {
            let _ = transaction.rollback().await;
            let context = "the stored result of the number set is invalid";
            return match set {
                NumberSet::Counter(_) => serde_json::from_str(&result)
                    .and_then(|result| NUMBER_COUNTER_SET.answer(result)),
                NumberSet::Pattern(_) => serde_json::from_str(&result)
                    .and_then(|result| NUMBER_SEQUENCE_SET.answer(result)),
            }
            .map_err(|error| with_source(context, error.into()));
        }
        Claim::Conflict => {
            let _ = transaction.rollback().await;
            return Err(refused(NumberSetRefusal::IdempotencyConflict));
        }
        Claim::InProgress | Claim::OutcomeUnknown => {
            let _ = transaction.rollback().await;
            return Err(failed("the write log holds an unfinished claim", None));
        }
    }
    if let Err(error) = write_number(&transaction, operation, set).await {
        let _ = transaction.rollback().await;
        return Err(error);
    }
    transaction
        .commit(postgres.scopes.execution(scope))
        .await
        .map_err(|error| with_source("commit the set", error.into()))?;
    Ok(answer)
}

async fn write_number(
    transaction: &OperationTransaction,
    operation: &RegisteredOperation,
    set: &NumberSet<'_>,
) -> Result<(), NumberSetError> {
    let database_error = |error: SqlError| {
        failed(
            "write the number sequence or counter",
            Some(into_guest_error(error).into()),
        )
    };
    let (app, name) = set.sequence();
    let lock = match set {
        NumberSet::Counter(_) => NumberSequenceLock::Shared,
        NumberSet::Pattern(_) => NumberSequenceLock::Exclusive,
    };
    // Validate against the pattern after any concurrent edit commits.
    transaction
        .session
        .lock_number_sequence(app, name, lock)
        .await
        .map_err(database_error)?;
    let Some((sequence, stored)) = transaction
        .session
        .counter_sequence(app, name)
        .await
        .map_err(database_error)?
    else {
        return Err(refused(NumberSetRefusal::SequenceNotFound));
    };

    let stored = wamn_number_pattern::parse(&stored).map_err(|_| match set {
        NumberSet::Counter(_) => refused(NumberSetRefusal::CounterNotFound),
        NumberSet::Pattern(_) => failed("parse the stored pattern", None),
    })?;
    let write_error = |error| match error {
        SqlError::PermissionDenied => refused(NumberSetRefusal::PermissionDenied {
            operation: wamn_package::sealed_operation_reference(operation.as_str()).to_owned(),
        }),
        error => database_error(error),
    };
    match set {
        NumberSet::Counter(counter) => {
            validate_counter(&stored, counter).map_err(refused)?;
            transaction
                .session
                .set_counter(&sequence, &counter.counter, &counter.key, counter.value)
                .await
                .map_err(write_error)
        }
        NumberSet::Pattern(pattern) => {
            let proposed = parse_pattern(pattern)?;
            let mut new_names: BTreeMap<_, _> = proposed
                .counters()
                .filter(|counter| !stored.counters().any(|old| old.name() == counter.name()))
                .map(|counter| (counter.name(), counter))
                .collect();
            if !new_names.is_empty() {
                let history = transaction
                    .session
                    .previous_counter_patterns(&sequence)
                    .await
                    .map_err(write_error)?;
                for source in &history {
                    let previous = wamn_number_pattern::parse(source)
                        .map_err(|_| failed("parse the previous number pattern", None))?;
                    for counter in previous.counters() {
                        if let Some(proposed) = new_names.remove(counter.name())
                            && counter_policy_changed(counter, proposed)
                        {
                            return Err(refused(NumberSetRefusal::PatternCounterChanged));
                        }
                    }
                    if new_names.is_empty() {
                        break;
                    }
                }
            }
            validate_pattern(&stored, &proposed)?;
            let sequence_counters: Vec<_> = proposed.sequence_counters().collect();
            let row_counters: Vec<_> = proposed
                .counters()
                .filter(|counter| !counter.uses_postgres_sequence())
                .map(wamn_number_pattern::Counter::name)
                .collect();
            let changed = transaction
                .session
                .set_pattern(
                    &sequence,
                    &pattern.pattern,
                    wamn_number_pattern::postgres_parts(&proposed),
                    &sequence_counters,
                    &row_counters,
                )
                .await
                .map_err(write_error)?;
            if !changed {
                return Err(refused(NumberSetRefusal::PatternCounterChanged));
            }
            Ok(())
        }
    }
}

fn validate_counter(stored: &Pattern, set: &NumberCounterSetRequest) -> Result<(), NumberSetRefusal> {
    let target = stored
        .counters()
        .find(|counter| counter.name() == set.counter)
        .ok_or(NumberSetRefusal::CounterNotFound)?;
    match target.policy() {
        Policy::Per(_) => Err(NumberSetRefusal::AssignedPerKey),
        Policy::Always if !set.key.is_empty() => Err(NumberSetRefusal::InvalidInput { field: "key" }),
        Policy::Always | Policy::Reset(_) => Ok(()),
    }
}

fn parse_pattern(set: &NumberSequenceSetRequest) -> Result<Pattern, NumberSetError> {
    let invalid = || refused(NumberSetRefusal::InvalidInput { field: "pattern" });
    if set.pattern.is_empty() || set.pattern.contains('\0') {
        return Err(invalid());
    }
    wamn_number_pattern::parse(&set.pattern).map_err(|_| invalid())
}

fn validate_pattern(stored: &Pattern, proposed: &Pattern) -> Result<(), NumberSetError> {
    if proposed.counters().any(|counter| {
        stored
            .counters()
            .find(|previous| previous.name() == counter.name())
            .is_some_and(|previous| counter_policy_changed(previous, counter))
    }) {
        return Err(refused(NumberSetRefusal::PatternCounterChanged));
    }
    let fields = stored.fields();
    if proposed.fields().iter().any(|field| !fields.contains(field)) {
        return Err(refused(NumberSetRefusal::PatternFieldsAdded));
    }
    if stored.is_bare_counter() && !proposed.is_bare_counter() {
        return Err(refused(NumberSetRefusal::PatternRequiresBareCounter));
    }
    Ok(())
}

fn counter_policy_changed(previous: &Counter, proposed: &Counter) -> bool {
    previous.policy() != proposed.policy() || previous.gapless() != proposed.gapless()
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use wamn_app::ingress::CredentialType;
    use wamn_authentication::authorization::Authorization;
    use wamn_identity_protocol::AuthorityClass;
    use wamn_postgres::{CredentialProvider, ResolvedCredential, WamnPostgres};
    use wamn_registry::{ProjectEnvKey, ProjectId};
    use wamn_routes::{HostOperation, HostRouteSet};

    use super::{
        AuthenticatedCaller, NumberCounterSetRequest, NumberSequenceSetRequest, NumberSet,
        NumberSetRefusal, OperationHost, parse_pattern, set_number, validate_pattern,
    };

    #[test]
    fn pattern_change_respects_stored_fields_and_counter_options() -> anyhow::Result<()> {
        use NumberSetRefusal::{
            InvalidInput, PatternCounterChanged, PatternFieldsAdded, PatternRequiresBareCounter,
        };

        let formatted = wamn_number_pattern::parse("{field:site}-{seq:n,reset=year}")?;
        let assigned = wamn_number_pattern::parse("{field:site}-{seq:n,per=year}")?;
        let bare = wamn_number_pattern::parse("{seq:n}")?;
        let gapless = wamn_number_pattern::parse("PO-{seq:n,gapless}")?;
        for (stored, pattern, expected) in [
            (&formatted, "PO-2/{seq:n,reset=year,width=4,pad=X,hex}", None),
            (&formatted, "PO-{seq:n", Some(InvalidInput { field: "pattern" })),
            (&formatted, "", Some(InvalidInput { field: "pattern" })),
            (&formatted, "PO-\0{seq:n}", Some(InvalidInput { field: "pattern" })),
            (&formatted, "{field:warehouse}-{seq:n,reset=year}", Some(PatternFieldsAdded)),
            (&formatted, "{seq:other,per=warehouse}", Some(PatternFieldsAdded)),
            (&formatted, "{seq:n,per=warehouse}", Some(PatternCounterChanged)),
            (&formatted, "PO-{seq:n}", Some(PatternCounterChanged)),
            (&formatted, "PO-{seq:n,per=year}", Some(PatternCounterChanged)),
            (&formatted, "PO-{seq:n,reset=site}", Some(PatternCounterChanged)),
            (&assigned, "PO-{seq:n,per=site}", Some(PatternCounterChanged)),
            (&assigned, "PO-{seq:n,reset=year}", Some(PatternCounterChanged)),
            (&formatted, "PO-{seq:other,per=site}", None),
            (&bare, "{seq:n,reset=date:YYYY}", Some(PatternCounterChanged)),
            (&bare, "{seq:n,gapless}", Some(PatternCounterChanged)),
            (&gapless, "PO-{seq:n}", Some(PatternCounterChanged)),
            (&gapless, "PO-{seq:n,width=4,gapless}", None),
            (&bare, "{seq:other}", None),
            (&bare, "{seq:n,width=2}", Some(PatternRequiresBareCounter)),
            (&bare, "PO-{seq:n}", Some(PatternRequiresBareCounter)),
        ] {
            let request = NumberSequenceSetRequest {
                app: "receiving".parse()?,
                sequence: "purchase_order".into(),
                pattern: pattern.into(),
            };
            assert_eq!(
                parse_pattern(&request)
                    .and_then(|proposed| validate_pattern(stored, &proposed))
                    .as_ref()
                    .err()
                    .and_then(super::NumberSetError::refusal),
                expected.as_ref(),
                "{pattern:?}",
            );
        }
        Ok(())
    }

    struct UnexpectedDatabaseAccess;

    #[async_trait::async_trait]
    impl CredentialProvider for UnexpectedDatabaseAccess {
        async fn resolve(
            &self,
            _project: &ProjectId,
            _class: AuthorityClass,
            _project_env_key: Option<&ProjectEnvKey>,
        ) -> anyhow::Result<Option<ResolvedCredential>> {
            panic!("a refused counter set must not request database credentials");
        }
    }

    #[tokio::test]
    async fn request_id_with_nul_is_refused_before_database_access() -> anyhow::Result<()> {
        let pools = Arc::new(WamnPostgres::with_provider(Arc::new(
            UnexpectedDatabaseAccess,
        )));
        let authorization = Authorization::new(Arc::clone(&pools));
        let postgres = OperationHost::new(
            pools,
            Arc::new(authorization),
            wamn_engine::engine::MEMORY_CAP_BYTES as u64,
            Arc::new(wamn_blobstore::client::ObjectStorage::default()),
        );
        let (attachment_id, attachment) = HostRouteSet::App
            .attachments()
            .find(|(_, attachment)| attachment.route.operation == HostOperation::NumberCounterSet)
            .expect("the application counter set route exists");
        let caller = AuthenticatedCaller::new(
            attachment_id.clone(),
            "00000000-0000-4000-8000-000000000081".parse()?,
            CredentialType::Session,
            false,
            [attachment.reference.clone()].into(),
            None,
        );
        let set = NumberCounterSetRequest {
            app: "app".parse()?,
            sequence: "sequence".into(),
            counter: "counter".into(),
            key: String::new(),
            value: 1,
        };

        let error = set_number(
            &postgres,
            &"default".parse()?,
            &"org--dev--a".parse()?,
            caller,
            &attachment.operation,
            "counter\0set",
            NumberSet::Counter(&set),
        )
        .await
        .expect_err("a NUL in the request id refuses the counter set");
        assert_eq!(
            error.refusal(),
            Some(&NumberSetRefusal::RequestIdContainsNul),
        );
        Ok(())
    }
}
