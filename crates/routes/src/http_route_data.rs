//! Release data and projection for ingress routes.

use serde::{Deserialize, Serialize};
use wamn_package::canonical_name::CanonicalName;
use wamn_package::{AttachmentAuthPolicy, OperationType, parse_attachment_auth_policy};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RouteDefinition {
    pub attachment_id: String,
    pub path: String,
    pub method: String,
    pub body_limit: u64,
    pub supports_changes: bool,
    pub cache_control: Option<String>,
    pub sealed_operation_id: String,
    pub idempotency_rule: Option<String>,
    pub etag_inputs: Option<EtagInputs>,
    pub operation_deadline_ms: u64,
    pub read_limits: Option<ReadLimits>,
    pub auth_policy: serde_json::Value,
}

impl RouteDefinition {
    pub fn requires_body_signature(&self) -> bool {
        matches!(
            parse_attachment_auth_policy(&self.auth_policy),
            Some(AttachmentAuthPolicy::Signature { .. })
        )
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Relation {
    pub schema: String,
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum EtagType {
    Get(String),
    List(Vec<Relation>),
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EtagInputs {
    pub release: wamn_digest::Digest,
    pub type_: EtagType,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BandStart {
    pub field: String,
    pub required: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReadLimits {
    pub page_limit: Option<PageLimit>,
    pub band_starts: Vec<BandStart>,
}

/// The bounds and JSON representation of one page limit.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PageLimit {
    pub minimum: Option<u32>,
    pub maximum: Option<u32>,
    pub wire_type: PageLimitType,
    pub nullable: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PageLimitType {
    Integer,
    DecimalString,
}

const ADAPTER_GOVERNED_BYTES: u64 = u32::MAX as u64;

/// Project an ingress route and return its parsed authentication policy.
///
/// Return `None` if the policy is invalid. Return a valid policy even if the route is invalid.
#[expect(
    clippy::too_many_arguments,
    reason = "route projection takes the admitted route facts"
)]
pub fn route_definition<'a>(
    attachment_id: &CanonicalName,
    definition: &serde_json::Value,
    auth_policy: &serde_json::Value,
    operation: &CanonicalName,
    type_: OperationType,
    supports_changes: bool,
    reads: impl Iterator<Item = (&'a str, &'a str)>,
    revision: Option<&str>,
    idempotency: Option<&str>,
    signs_files: bool,
    release_digest: &wamn_digest::Digest,
    operation_deadline_ms: u64,
) -> Option<(AttachmentAuthPolicy, Option<RouteDefinition>)> {
    let policy = parse_attachment_auth_policy(auth_policy)?;
    let route = definition.get("route").and_then(|route| {
        let body_limit = match definition.get("raw-body-bytes") {
            Some(raw_body_bytes) => {
                let authored = raw_body_bytes.get("maximum")?.as_u64()?;
                u32::try_from(authored).ok()?.into()
            }
            None => ADAPTER_GOVERNED_BYTES,
        };
        Some(RouteDefinition {
            supports_changes,
            read_limits: type_.is_read().then(|| {
                let request_element_schema = &definition["input-schema"]["items"];
                let properties = &request_element_schema["properties"];
                let filter = &properties["filter"];
                ReadLimits {
                    page_limit: page_limit(&properties["limit"]),
                    band_starts: filter["properties"]
                        .as_object()
                        .into_iter()
                        .flatten()
                        .filter(|(_, schema)| {
                            schema["required"]
                                .as_array()
                                .is_some_and(|fields| fields.iter().any(|field| field == "min"))
                        })
                        .map(|(field, _)| BandStart {
                            field: field.clone(),
                            required: filter["required"].as_array().is_some_and(|fields| {
                                fields.iter().any(|required| required == field)
                            }),
                        })
                        .collect(),
                }
            }),
            operation_deadline_ms,
            sealed_operation_id: operation.to_string(),
            idempotency_rule: (!type_.is_read())
                .then(|| idempotency.unwrap_or("request_id").to_owned()),
            etag_inputs: (!signs_files).then_some(type_).and_then(|type_| {
                let type_ = match type_ {
                    OperationType::Get => EtagType::Get(revision?.to_owned()),
                    OperationType::Query | OperationType::Projection => {
                        let mut reads = reads.peekable();
                        reads.peek()?;
                        EtagType::List(
                            reads
                                .map(|(schema, name)| Relation {
                                    schema: schema.to_owned(),
                                    name: name.to_owned(),
                                })
                                .collect(),
                        )
                    }
                    _ => return None,
                };
                Some(EtagInputs {
                    release: release_digest.to_owned(),
                    type_,
                })
            }),
            attachment_id: attachment_id.to_string(),
            path: route.get("path")?.as_str()?.to_string(),
            method: route.get("method")?.as_str()?.to_string(),
            body_limit,
            cache_control: (!signs_files)
                .then_some(type_)
                .and_then(|type_| read_cache_control(type_, &policy)),
            auth_policy: auth_policy.clone(),
        })
    });
    Some((policy, route))
}

fn page_limit(schema: &serde_json::Value) -> Option<PageLimit> {
    let bound = |name: &str| {
        schema[name]
            .as_u64()
            .and_then(|value| u32::try_from(value).ok())
    };
    let minimum = bound("minimum");
    let maximum = bound("maximum").map(|value| value.min(50_000));
    if minimum.is_none() && maximum.is_none() {
        return None;
    }
    let wire_type = schema.get("type");
    let has_type = |name: &str| {
        wire_type.is_some_and(|type_| {
            type_ == name
                || type_
                    .as_array()
                    .is_some_and(|types| types.iter().any(|type_| type_ == name))
        })
    };
    let wire_type = if wire_type.is_none() || has_type("integer") {
        PageLimitType::Integer
    } else if has_type("string") {
        PageLimitType::DecimalString
    } else {
        return None;
    };
    Some(PageLimit {
        minimum,
        maximum,
        wire_type,
        nullable: has_type("null"),
    })
}

/// The Cache-Control value for a successful read. Other operation types return None.
/// A read is private unless its route admits anonymous callers.
fn read_cache_control(type_: OperationType, policy: &AttachmentAuthPolicy) -> Option<String> {
    let target = if *policy == AttachmentAuthPolicy::None {
        "public"
    } else {
        "private"
    };
    match type_ {
        OperationType::Get => Some(format!("{target}, no-cache")),
        OperationType::Query | OperationType::Projection => {
            Some(format!("{target}, max-age=10, stale-while-revalidate=60"))
        }
        OperationType::Create
        | OperationType::Update
        | OperationType::Delete
        | OperationType::Command
        | OperationType::EventHandler
        | OperationType::ScreenTopic => None,
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    /// A read's page maximum is its declared maximum, and at most the platform
    /// ceiling of 50,000 rows (`docs/architecture/execution.md`).
    #[test]
    fn a_read_page_maximum_stops_at_the_platform_ceiling() {
        let operation = "base:widget/query@1.0.0".parse().unwrap();
        let digest = wamn_digest::canonical_json_sha256(&json!([]));
        for (declared, maximum) in [(100, 100), (100_000, 50_000)] {
            let definition = json!({
                "route": {"path": "/widget/query", "method": "GET"},
                "input-schema": {"items": {"properties": {"limit": {"maximum": declared}}}},
            });
            let (_, route) = super::route_definition(
                &"widget-query".parse().unwrap(),
                &definition,
                &json!({"modes": ["pat"]}),
                &operation,
                wamn_package::OperationType::Query,
                false,
                std::iter::empty(),
                None,
                None,
                false,
                &digest,
                1_000,
            )
            .unwrap();
            assert_eq!(
                route
                    .unwrap()
                    .read_limits
                    .unwrap()
                    .page_limit
                    .unwrap()
                    .maximum,
                Some(maximum)
            );
        }
    }
}
