use std::{
    collections::{HashMap, HashSet},
    fmt,
    io::{self, Write},
    sync::{Arc, Mutex},
    time::Duration,
};

use base64::{
    Engine as _,
    prelude::{BASE64_STANDARD, BASE64_URL_SAFE_NO_PAD},
};
use futures_util::{StreamExt, stream::FuturesUnordered};
use http_body_util::{BodyExt, Full};
use hyper::{
    Method, Request, Response, StatusCode,
    body::{Bytes, Incoming},
    header::{
        AUTHORIZATION, CACHE_CONTROL, CONTENT_LOCATION, CONTENT_TYPE, HeaderValue, LOCATION,
        REFERRER_POLICY,
    },
    server::conn::http1,
    service::service_fn,
};
use hyper_util::rt::TokioIo;
use jsonwebtoken::{Algorithm, DecodingKey, Validation, decode};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::{net::TcpListener, time::Instant};
use url::{Url, form_urlencoded};
use uuid::Uuid;

const LIFETIME: Duration = Duration::from_secs(70);

pub struct Client {
    pub id: String,
    pub secret: String,
}

impl fmt::Debug for Client {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Client").finish_non_exhaustive()
    }
}

impl Client {
    fn matches(&self, authorization: &str) -> bool {
        let Some(encoded) = authorization.strip_prefix("Basic ") else {
            return false;
        };
        let Ok(bytes) = BASE64_STANDARD.decode(encoded) else {
            return false;
        };
        let Some((id, secret)) = str::from_utf8(&bytes).ok().and_then(|s| s.split_once(':')) else {
            return false;
        };
        matches_field(id, &self.id) && matches_field(secret, &self.secret)
    }
}

fn matches_field(encoded: &str, expected: &str) -> bool {
    form_urlencoded::parse(encoded.as_bytes()).eq([(expected.into(), "".into())])
}

#[derive(Deserialize)]
struct Grant {
    grant_type: String,
    assertion: Option<String>,
    client_id: Option<String>,
    client_secret: Option<String>,
    code: Option<String>,
    code_verifier: Option<String>,
    redirect_uri: Option<String>,
}

pub struct Consent {
    pub client: Client,
    pub redirect_uri: String,
}

impl fmt::Debug for Consent {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Consent").finish_non_exhaustive()
    }
}

#[derive(Deserialize)]
struct Authorization {
    response_type: String,
    client_id: String,
    redirect_uri: String,
    state: String,
    code_challenge: String,
    code_challenge_method: String,
}

#[derive(Deserialize)]
struct Decision {
    decision: String,
}

struct Provider {
    consent: Consent,
    pending: Mutex<HashMap<String, (String, String)>>,
    codes: Mutex<HashMap<String, String>>,
}

impl Provider {
    fn page(&self, query: &str) -> Response<Full<Bytes>> {
        let Ok(request) = serde_urlencoded::from_str::<Authorization>(query) else {
            return empty(StatusCode::BAD_REQUEST);
        };
        if request.response_type != "code"
            || request.client_id != self.consent.client.id
            || request.redirect_uri != self.consent.redirect_uri
            || request.state.is_empty()
            || request.code_challenge.is_empty()
            || request.code_challenge_method != "S256"
        {
            return empty(StatusCode::BAD_REQUEST);
        }
        let query = format!("request={}", Uuid::new_v4().simple());
        let action = format!("/oauth/authorize?{query}");
        self.pending
            .lock()
            .unwrap()
            .insert(query, (request.state, request.code_challenge));
        let page = format!(
            r#"<!doctype html><title>Test provider</title>
<form method="post" action="{action}">
<p>Allow access?</p>
<button name="decision" value="allow">Allow</button>
<button name="decision" value="deny">Deny</button>
</form>"#
        );
        Response::builder()
            .header(CONTENT_TYPE, "text/html; charset=utf-8")
            .header(CONTENT_LOCATION, action)
            .header(REFERRER_POLICY, "no-referrer")
            .header(CACHE_CONTROL, "no-store")
            .body(Full::new(Bytes::from(page)))
            .unwrap()
    }

    async fn decide(&self, query: &str, body: Incoming) -> Response<Full<Bytes>> {
        let decision = body
            .collect()
            .await
            .ok()
            .and_then(|body| serde_urlencoded::from_bytes::<Decision>(&body.to_bytes()).ok());
        let Ok(mut redirect) = Url::parse(&self.consent.redirect_uri) else {
            return empty(StatusCode::BAD_REQUEST);
        };
        let Some((state, challenge)) = self.pending.lock().unwrap().remove(query) else {
            return empty(StatusCode::BAD_REQUEST);
        };
        match decision.as_ref().map(|form| form.decision.as_str()) {
            Some("allow") => {
                let code = Uuid::new_v4().simple().to_string();
                redirect.query_pairs_mut().append_pair("code", &code);
                self.codes.lock().unwrap().insert(code, challenge);
            }
            Some("deny") => {
                redirect
                    .query_pairs_mut()
                    .append_pair("error", "access_denied");
            }
            _ => return empty(StatusCode::BAD_REQUEST),
        }
        redirect.query_pairs_mut().append_pair("state", &state);
        Response::builder()
            .status(StatusCode::SEE_OTHER)
            .header(LOCATION, redirect.as_str())
            .body(Full::default())
            .unwrap()
    }

