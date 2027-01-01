//! Record platform command events through the system database journal.

use sqlx::types::Uuid;
use wamn_identity_protocol::PlatformComponent;
use wamn_platform_install::platform_event::{Command, EventType, Outcome, record};
use wamn_platform_install::provision_org::{create_env_worker_login, create_org_control_login};
use wamn_platform_install::provision_system::install_system;
use wamn_registry::{EnvName, ProjectId, name::SYSTEM_DATABASE};
use wamn_test_infrastructure::{containers::start_postgres, database};

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn a_platform_command_keeps_two_immutable_events() -> anyhow::Result<()> {
    let postgres = start_postgres().await?;
    let url = database::bootstrap_system(&postgres).await?;
    let mut admin = wamn_postgres::connect(url.as_str()).await?;
    install_system(
        &mut admin,
        postgres.admin_url(),
        &"example.invalid".parse()?,
    )
    .await?;
    let org = "journal".parse()?;
    let control = create_org_control_login(&mut admin, &org).await?;
    let worker = create_env_worker_login(&mut admin, &org, &"dev".parse()?, false, None).await?;
    let control_url =
        postgres.database_url(SYSTEM_DATABASE, control.login.as_str(), &control.password)?;
    let worker_url =
        postgres.database_url(SYSTEM_DATABASE, worker.login.as_str(), &worker.password)?;
    let mut control = wamn_postgres::connect(control_url.as_str()).await?;
    let mut worker = wamn_postgres::connect(worker_url.as_str()).await?;
    let actor = wamn_test_infrastructure::identity::platform_principal_id(
        &mut admin,
        &PlatformComponent::Provisioning.principal_name(),
    )
    .await?;
    let command = Command {
        id: Uuid::from_u128(1),
        event_type: EventType::EnvApply,
        principal_id: actor,
        env: Some("dev".parse()?),
        project: Some("stock".parse()?),
        app: None,
        package_digest: None,
        helm_revision: None,
    };
    let job = ("worker-namespace", "op-fixture");
    record(&mut control, &org, &command, Outcome::Started, None).await?;
    record(&mut worker, &org, &command, Outcome::Started, Some(job)).await?;
    record(
        &mut worker,
        &org,
        &command,
        Outcome::Failed("The lifecycle operation Job failed."),
        Some(job),
    )
    .await?;
    let duplicate = record(&mut worker, &org, &command, Outcome::Succeeded, Some(job))
        .await
        .expect_err("a second command result must fail");
    assert_eq!(
        duplicate
            .downcast_ref::<sqlx::Error>()
            .and_then(sqlx::Error::as_database_error)
            .and_then(sqlx::error::DatabaseError::code)
            .as_deref(),
        Some("23505")
    );

    let mut observer = database::observer(&postgres, SYSTEM_DATABASE).await?;
    let events = sqlx::query_as::<
        _,
        (
            String,
            String,
            Uuid,
            String,
            Option<String>,
            Option<String>,
            Option<String>,
            Option<String>,
            Option<String>,
        ),
    >(
        "SELECT event_type, outcome, principal_id, org, env, project, job_namespace, job_name, failure_summary
         FROM provisioning.platform_event WHERE command_id = $1 ORDER BY id",
    )
    .bind(command.id)
    .fetch_all(&mut observer)
    .await?;
    let [start, end] = events.as_slice() else {
        panic!("expected the control start and one Job result, got {events:?}");
    };
    for row in [start, end] {
        assert_eq!(row.0, "env_apply");
        assert_eq!(row.2, Uuid::from(actor));
        assert_eq!(row.3, org.as_str());
        assert_eq!(row.4.as_deref(), command.env.as_ref().map(EnvName::as_str));
        assert_eq!(
            row.5.as_deref(),
            command.project.as_ref().map(ProjectId::as_str)
        );
    }
    assert_eq!(
        (
            &*start.1,
            start.6.as_deref(),
            start.7.as_deref(),
            start.8.as_deref()
        ),
        ("started", None, None, None)
    );
    assert_eq!(
        (
            &*end.1,
            end.6.as_deref(),
            end.7.as_deref(),
            end.8.as_deref()
        ),
        (
            "failed",
            Some(job.0),
            Some(job.1),
            Some("The lifecycle operation Job failed.")
        )
    );

    for statement in [
        "UPDATE provisioning.platform_event SET outcome = 'refused' WHERE command_id = $1",
        "DELETE FROM provisioning.platform_event WHERE command_id = $1",
    ] {
        let error = sqlx::query(statement)
            .bind(command.id)
            .execute(&mut admin)
            .await
            .expect_err("the journal refuses row changes even through its administrator");
        assert_eq!(
            error
                .as_database_error()
                .and_then(sqlx::error::DatabaseError::code)
                .as_deref(),
            Some("55000")
        );
    }
    Ok(())
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn org_provisioning_journals_success_and_early_failure() -> anyhow::Result<()> {
    use http_body_util::Full;
    use hyper::{Method, Response, body::Bytes, service::service_fn};
    use hyper_util::rt::TokioIo;
    use serde_json::json;
    use wamn_kubernetes_client::client::KubernetesApi;
    use wamn_platform_install::provision_org::provision_org;

    let postgres = start_postgres().await?;
    let url = wamn_test_infrastructure::identity::system(&postgres).await;
    let mut observer = database::observer(&postgres, SYSTEM_DATABASE).await?;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let server_uri = format!("http://{}", listener.local_addr()?);
    let mut server = tokio::task::JoinSet::<anyhow::Result<()>>::new();
    server.spawn(async move {
        loop {
            let (stream, _) = listener.accept().await?;
            let fixture = service_fn(|request: hyper::Request<hyper::body::Incoming>| async move {
                let (status, body) = if request.method() == Method::PATCH {
                    (200, json!({"apiVersion":"v1","kind":"Secret","metadata":{"name":"fixture"}}))
                } else {
                    (403, json!({"kind":"Status","status":"Failure","reason":"Forbidden","code":403}))
                };
                Response::builder()
                    .status(status)
                    .header("content-type", "application/json")
                    .body(Full::new(Bytes::from(body.to_string())))
            });
            hyper::server::conn::http1::Builder::new()
                .keep_alive(false)
                .serve_connection(TokioIo::new(stream), fixture)
                .await?;
        }
    });

    let actor: Uuid =
        sqlx::query_scalar("SELECT id FROM identity.principal WHERE display_name = $1")
            .bind(PlatformComponent::Provisioning.principal_name())
            .fetch_one(&mut observer)
            .await?;
    for (name, expected) in [("refused-org", "failed"), ("created-org", "succeeded")] {
        let org = name.parse()?;
        let setup = if expected == "succeeded" {
            let mut config = kube::Config::new(server_uri.parse()?);
            config.default_namespace = "platform".into();
            Ok(KubernetesApi::from_config(config)?)
        } else {
            Err(anyhow::anyhow!("Kubernetes client setup refused"))
        };
        let result = provision_org(url.as_str(), &org, setup).await;
        let registered: bool =
            sqlx::query_scalar("SELECT EXISTS (SELECT FROM registry.org WHERE id = $1)")
                .bind(name)
                .fetch_one(&mut observer)
                .await?;
        assert_eq!(
            registered,
            expected == "succeeded",
            "provisioning result: {result:?}"
        );
        assert_eq!(result.is_ok(), registered, "{result:?}");
        let events = sqlx::query_as::<_, (Uuid, Uuid, String)>(
            "SELECT command_id, principal_id, outcome
             FROM provisioning.platform_event WHERE event_type = 'org_create' AND org = $1 ORDER BY id",
        )
        .bind(name)
        .fetch_all(&mut observer)
        .await?;
        let [started, ended] = events.as_slice() else {
            panic!("expected two events for {name}, got {events:?}");
        };
        assert_eq!(started, &(ended.0, actor, "started".to_owned()));
        assert_eq!(ended, &(started.0, actor, expected.to_owned()));
    }
    Ok(())
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn org_provisioning_reuses_the_login_until_its_verifier_changes() -> anyhow::Result<()> {
    use anyhow::Context as _;
    use http_body_util::{BodyExt as _, Full};
    use hyper::{Method, Response, body::Bytes, service::service_fn};
    use hyper_util::rt::TokioIo;
    use serde_json::{Value, json};
    use wamn_kubernetes_client::client::{KubernetesApi, secret_entry};
    use wamn_platform_install::provision_org::provision_org;

    let postgres = start_postgres().await?;
    let url = wamn_test_infrastructure::identity::system(&postgres).await;
    let mut observer = database::observer(&postgres, SYSTEM_DATABASE).await?;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let config = kube::Config::new(format!("http://{}", listener.local_addr()?).parse()?);
    let api = KubernetesApi::from_config(config)?;
    let (send, mut publications) = tokio::sync::mpsc::unbounded_channel();
    let mut server = tokio::task::JoinSet::<anyhow::Result<()>>::new();
    server.spawn(async move {
        let metadata = std::sync::Mutex::new(json!({"name": "fixture"}));
        loop {
            let (stream, _) = listener.accept().await?;
            let fixture = service_fn(|request: hyper::Request<hyper::body::Incoming>| async {
                anyhow::ensure!(request.method() == Method::PATCH);
                let body = request.into_body().collect().await?.to_bytes();
                let mut patch: Value = serde_json::from_slice(&body)?;
                let mut stored = metadata.lock().unwrap();
                if let Some(annotations) = patch.pointer_mut("/metadata/annotations") {
                    stored["annotations"] = annotations.take();
                }
                if patch.get("data").is_some() {
                    send.send(patch)
                        .map_err(|_| anyhow::anyhow!("test ended"))?;
                }
                let response = json!({"apiVersion":"v1","kind":"Secret","metadata": &*stored});
                Ok::<_, anyhow::Error>(
                    Response::builder()
                        .header("content-type", "application/json")
                        .body(Full::new(Bytes::from(response.to_string())))?,
                )
            });
            hyper::server::conn::http1::Builder::new()
                .keep_alive(false)
                .serve_connection(TokioIo::new(stream), fixture)
                .await?;
        }
    });

    let org = "repeat-org".parse()?;
    provision_org(url.as_str(), &org, Ok(api.clone())).await?;
    let published_login = |patch| {
        serde_json::from_value(patch).map_err(|_| anyhow::anyhow!("invalid control Secret patch"))
    };
    let first = published_login(publications.try_recv()?)?;
    let login = std::str::from_utf8(secret_entry(&first, "username")?)?;
    let verifier = "SELECT rolpassword FROM pg_catalog.pg_authid WHERE rolname = $1";
    let original: String = sqlx::query_scalar(verifier)
        .bind(login)
        .fetch_one(&mut observer)
        .await?;

    provision_org(url.as_str(), &org, Ok(api.clone())).await?;
    assert!(publications.is_empty());
    let repeated: String = sqlx::query_scalar(verifier)
        .bind(login)
        .fetch_one(&mut observer)
        .await?;
    assert!(original == repeated);

    let mut admin = wamn_postgres::connect(url.as_str()).await?;
    create_org_control_login(&mut admin, &org).await?;
    provision_org(url.as_str(), &org, Ok(api)).await?;
    let restored = published_login(publications.try_recv()?)?;
    assert!(secret_entry(&restored, "username")? == login.as_bytes());
    let password = std::str::from_utf8(secret_entry(&restored, "password")?)?;
    assert!(password.as_bytes() != secret_entry(&first, "password")?);
    let control = postgres.database_url(SYSTEM_DATABASE, login, password)?;
    wamn_postgres::connect(control.as_str())
        .await
        .context("connect with the replacement control login")?;
    Ok(())
}
