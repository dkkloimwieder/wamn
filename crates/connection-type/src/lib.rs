//! Portable connection definitions and runtime tags.

use std::borrow::Cow;
use std::sync::Arc;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use wamn_registry::integration_code::IntegrationCode;

pub mod google;
pub mod http_auth;

/// The runtime that executes an integration type.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum RuntimeType {
    Host,
    Wasm,
    Native,
}

impl std::fmt::Display for RuntimeType {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(match self {
            Self::Host => "host",
            Self::Wasm => "wasm",
            Self::Native => "native",
        })
    }
}

/// The connection types that connection binding supports.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum RequirementType {
    Blobstore,
    Http,
}

impl RequirementType {
    /// Resolve the compiled connector implementation for a catalog integration.
    pub fn for_integration(
        code: &wamn_registry::integration_code::IntegrationCode,
    ) -> Option<Self> {
        match code.as_str() {
            "http" => Some(Self::Http),
            "gcs" | "s3" => Some(Self::Blobstore),
            _ => None,
        }
    }
}

/// The source of a malformed connection definition.
#[derive(Debug)]
pub struct ConnectionDefinitionError {
    type_: DefinitionErrorType,
    source: Box<dyn std::error::Error + Send + Sync>,
}
#[derive(Debug)]
enum DefinitionErrorType {
    Fields,
    Coordinates,
}
impl ConnectionDefinitionError {
    /// Report an attempt to use a non-storage integration as storage.
    pub fn not_storage_integration() -> Self {
        Self::coordinates("not a storage integration")
    }

    fn fields(source: impl Into<Box<dyn std::error::Error + Send + Sync>>) -> Self {
        Self {
            type_: DefinitionErrorType::Fields,
            source: source.into(),
        }
    }
    fn coordinates(source: impl Into<Box<dyn std::error::Error + Send + Sync>>) -> Self {
        Self {
            type_: DefinitionErrorType::Coordinates,
            source: source.into(),
        }
    }
}
impl std::fmt::Display for ConnectionDefinitionError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let context = match self.type_ {
            DefinitionErrorType::Fields => "connection definition fields",
            DefinitionErrorType::Coordinates => "connection coordinates",
        };
        write!(f, "{context}: {}", self.source)
    }
}
impl std::error::Error for ConnectionDefinitionError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(self.source.as_ref())
    }
}

/// TLS verification selected by a connection definition.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum HttpTlsVerification {
    Disabled,
    VerifyAuthority,
}

/// The authority fields of an HTTP connection.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct HttpConnectionDefinition {
    pub primary_authority: String,
    pub tls_verification: HttpTlsVerification,
    #[serde(default)]
    pub auth: Option<serde_json::Value>,
}
impl HttpConnectionDefinition {
    pub fn parse(value: &serde_json::Value) -> Result<Self, ConnectionDefinitionError> {
        let definition: Self =
            Self::deserialize(value).map_err(ConnectionDefinitionError::fields)?;
        if definition.primary_authority.is_empty() {
            return Err(ConnectionDefinitionError::coordinates(
                "primary-authority must not be empty",
            ));
        }
        Ok(definition)
    }
}

/// How S3 requests identify the bucket.
#[derive(Debug, Clone, Copy, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum S3AddressingStyle {
    #[default]
    Path,
    VirtualHosted,
}

/// S3 request origin and signing parameters.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct S3Definition {
    pub endpoint: url::Url,
    pub region: String,
    pub addressing_style: S3AddressingStyle,
}

fn default_region() -> String {
    "us-east-1".into()
}

impl From<url::Url> for S3Definition {
    fn from(endpoint: url::Url) -> Self {
        Self {
            endpoint,
            region: default_region(),
            addressing_style: S3AddressingStyle::default(),
        }
    }
}

/// The storage provider of a connection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BlobstoreProvider {
    S3(S3Definition),
    Gcs,
}

/// Validated coordinates shared by storage admission, health and dispatch.
#[derive(Debug, PartialEq, Eq)]
pub struct BlobstoreDefinition {
    pub provider: BlobstoreProvider,
    pub container: Arc<str>,
    pub prefix: Arc<str>,
    pub cdn_host: Option<url::Url>,
}