    fn authenticates(&self, grant: &Grant) -> bool {
        grant.client_id.as_ref() == Some(&self.consent.client.id)
            && grant.client_secret.as_ref() == Some(&self.consent.client.secret)
    }

    fn redeem(&self, grant: &Grant) -> bool {
        let Some(challenge) = grant
            .code
            .as_ref()
            .and_then(|code| self.codes.lock().unwrap().remove(code))
        else {
            return false;
        };
        grant.redirect_uri.as_ref() == Some(&self.consent.redirect_uri)
            && grant.code_verifier.as_ref().is_some_and(|verifier| {
                !verifier.is_empty()
                    && BASE64_URL_SAFE_NO_PAD.encode(wamn_digest::sha256(verifier.as_bytes()))
                        == challenge
            })
    }
}

#[derive(Deserialize)]
struct Claims {
    scope: String,
}

pub struct JwtBearer {
    key: DecodingKey,
    validation: Validation,
    scope: String,
}

impl fmt::Debug for JwtBearer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("JwtBearer").finish_non_exhaustive()
    }
}

impl JwtBearer {
    pub fn rs256(
        public_key: &str,
        issuer: &str,
        audience: &str,
        scope: &str,
    ) -> anyhow::Result<Self> {
        let mut validation = Validation::new(Algorithm::RS256);
        validation.set_required_spec_claims(&["iss", "aud", "exp"]);
        validation.set_issuer(&[issuer]);
        validation.set_audience(&[audience]);
        validation.leeway = 0;
        Ok(Self {
            key: DecodingKey::from_rsa_pem(public_key.as_bytes())?,
            validation,
            scope: scope.into(),
        })
    }

    fn accepts(&self, assertion: &str) -> bool {
        decode::<Claims>(assertion, &self.key, &self.validation)
            .is_ok_and(|data| data.claims.scope == self.scope)
    }
}

#[derive(Default)]
struct State {
    requests: usize,
    part_keys: Vec<HeaderValue>,
    assertions: HashSet<String>,
    issued: HashMap<String, Instant>,
}

#[derive(Clone, Default)]
pub struct Tokens(Arc<Mutex<State>>);

impl fmt::Debug for Tokens {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Tokens").finish_non_exhaustive()
    }
}

impl Tokens {
    pub fn take_part_keys(&self) -> Vec<HeaderValue> {
        std::mem::take(&mut self.0.lock().unwrap().part_keys)
    }

    pub fn requests(&self) -> usize {
        self.0.lock().unwrap().requests
    }

    pub fn assertions(&self) -> HashSet<String> {
        self.0.lock().unwrap().assertions.clone()
    }

    /// Includes expired tokens so callers can check the entire event history.
    pub fn issued(&self) -> HashSet<String> {
        self.0.lock().unwrap().issued.keys().cloned().collect()
    }

    fn accepts(&self, authorization: &str) -> bool {
        authorization.strip_prefix("Bearer ").is_some_and(|token| {
            self.0
                .lock()
                .unwrap()
                .issued
                .get(token)
                .is_some_and(|time| time.elapsed() < LIFETIME)
        })
    }

    async fn exchange(
        &self,
        client: Option<&Client>,
        jwt: Option<&JwtBearer>,
        provider: Option<&Provider>,
        authorization: &str,
        body: Incoming,
    ) -> Response<Full<Bytes>> {
        self.0.lock().unwrap().requests += 1;
        let grant = body
            .collect()
            .await
            .ok()
            .and_then(|body| serde_urlencoded::from_bytes::<Grant>(&body.to_bytes()).ok());
        let accepted = match (grant, provider) {
            (Some(grant), _)
                if grant.grant_type == "urn:ietf:params:oauth:grant-type:jwt-bearer" =>
            {
                grant.assertion.is_some_and(|assertion| {
                    let valid = jwt.is_some_and(|jwt| jwt.accepts(&assertion));
                    self.0.lock().unwrap().assertions.insert(assertion);
                    valid
                })
            }
            (Some(grant), Some(provider))
                if grant.grant_type == "authorization_code" && provider.authenticates(&grant) =>
            {
                provider.redeem(&grant)
            }
            (Some(grant), _)
                if grant.grant_type == "client_credentials"
                    && client.is_some_and(|client| client.matches(authorization)) =>
            {
                true
            }
            _ => {
                return json_response(
                    StatusCode::UNAUTHORIZED,
                    &json!({"error": "invalid_client"}),
                );
            }
        };
        if !accepted {
            return json_response(StatusCode::BAD_REQUEST, &json!({"error":"invalid_grant"}));
        }
        let token = Uuid::new_v4().simple().to_string();
        let response = json_response(
            StatusCode::OK,
            &json!({
                "access_token": token, "token_type": "bearer", "expires_in": LIFETIME.as_secs()
            }),
        );
        self.0.lock().unwrap().issued.insert(token, Instant::now());
        response
    }
}

