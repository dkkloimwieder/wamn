//! Execute a batch with one idempotency claim per request element.

use anyhow::Context as _;
use serde::{
    Deserialize, Deserializer as _, Serialize,
    de::{self, SeqAccess, Visitor},
};
use serde_json::{
    Value, json,
    value::{RawValue, to_raw_value},
};
use std::borrow::Cow;
use std::collections::{BTreeMap, HashSet};
use std::fmt;
use std::io::{self, Write as _};
use std::ops::Range;
use tokio::time::Instant;
use wamn_app::result_signing::ResultSigningError;
use wamn_package::canonical_name::CanonicalName;

use super::node_types::{Emission, ErrorDetail, NodeError};
use crate::entry_operation::{operation::Refusal, postgres_types::PgError};

const RESPONSE_TOO_LARGE: &str = "response-too-large";

pub type NodeOutcome = Result<Emission, NodeError>;

/// State of the write log entry for one request.
#[derive(Debug)]
pub enum Claim {
    New,
    Finished(String),
    InProgress,
    OutcomeUnknown,
    Conflict,
}

#[derive(Debug, Clone, Copy)]
pub enum Entry {
    Http {
        deadline: Instant,
        response_bytes: usize,
    },
    Workflow,
}

#[derive(Debug)]
pub enum Settlement {
    Commit(String),
    Rollback,
    /// Roll back a work transaction. Leave a durable claim if effects are uncertain.
    Abandon,
}

#[derive(Debug)]
pub enum SettlementError {
    Refused(Refusal),
    RolledBack(PgError),
    Completion(PgError),
}

impl From<Refusal> for SettlementError {
    fn from(refusal: Refusal) -> Self {
        Self::Refused(refusal)
    }
}

/// One stored or emitted answer. Nested JSON stays encoded.
#[derive(Debug, Deserialize, Serialize)]
#[serde(transparent)]
pub struct Answer(BTreeMap<String, Box<RawValue>>);

impl Answer {
    fn error(error: &Value) -> serde_json::Result<Self> {
        Ok(Self(BTreeMap::from([(
            "error".into(),
            to_raw_value(error)?,
        )])))
    }

    fn successful(&self) -> bool {
        self.0.contains_key("value") && !self.0.contains_key("error")
    }
}

/// Host storage and invocation for one batch. Each claim ends before the next one starts.
pub trait LoggedOperation: Send {
    fn envelope_maximum(&self) -> Option<u32> {
        None
    }

    fn claim(
        &mut self,
        key: &str,
        hash: Vec<u8>,
    ) -> impl Future<Output = Result<Claim, Refusal>> + Send;

    fn invoke(
        &mut self,
        element: &Value,
    ) -> impl Future<Output = anyhow::Result<NodeOutcome>> + Send;

    /// Confirm a new claim after its invocation. A backend that sends the
    /// claim with the first statement of the invocation returns `false` when
    /// another request holds the key. The backend has then rolled back the
    /// work of the invocation, and the engine claims the key again once.
    fn claim_held(&mut self) -> impl Future<Output = Result<bool, Refusal>> + Send {
        std::future::ready(Ok(true))
    }

    fn settle(
        &mut self,
        settlement: Settlement,
    ) -> impl Future<Output = Result<(), SettlementError>> + Send;

    /// Retain the authority of a committed or replayed answer for signing.
    fn queue_signing(&mut self) -> bool {
        false
    }

    /// Sign one queued answer after the write phase finishes.
    fn sign_answer(
        &mut self,
        answer: Answer,
        _response_bytes: usize,
    ) -> impl Future<Output = Result<Answer, ResultSigningError>> + Send {
        std::future::ready(Ok(answer))
    }
}