impl Clone for BlobstoreDefinition {
    fn clone(&self) -> Self {
        Self {
            provider: self.provider.clone(),
            container: Arc::clone(&self.container),
            prefix: Arc::clone(&self.prefix),
            cdn_host: self.cdn_host.clone(),
        }
    }
}

impl BlobstoreDefinition {
    /// Parse parameters using the provider selected by the integration.
    pub fn parse_for(
        value: &serde_json::Value,
        integration_type: &IntegrationCode,
    ) -> Result<Self, ConnectionDefinitionError> {
        #[derive(Deserialize, PartialEq, Eq)]
        #[serde(rename_all = "lowercase")]
        enum Provider {
            S3,
            Gcs,
        }

        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Definition<'a> {
            #[serde(default)]
            provider: Option<Provider>,
            endpoint: Option<String>,
            #[serde(default = "default_region")]
            region: String,
            #[serde(default)]
            addressing_style: S3AddressingStyle,
            #[serde(borrow)]
            container: Cow<'a, str>,
            #[serde(borrow)]
            prefix: Cow<'a, str>,
            cdn_host: Option<String>,
        }
        let provider = match integration_type.as_str() {
            "s3" => Provider::S3,
            "gcs" => Provider::Gcs,
            _ => return Err(ConnectionDefinitionError::not_storage_integration()),
        };
        let definition =
            Definition::deserialize(value).map_err(ConnectionDefinitionError::fields)?;
        if definition.container.is_empty() || definition.prefix.is_empty() {
            return Err(ConnectionDefinitionError::coordinates(
                "container and prefix must not be empty",
            ));
        }
        if value
            .get("provider")
            .is_some_and(serde_json::Value::is_null)
        {
            return Err(ConnectionDefinitionError::coordinates(
                "provider must name a storage integration",
            ));
        }
        if definition
            .provider
            .is_some_and(|declared| declared != provider)
        {
            return Err(ConnectionDefinitionError::coordinates(
                "storage provider mismatch",
            ));
        }
        let provider = match provider {
            Provider::S3 => {
                let endpoint = definition
                    .endpoint
                    .filter(|endpoint| !endpoint.is_empty())
                    .ok_or_else(|| {
                        ConnectionDefinitionError::coordinates("s3 requires endpoint")
                    })?;
                let mut endpoint =
                    url::Url::parse(&endpoint).map_err(ConnectionDefinitionError::coordinates)?;
                if !is_http_origin(&endpoint) {
                    return Err(ConnectionDefinitionError::coordinates(
                        "S3 endpoint must be an HTTP origin without a path, query, or credentials",
                    ));
                }
                if definition.region.is_empty()
                    || http::HeaderValue::from_str(&definition.region).is_err()
                {
                    return Err(ConnectionDefinitionError::coordinates(
                        "S3 region must be nonempty and valid in an HTTP header",
                    ));
                }
                if definition.addressing_style == S3AddressingStyle::VirtualHosted {
                    let domain = endpoint.domain().ok_or_else(|| {
                        ConnectionDefinitionError::coordinates(
                            "Virtual-hosted S3 requires a DNS endpoint",
                        )
                    })?;
                    let host = format!("{}.{domain}", definition.container);
                    endpoint
                        .set_host(Some(&host))
                        .map_err(ConnectionDefinitionError::coordinates)?;
                    if endpoint.domain() != Some(host.as_str()) {
                        return Err(ConnectionDefinitionError::coordinates(
                            "Invalid S3 bucket host",
                        ));
                    }
                }
                BlobstoreProvider::S3(S3Definition {
                    endpoint,
                    region: definition.region,
                    addressing_style: definition.addressing_style,
                })
            }
            Provider::Gcs
                if ["endpoint", "region", "addressing_style"]
                    .iter()
                    .any(|key| value.get(key).is_some()) =>
            {
                return Err(ConnectionDefinitionError::coordinates(
                    "gcs takes no endpoint, region, or addressing_style",
                ));
            }
            Provider::Gcs => BlobstoreProvider::Gcs,
        };
        let cdn_host = definition
            .cdn_host
            .map(|host| -> Result<url::Url, ConnectionDefinitionError> {
                let origin = if host.contains("://") {
                    host
                } else {
                    format!("https://{host}")
                };
                let url = url::Url::parse(&origin).map_err(ConnectionDefinitionError::fields)?;
                if !is_http_origin(&url) {
                    return Err(ConnectionDefinitionError::coordinates(
                        "cdn_host must be an HTTP origin without a path, query, or credentials",
                    ));
                }
                Ok(url)
            })
            .transpose()?;
        // A present null is malformed, rather than an absent public origin.
        if value
            .get("cdn_host")
            .is_some_and(serde_json::Value::is_null)
        {
            return Err(ConnectionDefinitionError::coordinates(
                "cdn_host must be an HTTP origin",
            ));
        }
        Ok(Self {
            provider,
            container: Arc::from(definition.container.as_ref()),
            prefix: Arc::from(definition.prefix.as_ref()),
            cdn_host,
        })
    }
}

