//! Verify RFC 9068 access tokens against one configured issuer.

use std::path::Path;
use std::sync::{Arc, OnceLock, Weak};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use http::{Method, StatusCode, header};
use jsonwebtoken::jwk::{AlgorithmParameters, EllipticCurve, JwkSet, KeyOperations, PublicKeyUse};
use jsonwebtoken::{Algorithm, DecodingKey, Validation, decode, decode_header};
use tokio::sync::{Mutex, Notify, broadcast};
use tokio::time::{Instant, timeout_at};
use wamn_http_client::{EmptyTrustBundle, HttpClient, TrustConfigurationError};
use wamn_identity_protocol::issuer::JWKS_PATH;
use wamn_identity_protocol::records::AccessTokenClaims;
use wamn_registry::{OrgId, name::org_audience};

const CLOCK_TOLERANCE: u64 = 30;
const FETCH_INTERVAL: Duration = Duration::from_secs(1);
const FETCH_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_JWKS_BYTES: usize = 65_536;
// The JWKS lifetime cap and the default when max-age is absent or invalid.
pub const MAX_KEY_LIFETIME: Duration = Duration::from_secs(300);

/// One verifier and its cache of the issuer's complete public key set.
#[derive(Debug)]
pub struct AccessTokenVerifier {
    source: Arc<dyn KeySource>,
    validation: Validation,
    cache: Arc<Mutex<KeyCache>>,
    refresh: Arc<Notify>,
    worker: OnceLock<tokio::task::JoinHandle<()>>,
}

impl Drop for AccessTokenVerifier {
    fn drop(&mut self) {
        if let Some(worker) = self.worker.get() {
            worker.abort();
        }
    }
}

type FetchResult = Result<Arc<FetchedKeys>, Arc<AccessTokenError>>;

#[derive(Debug, Default)]
struct KeyCache {
    keys: Option<Arc<FetchedKeys>>,
    last_fetch: Option<Instant>,
    pending: Option<broadcast::Sender<FetchResult>>,
}

#[derive(Debug)]
pub struct FetchedKeys {
    pub document: JwkSet,
    pub fresh_until: Instant,
}

/// The issuer's signing keys and their freshness deadline.
#[async_trait::async_trait]
pub trait KeySource: std::fmt::Debug + Send + Sync {
    async fn fetch(&self, started: Instant) -> Result<FetchedKeys, AccessTokenError>;
}

/// The identity and admission deadline extracted from a verified token.
#[derive(Debug)]
pub struct AccessToken {
    issuer: String,
    subject: String,
    expires_at: u64,
    issued_at: u64,
    keys_fresh_until: Instant,
}

impl AccessToken {
    /// The exact configured issuer matched by this token.
    pub fn issuer(&self) -> &str {
        &self.issuer
    }

    /// The issuer's principal UUID in wire form.
    pub fn subject(&self) -> &str {
        &self.subject
    }

    /// Confirm that the token and key set still allow admission after a database read.
    pub fn is_current(&self) -> bool {
        Instant::now() < self.keys_fresh_until
            && SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .is_ok_and(|now| {
                    now.as_secs() < self.expires_at.saturating_add(CLOCK_TOLERANCE)
                        && self.issued_at <= now.as_secs().saturating_add(CLOCK_TOLERANCE)
                })
    }
}

/// Internal verification failure. HTTP callers return an opaque authentication refusal.
#[derive(Debug)]
pub struct AccessTokenError {
    stage: AccessTokenErrorStage,
    context: &'static str,
    source: Option<Box<dyn std::error::Error + Send + Sync>>,
}

impl AccessTokenError {
    pub(crate) fn key_fetch_failed(&self) -> bool {
        matches!(self.stage, AccessTokenErrorStage::KeyFetch)
    }
}

impl std::fmt::Display for AccessTokenError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{:?}: {}", self.stage, self.context)
    }
}

impl std::error::Error for AccessTokenError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        self.source.as_deref().map(|source| source as _)
    }
}

#[derive(Debug, Clone, Copy)]
pub enum AccessTokenErrorStage {
    Configuration,
    KeyFetch,
    Token,
}