/// Validate every request before claiming a key. Commit only a correlated value without an error.
pub async fn invoke(
    backend: &mut impl LoggedOperation,
    operation: &CanonicalName,
    input: &Value,
    key_field: Option<&str>,
    entry: Entry,
) -> anyhow::Result<Result<NodeOutcome, Refusal>> {
    let requests = match requests(input, key_field, backend.envelope_maximum()) {
        Ok(requests) => requests,
        Err(error) => {
            return Ok(Ok(Err(NodeError::InvalidInput(ErrorDetail {
                code: Some("invalid_input".into()),
                message: error.to_string(),
            }))));
        }
    };
    let single = requests.len() == 1;
    let response_bytes = match entry {
        Entry::Http { response_bytes, .. } => response_bytes,
        Entry::Workflow => usize::MAX,
    };
    if response_bytes < 2 {
        return Ok(Ok(Err(response_too_large().into())));
    }
    let mut response = BoundedBytes {
        bytes: vec![b'['],
        limit: response_bytes - 1,
    };
    let mut signing = Vec::new();
    let mut port = None;
    for (element, id, key) in requests {
        if let Entry::Http { deadline, .. } = entry
            && Instant::now() >= deadline
        {
            if let Err(error) = response.append(&json!({"request_id": id, "error": {
                "code": "timeout", "message": "not reached before deadline"
            }})) {
                return Ok(Ok(Err(error)));
            }
            continue;
        }
        let mut invoked = None;
        let mut claimed_again = false;
        let claim = loop {
            let claim = match backend.claim(key, request_hash(element, key_field)).await {
                Ok(claim) => claim,
                Err(refusal) => return Ok(Err(refusal)),
            };
            if !matches!(claim, Claim::New) {
                break claim;
            }
            let outcome = backend.invoke(element).await;
            match backend.claim_held().await {
                Ok(true) => {
                    invoked = Some(outcome);
                    break claim;
                }
                // The key is taken: claim it again, and discard the result of the run.
                Ok(false) if !claimed_again => claimed_again = true,
                // A backend that holds its claims again after a taken key ends
                // here. The host's backend claims again at begin, so it never
                // does. The backend rolled the run back, so the caller can retry.
                Ok(false) => return Ok(Err(Refusal::Postgres(PgError::SerializationFailure))),
                Err(refusal) => return Ok(Err(refusal)),
            }
        };
        let (mut answer, committed) = match claim {
            Claim::Finished(result) => {
                if result.len() > response_bytes {
                    return Ok(Ok(Err(response_too_large().into())));
                }
                (serde_json::from_str(&result)?, true)
            }
            Claim::InProgress => (
                refusal("in-progress", "the operation is still running")?,
                false,
            ),
            Claim::OutcomeUnknown => (unknown_outcome()?, false),
            Claim::Conflict => {
                let name = operation
                    .as_str()
                    .split('@')
                    .next()
                    .unwrap_or(operation.as_str());
                (
                    Answer::error(&json!({
                        "code": "idempotency_conflict",
                        "message": format!("the key {key} repeats with another input"),
                        "detail": {"field": key_field.unwrap_or("request_id"), "intent": format!("{name}#{key}")},
                    }))?,
                    false,
                )
            }
            Claim::New => match invoked.expect("a new claim holds after its invocation") {
                Ok(Ok(emission)) => {
                    port = emission.port.or(port);
                    if emission.payload.len() > response_bytes {
                        let _ = backend.settle(Settlement::Abandon).await;
                        return Ok(Ok(Err(response_too_large().into())));
                    }
                    let answer = match correlated_result(&emission.payload, id) {
                        Ok(answer) => answer,
                        Err(error) => {
                            let _ = backend.settle(Settlement::Abandon).await;
                            return Err(error);
                        }
                    };
                    drop(emission.payload);
                    let commit = answer.successful();
                    let settlement = if commit {
                        match encode_result(&answer, response_bytes) {
                            Ok(result) => Settlement::Commit(result),
                            Err(error) => {
                                let _ = backend.settle(Settlement::Abandon).await;
                                return Ok(Ok(Err(error.into())));
                            }
                        }
                    } else {
                        Settlement::Rollback
                    };
                    match backend.settle(settlement).await {
                        Ok(()) => (answer, commit),
                        Err(SettlementError::Refused(Refusal::OutcomeUnknown)) => {
                            (unknown_outcome()?, false)
                        }
                        Err(SettlementError::RolledBack(error))
                            if matches!(entry, Entry::Http { .. }) =>
                        {
                            (commit_error(&error, "the commit rolled back")?, false)
                        }
                        Err(SettlementError::Completion(error))
                            if matches!(entry, Entry::Http { .. }) =>
                        {
                            (
                                commit_error(&error, "the write log could not record the result")?,
                                false,
                            )
                        }
                        Err(error) => return Ok(Err(settlement_refusal(error))),
                    }
                }
                Ok(Err(error)) => {
                    let settlement = if matches!(error, NodeError::Cancelled) {
                        Settlement::Abandon
                    } else {
                        Settlement::Rollback
                    };
                    if let Err(error) = backend.settle(settlement).await {
                        return Ok(Err(settlement_refusal(error)));
                    }
                    if single {
                        return Ok(Ok(Err(error)));
                    }
                    let detail = match error {
                        NodeError::Terminal(detail)
                        | NodeError::Retryable(detail)
                        | NodeError::InvalidInput(detail) => detail,
                        NodeError::RateLimited(limited) => limited.detail,
                        NodeError::Cancelled => return Ok(Ok(Err(error))),
                    };
                    (
                        Answer::error(&json!({"code":detail.code,"message":detail.message}))?,
                        false,
                    )
                }
                Err(error) => {
                    let _ = backend.settle(Settlement::Abandon).await;
                    return Err(error);
                }
            },
        };
        answer.0.insert("request_id".into(), to_raw_value(id)?);
        let range = match response.append(&answer) {
            Ok(range) => range,
            Err(error) => return Ok(Ok(Err(error))),
        };
        if committed && answer.successful() && backend.queue_signing() {
            signing.push(range);
        }
    }
    let mut response = match sign_answers(backend, response, signing).await {
        Ok(response) => response,
        Err(error)
            if matches!(entry, Entry::Http { .. })
                && error.code.as_deref() != Some(RESPONSE_TOO_LARGE) =>
        {
            return Ok(Err(Refusal::ResultSigningFailed));
        }
        Err(error) => return Ok(Ok(Err(error.into()))),
    };
    response.bytes.reserve_exact(1);
    response.bytes.push(b']');
    Ok(Ok(Ok(Emission {
        payload: response.into_string(),
        port,
    })))
}

