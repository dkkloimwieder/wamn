use super::*;
use crate::bound_http::tests::{capture, fields};
use anyhow::{Context as _, ensure};
use async_nats::{Client, HeaderMap};
use futures_util::{FutureExt as _, StreamExt as _};
use tokio::time::{Duration, Instant, timeout};
use wamn_routes::edge_call as wire;
use wamn_test_infrastructure::containers;

fn caller(app: AppConfig, authorization: Authorization) -> anyhow::Result<ConnectionHttp> {
    Ok(bound_app(authorization, app, Arc::new(NoContent))?.0)
}

fn request(name: &str) -> Request {
    Request {
        requirement: name.into(),
        method: "POST".into(),
        path_and_query: "/print?id=1".into(),
        headers: vec![crate::bound_http::Header {
            name: "x-guest".into(),
            value: b"ignored".to_vec(),
        }],
        body: Some(b"private-input".to_vec()),
        idempotency_key: None,
    }
}

#[tokio::test]
async fn an_unflagged_sibling_cannot_use_devices() -> anyhow::Result<()> {
    let mut app = probe_app(vec![], "probe".parse()?)?;
    let mut sibling = app.components[0].clone();
    sibling.name = "other".into();
    sibling.operations.clear();
    sibling.edge_connections = true;
    app.components.push(sibling);
    let pools = Arc::new(WamnPostgres::with_provider(Arc::new(
        StaticCredentialProvider::default(),
    )));
    let http = caller(app, Authorization::new(pools))?;
    assert!(matches!(
        http.send("scope", request("printer")).await,
        Err(ConnectionError::Unbound)
    ));
    Ok(())
}

async fn clients(subject: &str) -> anyhow::Result<(containers::Nats, Client, Client)> {
    // Let the server carry an oversized reply so the host must enforce its limit.
    let rendered = containers::render_platform_with(
        json!({"nats":{"config":{
            "cluster":{"enabled":false}, "resolver":{"enabled":false},
            "merge":{"max_payload":2 * wire::MAX_MESSAGE_BYTES}
        }}}),
        &[],
    )?;
    let host = nkeys::KeyPair::new_user();
    let device = nkeys::KeyPair::new_user();
    let config = format!(
        r#"authorization {{
        users: [
            {{ nkey: "{}", permissions: {{ publish: "edge.acme.dev.>", subscribe: "_INBOX.>" }} }},
            {{ nkey: "{}", permissions: {{ subscribe: "{subject}", publish: {{deny: [">"]}}, allow_responses: true }} }}
        ]
    }}"#,
        host.public_key(),
        device.public_key()
    );
    let server = containers::start_nats(&rendered, &config).await?;
    let host = server
        .connect_options()
        .nkey(host.seed()?)
        .connect(server.url())
        .await?;
    let device = server
        .connect_options()
        .nkey(device.seed()?)
        .connect(server.url())
        .await?;
    Ok((server, host, device))
}