impl AccessTokenErrorStage {
    pub fn refusal(self, context: &'static str) -> AccessTokenError {
        AccessTokenError {
            stage: self,
            context,
            source: None,
        }
    }

    pub fn caused_by(
        self,
        context: &'static str,
        source: impl Into<Box<dyn std::error::Error + Send + Sync>>,
    ) -> AccessTokenError {
        AccessTokenError {
            stage: self,
            context,
            source: Some(source.into()),
        }
    }
}

impl AccessTokenVerifier {
    /// Bind the verifier to one issuer and audience with the configured key source.
    ///
    /// # Errors
    /// Refuses incomplete, invalid, or unsupported verification settings.
    pub fn new<S: KeySource + 'static>(
        issuer: &str,
        jwks_url: &str,
        audience: &str,
        algorithms: &[String],
        key_source: impl FnOnce(url::Url) -> Result<S, AccessTokenError>,
    ) -> Result<Self, AccessTokenError> {
        https_url(issuer)
            .filter(|url| url.query().is_none())
            .ok_or_else(|| {
                AccessTokenErrorStage::Configuration
                    .refusal("issuer must be an HTTPS URL without a query")
            })?;
        let endpoint = https_url(jwks_url).ok_or_else(|| {
            AccessTokenErrorStage::Configuration.refusal("JWKS URL must use HTTPS")
        })?;
        if algorithms != ["EdDSA"] || audience.trim().is_empty() {
            return Err(AccessTokenErrorStage::Configuration
                .refusal("an audience and the EdDSA algorithm are required"));
        }
        let source = Arc::new(key_source(endpoint)?);
        let mut validation = Validation::new(Algorithm::EdDSA);
        validation.set_issuer(&[issuer]);
        validation.set_audience(&[audience]);
        validation.set_required_spec_claims(&["iss", "sub", "aud", "exp"]);
        validation.leeway = CLOCK_TOLERANCE;
        validation.validate_nbf = true;
        Ok(Self {
            source,
            validation,
            cache: Arc::default(),
            refresh: Arc::default(),
            worker: OnceLock::new(),
        })
    }

    /// Authenticate one bearer token. Its subject is usable only until admission expires.
    ///
    /// # Errors
    /// Refuses unsupported profiles, unavailable keys, invalid signatures, and invalid claims.
    pub async fn verify(&self, token: &str) -> Result<AccessToken, AccessTokenError> {
        let header = decode_header(token).map_err(|source| {
            AccessTokenErrorStage::Token.caused_by("decode access token header", source)
        })?;
        if header.typ.as_deref() != Some("at+jwt")
            || !self.validation.algorithms.contains(&header.alg)
            || header.crit.is_some()
        {
            return Err(AccessTokenErrorStage::Token.refusal("unsupported access token header"));
        }
        let kid = header
            .kid
            .as_deref()
            .filter(|kid| !kid.is_empty())
            .ok_or_else(|| AccessTokenErrorStage::Token.refusal("access token has no key ID"))?;
        let keys = self.keys_for(kid).await?;
        let mut matching = keys
            .document
            .keys
            .iter()
            .filter(|key| key.common.key_id.as_deref() == Some(kid));
        let key = matching
            .next()
            .ok_or_else(|| AccessTokenErrorStage::Token.refusal("unknown signing key"))?;
        if matching.next().is_some()
            || !matches!(&key.algorithm, AlgorithmParameters::OctetKeyPair(params) if params.curve == EllipticCurve::Ed25519)
            || key
                .common
                .key_algorithm
                .is_some_and(|algorithm| algorithm != header.alg.into())
            || key
                .common
                .public_key_use
                .as_ref()
                .is_some_and(|purpose| purpose != &PublicKeyUse::Signature)
            || key
                .common
                .key_operations
                .as_ref()
                .is_some_and(|operations| !operations.contains(&KeyOperations::Verify))
        {
            return Err(AccessTokenErrorStage::Token.refusal("unsuitable signing key"));
        }
        let decoding_key = DecodingKey::from_jwk(key).map_err(|source| {
            AccessTokenErrorStage::Token.caused_by("decode signing key", source)
        })?;
        let claims = decode::<AccessTokenClaims>(token, &decoding_key, &self.validation)
            .map_err(|source| {
                AccessTokenErrorStage::Token.caused_by("verify access token", source)
            })?
            .claims;
        if claims.iat < 0
            || claims.jti.is_empty()
            || claims.client_id.is_empty()
            || claims.exp <= claims.iat
        {
            return Err(AccessTokenErrorStage::Token.refusal("invalid access token claims"));
        }
        let token = AccessToken {
            issuer: claims.iss,
            subject: claims.sub.to_string(),
            expires_at: claims.exp.cast_unsigned(),
            issued_at: claims.iat.cast_unsigned(),
            keys_fresh_until: keys.fresh_until,
        };
        if !token.is_current() {
            return Err(AccessTokenErrorStage::Token
                .refusal("access token is outside its admission window"));
        }
        Ok(token)
    }

    async fn keys_for(&self, kid: &str) -> Result<Arc<FetchedKeys>, AccessTokenError> {
        let mut cache = self.cache.lock().await;
        let now = Instant::now();
        let fresh = cache.keys.as_ref().filter(|keys| now < keys.fresh_until);
        if let Some(keys) = fresh.filter(|keys| keys.document.find(kid).is_some()) {
            return Ok(Arc::clone(keys));
        }
        // Each attempt has its own channel so a later fetch cannot replace its result.
        let mut result = if let Some(pending) = &cache.pending {
            pending.subscribe()
        } else {
            if cache
                .last_fetch
                .is_some_and(|last| now - last < FETCH_INTERVAL)
            {
                return fresh.map(Arc::clone).ok_or_else(|| {
                    AccessTokenErrorStage::KeyFetch.refusal("JWKS refresh is rate limited")
                });
            }
            let (pending, result) = broadcast::channel(1);
            cache.pending = Some(pending);
            self.worker.get_or_init(|| {
                tokio::spawn(refresh_keys(
                    Arc::downgrade(&self.cache),
                    Arc::clone(&self.source),
                    Arc::clone(&self.refresh),
                ))
            });
            self.refresh.notify_one();
            result
        };
        drop(cache);
        let keys = result
            .recv()
            .await
            .map_err(|source| AccessTokenErrorStage::KeyFetch.caused_by("wait for JWKS", source))?
            .map_err(|error| error.stage.caused_by(error.context, error))?;
        if Instant::now() >= keys.fresh_until {
            return Err(AccessTokenErrorStage::KeyFetch.refusal("JWKS is stale"));
        }
        Ok(keys)
    }
}

