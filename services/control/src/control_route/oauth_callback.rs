//! Public control callback pages. Control checks the authority of the stored principal.

use crate::body::{HttpBody, oauth_callback_page as page};

use super::oauth_authorization::Authorization;

/// Answer only the exact callback path and GET method, without a session.
pub async fn response(
    oauth: &Authorization,
    logins: &crate::project_login::ProjectLogins,
    request: hyper::Request<HttpBody>,
) -> hyper::Response<HttpBody> {
    if request.uri().path() != "/oauth/callback" {
        return page(404, "OAuth callback not found");
    }
    if request.method() != hyper::Method::GET {
        return page(405, "OAuth callback requires GET");
    }
    let query = request.uri().query().unwrap_or_default();
    let Some(callback) = oauth.state_key.verify(query) else {
        return page(400, "Invalid OAuth callback");
    };
    let Ok(login) = logins.options(&callback.project, &callback.env).await else {
        return page(503, "callback database unavailable");
    };
    let local;
    let envelope = if let Some(envelope) = oauth.shared_envelope() {
        envelope.as_ref()
    } else {
        let Ok(namespace) = logins.namespace(&callback.env).await else {
            return page(503, "callback database unavailable");
        };
        let Ok(key) = logins.oauth_key(&namespace).await else {
            return page(503, "callback key unavailable");
        };
        local = key;
        &local
    };
    let Ok(database) = wamn_postgres::connect(login.clone()).await else {
        return page(503, "callback database unavailable");
    };
    let result = oauth
        .callback(logins.system(), &login, database, envelope, callback)
        .await;
    match result {
        Ok(()) => page(200, "Authorization succeeded. You can close this page."),
        Err(error) => page(400, &error.reason),
    }
}

#[tokio::test]
async fn invalid_oauth_callbacks_do_no_external_work() -> anyhow::Result<()> {
    use http_body_util::BodyExt as _;
    use std::net::TcpListener;
    use wamn_kubernetes_client::client::KubernetesApi;
    use zeroize::Zeroizing;

    let database = TcpListener::bind("127.0.0.1:0")?;
    let api = TcpListener::bind("127.0.0.1:0")?;
    database.set_nonblocking(true)?;
    api.set_nonblocking(true)?;
    let pool = sqlx::postgres::PgPoolOptions::new()
        .connect_lazy(&format!("postgres://{}/control", database.local_addr()?))?;
    let kubernetes = KubernetesApi::from_config(kube::Config::new(
        format!("http://{}", api.local_addr()?).parse()?,
    ))?;
    let logins = crate::project_login::ProjectLogins::new(kubernetes, pool, "acme".parse()?);
    let oauth = Authorization::new(
        "https://control.example.invalid",
        None,
        Zeroizing::new([1; 32]),
    )?;
    let other = super::oauth_state::StateKey::new(Zeroizing::new([2; 32]));
    let project = "billing".parse()?;
    let env = "dev".parse()?;
    let (payload, signed) = oauth.state_key.issue(&project, &env);
    let (invented, _) = oauth.state_key.issue(&project, &env);
    let (_, foreign) = other.issue(&project, &env);
    let request = |query: &str| {
        hyper::Request::get(format!("/oauth/callback?{query}"))
            .body(crate::body::full(bytes::Bytes::new()))
            .unwrap()
    };
    let expected = page(400, "Invalid OAuth callback")
        .into_body()
        .collect()
        .await?
        .to_bytes();
    for query in [
        "code=test".to_owned(),
        "state=billing/dev/invented&error=private".to_owned(),
        format!("state={payload}.!"),
        format!("state={}", signed.replace(&payload, &invented)),
        format!("state={signed}&state={signed}"),
        format!("state={signed}&code=a&code=b"),
        format!("state={signed}&error=a&error=b"),
        format!("state={}", signed.replace("billing/", "orders/")),
        format!("state={}", signed.replace("/dev/", "/prod/")),
        format!("state={foreign}"),
    ] {
        let reply = response(&oauth, &logins, request(&query)).await;
        assert_eq!(reply.status(), 400);
        assert_eq!(reply.into_body().collect().await?.to_bytes(), expected);
    }
    for listener in [&database, &api] {
        assert_eq!(
            listener.accept().unwrap_err().kind(),
            std::io::ErrorKind::WouldBlock
        );
    }

    let database = tokio::net::TcpListener::from_std(database)?;
    tokio::select! {
        result = database.accept() => { result?; }
        _ = response(&oauth, &logins, request(&format!("state={signed}&code=test"))) => panic!("valid state did not reach the database"),
    }
    Ok(())
}