/// Serve fixed HTTP/1.1 answers until the caller drops the future.
pub async fn serve<W>(
    listener: TcpListener,
    token: String,
    client: Option<Client>,
    jwt: Option<JwtBearer>,
    consent: Option<Consent>,
    tokens: Tokens,
    log: W,
) -> io::Result<()>
where
    W: Write + Send + 'static,
{
    let authorization = format!("Bearer {token}");
    let provider = consent.map(|consent| Provider {
        consent,
        pending: Mutex::default(),
        codes: Mutex::default(),
    });
    let log = Mutex::new(log);
    let mut routes = matchit::Router::new();
    routes
        .insert("/part/{number}", ())
        .expect("valid part route");
    let service = service_fn(|request: Request<Incoming>| async {
        let (parts, body) = request.into_parts();
        let path = parts.uri.path();
        let number = routes
            .at(path)
            .ok()
            .and_then(|route| route.params.get("number"));
        let auth = parts
            .headers
            .get(AUTHORIZATION)
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default();
        let response = if parts.method == Method::POST && path == "/oauth/token" {
            tokens
                .exchange(client.as_ref(), jwt.as_ref(), provider.as_ref(), auth, body)
                .await
        } else if path == "/oauth/authorize"
            && let Some(provider) = &provider
            && matches!(parts.method, Method::GET | Method::POST)
        {
            let query = parts.uri.query().unwrap_or_default();
            if parts.method == Method::GET {
                provider.page(query)
            } else {
                provider.decide(query, body).await
            }
        } else if auth == authorization || (number.is_some() && tokens.accepts(auth)) {
            let response = answer(&parts, number, body).await;
            if response.status() == StatusCode::OK {
                let keys = parts.headers.get_all("idempotency-key");
                tokens
                    .0
                    .lock()
                    .unwrap()
                    .part_keys
                    .extend(keys.iter().cloned());
            }
            response
        } else {
            empty(StatusCode::UNAUTHORIZED)
        };
        writeln!(
            log.lock().unwrap(),
            "{} {path} {}",
            parts.method,
            response.status().as_u16()
        )?;
        if response.status() == StatusCode::OK
            && matches!(parts.method, Method::GET | Method::POST)
            && number == Some("slow")
        {
            // Stay five seconds beyond the bound HTTP deadline in crates/http/src/transport.rs.
            tokio::time::sleep(wamn_app::MAX_HOST_CALL_DURATION + Duration::from_secs(5)).await;
        }
        Ok::<_, io::Error>(response)
    });
    let mut connections = FuturesUnordered::new();
    loop {
        tokio::select! {
            accepted = listener.accept() => {
                let (stream, _) = accepted?;
                connections.push(http1::Builder::new().serve_connection(TokioIo::new(stream), &service));
            }
            _ = connections.next(), if !connections.is_empty() => {}
        }
    }
}

async fn answer(
    parts: &hyper::http::request::Parts,
    number: Option<&str>,
    body: Incoming,
) -> Response<Full<Bytes>> {
    let value = match (&parts.method, number) {
        (&Method::GET, Some("missing")) => return empty(StatusCode::NOT_FOUND),
        (&Method::GET, Some("fail")) => return empty(StatusCode::INTERNAL_SERVER_ERROR),
        (&Method::GET, Some(n)) => json!({"number": n, "name": format!("Part {n}")}),
        (&Method::PUT | &Method::POST, Some(n)) => {
            let media = parts
                .headers
                .get(CONTENT_TYPE)
                .and_then(|v| v.to_str().ok())
                .and_then(|v| v.parse::<mime::Mime>().ok());
            if media.is_none_or(|m| m.essence_str() != "application/json")
                || !body
                    .collect()
                    .await
                    .is_ok_and(|bytes| serde_json::from_slice::<Value>(&bytes.to_bytes()).is_ok())
            {
                return empty(StatusCode::BAD_REQUEST);
            }
            json!({"number": n, "stored": false})
        }
        _ => return empty(StatusCode::NOT_FOUND),
    };
    json_response(StatusCode::OK, &value)
}

fn json_response(status: StatusCode, value: &Value) -> Response<Full<Bytes>> {
    Response::builder()
        .status(status)
        .header(CONTENT_TYPE, "application/json")
        .body(Full::new(Bytes::from(value.to_string())))
        .unwrap()
}

fn empty(status: StatusCode) -> Response<Full<Bytes>> {
    Response::builder()
        .status(status)
        .body(Full::default())
        .unwrap()
}