async fn refresh_keys(
    cache: Weak<Mutex<KeyCache>>,
    source: Arc<dyn KeySource>,
    refresh: Arc<Notify>,
) {
    let mut next = None;
    loop {
        if let Some(deadline) = next {
            let _ = timeout_at(deadline, refresh.notified()).await;
        } else {
            refresh.notified().await;
        }
        let started = {
            let Some(state) = cache.upgrade() else { return };
            let mut state = state.lock().await;
            let now = Instant::now();
            // A request can wake us at the same time as the timer.
            if state.pending.is_none() {
                if next.is_none_or(|deadline| now < deadline) {
                    continue;
                }
                if state
                    .keys
                    .as_ref()
                    .is_none_or(|keys| now >= keys.fresh_until)
                {
                    next = None;
                    continue;
                }
                state.pending = Some(broadcast::channel(1).0);
            }
            state.last_fetch = Some(now);
            now
        };
        let result = source.fetch(started).await.map(|mut keys| {
            keys.fresh_until = keys.fresh_until.min(started + MAX_KEY_LIFETIME);
            Arc::new(keys)
        });
        let Some(state) = cache.upgrade() else { return };
        let mut state = state.lock().await;
        let retry = Instant::now() + FETCH_INTERVAL;
        next = match &result {
            Ok(keys) => {
                state.keys = Some(Arc::clone(keys));
                Some(started + ((keys.fresh_until - started) / 2).max(FETCH_INTERVAL))
            }
            Err(_) => state
                .keys
                .as_ref()
                .filter(|keys| retry < keys.fresh_until)
                .map(|_| retry),
        };
        if let Some(pending) = state.pending.take() {
            let _ = pending.send(result.map_err(Arc::new));
        }
    }
}