async fn permission(project: &mut sqlx::PgConnection, id: Uuid, allow: bool) -> anyhow::Result<()> {
    let mut tx = wamn_postgres::provisioning_transaction::provisioning_transaction(project).await?;
    sqlx::query(if allow {
        "INSERT INTO platform.connection_app(connection, app) VALUES ($1,'probe')"
    } else {
        "DELETE FROM platform.connection_app WHERE connection=$1 AND app='probe'"
    })
    .bind(id)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(())
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn device_permission_and_delivery() -> anyhow::Result<()> {
    use wamn_test_infrastructure::database;
    let (database, other_database) = tokio::try_join!(database::project(), database::project())?;
    {
        let mut other = other_database.admin().await?;
        let mut tx =
            wamn_postgres::provisioning_transaction::provisioning_transaction(&mut other).await?;
        let id = fixture_connection(&mut tx, "7-printer", "edge", json!({})).await?;
        tx.commit().await?;
        permission(&mut other, id, true).await?;
    }
    let mut project = database.admin().await?;
    let mut tx =
        wamn_postgres::provisioning_transaction::provisioning_transaction(&mut project).await?;
    let id = fixture_connection(&mut tx, "7-printer", "edge", json!({})).await?;
    let web = fixture_connection(&mut tx, "web", "http", json!({})).await?;
    fixture_connection(&mut tx, "other", "http", json!({})).await?;
    sqlx::query("UPDATE platform.connection SET log_level='info' WHERE id=$1")
        .bind(web)
        .execute(&mut *tx)
        .await?;
    let service: Uuid = sqlx::query_scalar(
        "UPDATE platform.connection SET log_level='info', log_payload=true WHERE id=$1 RETURNING service_principal_id",
    ).bind(id).fetch_one(&mut *tx).await?;
    tx.commit().await?;
    let mut app = probe_app(
        vec![binding("web", "wamn:connection/http", "http", web)?],
        "probe".parse()?,
    )?;
    app.components[0].edge_connections = true;
    let subject =
        wamn_registry::name::edge_device_subject(&app.org, &app.project, &app.env, "7-printer");
    let (_server, host, device) = clients(&subject).await?;
    let mut http =
        caller(app.clone(), Authorization::new(project_pools(&database)?))?.with_edge(host.clone());
    app.project = "another".parse()?;
    let other_pools = project_pools_for(&other_database, app.project.clone())?;
    let other = caller(app, Authorization::new(other_pools))?.with_edge(host);
    let (_guard, lines) = capture();
    let logged = |expected: &str| -> anyhow::Result<()> {
        let line = lines
            .try_recv()
            .with_context(|| format!("missing event for {expected}"))?;
        ensure!(lines.try_recv().is_err(), "extra event for {expected}");
        ensure!(
            !line.to_string().contains("private-"),
            "body logged for {expected}"
        );
        let data = fields(&line);
        ensure!(
            expected != "app_not_allowed" || data["target"] == "7-printer/print?id=redacted",
            "incorrect target for {expected}"
        );
        ensure!(
            data.get("reason").unwrap_or(&data["outcome"]) == expected,
            "expected {expected}"
        );
        Ok(())
    };
    http.scopes
        .update::<crate::scope_registry::Authority, _>("scope", |record| record.depth = 3);
    let call = || request("7-printer");
    let mut calls = device.subscribe(subject).await?;
    device.flush().await?;
    ensure!(matches!(
        http.send("scope", call()).await,
        Err(ConnectionError::AuthorityDenied)
    ));
    logged("app_not_allowed")?;
    permission(&mut project, id, true).await?;
    let mut exchange =
        async |user: Uuid,
               body: bytes::Bytes|
               -> anyhow::Result<Result<crate::bound_http::Response, ConnectionError>> {
            let respond = async {
                let msg = calls.next().await.context("device subscription ended")?;
                let headers = msg.headers.context("missing request headers")?;
                ensure!(
                    headers
                        .get(wire::USER)
                        .is_some_and(|v| v.as_str() == user.to_string())
                );
                ensure!(
                    headers
                        .get(wire::METHOD)
                        .is_some_and(|v| v.as_str() == "POST")
                );
                ensure!(
                    headers
                        .get(wire::PATH)
                        .is_some_and(|v| v.as_str() == "/print?id=1")
                );
                ensure!(
                    headers
                        .get(wire::REMAINING_MS)
                        .context("missing deadline")?
                        .as_str()
                        .parse::<u64>()?
                        > 0
                );
                ensure!(
                    headers
                        .get(wamn_event::DEPTH_HEADER)
                        .is_some_and(|v| v.as_str() == "3")
                );
                ensure!(headers.get("x-guest").is_none());
                assert!(msg.payload == "private-input");
                let mut answer = HeaderMap::new();
                answer.insert(wire::STATUS, "403");
                answer.insert(wire::CONTENT_TYPE, "text/plain");
                device
                    .publish_with_headers(msg.reply.context("missing reply subject")?, answer, body)
                    .await?;
                Ok::<_, anyhow::Error>(())
            };
            let (result, sent) = tokio::join!(
                http.send("scope", call()),
                timeout(Duration::from_secs(30), respond)
            );
            sent??;
            Ok(result)
        };
    let response = exchange(service, "private-answer".into()).await??;
    assert!(response.status == 403 && response.body == b"private-answer");
    logged("responded")?;
    permission(&mut project, id, false).await?;
    ensure!(matches!(
        http.send("scope", call()).await,
        Err(ConnectionError::AuthorityDenied)
    ));
    logged("app_not_allowed")?;
    // Only the second project has permission, and its subject has no listener.
    let start = Instant::now();
    ensure!(matches!(
        other.send("scope", call()).await,
        Err(ConnectionError::Transport(_))
    ));
    ensure!(start.elapsed() < Duration::from_secs(15));
    logged("no_responders")?;
    permission(&mut project, id, true).await?;
    let user = Uuid::new_v4();
    http.scopes
        .update::<Scope, _>("scope", |s| s.principal = Some(user.into()));
    ensure!(matches!(
        exchange(user, vec![0; wire::MAX_MESSAGE_BYTES].into()).await?,
        Err(ConnectionError::Transport(_))
    ));
    logged("answer_too_large")?;
    let mut large = call();
    large.body = Some(vec![0; wire::MAX_MESSAGE_BYTES]);
    ensure!(matches!(
        http.send("scope", large).await,
        Err(ConnectionError::Transport(_))
    ));
    logged("request_too_large")?;
    for (name, reason) in [
        ("absent", "unknown_connection"),
        ("other", "wrong_type"),
        ("a.b", "invalid_device_name"),
    ] {
        ensure!(matches!(
            http.send("scope", request(name)).await,
            Err(ConnectionError::Unbound)
        ));
        logged(reason)?;
    }
    ensure!(http.send("scope", request("web")).await?.status == 204);
    ensure!(
        fields(&lines.try_recv()?)["outcome"] == "responded",
        "expected web to respond"
    );
    let mut tx =
        wamn_postgres::provisioning_transaction::provisioning_transaction(&mut project).await?;
    sqlx::query("UPDATE platform.connection SET active=false WHERE id=$1")
        .bind(id)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    ensure!(matches!(
        http.send("scope", call()).await,
        Err(ConnectionError::Unbound)
    ));
    logged("inactive")?;
    device.flush().await?;
    ensure!(calls.next().now_or_never().is_none());
    let mut tx =
        wamn_postgres::provisioning_transaction::provisioning_transaction(&mut project).await?;
    sqlx::query("UPDATE platform.connection SET active=true WHERE id=$1")
        .bind(id)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    let connected = http.edge.take();
    ensure!(matches!(
        http.send("scope", call()).await,
        Err(ConnectionError::Transport(_))
    ));
    logged("not_connected")?;
    http.edge = connected;
    let silent = async {
        let _call = timeout(Duration::from_secs(30), calls.next())
            .await?
            .context("missing call")?;
        tokio::time::pause();
        tokio::time::advance(wamn_app::MAX_HOST_CALL_DURATION).await;
        Ok::<_, anyhow::Error>(())
    };
    let (result, received) = tokio::join!(http.send("scope", call()), silent);
    received?;
    tokio::time::resume();
    ensure!(matches!(result, Err(ConnectionError::Timeout)));
    logged("timeout")?;
    device.flush().await?;
    ensure!(calls.next().now_or_never().is_none());
    Ok(())
}
