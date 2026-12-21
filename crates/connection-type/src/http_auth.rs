//! Authentication parameters for host HTTP connections.

use http::header::HeaderName;
use serde::Deserialize;
use serde::de::Error as _;
use serde_json::Value;

/// One HTTP authentication method and its parameters.
#[derive(Debug)]
pub enum AuthType {
    None,
    Basic,
    ApiKey(ApiKeyLocation),
    Hmac { header: AuthHeaderName },
    AwsSigv4 { region: String, service: String },
    OAuth(OAuth),
}

/// The credential stored for an HTTP HMAC connection.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HmacCredential {
    secret: String,
}

impl std::fmt::Debug for HmacCredential {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("HmacCredential(..)")
    }
}

impl HmacCredential {
    /// Read the nonempty signing key from a credential object.
    pub fn parse_secret(material: &str) -> Option<String> {
        let credential: Self = parse_credential(material)?;
        (!credential.secret.is_empty()).then_some(credential.secret)
    }
}

/// Decode an HTTP credential object. Serde also accepts arrays for structs.
pub fn parse_credential<T: serde::de::DeserializeOwned>(material: &str) -> Option<T> {
    if !material.trim_start().starts_with('{') {
        return None;
    }
    serde_json::from_str(material).ok()
}

impl AuthType {
    /// Parse parameters for the method selected by the catalog.
    pub fn parse(code: &str, parameters: Option<&Value>) -> Result<Self, serde_json::Error> {
        let parameters = parameters.unwrap_or(&Value::Null);
        Ok(match code {
            "none" => Self::None,
            "http_basic" => Self::Basic,
            "api_key" => {
                let name = required_text(parameters, "name")?;
                let location = match parameters["in"].as_str() {
                    Some("header") => ApiKeyLocation::Header(AuthHeaderName::parse(name)?),
                    Some("query") => ApiKeyLocation::Query(name.to_owned()),
                    _ => return Err(serde_json::Error::custom("invalid API key location")),
                };
                Self::ApiKey(location)
            }
            "hmac" => {
                let parameters = HmacParameters::deserialize(parameters)?;
                if parameters.algorithm != "sha256" {
                    return Err(serde_json::Error::custom("unsupported HMAC algorithm"));
                }
                Self::Hmac {
                    header: AuthHeaderName::parse(parameters.header)?,
                }
            }
            "aws_sigv4" => Self::AwsSigv4 {
                region: required_text(parameters, "region")?.to_owned(),
                service: required_text(parameters, "service")?.to_owned(),
            },
            "oauth2_client_credentials" => Self::OAuth(OAuth::ClientCredentials(
                OAuthParameters::deserialize(parameters).and_then(|parameters| {
                    if parameters.authorize_url.is_some() {
                        return Err(serde_json::Error::custom(
                            "unexpected OAuth authorization URL",
                        ));
                    }
                    Ok(parameters)
                }),
            )),
            "oauth2_client_credentials_jwt" => Self::OAuth(OAuth::ClientAssertion(
                JwtParameters::deserialize(parameters),
            )),
            "oauth2_jwt_bearer" => Self::OAuth(OAuth::JwtBearer(JwtBearerParameters::deserialize(
                parameters,
            ))),
            "oauth2_authorization_code" => Self::OAuth(OAuth::AuthorizationCode(
                OAuthParameters::deserialize(parameters),
            )),
            _ => {
                return Err(serde_json::Error::custom(
                    "unsupported HTTP authentication type",
                ));
            }
        })
    }
}

fn required_text<'a>(parameters: &'a Value, field: &str) -> Result<&'a str, serde_json::Error> {
    parameters[field]
        .as_str()
        .filter(|value| !value.is_empty())
        .ok_or_else(|| serde_json::Error::custom(format!("{field} must be a nonempty string")))
}

#[derive(Debug)]
pub enum ApiKeyLocation {
    Header(AuthHeaderName),
    Query(String),
}

/// A header name that a connection can set.
#[derive(Debug)]
pub struct AuthHeaderName(HeaderName);

impl AuthHeaderName {
    fn parse(value: &str) -> Result<Self, serde_json::Error> {
        let name = HeaderName::from_bytes(value.as_bytes()).map_err(serde_json::Error::custom)?;
        if reserved_header(&name) {
            return Err(serde_json::Error::custom("reserved HTTP header"));
        }
        Ok(Self(name))
    }

    pub fn as_header_name(&self) -> &HeaderName {
        &self.0
    }
}

/// Return whether the transport controls this header.
pub fn reserved_header(name: &HeaderName) -> bool {
    matches!(
        name.as_str(),
        "host"
            | "content-length"
            | "transfer-encoding"
            | "connection"
            | "keep-alive"
            | "te"
            | "trailer"
            | "upgrade"
            | "proxy-connection"
            | "proxy-authorization"
            | "idempotency-key"
            | "x-http-method-override"
            | "x-http-method"
    )
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct HmacParameters<'a> {
    algorithm: &'a str,
    header: &'a str,
}

#[derive(Debug)]
pub enum OAuth {
    ClientCredentials(Result<OAuthParameters, serde_json::Error>),
    JwtBearer(Result<JwtBearerParameters, serde_json::Error>),
    ClientAssertion(Result<JwtParameters, serde_json::Error>),
    AuthorizationCode(Result<OAuthParameters, serde_json::Error>),
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OAuthParameters {
    pub client_id: String,
    pub token_url: String,
    pub token_authority: Option<String>,
    pub scopes: Vec<String>,
    pub authorize_url: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct JwtParameters {
    pub client_id: String,
    pub token_url: String,
    pub token_authority: Option<String>,
    #[serde(default)]
    pub scopes: Vec<String>,
    pub key_id: String,
    pub algorithm: JwtAlgorithm,
    #[serde(default)]
    pub scope_separator: ScopeSeparator,
}

#[derive(Debug, Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub struct JwtBearerParameters {
    pub issuer: String,
    pub token_url: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub token_authority: Option<String>,
    #[serde(default)]
    pub scopes: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub subject: Option<String>,
    pub key_id: String,
    pub algorithm: JwtAlgorithm,
    #[serde(default)]
    pub scope_separator: ScopeSeparator,
}

#[derive(Debug, Deserialize, serde::Serialize)]
pub enum JwtAlgorithm {
    PS256,
    ES256,
    RS256,
}

#[derive(Debug, Default, Deserialize, serde::Serialize)]
pub enum ScopeSeparator {
    #[default]
    #[serde(rename = " ")]
    Space,
    #[serde(rename = ",")]
    Comma,
}