fn https_url(value: &str) -> Option<url::Url> {
    url::Url::parse(value).ok().filter(|url| {
        url.scheme() == "https"
            && url.host().is_some()
            && url.username().is_empty()
            && url.password().is_none()
            && url.fragment().is_none()
    })
}

/// Use the identity issuer's public keys and the org's token audience.
pub fn org_access_token_verifier(
    issuer: &str,
    org: &OrgId,
    ca_path: &Path,
) -> Result<AccessTokenVerifier, AccessTokenError> {
    AccessTokenVerifier::new(
        issuer,
        &format!("{}{JWKS_PATH}", issuer.trim_end_matches('/')),
        &org_audience(org),
        &["EdDSA".into()],
        |endpoint| HttpsKeySource::new(endpoint, ca_path),
    )
}

#[derive(Debug)]
struct HttpsKeySource {
    endpoint: url::Url,
    client: HttpClient,
}

impl HttpsKeySource {
    fn new(endpoint: url::Url, ca_path: &Path) -> Result<Self, AccessTokenError> {
        let pem = std::fs::read(ca_path).map_err(|source| {
            AccessTokenErrorStage::Configuration.caused_by("read JWKS CA bundle", source)
        })?;
        let configure = |source| {
            AccessTokenErrorStage::Configuration.caused_by("configure JWKS client", source)
        };
        let client = HttpClient::builder(FETCH_TIMEOUT)
            .roots(&pem)
            .map_err(|source| {
                if source.is::<EmptyTrustBundle>() {
                    AccessTokenErrorStage::Configuration.refusal("JWKS CA bundle is empty")
                } else if source.is::<TrustConfigurationError>() {
                    configure(source)
                } else {
                    AccessTokenErrorStage::Configuration.caused_by("parse JWKS CA bundle", source)
                }
            })?
            .https_only(true)
            .build()
            .map_err(configure)?;
        Ok(Self { endpoint, client })
    }
}

#[async_trait::async_trait]
impl KeySource for HttpsKeySource {
    async fn fetch(&self, started: Instant) -> Result<FetchedKeys, AccessTokenError> {
        let mut response = self
            .client
            .request(Method::GET, self.endpoint.as_str())
            .send()
            .await
            .map_err(|source| AccessTokenErrorStage::KeyFetch.caused_by("request JWKS", source))?;
        if response.status() != StatusCode::OK {
            return Err(AccessTokenErrorStage::KeyFetch.refusal("JWKS response is not HTTP 200"));
        }
        let mut ages = response.headers().get_all(header::AGE).iter();
        let age = match ages.next() {
            Some(value) => value
                .to_str()
                .ok()
                .and_then(|age| age.parse::<u64>().ok())
                .ok_or_else(|| AccessTokenErrorStage::KeyFetch.refusal("invalid JWKS Age"))?,
            None => 0,
        };
        if ages.next().is_some() {
            return Err(AccessTokenErrorStage::KeyFetch.refusal("multiple JWKS Age values"));
        }
        let remaining = jwks_lifetime(response.headers())
            .checked_sub(Duration::from_secs(age))
            .ok_or_else(|| AccessTokenErrorStage::KeyFetch.refusal("JWKS is stale"))?;
        let fresh_until = started + remaining;
        let mut body = Vec::new();
        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(|source| AccessTokenErrorStage::KeyFetch.caused_by("read JWKS body", source))?
        {
            if chunk.len() > MAX_JWKS_BYTES - body.len() {
                return Err(
                    AccessTokenErrorStage::KeyFetch.refusal("JWKS exceeds the response size limit")
                );
            }
            body.extend_from_slice(&chunk);
        }
        let document = serde_json::from_slice(&body)
            .map_err(|source| AccessTokenErrorStage::KeyFetch.caused_by("parse JWKS", source))?;
        if Instant::now() >= fresh_until {
            return Err(AccessTokenErrorStage::KeyFetch.refusal("JWKS is stale"));
        }
        Ok(FetchedKeys {
            document,
            fresh_until,
        })
    }
}