async fn sign_answers(
    backend: &mut impl LoggedOperation,
    response: BoundedBytes,
    answers: Vec<Range<usize>>,
) -> Result<BoundedBytes, ResultSigningError> {
    if answers.is_empty() {
        return Ok(response);
    }
    let mut output = BoundedBytes {
        bytes: Vec::new(),
        limit: response.limit,
    };
    let mut offset = 0;
    for answer in answers {
        output
            .write_all(&response.bytes[offset..answer.start])
            .map_err(|_| response_too_large())?;
        offset = answer.end;
        let value = serde_json::from_slice(&response.bytes[answer])
            .expect("response contains an encoded answer");
        // Leave room for all later answers at their current sizes.
        let max_end = response.limit - (response.bytes.len() - offset);
        let remaining = max_end - output.bytes.len();
        // The signer encodes one answer in its own array.
        let signed = backend
            .sign_answer(value, remaining.saturating_add(2))
            .await?;
        serde_json::to_writer(&mut output, &signed).map_err(|_| response_too_large())?;
        if output.bytes.len() > max_end {
            return Err(response_too_large());
        }
    }
    output
        .write_all(&response.bytes[offset..])
        .map_err(|_| response_too_large())?;
    Ok(output)
}

struct BoundedBytes {
    bytes: Vec<u8>,
    limit: usize,
}

