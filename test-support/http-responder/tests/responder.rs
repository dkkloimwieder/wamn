use std::{
    io::{self, Write},
    sync::{Arc, Mutex},
    time::Duration,
};

use reqwest::{Client, header::CONTENT_TYPE};
use serde_json::{Value, json};
use tokio::{net::TcpListener, time::timeout};
use uuid::Uuid;

struct Log(Arc<Mutex<Vec<u8>>>);

impl Write for Log {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.0.lock().unwrap().write(buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[tokio::test]
async fn fixed_answers_and_access_log() -> anyhow::Result<()> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let base = format!("http://{}", listener.local_addr()?);
    let token = Uuid::new_v4().to_string();
    let log = Arc::new(Mutex::new(Vec::new()));
    let server = tokio::spawn(wamn_http_responder::serve(
        listener,
        token.clone(),
        None,
        None,
        None,
        wamn_http_responder::Tokens::default(),
        Log(Arc::clone(&log)),
    ));
    let client = Client::new();
    let part = format!("{base}/part/A42");
    for request in [
        client.get(&part),
        client
            .put(format!("{base}/other"))
            .bearer_auth(Uuid::new_v4()),
    ] {
        let response = request.send().await?;
        assert_eq!(response.status(), 401);
        assert!(response.bytes().await?.is_empty());
    }

    let get = |path: &str| client.get(format!("{base}{path}")).bearer_auth(&token);
    let put = || client.put(&part).bearer_auth(&token);
    for (request, expected) in [
        (
            get("/part/A42?ignored=yes"),
            json!({"number":"A42","name":"Part A42"}),
        ),
        (
            put()
                .header(CONTENT_TYPE, "application/json; charset=utf-8")
                .body("{}"),
            json!({"number":"A42","stored":false}),
        ),
    ] {
        let response = request.send().await?;
        assert_eq!(response.status(), 200);
        assert_eq!(response.headers()[CONTENT_TYPE], "application/json");
        assert_eq!(
            serde_json::from_slice::<Value>(&response.bytes().await?)?,
            expected
        );
    }
    for (request, status) in [
        (get("/part/missing"), 404),
        (get("/part/fail"), 500),
        (put().body("{}"), 400),
        (
            put().header(CONTENT_TYPE, "application/json").body("{"),
            400,
        ),
        (put().header(CONTENT_TYPE, "application/json"), 400),
        (get("/part/A42/extra"), 404),
        (client.post(&part).bearer_auth(&token), 400),
    ] {
        assert_eq!(request.send().await?.status(), status);
    }

    assert!(
        timeout(Duration::from_millis(250), get("/part/slow").send())
            .await
            .is_err()
    );
    server.abort();
    let bytes = log.lock().unwrap();
    let lines = std::str::from_utf8(&bytes)?;
    assert!(!lines.contains(&token));
    assert_eq!(
        lines,
        "GET /part/A42 401
PUT /other 401
GET /part/A42 200
PUT /part/A42 200
GET /part/missing 404
GET /part/fail 500
PUT /part/A42 400
PUT /part/A42 400
PUT /part/A42 400
GET /part/A42/extra 404
POST /part/A42 400
GET /part/slow 200
"
    );
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn client_credentials_and_expiry() -> anyhow::Result<()> {
    use tokio::time::advance;
    use url::form_urlencoded::byte_serialize;
    use wamn_http_responder::Tokens;

    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let base = format!("http://{}", listener.local_addr()?);
    let fixed = Uuid::new_v4();
    let credentials = wamn_http_responder::Client {
        id: format!("{} :+", Uuid::new_v4()),
        secret: format!("{} +:&=", Uuid::new_v4()),
    };
    let id: String = byte_serialize(credentials.id.as_bytes()).collect();
    let secret: String = byte_serialize(credentials.secret.as_bytes()).collect();
    let tokens = Tokens::default();
    let log = Arc::new(Mutex::new(Vec::new()));
    let server = tokio::spawn(wamn_http_responder::serve(
        listener,
        fixed.to_string(),
        Some(credentials),
        None,
        None,
        tokens.clone(),
        Log(Arc::clone(&log)),
    ));
    let http = Client::builder().pool_idle_timeout(None).build()?;
    let post = |grant: &str| {
        http.post(format!("{base}/oauth/token"))
            .header(CONTENT_TYPE, "application/x-www-form-urlencoded")
            .body(
                url::form_urlencoded::Serializer::new(String::new())
                    .extend_pairs([("grant_type", grant), ("scope", "read parts")])
                    .finish(),
            )
    };
    let request = || post("client_credentials");
    for (index, invalid) in [
        request().basic_auth(&id, Some(Uuid::new_v4())),
        request().basic_auth(Uuid::new_v4(), Some(&secret)),
        request(),
        post("refresh_token").basic_auth(&id, Some(&secret)),
    ]
    .into_iter()
    .enumerate()
    {
        let response = invalid.send().await?;
        assert_eq!(response.status(), 401);
        let value: Value = serde_json::from_slice(&response.bytes().await?)?;
        anyhow::ensure!(
            value == json!({"error": "invalid_client"}),
            "unexpected OAuth response"
        );
        assert_eq!(tokens.requests(), index + 1);
    }
    assert!(tokens.issued().is_empty());
    let before = tokens.requests();
    let response = request().basic_auth(&id, Some(&secret)).send().await?;
    assert_eq!(tokens.requests(), before + 1);
    assert_eq!(response.status(), 200);
    assert_eq!(response.headers()[CONTENT_TYPE], "application/json");
    let value: Value = serde_json::from_slice(&response.bytes().await?)?;
    let token = value["access_token"].as_str().unwrap();
    assert!(!token.is_empty());
    anyhow::ensure!(
        value == json!({"access_token": token, "token_type": "bearer", "expires_in": 70}),
        "unexpected OAuth response"
    );
    let get = |token: &str| http.get(format!("{base}/part/1")).bearer_auth(token).send();
    advance(Duration::from_secs(69)).await;
    assert_eq!(get(token).await?.status(), 200);
    advance(Duration::from_secs(1)).await;
    assert_eq!(get(token).await?.status(), 401);
    assert_eq!(get(&fixed.to_string()).await?.status(), 200);
    assert!(tokens.issued().contains(token));
    assert_eq!(tokens.requests(), before + 1);
    server.abort();
    let bytes = log.lock().unwrap();
    assert!(
        bytes.as_slice()
            == b"POST /oauth/token 401
POST /oauth/token 401
POST /oauth/token 401
POST /oauth/token 401
POST /oauth/token 200
GET /part/1 200
GET /part/1 401
GET /part/1 200
"
    );
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn jwt_bearer() -> anyhow::Result<()> {
    use jsonwebtoken::{Algorithm, EncodingKey, Header, encode, get_current_timestamp};
    use rcgen::{KeyPair, PKCS_RSA_SHA256};
    use wamn_http_responder::{JwtBearer, Tokens};

    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let base = format!("http://{}", listener.local_addr()?);
    let audience = format!("{base}/oauth/token");
    let pair = KeyPair::generate_for(&PKCS_RSA_SHA256)?;
    let jwt = JwtBearer::rs256(&pair.public_key_pem(), "issuer", &audience, "part")?;
    let tokens = Tokens::default();
    let server = tokio::spawn(wamn_http_responder::serve(
        listener,
        Uuid::new_v4().to_string(),
        None,
        Some(jwt),
        None,
        tokens.clone(),
        io::sink(),
    ));
    let http = Client::builder().pool_idle_timeout(None).build()?;
    let post = |assertion: Option<&str>| {
        let mut form = url::form_urlencoded::Serializer::new(String::new());
        form.append_pair("grant_type", "urn:ietf:params:oauth:grant-type:jwt-bearer");
        if let Some(assertion) = assertion {
            form.append_pair("assertion", assertion);
        }
        http.post(&audience)
            .header(CONTENT_TYPE, "application/x-www-form-urlencoded")
            .body(form.finish())
            .send()
    };
    let key = EncodingKey::from_rsa_pem(pair.serialize_pem().as_bytes())?;
    let other = KeyPair::generate_for(&PKCS_RSA_SHA256)?;
    let wrong = EncodingKey::from_rsa_pem(other.serialize_pem().as_bytes())?;
    let now = get_current_timestamp();
    let exp = now + 300;
    let sign = |key: &EncodingKey, iss: &str, aud: &str, exp: u64, scope: &str| {
        encode(
            &Header::new(Algorithm::RS256),
            &json!({"iss":iss,"aud":aud,"exp":exp,"scope":scope}),
            key,
        )
    };
    for assertion in [
        Some(sign(&wrong, "issuer", &audience, exp, "part")?),
        Some(sign(&key, "other", &audience, exp, "part")?),
        Some(sign(&key, "issuer", "other", exp, "part")?),
        Some(sign(&key, "issuer", &audience, now - 1, "part")?),
        Some(sign(&key, "issuer", &audience, exp, "other")?),
        None,
    ] {
        let before = tokens.requests();
        let response = post(assertion.as_deref()).await?;
        assert_eq!(response.status(), 400);
        let value: Value = serde_json::from_slice(&response.bytes().await?)?;
        anyhow::ensure!(
            value == json!({"error":"invalid_grant"}),
            "unexpected OAuth response"
        );
        assert_eq!(tokens.requests(), before + 1);
        if let Some(assertion) = assertion {
            assert!(tokens.assertions().contains(&assertion));
        }
    }
    let assertion = sign(&key, "issuer", &audience, exp, "part")?;
    let response = post(Some(&assertion)).await?;
    assert_eq!(response.status(), 200);
    assert!(tokens.assertions().contains(&assertion));
    let value: Value = serde_json::from_slice(&response.bytes().await?)?;
    let response = http
        .get(format!("{base}/part/1"))
        .bearer_auth(value["access_token"].as_str().unwrap())
        .send()
        .await?;
    assert_eq!(response.status(), 200);
    server.abort();
    Ok(())
}

#[tokio::test]
async fn authorization_code() -> anyhow::Result<()> {
    use reqwest::header::{CACHE_CONTROL, CONTENT_LOCATION, LOCATION, REFERRER_POLICY};
    use url::{Url, form_urlencoded};
    use wamn_http_responder::{Consent, Tokens};

    // RFC 7636 Appendix B.
    const VERIFIER: &str = "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk";
    const CHALLENGE: &str = "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM";
    const REDIRECT: &str = "https://client.example/callback?source=test";
    const OTHER: &str = "https://client.example/other";

    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let base = Url::parse(&format!("http://{}", listener.local_addr()?))?;
    let secret = Uuid::new_v4();
    let consent = Consent {
        client: wamn_http_responder::Client {
            id: "test client".into(),
            secret: secret.to_string(),
        },
        redirect_uri: REDIRECT.into(),
    };
    let tokens = Tokens::default();
    let log = Arc::new(Mutex::new(Vec::new()));
    let server = tokio::spawn(wamn_http_responder::serve(
        listener,
        Uuid::new_v4().to_string(),
        None,
        None,
        Some(consent),
        tokens.clone(),
        Log(Arc::clone(&log)),
    ));
    let http = Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()?;
    let state = format!("{} +&=<>", Uuid::new_v4());
    let authorize = |redirect: &str| {
        let mut url = base.join("/oauth/authorize").unwrap();
        url.query_pairs_mut().extend_pairs([
            ("response_type", "code"),
            ("client_id", "test client"),
            ("redirect_uri", redirect),
            ("state", state.as_str()),
            ("code_challenge", CHALLENGE),
            ("code_challenge_method", "S256"),
        ]);
        http.get(url).send()
    };
    let invalid = authorize(OTHER)
        .await
        .map_err(reqwest::Error::without_url)?;
    assert_eq!(invalid.status(), 400);
    assert!(!invalid.headers().contains_key(LOCATION));

    let decide = async |decision: &str| -> anyhow::Result<String> {
        let page = authorize(REDIRECT)
            .await
            .map_err(reqwest::Error::without_url)?;
        assert_eq!(page.status(), 200);
        assert_eq!(page.headers()[REFERRER_POLICY], "no-referrer");
        assert_eq!(page.headers()[CACHE_CONTROL], "no-store");
        let action = base.join(page.headers()[CONTENT_LOCATION].to_str()?)?;
        let html = page.text().await.map_err(reqwest::Error::without_url)?;
        assert!(!html.contains(&state));
        assert!(html.contains("<title>Test provider</title>"));
        assert!(html.contains("Allow access?"));
        let response = http
            .post(action)
            .header(CONTENT_TYPE, "application/x-www-form-urlencoded")
            .body(
                form_urlencoded::Serializer::new(String::new())
                    .append_pair("decision", decision)
                    .finish(),
            )
            .send()
            .await
            .map_err(reqwest::Error::without_url)?;
        assert!(matches!(response.status().as_u16(), 302 | 303));
        let redirect = Url::parse(response.headers()[LOCATION].to_str()?)?;
        assert!(
            redirect[..url::Position::AfterPath]
                == Url::parse(REDIRECT)?[..url::Position::AfterPath]
        );
        let has = |name: &str, expected: &str| {
            redirect
                .query_pairs()
                .any(|(key, value)| key == name && value == expected)
        };
        assert!(has("source", "test"));
        assert!(has("state", &state));
        let code = redirect.query_pairs().find(|(key, _)| key == "code");
        if decision == "deny" {
            assert!(has("error", "access_denied"));
            assert!(code.is_none());
            return Ok(String::new());
        }
        let (_, code) = code.unwrap();
        assert!(!code.is_empty());
        Ok(code.into_owned())
    };
    decide("deny").await?;

    let exchange = async |code: &str,
                          secret: Uuid,
                          verifier: &str,
                          redirect: &str,
                          status: u16|
           -> anyhow::Result<()> {
        let body = form_urlencoded::Serializer::new(String::new())
            .extend_pairs([
                ("grant_type", "authorization_code"),
                ("client_id", "test client"),
                ("client_secret", &secret.to_string()),
                ("code", code),
                ("code_verifier", verifier),
                ("redirect_uri", redirect),
            ])
            .finish();
        let response = http
            .post(base.join("/oauth/token")?)
            .header(CONTENT_TYPE, "application/x-www-form-urlencoded")
            .body(body)
            .send()
            .await?;
        assert_eq!(response.status(), status);
        let value: Value = serde_json::from_slice(&response.bytes().await?)?;
        match status {
            401 => assert!(value["error"] == "invalid_client"),
            400 => assert!(value["error"] == "invalid_grant"),
            200 => assert!(
                tokens
                    .issued()
                    .contains(value["access_token"].as_str().unwrap())
            ),
            _ => unreachable!(),
        }
        Ok(())
    };
    let code = decide("allow").await?;
    exchange(&code, Uuid::new_v4(), VERIFIER, REDIRECT, 401).await?;
    exchange(&code, secret, VERIFIER, REDIRECT, 200).await?;
    exchange(&code, secret, VERIFIER, REDIRECT, 400).await?;
    for (verifier, redirect) in [(CHALLENGE, REDIRECT), (VERIFIER, OTHER)] {
        let next = decide("allow").await?;
        assert!(next != code);
        exchange(&next, secret, verifier, redirect, 400).await?;
        exchange(&next, secret, VERIFIER, REDIRECT, 400).await?;
    }
    server.abort();
    let bytes = log.lock().unwrap();
    let lines = std::str::from_utf8(&bytes)?;
    assert!(!lines.contains('?'));
    assert!(!lines.contains(&secret.to_string()));
    assert!(!lines.contains(&code));
    Ok(())
}