fn is_http_origin(url: &url::Url) -> bool {
    matches!(url.scheme(), "http" | "https")
        && url.has_host()
        && url.username().is_empty()
        && url.password().is_none()
        && url.path() == "/"
        && url.query().is_none()
        && url.fragment().is_none()
}

/// Parse an org handle without accepting ambiguous or empty coordinates.
pub fn parse_org_credential_handle(handle: &str) -> Result<(wamn_registry::OrgId, &str), String> {
    let invalid = || "invalid org credential handle; expected org:<org>:<name>".to_owned();
    let (org, name) = handle
        .strip_prefix("org:")
        .and_then(|tail| tail.split_once(':'))
        .ok_or_else(invalid)?;
    let name = if let Some((name, generation)) = name.split_once('@') {
        if generation.parse::<i64>().ok().is_none_or(|n| n < 1) {
            return Err(invalid());
        }
        name
    } else {
        name
    };
    let org = org.parse::<wamn_registry::OrgId>().map_err(|_| invalid())?;
    if name.is_empty()
        || name.len() > 63
        || !name.as_bytes()[0].is_ascii_lowercase()
        || !name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_')
    {
        return Err(invalid());
    }
    Ok((org, name))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn integration_dispatch_refuses_an_unimplemented_catalog_code() {
        assert_eq!(
            RequirementType::for_integration(&"http".parse().unwrap()),
            Some(RequirementType::Http)
        );
        assert_eq!(
            RequirementType::for_integration(&"gcs".parse().unwrap()),
            Some(RequirementType::Blobstore)
        );
        assert_eq!(
            RequirementType::for_integration(&"s3".parse().unwrap()),
            Some(RequirementType::Blobstore)
        );
        assert_eq!(
            RequirementType::for_integration(&"unimplemented".parse().unwrap()),
            None
        );
    }

    #[test]
    fn an_http_definition_needs_exactly_the_coordinates_the_plugin_reads() {
        HttpConnectionDefinition::parse(&serde_json::json!({
            "primary-authority": "https://erp.example", "tls-verification": "verify-authority"
        }))
        .expect("the two coordinates the plugin reads are a complete definition");
    }

    #[test]
    fn a_missing_http_primary_authority_is_refused_by_name() {
        let error = HttpConnectionDefinition::parse(
            &serde_json::json!({"tls-verification": "verify-authority"}),
        )
        .expect_err("primary-authority is read at resolve time");
        drop(error);
    }

    #[test]
    fn a_missing_http_tls_verification_is_refused_by_name() {
        let error = HttpConnectionDefinition::parse(
            &serde_json::json!({"primary-authority": "https://erp.example"}),
        )
        .expect_err("tls-verification is read at resolve time");
        drop(error);
    }

    #[test]
    fn an_extra_http_coordinate_is_refused_by_name() {
        for key in ["provider", "endpoint", "headers"] {
            let mut definition = serde_json::json!({
                "primary-authority": "https://erp.example", "tls-verification": "verify-authority"
            });
            definition[key] = serde_json::json!("unused");
            assert!(HttpConnectionDefinition::parse(&definition).is_err());
        }
    }

    #[test]
    fn an_empty_http_coordinate_is_refused_by_name() {
        for coordinate in ["primary-authority", "tls-verification"] {
            let mut definition = serde_json::json!({
                "primary-authority": "https://erp.example", "tls-verification": "verify-authority"
            });
            definition[coordinate] = serde_json::json!("");
            let error = HttpConnectionDefinition::parse(&definition)
                .expect_err("the plugin needs a nonempty coordinate");
            drop(error);
        }
    }

    #[test]
    fn a_nonstring_http_coordinate_is_refused_by_name() {
        for coordinate in ["primary-authority", "tls-verification"] {
            let mut definition = serde_json::json!({
                "primary-authority": "https://erp.example", "tls-verification": "verify-authority"
            });
            definition[coordinate] = serde_json::json!(42);
            assert!(HttpConnectionDefinition::parse(&definition).is_err());
        }
    }

    #[test]
    fn refuses_a_connection_definition_its_type_refuses() {
        let invalid = serde_json::json!("not an object");
        assert!(HttpConnectionDefinition::parse(&invalid).is_err());
        let integration = "gcs".parse().unwrap();
        assert!(BlobstoreDefinition::parse_for(&invalid, &integration).is_err());
    }

    #[test]
    fn reads_an_http_connection_and_refuses_an_unknown_type() {
        assert_eq!(
            serde_json::from_value::<RequirementType>(serde_json::json!("http")).unwrap(),
            RequirementType::Http
        );
        assert!(
            serde_json::from_value::<RequirementType>(serde_json::json!("ftp"))
                .unwrap_err()
                .is_data()
        );
    }

    #[test]
    fn s3_rejects_a_newline_in_the_signing_region() {
        let definition = serde_json::json!({
            "endpoint": "https://s3.example.com",
            "container": "files",
            "prefix": "app",
            "region": "us-east-1\n"
        });
        let integration = "s3".parse().unwrap();
        assert!(BlobstoreDefinition::parse_for(&definition, &integration).is_err());
    }

    #[test]
    fn blobstore_cdn_host_is_optional_and_accepts_only_an_http_origin() {
        for name in ["gcs", "s3"] {
            let integration = name.parse().unwrap();
            let mut definition =
                serde_json::json!({"provider": name, "container": "files", "prefix": "app"});
            if name == "s3" {
                definition["endpoint"] = "https://s3.example.com".into();
            }
            for field in definition
                .as_object()
                .unwrap()
                .keys()
                .filter(|field| field.as_str() != "provider")
            {
                let mut absent = definition.clone();
                absent.as_object_mut().unwrap().remove(field);
                assert!(BlobstoreDefinition::parse_for(&absent, &integration).is_err());
                let mut empty = definition.clone();
                empty[field] = "".into();
                assert!(BlobstoreDefinition::parse_for(&empty, &integration).is_err());
            }
            let mut extra = definition.clone();
            extra["unused"] = "unused".into();
            assert!(BlobstoreDefinition::parse_for(&extra, &integration).is_err());
            for field in ["cdn_host", "endpoint"] {
                if field == "endpoint" && name != "s3" {
                    continue;
                }
                let mut with_origin = definition.clone();
                with_origin[field] = "storage.example.com".into();
                assert_eq!(
                    BlobstoreDefinition::parse_for(&with_origin, &integration).is_ok(),
                    field == "cdn_host",
                    "{name} {field} without a scheme"
                );
                for origin in ["https://storage.example.com", "http://localhost:9000/"] {
                    with_origin[field] = origin.into();
                    BlobstoreDefinition::parse_for(&with_origin, &integration).unwrap();
                }
                for origin in [
                    serde_json::json!(null),
                    serde_json::json!(42),
                    serde_json::json!(""),
                    serde_json::json!("https://storage.example.com/path"),
                    serde_json::json!("https://user@storage.example.com"),
                    serde_json::json!("https://storage.example.com?query"),
                    serde_json::json!("https://storage.example.com#fragment"),
                    serde_json::json!("ftp://storage.example.com"),
                ] {
                    with_origin[field] = origin;
                    assert!(
                        BlobstoreDefinition::parse_for(&with_origin, &integration).is_err(),
                        "{name} {field} accepted {}",
                        with_origin[field]
                    );
                }
            }
        }
    }
}

#[cfg(test)]
mod org_handle_tests {
    use super::*;

    #[test]
    fn org_handle_parser_accepts_only_scoped_handles() {
        assert_eq!(
            parse_org_credential_handle("org:acme:erp_main").unwrap(),
            ("acme".parse().unwrap(), "erp_main")
        );
        for bad in [
            "erp",
            "org:",
            "org::erp",
            "org:acme:",
            "org:acme:erp:other",
            "org:ACME:erp",
            "org:acme:1erp",
            "org:wamn:erp",
        ] {
            assert!(parse_org_credential_handle(bad).is_err(), "{bad}");
        }
    }
}