impl BoundedBytes {
    fn append(&mut self, answer: &impl Serialize) -> Result<Range<usize>, NodeError> {
        let mut write = || {
            if self.bytes.len() > 1 {
                self.write_all(b",")?;
            }
            let start = self.bytes.len();
            serde_json::to_writer(&mut *self, answer).map_err(io::Error::other)?;
            Ok(start..self.bytes.len())
        };
        write().map_err(|_: io::Error| response_too_large().into())
    }

    fn into_string(self) -> String {
        String::from_utf8(self.bytes).expect("serialized JSON is UTF-8")
    }
}

impl io::Write for BoundedBytes {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if bytes.len() > self.limit - self.bytes.len() {
            return Err(io::Error::other(
                "operation response exceeds its byte limit",
            ));
        }
        let required = self.bytes.len() + bytes.len();
        let capacity = self.bytes.capacity();
        if required > capacity {
            let capacity = capacity.saturating_mul(2).max(required).min(self.limit);
            self.bytes.reserve_exact(capacity - self.bytes.len());
        }
        self.bytes.extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Encode a result without allocating beyond its response byte limit.
pub fn encode_result(
    value: &impl serde::Serialize,
    response_bytes: usize,
) -> Result<String, ResultSigningError> {
    let mut output = BoundedBytes {
        bytes: Vec::new(),
        limit: response_bytes,
    };
    serde_json::to_writer(&mut output, value).map_err(|_| response_too_large())?;
    Ok(output.into_string())
}

pub fn response_too_large() -> ResultSigningError {
    ResultSigningError {
        code: Some(RESPONSE_TOO_LARGE.into()),
        message: "operation response exceeds its byte limit".into(),
    }
}

fn settlement_refusal(error: SettlementError) -> Refusal {
    match error {
        SettlementError::Refused(refusal) => refusal,
        SettlementError::RolledBack(error) | SettlementError::Completion(error) => {
            Refusal::Postgres(error)
        }
    }
}

fn commit_error(error: &PgError, message: &str) -> serde_json::Result<Answer> {
    let code = match error {
        PgError::StatementTimeout => "timeout",
        PgError::SerializationFailure | PgError::ConnectionUnavailable => "retry",
        _ => "internal_error",
    };
    Answer::error(&json!({"code": code, "message": format!("{message}: {error:?}")}))
}

fn requests<'a>(
    input: &'a Value,
    key_field: Option<&str>,
    envelope_maximum: Option<u32>,
) -> anyhow::Result<Vec<(&'a Value, &'a str, &'a str)>> {
    let elements = input
        .as_array()
        .context("operation input is not a request element list")?;
    if let Some(maximum) = envelope_maximum
        && elements.len() > maximum as usize
    {
        return Err(RequestCountError {
            count: elements.len(),
            maximum,
        })
        .context("invalid request element count");
    }
    let mut keys = HashSet::new();
    let mut requests = Vec::with_capacity(elements.len());
    for element in elements {
        let id = element["request_id"]
            .as_str()
            .context("request element has no request_id")?;
        let key = key_field
            .map_or(Some(id), |field| {
                field
                    .split('.')
                    .try_fold(element, |value, field| value.get(field))
                    .and_then(Value::as_str)
            })
            .context("request element has no caller key")?;
        if key.contains('\0') {
            return Err(RequestKeyNulError {
                field: key_field.unwrap_or("request_id").into(),
            }
            .into());
        }
        anyhow::ensure!(keys.insert(key), "caller key repeats within one operation");
        requests.push((element, id, key));
    }
    Ok(requests)
}

#[derive(Debug)]
struct RequestCountError {
    count: usize,
    maximum: u32,
}

impl fmt::Display for RequestCountError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "request has {} elements, maximum is {}",
            self.count, self.maximum
        )
    }
}

impl std::error::Error for RequestCountError {}

#[derive(Debug)]
struct RequestKeyNulError {
    field: String,
}

impl fmt::Display for RequestKeyNulError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{} must not contain a NUL character", self.field)
    }
}