fn jwks_lifetime(headers: &header::HeaderMap) -> Duration {
    headers
        .get_all(header::CACHE_CONTROL)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(','))
        .filter_map(|directive| directive.trim().split_once('='))
        .find(|(name, value)| {
            name.eq_ignore_ascii_case("max-age")
                && !value.is_empty()
                && value.as_bytes().iter().all(u8::is_ascii_digit)
        })
        .and_then(|(_, value)| value.parse().ok())
        .map_or(MAX_KEY_LIFETIME, Duration::from_secs)
        .min(MAX_KEY_LIFETIME)
}

#[cfg(test)]
mod tests {
    use super::*;
    use base64::Engine as _;
    use jsonwebtoken::{EncodingKey, Header, encode};
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tracing::instrument::WithSubscriber as _;
    use tracing_subscriber::fmt::writer::MakeWriterExt as _;
    use wamn_app::ingress::{AuthenticationRequest, Header as RequestHeader, RouteAuthenticator};

    use crate::authorization::Authorization;
    use crate::route_authentication::{ControlRouteAuthenticator, PlatformRouteAuthenticator};
    use wamn_package::AttachmentAuthPolicy;
    use wamn_postgres::{StaticCredentialProvider, WamnPostgres};

    const ISSUER: &str = "https://identity.example";
    const AUDIENCE: &str = "urn:wamn:org:acme";
    const SUBJECT: &str = "11111111-1111-4111-8111-111111111111";

    /// One Ed25519 signing key and its public JWK.
    struct SigningKey {
        kid: &'static str,
        encoding: EncodingKey,
        jwk: jsonwebtoken::jwk::Jwk,
    }

    fn signing_key(kid: &'static str) -> SigningKey {
        let pair = rcgen::KeyPair::generate_for(&rcgen::PKCS_ED25519).unwrap();
        SigningKey {
            kid,
            encoding: EncodingKey::from_ed_pem(pair.serialize_pem().as_bytes()).unwrap(),
            jwk: serde_json::from_value(serde_json::json!({
                "kty": "OKP", "crv": "Ed25519", "use": "sig", "kid": kid,
                "x": base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(pair.public_key_raw()),
            }))
            .unwrap(),
        }
    }

    #[derive(Debug)]
    struct Issuer {
        keys: Mutex<Option<Vec<jsonwebtoken::jwk::Jwk>>>,
        fetches: AtomicUsize,
        lifetime: Duration,
        delay: Duration,
    }

    #[async_trait::async_trait]
    impl KeySource for Arc<Issuer> {
        async fn fetch(&self, started: Instant) -> Result<FetchedKeys, AccessTokenError> {
            self.fetches.fetch_add(1, Ordering::SeqCst);
            if !self.delay.is_zero() {
                tokio::time::sleep(self.delay).await;
            }
            let keys = self
                .keys
                .lock()
                .unwrap()
                .clone()
                .ok_or_else(|| AccessTokenErrorStage::KeyFetch.refusal("JWKS unavailable"))?;
            Ok(FetchedKeys {
                document: JwkSet { keys },
                fresh_until: started + self.lifetime,
            })
        }
    }

    fn issuer(keys: Option<Vec<jsonwebtoken::jwk::Jwk>>) -> (Arc<Issuer>, AccessTokenVerifier) {
        timed_issuer(keys, MAX_KEY_LIFETIME, Duration::ZERO)
    }

    fn timed_issuer(
        keys: Option<Vec<jsonwebtoken::jwk::Jwk>>,
        lifetime: Duration,
        delay: Duration,
    ) -> (Arc<Issuer>, AccessTokenVerifier) {
        let issuer = Arc::new(Issuer {
            keys: Mutex::new(keys),
            fetches: AtomicUsize::new(0),
            lifetime,
            delay,
        });
        let verifier = AccessTokenVerifier::new(
            ISSUER,
            "https://identity.example/jwks",
            AUDIENCE,
            &["EdDSA".to_owned()],
            |_| Ok(Arc::clone(&issuer)),
        )
        .unwrap();
        (issuer, verifier)
    }

    fn now() -> i64 {
        i64::try_from(
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_secs(),
        )
        .unwrap()
    }

    fn claims() -> serde_json::Value {
        serde_json::json!({
            "iss": ISSUER, "sub": SUBJECT, "aud": AUDIENCE, "exp": now() + 900,
            "iat": now() - 60, "jti": "token", "client_id": "web",
        })
    }