impl std::error::Error for RequestKeyNulError {}

fn request_hash(element: &Value, key_field: Option<&str>) -> Vec<u8> {
    let mut body = element.clone();
    body.as_object_mut()
        .expect("validated request is an object")
        .remove("request_id");
    if let Some(field) = key_field {
        let segments = field.split('.').collect::<Vec<_>>();
        if let Some((last, parents)) = segments.split_last()
            && let Some(Value::Object(parent)) = parents
                .iter()
                .try_fold(&mut body, |value, name| value.get_mut(*name))
        {
            parent.remove(*last);
        }
    }
    wamn_digest::canonical_json_sha256(&body)
        .to_string()
        .into_bytes()
}

fn correlated_result(payload: &str, id: &str) -> anyhow::Result<Answer> {
    let mut reader = serde_json::Deserializer::from_str(payload);
    let mut result = reader
        .deserialize_seq(CorrelatedResult(id))?
        .context("operation returned no correlated result")?;
    reader.end()?;
    result.0.remove("request_id");
    Ok(result)
}

struct CorrelatedResult<'a>(&'a str);

#[derive(Deserialize)]
struct Correlation<'a> {
    #[serde(default, borrow)]
    request_id: Option<Cow<'a, str>>,
}

impl<'de> Visitor<'de> for CorrelatedResult<'_> {
    type Value = Option<Answer>;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("a list of request element results")
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut answers: A) -> Result<Self::Value, A::Error> {
        let mut result = None;
        while let Some(answer) = answers.next_element::<&RawValue>()? {
            let answer = answer.get();
            if result.is_none()
                && answer.starts_with('{')
                && serde_json::from_str::<Correlation<'_>>(answer)
                    .is_ok_and(|value| value.request_id.as_deref() == Some(self.0))
            {
                result = Some(serde_json::from_str(answer).map_err(de::Error::custom)?);
            }
        }
        Ok(result)
    }
}

fn unknown_outcome() -> serde_json::Result<Answer> {
    refusal(
        "outcome-unknown",
        "check the external system before sending a new key",
    )
}

fn refusal(code: &str, message: &str) -> serde_json::Result<Answer> {
    Answer::error(&json!({"code": code, "message": message, "detail": null}))
}

#[cfg(test)]
mod tests {
    use super::*;

    struct LoggedCommand {
        maximum: u32,
        claims: usize,
    }