    fn header(kid: &str) -> Header {
        let mut header = Header::new(Algorithm::EdDSA);
        header.typ = Some("at+jwt".to_owned());
        header.kid = Some(kid.to_owned());
        header
    }

    fn token(key: &SigningKey, header: &Header, claims: &serde_json::Value) -> String {
        encode(header, claims, &key.encoding).unwrap()
    }

    #[tokio::test]
    async fn control_distinguishes_unavailable_keys_from_an_invalid_signature() {
        let key = signing_key("current");
        let claims = claims();
        let attachment = "control-http".parse().unwrap();
        let bearer = |jwt| {
            [RequestHeader {
                name: "authorization".to_owned(),
                value: format!("Bearer {jwt}"),
            }]
        };
        let valid = bearer(token(&key, &header(key.kid), &claims));
        let invalid = bearer(token(&signing_key("other"), &header(key.kid), &claims));

        let (_unavailable, verifier) = issuer(None);
        let rejected = ControlRouteAuthenticator::new(verifier)
            .authenticate_control(&attachment, &valid)
            .await
            .unwrap_err();
        assert_eq!(rejected.status, 503);
        assert_eq!(rejected.code, "authentication-unavailable");

        let (_available, verifier) = issuer(Some(vec![key.jwk]));
        let authenticator = ControlRouteAuthenticator::new(verifier);
        let rejected = authenticator
            .authenticate_control(&attachment, &invalid)
            .await
            .unwrap_err();
        assert_eq!(rejected.status, 401);
        assert_eq!(rejected.code, "unauthorized");
        authenticator
            .authenticate_control(&attachment, &valid)
            .await
            .unwrap();
    }

    #[tokio::test(start_paused = true)]
    async fn host_sessions_distinguish_unavailable_keys_from_invalid_tokens() {
        let key = signing_key("current");
        let other = signing_key("other");
        let claims = claims();
        let valid = token(&key, &header(key.kid), &claims);
        let invalid = token(&other, &header(key.kid), &claims);
        let unknown = token(&other, &header(other.kid), &claims);
        let target = "acme--dev--billing".parse().unwrap();
        let attachment = "session-http".parse().unwrap();
        let postgres = Arc::new(WamnPostgres::with_provider(Arc::new(
            StaticCredentialProvider::default(),
        )));
        let authorization = Arc::new(Authorization::new(postgres));
        let reject = async |authenticator: &PlatformRouteAuthenticator, jwt: &str| {
            let rejection = authenticator
                .authenticate(
                    AuthenticationRequest {
                        target: &target,
                        attachment_id: &attachment,
                        policy: &AttachmentAuthPolicy::Session,
                        headers: &[RequestHeader {
                            name: "authorization".to_owned(),
                            value: format!("Bearer {jwt}"),
                        }],
                        body: &[],
                    },
                    &mut wamn_app::ingress::SignatureObservation::default(),
                )
                .await
                .expect_err("the session must be refused");
            (rejection.status, rejection.code)
        };

        let (_unavailable, verifier) = issuer(None);
        let authenticator =
            PlatformRouteAuthenticator::new(Arc::clone(&authorization), Some(verifier));
        let log = tempfile::NamedTempFile::new().unwrap();
        let warnings = log.reopen().unwrap().with_filter(|metadata| {
            *metadata.level() == tracing::Level::WARN
                && metadata.target() == "wamn_authentication::route_authentication"
        });
        let subscriber = tracing_subscriber::fmt()
            .with_max_level(tracing::Level::WARN)
            .with_ansi(false)
            .with_writer(warnings)
            .finish();
        let (status, code) = reject(&authenticator, &valid)
            .with_subscriber(subscriber)
            .await;
        assert_eq!((status, code.as_str()), (503, "authentication-unavailable"));
        let warning = std::fs::read_to_string(log.path()).unwrap();
        assert!(!warning.is_empty(), "a failed key fetch must log a warning");
        assert!(
            warning.contains(target.as_str()),
            "the warning must identify the project deployment"
        );
        assert!(
            !warning.contains(&valid),
            "the warning must omit the bearer token"
        );

        let (available, verifier) = issuer(Some(vec![key.jwk]));
        let authenticator = PlatformRouteAuthenticator::new(authorization, Some(verifier));
        for (jwt, case) in [(&unknown, "missing key"), (&invalid, "invalid signature")] {
            let (status, code) = reject(&authenticator, jwt).await;
            assert_eq!((status, code.as_str()), (401, "unauthorized"), "{case}");
        }

        *available.keys.lock().unwrap() = None;
        tokio::time::advance(FETCH_INTERVAL / 2).await;
        let (status, code) = reject(&authenticator, &unknown).await;
        assert_eq!((status, code.as_str()), (401, "unauthorized"));

        tokio::time::advance(FETCH_INTERVAL).await;
        let (status, code) = reject(&authenticator, &unknown).await;
        assert_eq!(
            (status, code.as_str()),
            (503, "authentication-unavailable"),
            "failed refresh"
        );
    }

    #[tokio::test]
    async fn only_tokens_of_the_access_token_profile_are_admitted() {
        let key = signing_key("current");
        let (_issuer, verifier) = issuer(Some(vec![key.jwk.clone()]));
        let admitted = verifier
            .verify(&token(&key, &header(key.kid), &claims()))
            .await
            .unwrap();
        assert_eq!((admitted.issuer(), admitted.subject()), (ISSUER, SUBJECT));
        // 30 seconds of clock tolerance for exp and iat.
        for (claim, offset) in [("exp", -20), ("iat", 20)] {
            let mut tolerated = claims();
            tolerated[claim] = (now() + offset).into();
            let token = token(&key, &header(key.kid), &tolerated);
            verifier.verify(&token).await.unwrap();
        }

        let mut refused = Vec::new();
        for (claim, value) in [
            ("iss", serde_json::json!("https://other.example")),
            ("aud", serde_json::json!("urn:wamn:org:globex")),
            ("exp", serde_json::json!(now() - 40)),
            ("iat", serde_json::json!(now() + 40)),
            ("sub", serde_json::json!("")),
            ("jti", serde_json::json!("")),
            ("client_id", serde_json::json!("")),
        ] {
            let mut changed = claims();
            changed[claim] = value;
            refused.push((claim, token(&key, &header(key.kid), &changed)));
        }
        let complete = claims();
        for claim in complete.as_object().unwrap().keys() {
            let mut missing = claims();
            missing.as_object_mut().unwrap().remove(claim);
            refused.push((claim.as_str(), token(&key, &header(key.kid), &missing)));
        }
        let mut untyped = header(key.kid);
        untyped.typ = Some("JWT".to_owned());
        refused.push(("typ", token(&key, &untyped, &claims())));
        let mut unnamed = header(key.kid);
        unnamed.kid = None;
        refused.push(("kid", token(&key, &unnamed, &claims())));
        let mut hmac = header(key.kid);
        hmac.alg = Algorithm::HS256;
        refused.push((
            "alg",
            encode(&hmac, &claims(), &EncodingKey::from_secret(b"secret")).unwrap(),
        ));
        let forged = SigningKey {
            kid: key.kid,
            ..signing_key("forged")
        };
        refused.push(("signature", token(&forged, &header(key.kid), &claims())));
        for (case, token) in refused {
            assert!(verifier.verify(&token).await.is_err(), "{case}");
        }
    }

    #[tokio::test(start_paused = true)]
    async fn an_unknown_key_id_fetches_the_key_set_again() {
        let (current, next) = (signing_key("current"), signing_key("next"));
        let (issuer, verifier) = issuer(Some(vec![current.jwk.clone()]));
        verifier
            .verify(&token(&current, &header(current.kid), &claims()))
            .await
            .unwrap();
        let next_token = token(&next, &header(next.kid), &claims());
        issuer.keys.lock().unwrap().as_mut().unwrap().push(next.jwk);
        tokio::time::advance(FETCH_INTERVAL).await;
        let admitted = verifier.verify(&next_token).await.unwrap();
        assert_eq!(issuer.fetches.load(Ordering::SeqCst), 2);
        tokio::time::advance(MAX_KEY_LIFETIME).await;
        assert!(!admitted.is_current());
        *issuer.keys.lock().unwrap() = None;
        assert!(
            verifier
                .verify(&next_token)
                .await
                .unwrap_err()
                .key_fetch_failed()
        );
    }