    #[expect(
        clippy::unused_async_trait_impl,
        reason = "the fixture answers without host I/O"
    )]
    impl LoggedOperation for LoggedCommand {
        fn envelope_maximum(&self) -> Option<u32> {
            Some(self.maximum)
        }

        async fn claim(&mut self, _: &str, _: Vec<u8>) -> Result<Claim, Refusal> {
            self.claims += 1;
            Ok(Claim::Finished(r#"{"value":true}"#.into()))
        }

        async fn invoke(&mut self, _: &Value) -> anyhow::Result<NodeOutcome> {
            unreachable!("a finished claim replays its answer")
        }

        async fn settle(&mut self, _: Settlement) -> Result<(), SettlementError> {
            unreachable!("a finished claim needs no settlement")
        }
    }

    #[tokio::test]
    async fn claimed_command_refuses_excess_elements_before_claiming() {
        let operation = "shop:orders/place@1.0.0".parse().unwrap();
        let mut backend = LoggedCommand {
            maximum: 1,
            claims: 0,
        };
        let mut input = json!([
            {"request_id": "first", "caller_key": "one"},
            {"request_id": "second", "caller_key": "two"},
        ]);
        let outcome = invoke(
            &mut backend,
            &operation,
            &input,
            Some("caller_key"),
            Entry::Workflow,
        )
        .await
        .unwrap()
        .unwrap();
        let NodeError::InvalidInput(detail) = outcome.unwrap_err() else {
            panic!("an oversized command must return invalid input");
        };
        assert_eq!(detail.code.as_deref(), Some("invalid_input"));
        assert_eq!(backend.claims, 0);

        input.as_array_mut().unwrap().pop();
        invoke(
            &mut backend,
            &operation,
            &input,
            Some("caller_key"),
            Entry::Workflow,
        )
        .await
        .unwrap()
        .unwrap()
        .unwrap();
        assert_eq!(backend.claims, 1);
    }

    /// A backend whose claims find their key taken after the run.
    struct TakenAfterRun {
        claims: usize,
        /// The result that the second claim finds. Without one, it claims the key.
        stored: Option<&'static str>,
    }

    #[expect(
        clippy::unused_async_trait_impl,
        reason = "the fixture answers without host I/O"
    )]
    impl LoggedOperation for TakenAfterRun {
        async fn claim(&mut self, _: &str, _: Vec<u8>) -> Result<Claim, Refusal> {
            self.claims += 1;
            Ok(match self.stored {
                Some(result) if self.claims > 1 => Claim::Finished(result.into()),
                _ => Claim::New,
            })
        }

        async fn invoke(&mut self, _: &Value) -> anyhow::Result<NodeOutcome> {
            Ok(Ok(Emission {
                payload: r#"[{"request_id":"first","value":"run"}]"#.into(),
                port: None,
            }))
        }

        async fn claim_held(&mut self) -> Result<bool, Refusal> {
            Ok(false)
        }

        async fn settle(&mut self, _: Settlement) -> Result<(), SettlementError> {
            unreachable!("a taken key needs no settlement")
        }
    }

    #[tokio::test]
    async fn a_key_taken_after_the_run_answers_with_the_stored_result() {
        let operation = "shop:orders/place@1.0.0".parse().unwrap();
        let mut backend = TakenAfterRun {
            claims: 0,
            stored: Some(r#"{"value":"stored"}"#),
        };
        let emission = invoke(
            &mut backend,
            &operation,
            &json!([{"request_id": "first"}]),
            None,
            Entry::Workflow,
        )
        .await
        .unwrap()
        .unwrap()
        .unwrap();
        let answers: Value = serde_json::from_str(&emission.payload).unwrap();
        assert_eq!(answers, json!([{"request_id": "first", "value": "stored"}]));
        assert_eq!(backend.claims, 2);
    }

    #[tokio::test]
    async fn a_key_taken_after_the_second_run_is_refused() {
        let operation = "shop:orders/place@1.0.0".parse().unwrap();
        let mut backend = TakenAfterRun {
            claims: 0,
            stored: None,
        };
        let outcome = invoke(
            &mut backend,
            &operation,
            &json!([{"request_id": "first"}]),
            None,
            Entry::Workflow,
        )
        .await
        .unwrap();
        assert!(matches!(
            outcome,
            Err(Refusal::Postgres(PgError::SerializationFailure))
        ));
        assert_eq!(backend.claims, 2);
    }

    #[tokio::test]
    async fn claimed_command_refuses_nul_in_key_before_claiming() {
        let operation = "shop:orders/place@1.0.0".parse().unwrap();
        let mut backend = LoggedCommand {
            maximum: 2,
            claims: 0,
        };
        let key_field = "command.idempotency_key";
        let input = json!([
            {"request_id": "first", "command": {"idempotency_key": "one"}},
            {"request_id": "second", "command": {"idempotency_key": "two\0three"}},
        ]);
        let outcome = invoke(
            &mut backend,
            &operation,
            &input,
            Some(key_field),
            Entry::Workflow,
        )
        .await
        .unwrap()
        .unwrap();
        let NodeError::InvalidInput(detail) = outcome.unwrap_err() else {
            panic!("a command key with a NUL character must return invalid input");
        };
        assert_eq!(detail.code.as_deref(), Some("invalid_input"));
        assert!(detail.message.contains(key_field), "{}", detail.message);
        assert_eq!(backend.claims, 0);
    }
}