    #[tokio::test(start_paused = true)]
    async fn refresh_starts_halfway_through_the_lifetime_and_keeps_serving_valid_keys() {
        let key = signing_key("current");
        let lifetime = Duration::from_secs(20);
        let delay = Duration::from_secs(4);
        let (issuer, verifier) = timed_issuer(Some(vec![key.jwk]), lifetime, delay);
        let started = Instant::now();
        verifier.keys_for(key.kid).await.unwrap();
        let halfway = started + lifetime / 2;
        tokio::time::sleep_until(halfway - FETCH_INTERVAL).await;
        assert_eq!(issuer.fetches.load(Ordering::SeqCst), 1);
        tokio::time::sleep_until(halfway + FETCH_INTERVAL).await;
        assert_eq!(issuer.fetches.load(Ordering::SeqCst), 2);
        let cached = verifier.keys_for(key.kid).await.unwrap();
        assert_eq!(cached.fresh_until, started + lifetime);
        let refreshed = verifier.keys_for("unknown").await.unwrap();
        let refresh_start = refreshed.fresh_until - lifetime;
        assert!((halfway..halfway + FETCH_INTERVAL).contains(&refresh_start));
        assert_eq!(issuer.fetches.load(Ordering::SeqCst), 2);
        drop(verifier);
        tokio::time::sleep(lifetime).await;
        assert_eq!(issuer.fetches.load(Ordering::SeqCst), 2);
    }

    #[tokio::test(start_paused = true)]
    async fn waiters_share_a_failed_fetch_even_if_the_first_request_leaves() {
        let (issuer, verifier) = timed_issuer(None, MAX_KEY_LIFETIME, FETCH_TIMEOUT);
        let started = Instant::now();
        let first = verifier.keys_for("current");
        assert!(tokio::time::timeout(FETCH_INTERVAL, first).await.is_err());
        let (one, two) = tokio::join!(verifier.keys_for("current"), verifier.keys_for("other"));
        assert!(one.is_err_and(|error| error.key_fetch_failed()));
        assert!(two.is_err_and(|error| error.key_fetch_failed()));
        assert!((FETCH_TIMEOUT..FETCH_TIMEOUT + FETCH_INTERVAL).contains(&started.elapsed()));
        assert_eq!(issuer.fetches.load(Ordering::SeqCst), 1);
        *issuer.keys.lock().unwrap() = Some(vec![signing_key("current").jwk]);
        verifier.keys_for("current").await.unwrap();
        assert_eq!(issuer.fetches.load(Ordering::SeqCst), 2);
    }

    #[tokio::test(start_paused = true)]
    async fn failed_refreshes_retry_without_extending_key_freshness() {
        let key = signing_key("current");
        let lifetime = Duration::from_secs(10);
        let (issuer, verifier) = timed_issuer(Some(vec![key.jwk]), lifetime, Duration::ZERO);
        verifier.keys_for(key.kid).await.unwrap();
        *issuer.keys.lock().unwrap() = None;
        tokio::time::sleep(lifetime / 2 + FETCH_INTERVAL * 2).await;
        assert!(issuer.fetches.load(Ordering::SeqCst) >= 3);
        verifier.keys_for(key.kid).await.unwrap();
        tokio::time::advance(lifetime / 2).await;
        assert!(
            verifier
                .keys_for(key.kid)
                .await
                .is_err_and(|error| error.key_fetch_failed())
        );
    }

    #[test]
    fn the_key_set_lifetime_follows_max_age_up_to_300_seconds() {
        let lifetime = |value: Option<&str>| {
            let mut headers = header::HeaderMap::new();
            if let Some(value) = value {
                headers.insert(header::CACHE_CONTROL, value.parse().unwrap());
            }
            jwks_lifetime(&headers).as_secs()
        };
        assert_eq!(lifetime(Some("public, max-age=60")), 60);
        for value in [
            None,
            Some("max-age=600"),
            Some("max-age=-1"),
            Some("no-cache"),
        ] {
            assert_eq!(lifetime(value), 300, "{value:?}");
        }
    }
}
