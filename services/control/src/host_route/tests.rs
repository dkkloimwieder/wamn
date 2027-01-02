use std::collections::HashSet;
use std::net::SocketAddr;
use std::path::Path;
use std::pin::Pin;
use std::time::Duration;
use wamn_routes::host_wire::DeclaredRefusal;

use anyhow::Context as _;
use hyper::{Method, Request, body::Incoming, service::service_fn};
use hyper_util::rt::TokioIo;
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::process::Command;
use tokio::task::JoinSet;
use wamn_authentication::access_token::{
    AccessTokenError, AccessTokenVerifier, FetchedKeys, KeySource,
};
use wamn_authentication::route_authentication::ControlRouteAuthenticator;
use wamn_identity::authentication_event::{ClientAddress, Event, EventType};
use wamn_identity::identity::issuer::Issuer;
use wamn_identity::identity::password::issue_invitation;
use wamn_identity::identity::session_keys::{initialize_session_key, session_jwks};
use wamn_identity::password::{Password, password_work};
use wamn_identity::session_exchange::{self, Exchange};
use wamn_identity::session_token;
use wamn_identity_protocol::{PlatformComponent, PrincipalId};
use wamn_kubernetes_client::client::KubernetesApi;
use wamn_registry::{OrgId, name};
use wamn_test_infrastructure::containers::Postgres;
use wamn_test_infrastructure::database::{PASSWORD, System, database_admin_url};

use wamn_identity_client::users::UserClient;

use crate::project_login::ProjectLogins;

use super::{Arc, HostRouteDelivery, HostRouteHandlers, Writer};

#[derive(Debug)]
struct PublicKeys(Value);

pub(crate) mod environments;

impl KeySource for PublicKeys {
    fn fetch<'a, 'future>(
        &'a self,
        started: tokio::time::Instant,
    ) -> Pin<Box<dyn Future<Output = Result<FetchedKeys, AccessTokenError>> + Send + 'future>>
    where
        'a: 'future,
        Self: 'future,
    {
        Box::pin(async move {
            Ok(FetchedKeys {
                document: serde_json::from_value(self.0.clone()).expect("issuer JWKS"),
                fresh_until: started + Duration::from_secs(60),
            })
        })
    }
}

pub(crate) async fn request(
    address: std::net::SocketAddr,
    token: &str,
    line: &str,
    body: &str,
) -> anyhow::Result<(u16, Value)> {
    let mut stream = tokio::net::TcpStream::connect(address).await?;
    stream.write_all(format!(
        "{line} HTTP/1.0\r\nAuthorization: Bearer {token}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
        body.len(),
    ).as_bytes()).await?;
    let mut raw = String::new();
    stream.read_to_string(&mut raw).await?;
    let (headers, body) = raw.split_once("\r\n\r\n").expect("HTTP response");
    let status = headers
        .split_whitespace()
        .nth(1)
        .expect("HTTP status")
        .parse()?;
    Ok((status, serde_json::from_str(body)?))
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn restore_active_env_over_newer_inactive_copy() -> anyhow::Result<()> {
    restore_env_status(true).await
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn restore_inactive_env_over_newer_active_copy() -> anyhow::Result<()> {
    restore_env_status(false).await
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn first_owner_recorded_before_restore_gets_admin_on_retention() -> anyhow::Result<()> {
    use wamn_identity::identity::create_or_reuse_user;
    use wamn_postgres::provisioning_transaction::provisioning_transaction;
    use wamn_test_infrastructure::{database, identity};

    let system = database::system().await?;
    let mut admin = system.admin().await?;
    let mut tx = provisioning_transaction(&mut admin).await?;
    sqlx::raw_sql(
        "INSERT INTO registry.project (org, id) VALUES ('acme', 'alpha');
         SELECT registry.provision_env('acme', 'dev');
         INSERT INTO registry.project_env (org, env, project, instance_suffix, schema_mode)
         VALUES ('acme', 'dev', 'alpha', 'a1b2c3d4', 'migrate');",
    )
    .execute(&mut *tx)
    .await?;
    let email = "owner@example.invalid";
    let user = create_or_reuse_user(&mut tx, email, "Owner").await?;
    tx.commit().await?;

    let org = "acme".parse()?;
    let login = &system.control_login;
    let url = system.login_url(login.login.as_str(), &login.password)?;
    let writer = Writer::new(url.to_string(), wamn_postgres::connect(url.as_str()).await?);
    let status =
        crate::control_route::users::record_first_owner(&writer, &org, email, &user.principal_id)
            .await?;
    assert_eq!(status, hyper::StatusCode::NO_CONTENT);

    let control = wamn_postgres::pool(url.as_str(), 1).await?;
    identity::project(&system.postgres, "alpha_dev").await;
    let login = system
        .postgres
        .database_url("alpha_dev", wamn_role::PLATFORM_LOGIN, PASSWORD)?;
    crate::retention::identities(
        &control,
        &org,
        &system.identity_issuer,
        &mut crate::retention::HistoryPositions::default(),
        |triple, instance| {
            let login = login.as_str().parse().map_err(anyhow::Error::from);
            std::future::ready((triple, instance, login))
        },
    )
    .await?;
    let mut observer = database::observer(&system.postgres, "alpha_dev").await?;
    let active_admin: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT FROM platform.\"user\" u JOIN platform.user_role r ON r.user_id=u.id
         WHERE u.id=$1 AND u.type='user' AND u.active AND r.role_name='admin')",
    )
    .bind(uuid::Uuid::from(user.principal_id))
    .fetch_one(&mut observer)
    .await?;
    assert!(active_admin);
    Ok(())
}

async fn restore_env_status(active: bool) -> anyhow::Result<()> {
    use crate::control_sql::status_mirrors;
    use wamn_env::env_org::set_env_status;
    use wamn_postgres::provisioning_transaction::provisioning_transaction;
    use wamn_test_infrastructure::{database, identity};

    let system = database::system().await?;
    let mut admin = system.admin().await?;
    let login = &system.control_login;
    let url = system.login_url(login.login.as_str(), &login.password)?;
    let control = wamn_postgres::pool(url.as_str(), 1).await?;
    let org = "acme".parse()?;
    let project = "alpha".parse()?;
    let envs = ["dev".parse()?];
    let mut tx = provisioning_transaction(&mut admin).await?;
    sqlx::raw_sql(
        "INSERT INTO registry.project (org, id) VALUES ('acme', 'alpha');
         SELECT registry.provision_env('acme', 'dev');
         INSERT INTO registry.project_env (org, env, project, instance_suffix)
         VALUES ('acme', 'dev', 'alpha', 'a1b2c3d4');",
    )
    .execute(&mut *tx)
    .await?;
    set_env_status(&mut tx, &org, &project, &envs, active).await?;
    tx.commit().await?;
    let backup = status_mirrors(&control, &org, None, None).await?.remove(0);

    identity::project(&system.postgres, "alpha_dev").await;
    let mut observer = database::observer(&system.postgres, "alpha_dev").await?;
    let login = system
        .postgres
        .database_url("alpha_dev", wamn_role::PLATFORM_LOGIN, PASSWORD)?;
    let copy = async || {
        crate::retention::identities(
            &control,
            &org,
            &system.identity_issuer,
            &mut crate::retention::HistoryPositions::default(),
            |triple, instance| {
                std::future::ready((
                    triple,
                    instance,
                    login.as_str().parse().map_err(anyhow::Error::from),
                ))
            },
        )
        .await
    };
    let mut tx = provisioning_transaction(&mut admin).await?;
    set_env_status(&mut tx, &org, &project, &envs, !active).await?;
    tx.commit().await?;
    copy().await?;
    let state = include_str!("../../../../deploy/sql/restore-check-project.sql");
    let (current, version): (bool, i64) = sqlx::query_as(state).fetch_one(&mut observer).await?;
    assert_eq!(current, !active);
    assert!(version > backup.version);

    // Restore only the system database. Undo the flag trigger's version advance last.
    let mut tx = provisioning_transaction(&mut admin).await?;
    set_env_status(&mut tx, &org, &project, &envs, backup.active).await?;
    sqlx::query("UPDATE registry.org SET status_version = $1 WHERE id = $2")
        .bind(backup.version)
        .bind(org.as_str())
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    copy().await?;
    let unchanged: (bool, i64) = sqlx::query_as(state).fetch_one(&mut observer).await?;
    assert_eq!(unchanged, (current, version));

    wamn_platform_install::provision_system::recover_system(&mut admin, "system-r2").await?;
    copy().await?;
    let expected: (bool, i64) = sqlx::query_as(include_str!(
        "../../../../deploy/sql/restore-check-system.sql"
    ))
    .fetch_one(&control)
    .await?;
    let restored: (bool, i64) = sqlx::query_as(state).fetch_one(&mut observer).await?;
    assert_eq!(restored, expected);
    assert_eq!(restored.0, backup.active);
    assert!(restored.1 > version);
    Ok(())
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn literal_control_http_wire() -> anyhow::Result<()> {
    let system = wamn_test_infrastructure::database::system().await?;
    let mut admin = system.admin().await?;
    let org: wamn_registry::OrgId = "acme".parse()?;
    let login = &system.control_login;
    let database = system
        .login_url(login.login.as_str(), &login.password)?
        .to_string();
    let mut seed =
        wamn_postgres::provisioning_transaction::provisioning_transaction(&mut admin).await?;
    sqlx::raw_sql(
        "INSERT INTO registry.project (org, id) VALUES ('acme', 'alpha'), ('acme', 'beta');
         SELECT registry.provision_env('acme', 'dev');
         SELECT registry.provision_env('acme', 'paused');
         UPDATE registry.env SET active = false WHERE org = 'acme' AND env = 'paused';
         INSERT INTO registry.project_env (org, env, project, instance_suffix)
           SELECT org, env, 'alpha', 'a1b2c3d4'
           FROM registry.env WHERE org = 'acme';
         INSERT INTO registry.env_app (org, env, project, app, active)
           VALUES ('acme', 'paused', 'alpha', 'history', false);
         INSERT INTO identity.principal (id, type, subject, email, display_name) VALUES
           ('00000000-0000-0000-0000-000000000001', 'user', 'admin@example.invalid', 'admin@example.invalid', 'Admin'),
           ('00000000-0000-0000-0000-000000000002', 'user', 'member@example.invalid', 'member@example.invalid', 'Member'),
           ('00000000-0000-0000-0000-000000000003', 'user', 'project@example.invalid', 'project@example.invalid', 'Project');
         INSERT INTO identity.principal (type, subject, email, display_name, active) VALUES
           ('user', 'disabled@example.invalid', 'disabled@example.invalid', 'Disabled', false);
         INSERT INTO identity.org_membership (principal_id, org, active)
           SELECT id, 'acme', active FROM identity.principal WHERE email LIKE '%@example.invalid';
         INSERT INTO identity.org_role (principal_id, org, role) VALUES
           ('00000000-0000-0000-0000-000000000001', 'acme', 'org-admin');
         INSERT INTO identity.project_role (principal_id, org, project, role, env) SELECT
           '00000000-0000-0000-0000-000000000003', 'acme', 'alpha', 'project-admin', env FROM registry.project_env WHERE org='acme' AND project='alpha';",
    ).execute(&mut *seed).await?;
    seed.commit().await?;

    let principals: [PrincipalId; 3] = [
        "00000000-0000-0000-0000-000000000001".parse()?,
        "00000000-0000-0000-0000-000000000002".parse()?,
        "00000000-0000-0000-0000-000000000003".parse()?,
    ];
    let mut issuer = control_issuer(&system).await?;
    let identity_issuer = &system.identity_issuer;
    let (authenticator, tokens) =
        control_sessions(&mut admin, &mut issuer, identity_issuer, &org, &principals).await?;
    let (address, mut server) =
        serve_control_http(database, org.clone(), identity_issuer, authenticator).await?;

    let invalid_key = json!([{"request_id":"invalid-key","value":{
        "project":"alpha","env":"dev","name":"printer","display_name":"Printer",
        "roles":["reader"],"lifetime_seconds":3600,"public_key":""
    }}]);
    let (_, body) = request(
        address,
        &tokens[2],
        "POST /wamn_control/edge_device/create",
        &invalid_key.to_string(),
    )
    .await?;
    assert_eq!(body[0]["error"]["code"], "invalid_input");
    assert_eq!(body[0]["error"]["detail"]["field"], "public_key");

    // Only alpha grants this caller project administration.
    for action in ["grant", "revoke"] {
        let line = format!("POST /wamn_control/connection_app/{action}");
        let body = json!([{"request_id":action,"value":{"project":"beta","env":"dev","name":"printer","app":"shop"}}]);
        let (status, _) = request(address, &tokens[2], &line, &body.to_string()).await?;
        assert_eq!(status, 403);
    }
    for action in ["create", "revoke"] {
        let mut value = json!({"project":"beta","env":"dev","name":"printer"});
        if action == "create" {
            value["display_name"] = json!("Printer");
            value["roles"] = json!(["reader"]);
            value["lifetime_seconds"] = json!(3600);
            value["public_key"] = nkeys::KeyPair::new_user().public_key().into();
        }
        let line = format!("POST /wamn_control/edge_device/{action}");
        let body = json!([{"request_id":"device","value":value}]);
        let (status, _) = request(address, &tokens[2], &line, &body.to_string()).await?;
        assert_eq!(status, 403);
    }

    let cases = [
        (
            0,
            "GET /wamn_control/control/mine",
            "",
            200,
            r#"[{"value":{"org_admin":true,"projects":[{"project":"alpha","admin_envs":["dev","paused"]},{"project":"beta","admin_envs":[]}],"next_cursor":null,"total":2}}]"#,
        ),
        (
            0,
            "POST /wamn_control/project/create",
            r#"[{"request_id":"write-1","value":{"project":"gamma"}}]"#,
            200,
            r#"[{"request_id":"write-1","value":{"project":"gamma"}}]"#,
        ),
        (
            0,
            "POST /wamn_control/project/create",
            r#"[{"request_id":"write-2","value":{"project":"gamma"}}]"#,
            200,
            r#"[{"request_id":"write-2","error":{"code":"project_exists","detail":{"field":"project"}}}]"#,
        ),
        (
            1,
            "POST /wamn_control/project/create",
            r#"[{"request_id":"write-3","value":{"project":"delta"}}]"#,
            403,
            r#"{"error":{"code":"permission-denied","operation":"wamn-control:project/create@0.10.0"}}"#,
        ),
        (
            2,
            "GET /wamn_control/env/list?project=%22alpha%22",
            "",
            200,
            r#"[{"value":{"envs":[{"name":"dev","state":"active"},{"name":"paused","state":"inactive"}],"next_cursor":null,"total":2}}]"#,
        ),
        (
            2,
            "GET /wamn_control/env/list?project=%22beta%22",
            "",
            403,
            r#"{"error":{"code":"permission-denied","operation":"wamn-control:env/list@0.10.0"}}"#,
        ),
    ];
    for (actor, line, body, status, expected) in cases {
        let observed = request(address, &tokens[actor], line, body).await?;
        assert_eq!(
            observed,
            (status, serde_json::from_str(expected)?),
            "{line}"
        );
    }
    // The inactive scope reaches the reader only for an authorized caller.
    let mut logs = json!({
        "project":"alpha", "env":"paused", "app":"history",
        "start":"2026-12-18T00:00:00Z", "end":"2026-12-18T01:00:00Z",
        "lowest":"info", "row_limit":1
    });
    let log_request = |input: &Value| {
        let query = wamn_routes::read_query::encode_read_query(input.as_object().unwrap());
        format!("GET /wamn_control/log/read?{query}")
    };
    let line = log_request(&logs);
    for actor in [0, 2] {
        let (status, body) = request(address, &tokens[actor], &line, "").await?;
        assert_eq!(status, 200);
        assert_eq!(body[0]["error"]["code"], "not_found");
        assert_eq!(body[0]["error"]["detail"]["field"], "log_store");
    }
    for (actor, project, env) in [
        (1, "alpha", "missing"),
        (1, "missing", "paused"),
        (1, "beta", "paused"),
        (2, "beta", "paused"),
    ] {
        logs["project"] = json!(project);
        logs["env"] = json!(env);
        let (status, body) = request(address, &tokens[actor], &log_request(&logs), "").await?;
        assert_eq!(status, 403);
        assert_eq!(body["error"]["code"], "permission-denied");
    }
    for (actor, line) in [
        (0, "GET /wamn_control/env/document?env=%22BAD%20NAME%22"),
        (
            2,
            "GET /wamn_control/member/list?project=%22alpha%22&env=%22%22",
        ),
    ] {
        let (status, body) = request(address, &tokens[actor], line, "").await?;
        assert_eq!(status, 200);
        assert_eq!(body[0]["error"]["code"], "invalid_input");
        assert_eq!(body[0]["error"]["detail"]["field"], "env");
    }
    let (status, body) = request(address, &tokens[0], "GET /wamn_control/user/list", "").await?;
    assert_eq!(status, 200);
    let users = body[0]["value"]["users"].as_array().expect("user list");
    for (email, membership, principal) in [
        ("admin@example.invalid", "active", "active"),
        ("disabled@example.invalid", "inactive", "disabled"),
    ] {
        let user = users
            .iter()
            .find(|user| user["email"] == email)
            .expect(email);
        assert_eq!(user["status"], membership);
        assert_eq!(user["principal_status"], principal);
    }

    for (line, value) in [
        (
            "POST /wamn_control/app/stop",
            json!({"project":"alpha","env":"paused","app":"reports"}),
        ),
        (
            "POST /wamn_control/env/configure",
            json!({"project":"alpha","env":"paused","document":{}}),
        ),
    ] {
        let input = json!([{"request_id":"paused", "value":value}]);
        let (status, body) = request(address, &tokens[0], line, &input.to_string()).await?;
        assert_eq!(status, 200);
        assert_eq!(body[0]["error"]["code"], "invalid_input");
        assert_eq!(body[0]["error"]["detail"]["field"], "env");
        assert_eq!(
            body[0]["error"]["detail"]["message"],
            wamn_env::env::worker::INACTIVE_ENV
        );
        assert!(server.created.is_empty());
    }

    // The test has no project database. A failed status copy must still submit the Job.
    let env = "dev".parse()?;
    let target = name::project_env_resource_name(&org, &"alpha".parse()?, &env);
    let mut commands = HashSet::new();
    for (index, verb) in ["deactivate", "deactivate", "activate", "activate"]
        .iter()
        .enumerate()
    {
        let line = format!("POST /wamn_control/env/{verb}");
        let input = json!([{"request_id":format!("status-{index}"), "value":{"project":"alpha","env":env}}]);
        let (_, body) = request(address, &tokens[0], &line, &input.to_string()).await?;
        assert_eq!(body[0]["error"]["code"], "app_write_incomplete");
        let job = server.created.try_recv()?;
        assert_eq!(
            job["metadata"]["annotations"][wamn_kubernetes::job::TARGET_ANNOTATION],
            target
        );
        let config = server.created.try_recv()?;
        assert_eq!(
            config["metadata"]["ownerReferences"][0]["name"],
            job["metadata"]["name"]
        );
        let task = serde_json::from_str(
            config["data"]["request.json"]
                .as_str()
                .context("worker input")?,
        )?;
        let wamn_env::env::worker::Task::EnvCompute {
            env: submitted,
            command_id,
            stop,
        } = task
        else {
            anyhow::bail!("expected an environment compute task");
        };
        assert_eq!(submitted, env);
        assert!(!stop);
        assert!(commands.insert(command_id));
        assert!(server.created.is_empty());
    }
    Ok(())
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn landing_lists_browser_apps_with_project_access_and_refuses_other_defaults()
-> anyhow::Result<()> {
    let system = wamn_test_infrastructure::database::system().await?;
    let mut admin = system.admin().await?;
    let org: OrgId = "acme".parse()?;
    let login = &system.control_login;
    let database = system
        .login_url(login.login.as_str(), &login.password)?
        .to_string();
    let caller: PrincipalId = "00000000-0000-0000-0000-000000000001".parse()?;
    let mut seed =
        wamn_postgres::provisioning_transaction::provisioning_transaction(&mut admin).await?;
    sqlx::raw_sql(
        "INSERT INTO registry.project (org, id) VALUES ('acme', 'stock');
         SELECT registry.provision_env('acme', 'dev');
         SELECT registry.provision_env('acme', 'qa');
         SELECT registry.provision_env('acme', 'private');
         INSERT INTO registry.project_env (org, env, project, instance_suffix)
           SELECT org, env, 'stock', 'a1b2c3d4'
           FROM registry.env WHERE org = 'acme';
         INSERT INTO identity.principal (id, type, subject, email, display_name)
           VALUES ('00000000-0000-0000-0000-000000000001', 'user', 'member@example.invalid',
                   'member@example.invalid', 'Member');
         INSERT INTO identity.org_membership (principal_id, org, default_project, default_app)
           VALUES ('00000000-0000-0000-0000-000000000001', 'acme', 'stock', 'restricted');
         INSERT INTO identity.project_env_membership (principal_id, org, project, env)
           SELECT '00000000-0000-0000-0000-000000000001', org, project, env
           FROM registry.project_env WHERE org = 'acme' AND env IN ('dev', 'qa');
         INSERT INTO registry.env_app (org, env, project, app, client_package, client_web)
           SELECT 'acme', env, 'stock', app, 'stock', 'sha256:' || repeat('1', 64)
           FROM (VALUES ('dev', 'receiving'), ('qa', 'receiving'), ('private', 'restricted'))
                AS apps(env, app);
         INSERT INTO registry.env_app (org, env, project, app)
           VALUES ('acme', 'dev', 'stock', 'api-only');",
    )
    .execute(&mut *seed)
    .await?;
    seed.commit().await?;

    let mut issuer = control_issuer(&system).await?;
    let identity_issuer = &system.identity_issuer;
    let (authenticator, tokens) =
        control_sessions(&mut admin, &mut issuer, identity_issuer, &org, &[caller]).await?;
    let (address, _server) =
        serve_control_http(database, org, identity_issuer, authenticator).await?;
    let (status, mut result) =
        request(address, &tokens[0], "GET /wamn_control/app/mine", "").await?;
    assert_eq!(status, 200, "{result}");
    let value = result[0]["value"].take();
    assert_eq!(value.get("default"), Some(&Value::Null));
    let result: wamn_routes::host_wire::AppMineResult = serde_json::from_value(value)?;
    let listed: HashSet<_> = result
        .apps
        .iter()
        .map(|app| (app.env.as_str(), app.app.as_str()))
        .collect();
    assert_eq!(
        listed,
        HashSet::from([("dev", "receiving"), ("qa", "receiving")])
    );

    for app in ["restricted", "api-only"] {
        let (status, result) = request(
            address,
            &tokens[0],
            "PUT /wamn_control/app/default",
            &serde_json::json!([{"request_id": app, "value": {"project": "stock", "app": app}}])
                .to_string(),
        )
        .await?;
        assert_eq!(status, 200);
        assert_eq!(result[0]["request_id"], app);
        assert_eq!(result[0]["error"]["code"], "not_found");
        assert_eq!(result[0]["error"]["detail"]["field"], "app");
    }
    let (status, cleared) = request(
        address,
        &tokens[0],
        "PUT /wamn_control/app/default",
        r#"[{"request_id":"clear","value":null}]"#,
    )
    .await?;
    assert_eq!(status, 200);
    assert_eq!(cleared[0]["request_id"], "clear");
    assert!(cleared[0]["value"].is_object(), "{cleared}");
    let stored: (Option<String>, Option<String>) = sqlx::query_as(
        "SELECT default_project, default_app FROM identity.org_membership
         WHERE org = 'acme' AND principal_id = $1",
    )
    .bind(uuid::Uuid::from(caller))
    .fetch_one(&mut admin)
    .await?;
    assert_eq!(stored, (None, None));
    Ok(())
}

#[tokio::test]
#[ignore = "requires: docker, input:web-install, bin:helm, bin:pnpm"]
async fn generated_org_client_live() -> anyhow::Result<()> {
    use wamn_identity::identity::{create_or_reuse_user, org::invite_member};
    use wamn_identity_protocol::records::MemberGrants;

    let system = wamn_test_infrastructure::database::system().await?;
    let mut admin = system.admin().await?;
    let org: wamn_registry::OrgId = "acme".parse()?;
    let login = &system.control_login;
    let database = system.login_url(login.login.as_str(), &login.password)?;

    let mut seed =
        wamn_postgres::provisioning_transaction::provisioning_transaction(&mut admin).await?;
    sqlx::query("INSERT INTO registry.project (org, id) VALUES ($1, 'billing')")
        .bind(org.as_str())
        .execute(&mut *seed)
        .await?;
    sqlx::raw_sql("SELECT registry.provision_env('acme','dev');
        INSERT INTO registry.project_env (org,project,env,instance_suffix) VALUES ('acme','billing','dev','a1b2c3d4')").execute(&mut *seed).await?;
    let boss = create_or_reuse_user(&mut seed, "boss@example.test", "Boss")
        .await?
        .principal_id;
    let cat = create_or_reuse_user(&mut seed, "cat@example.test", "Cat")
        .await?
        .principal_id;
    let ann = create_or_reuse_user(&mut seed, "ann@example.test", "Ann")
        .await?
        .principal_id;
    let dan = create_or_reuse_user(&mut seed, "dan@example.test", "Dan")
        .await?
        .principal_id;
    invite_member(
        &mut seed,
        &boss,
        &org,
        &MemberGrants {
            org_admin: true,
            ..MemberGrants::default()
        },
    )
    .await?;
    invite_member(
        &mut seed,
        &cat,
        &org,
        &MemberGrants {
            project_admins: vec![("billing".parse()?, "dev".parse()?)],
            ..MemberGrants::default()
        },
    )
    .await?;
    invite_member(&mut seed, &ann, &org, &MemberGrants::default()).await?;
    seed.commit().await?;

    let mut issuer = control_issuer(&system).await?;
    let identity_issuer = &system.identity_issuer;
    let (authenticator, tokens) =
        control_sessions(&mut admin, &mut issuer, identity_issuer, &org, &[boss, cat]).await?;
    let (address, _server) =
        serve_control_http(database.into(), org, identity_issuer, authenticator).await?;
    let directory = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../web/platform_ui");
    let run = async |pattern: &str| -> anyhow::Result<()> {
        let report = tempfile::NamedTempFile::new()?;
        let status = Command::new("pnpm")
            .current_dir(&directory)
            .args([
                "exec",
                "vitest",
                "run",
                "test/control-org-client.live.test.ts",
                "--testNamePattern",
                pattern,
                "--reporter=default",
                "--reporter=json",
                "--outputFile.json",
            ])
            .arg(report.path())
            .env(
                "WAMN_CONTROL_ORG_CLIENT_BASE_URL",
                format!("http://{address}"),
            )
            .env("WAMN_CONTROL_ORG_CLIENT_BOSS_TOKEN", &tokens[0])
            .env("WAMN_CONTROL_ORG_CLIENT_CAT_TOKEN", &tokens[1])
            .env("WAMN_CONTROL_ORG_CLIENT_BOSS_ID", boss.to_string())
            .env("WAMN_CONTROL_ORG_CLIENT_ANN_ID", ann.to_string())
            .env("WAMN_CONTROL_ORG_CLIENT_DAN_ID", dan.to_string())
            .status()
            .await
            .context("run the generated org client test")?;
        anyhow::ensure!(
            status.success(),
            "Vitest exited with {status} for {pattern}"
        );
        let result: Value = serde_json::from_reader(report.as_file())?;
        anyhow::ensure!(
            result["numPassedTests"] == 1,
            "expected one passing test for {pattern}"
        );
        Ok(())
    };
    run("admits a project admin to its project only$").await?;

    // Cat needs an active deployment. Boss tests Ann's login failure without an app projection.
    let mut tx =
        wamn_postgres::provisioning_transaction::provisioning_transaction(&mut admin).await?;
    sqlx::query("UPDATE registry.project_env SET active=false WHERE org='acme' AND project='billing' AND env='dev'")
        .execute(&mut *tx).await?;
    tx.commit().await?;
    run("answers and refuses as the contracts declare$").await
}

async fn activity_test_org(
    postgres: &Postgres,
    database_name: &str,
    org: &wamn_registry::OrgId,
) -> anyhow::Result<(url::Url, String, PrincipalId)> {
    use wamn_identity::identity::{create_or_reuse_user, org::invite_member};
    use wamn_identity_protocol::records::MemberGrants;
    use wamn_platform_install::provision_org::create_org_control_login;

    let database = database_admin_url(postgres, database_name)?;
    let mut admin = wamn_postgres::connect(database.as_str()).await?;
    let login = create_org_control_login(&mut admin, org).await?;
    let control_url =
        postgres.database_url(database_name, login.login.as_str(), &login.password)?;
    let mut seed =
        wamn_postgres::provisioning_transaction::provisioning_transaction(&mut admin).await?;
    let email = "owner@example.invalid";
    let principal = create_or_reuse_user(&mut seed, email, "Owner")
        .await?
        .principal_id;
    invite_member(
        &mut seed,
        &principal,
        org,
        &MemberGrants {
            org_admin: true,
            ..MemberGrants::default()
        },
    )
    .await?;
    seed.commit().await?;
    Ok((database, control_url.to_string(), principal))
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn two_control_pods_cannot_revoke_both_org_admins() -> anyhow::Result<()> {
    use sqlx::Connection as _;
    use wamn_app::ingress::{AuthenticatedCaller, CredentialType};
    use wamn_app::native_routes::{DeliveryError, Refusal};
    use wamn_identity::identity::{create_or_reuse_user, org::invite_member};
    use wamn_identity_protocol::records::MemberGrants;
    use wamn_postgres::provisioning_transaction::provisioning_transaction;
    use wamn_routes::{HostOperation, HostRouteSet};

    let postgres = wamn_test_infrastructure::containers::start_postgres().await?;
    wamn_test_infrastructure::identity::system(&postgres).await;
    let org: OrgId = "mutual-revoke".parse()?;
    let (database, control_url, first) =
        activity_test_org(&postgres, name::SYSTEM_DATABASE, &org).await?;
    let mut admin = wamn_postgres::connect(database.as_str()).await?;
    let mut seed = provisioning_transaction(&mut admin).await?;
    let second = create_or_reuse_user(&mut seed, "second@example.invalid", "Second")
        .await?
        .principal_id;
    invite_member(
        &mut seed,
        &second,
        &org,
        &MemberGrants {
            org_admin: true,
            ..MemberGrants::default()
        },
    )
    .await?;
    seed.commit().await?;

    let pod = async |database| {
        let issuer = "https://identity.example.invalid";
        let verifier = AccessTokenVerifier::new(
            issuer,
            &format!("{issuer}/.well-known/jwks.json"),
            &name::org_audience(&org),
            &["EdDSA".into()],
            |_| Ok(PublicKeys(json!({"keys": []}))),
        )?;
        control_delivery(
            database,
            org.clone(),
            issuer,
            ControlRouteAuthenticator::new(verifier),
        )
        .await
    };
    let (a, _server_a) = pod(control_url.clone()).await?;
    let (b, _server_b) = pod(control_url).await?;
    let (id, attachment) = HostRouteSet::Control
        .attachments()
        .find(|(_, attachment)| attachment.route.operation == HostOperation::OrgAdminRevoke)
        .context("org admin revoke route")?;
    let revoke = async |pod: &HostRouteDelivery, caller, target: PrincipalId| {
        let caller = AuthenticatedCaller::new(
            id.clone(),
            caller,
            CredentialType::Session,
            false,
            HashSet::new(),
            None,
        );
        pod.handle(attachment, &caller, json!({"principal_id": target}))
            .await
    };

    let mut held = admin.begin().await?;
    crate::control_sql::lock_org_authority(&mut held, &org).await?;
    let release = async {
        loop {
            let waiting: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM pg_locks WHERE locktype = 'advisory' AND NOT granted
                 AND pg_backend_pid() = ANY(pg_blocking_pids(pid))",
            )
            .fetch_one(&mut *held)
            .await?;
            if waiting == 2 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        held.commit().await
    };
    let (left, right, released) = tokio::time::timeout(Duration::from_secs(10), async {
        tokio::join!(
            revoke(&a, first, second),
            revoke(&b, second, first),
            release
        )
    })
    .await?;
    released?;
    let winner = match (left, right) {
        (Ok(_), Err(Refusal::Delivery(DeliveryError::PermissionDenied(_)))) => first,
        (Err(Refusal::Delivery(DeliveryError::PermissionDenied(_))), Ok(_)) => second,
        _ => anyhow::bail!("expected one successful revoke and one permission denial"),
    };
    let remaining: Vec<uuid::Uuid> =
        sqlx::query_scalar("SELECT principal_id FROM identity.org_role WHERE org=$1 AND role=$2")
            .bind(org.as_str())
            .bind(wamn_identity::control_admission::ORG_ADMIN_ROLE)
            .fetch_all(&mut admin)
            .await?;
    assert_eq!(remaining, [uuid::Uuid::from(winner)]);
    Ok(())
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn project_admin_grant_distinguishes_missing_and_inactive_projects() -> anyhow::Result<()> {
    use wamn_app::ingress::{AuthenticatedCaller, CredentialType};
    use wamn_app::native_routes::{DeliveryError, Refusal};
    use wamn_platform_install::provision_org::{OrgActivity, set_activity};
    use wamn_registry::name::SYSTEM_DATABASE;
    use wamn_routes::{HostOperation, HostRouteSet};

    let postgres = wamn_test_infrastructure::containers::start_postgres().await?;
    wamn_test_infrastructure::identity::system(&postgres).await;
    let org: OrgId = "grant-projects".parse()?;
    let (database, control_url, principal) =
        activity_test_org(&postgres, SYSTEM_DATABASE, &org).await?;
    let mut admin = wamn_postgres::connect(database.as_str()).await?;
    let mut seed =
        wamn_postgres::provisioning_transaction::provisioning_transaction(&mut admin).await?;
    sqlx::query("INSERT INTO registry.project (org, id, active) VALUES ($1, 'paused', false)")
        .bind(org.as_str())
        .execute(&mut *seed)
        .await?;
    seed.commit().await?;

    let identity_issuer = "https://identity.example.invalid";
    let verifier = AccessTokenVerifier::new(
        identity_issuer,
        &format!("{identity_issuer}/.well-known/jwks.json"),
        &wamn_registry::name::org_audience(&org),
        &["EdDSA".into()],
        |_| Ok(PublicKeys(serde_json::json!({"keys": []}))),
    )?;
    let (delivery, _kubernetes) = control_delivery(
        control_url,
        org.clone(),
        identity_issuer,
        ControlRouteAuthenticator::new(verifier),
    )
    .await?;
    let (id, attachment) = HostRouteSet::Control
        .attachments()
        .find(|(_, attachment)| attachment.route.operation == HostOperation::ProjectAdminGrant)
        .context("project admin grant route")?;
    let caller = AuthenticatedCaller::new(
        id.clone(),
        principal,
        CredentialType::Session,
        false,
        HashSet::new(),
        None,
    );
    let grant = async |project: &str| {
        let payload =
            serde_json::json!({"project": project, "env":"dev", "principal_id": principal});
        delivery.handle(attachment, &caller, payload).await
    };
    let missing = grant("nowhere").await;
    assert!(
        matches!(&missing, Err(Refusal::Declared(refusal)) if matches!(
            refusal.as_ref(),
            DeclaredRefusal::ProjectNotFound { field } if *field == "project"
        )),
        "{missing:?}"
    );
    let inactive = grant("paused").await;
    assert!(
        matches!(
            &inactive,
            Err(Refusal::Delivery(DeliveryError::PermissionDenied(_)))
        ),
        "{inactive:?}"
    );
    set_activity(database.as_str(), &org, OrgActivity::Inactive).await?;
    let inactive_org = grant("nowhere").await;
    assert!(
        matches!(
            &inactive_org,
            Err(Refusal::Delivery(DeliveryError::PermissionDenied(_)))
        ),
        "{inactive_org:?}"
    );
    Ok(())
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn inactive_org_refuses_control_commands() -> anyhow::Result<()> {
    use wamn_platform_install::provision_org::{OrgActivity, set_activity};

    let system = wamn_test_infrastructure::database::system().await?;
    let org = "activity-org".parse()?;
    let (database, control_url, principal) =
        activity_test_org(&system.postgres, &system.database, &org).await?;
    let mut admin = wamn_postgres::connect(database.as_str()).await?;
    let mut issuer = control_issuer(&system).await?;
    let identity_issuer = &system.identity_issuer;
    let (authenticator, tokens) =
        control_sessions(&mut admin, &mut issuer, identity_issuer, &org, &[principal]).await?;
    let (address, _server) =
        serve_control_http(control_url, org.clone(), identity_issuer, authenticator).await?;

    set_activity(database.as_str(), &org, OrgActivity::Inactive).await?;
    let command = "POST /wamn_control/project/create";
    let input = r#"[{"request_id":"create","value":{"project":"widgets"}}]"#;
    let (status, _) = request(address, &tokens[0], command, input).await?;
    assert_eq!(status, 403);
    Ok(())
}

fn control_session_envelope() -> anyhow::Result<wamn_envelope::encryption::Envelope> {
    Ok(wamn_key::from_secret(&[7; 32])?)
}

fn control_session_password() -> Password {
    Password::new("control session fixture passphrase".to_owned()).expect("valid fixture password")
}

pub(crate) async fn control_issuer(system: &System) -> anyhow::Result<sqlx::PgConnection> {
    let login = system.declared_login(wamn_role::IDENTITY_ISSUER_ROLE)?;
    let url = system.login_url(login, PASSWORD)?;
    wamn_postgres::connect(url.as_str()).await
}

pub(crate) async fn control_sessions(
    admin: &mut sqlx::PgConnection,
    issuer: &mut sqlx::PgConnection,
    identity_issuer: &str,
    org: &wamn_registry::OrgId,
    principals: &[PrincipalId],
) -> anyhow::Result<(ControlRouteAuthenticator, Vec<String>)> {
    let envelope = control_session_envelope()?;
    let audience = wamn_registry::name::org_audience(org);
    initialize_session_key(issuer, identity_issuer, &envelope).await?;
    let jwks = serde_json::to_value(session_jwks(issuer, identity_issuer).await?)?;
    let verifier = AccessTokenVerifier::new(
        identity_issuer,
        &format!("{identity_issuer}/.well-known/jwks.json"),
        &audience,
        &["EdDSA".into()],
        |_| Ok(PublicKeys(jwks)),
    )?;
    let work = password_work();
    let mut tokens = Vec::with_capacity(principals.len());
    for principal in principals {
        let email: String =
            sqlx::query_scalar("SELECT email FROM identity.principal WHERE id = $1")
                .bind(uuid::Uuid::from(*principal))
                .fetch_one(&mut *admin)
                .await?;
        let invitation =
            issue_invitation(admin, PlatformComponent::Provisioning, principal).await?;
        Issuer(issuer)
            .enroll(
                &work,
                principal,
                invitation.secret(),
                control_session_password(),
                &mut Event::new(
                    EventType::PasswordEnroll,
                    ClientAddress::Socket("192.0.2.12".parse()?),
                ),
            )
            .await?;
        let session = session_exchange::login(
            &mut Issuer(issuer),
            Exchange {
                issuer: identity_issuer,
                audience: &audience,
                started_at: session_token::unix_seconds().context("current Unix time")?,
                envelope: &envelope,
            },
            &work,
            &email,
            control_session_password(),
            None,
        )
        .await
        .map_err(|error| anyhow::anyhow!("fixture login failed: {error:?}"))?;
        tokens.push(session.token.token().to_owned());
    }
    Ok((ControlRouteAuthenticator::new(verifier), tokens))
}

#[derive(Default)]
struct KubernetesResponses {
    workloads: Option<(u16, Value)>,
    missing_secret: bool,
    refuse_jobs_in: Option<String>,
}

pub(crate) struct TestServer {
    tasks: JoinSet<anyhow::Result<()>>,
    responses: Arc<tokio::sync::Mutex<KubernetesResponses>>,
    requests: Arc<std::sync::atomic::AtomicUsize>,
    created: tokio::sync::mpsc::UnboundedReceiver<Value>,
}

async fn serve_kubernetes(
    control: &sqlx::PgPool,
    org: &OrgId,
) -> anyhow::Result<(KubernetesApi, TestServer)> {
    let deployments: Vec<(String, String, String, String)> = sqlx::query_as(
        "SELECT p.project, p.env, p.instance_suffix, e.namespace
         FROM registry.project_env p JOIN registry.env e USING (org, env)
         WHERE p.org = $1 AND p.active",
    )
    .bind(org.as_str())
    .fetch_all(control)
    .await?;
    let mut resources = Vec::with_capacity(deployments.len());
    for (project, env, instance, namespace) in deployments {
        let database = name::project_env_database_name(
            org,
            &project.parse()?,
            &env.parse()?,
            &instance.parse()?,
        );
        let secret = name::project_login_certificate(&database, wamn_role::PLATFORM_LOGIN);
        resources.push((
            format!("/api/v1/namespaces/{namespace}/secrets/{secret}"),
            json!({
                "apiVersion": "v1",
                "kind": "Secret",
                "metadata": {"name": secret, "namespace": namespace},
                "data": {"tls.crt": "Zml4dHVyZQ==", "tls.key": "Zml4dHVyZQ==", "ca.crt": "Zml4dHVyZQ=="}
            }),
        ));
    }
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let endpoint = format!("http://{}", listener.local_addr()?);
    let mut tasks = JoinSet::new();
    let (sender, created) = tokio::sync::mpsc::unbounded_channel();
    let requests = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let responses = Arc::new(tokio::sync::Mutex::new(KubernetesResponses::default()));
    let replies = Arc::clone(&responses);
    let count = Arc::clone(&requests);
    tasks.spawn(async move {
        let objects = tokio::sync::Mutex::new(std::collections::HashMap::new());
        loop {
            let (stream, _) = listener.accept().await?;
            let service = service_fn(|request: Request<Incoming>| async {
                use http_body_util::BodyExt as _;
                count.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                let (request, body) = request.into_parts();
                if request.method == Method::POST {
                    let bytes = body.collect().await?.to_bytes();
                    let mut object: Value = serde_json::from_slice(&bytes)?;
                    if request.uri.path().ends_with("/jobs")
                        && let Some(namespace) = &replies.lock().await.refuse_jobs_in
                        && request.uri.path()
                            == format!("/apis/batch/v1/namespaces/{namespace}/jobs")
                    {
                        return Ok(wamn_http::native_routes::json_response(
                            403,
                            &json!({
                                "apiVersion":"v1","kind":"Status","status":"Failure",
                                "reason":"Forbidden","message":"Job creation refused","code":403
                            }),
                        ));
                    }
                    object["metadata"]["uid"] = uuid::Uuid::new_v4().to_string().into();
                    let name = object["metadata"]["name"].as_str().context("object name")?;
                    let path = format!("{}/{name}", request.uri.path());
                    objects.lock().await.insert(path, object.clone());
                    let response = wamn_http::native_routes::json_response(201, &object);
                    sender.send(object)?;
                    return Ok::<_, anyhow::Error>(response);
                }
                if request.method == Method::PATCH {
                    let patch: Value = serde_json::from_slice(&body.collect().await?.to_bytes())?;
                    if let Some(object) = objects.lock().await.get_mut(request.uri.path()) {
                        if let Some(suspend) = patch["spec"]["suspend"].as_bool() {
                            object["spec"]["suspend"] = suspend.into();
                        }
                        return Ok(wamn_http::native_routes::json_response(200, object));
                    }
                }
                if request.method == Method::GET {
                    if let Some(object) = objects.lock().await.get(request.uri.path()) {
                        return Ok(wamn_http::native_routes::json_response(200, object));
                    }
                    if request.uri.path().ends_with("/pods") {
                        return Ok(wamn_http::native_routes::json_response(
                            200,
                            &json!({
                                "apiVersion":"v1","kind":"PodList","metadata":{},"items":[]
                            }),
                        ));
                    }
                }
                let replies = replies.lock().await;
                if request.uri.path().ends_with("/workloaddaemonsets")
                    && let Some((status, body)) = &replies.workloads
                {
                    return Ok(wamn_http::native_routes::json_response(*status, body));
                }
                let resource = resources
                    .iter()
                    .filter(|_| !replies.missing_secret)
                    .find(|(path, _)| request.method == Method::GET && request.uri.path() == path);
                let response: hyper::Response<crate::body::HttpBody> = match resource {
                    Some((_, body)) => wamn_http::native_routes::json_response(200, body),
                    None => wamn_http::native_routes::json_response(
                        404,
                        &json!({
                            "apiVersion": "v1",
                            "kind": "Status",
                            "status": "Failure",
                            "reason": "NotFound",
                            "code": 404
                        }),
                    ),
                };
                Ok(response)
            });
            hyper::server::conn::http1::Builder::new()
                .keep_alive(false)
                .serve_connection(TokioIo::new(stream), service)
                .await?;
        }
    });
    let kubernetes = KubernetesApi::from_config(kube::Config::new(endpoint.parse()?))?;
    Ok((
        kubernetes,
        TestServer {
            tasks,
            responses,
            requests,
            created,
        },
    ))
}

pub(crate) async fn serve_control_http(
    database: String,
    org: wamn_registry::OrgId,
    identity_issuer: &str,
    authenticator: ControlRouteAuthenticator,
) -> anyhow::Result<(SocketAddr, TestServer)> {
    let (delivery, server) =
        control_delivery(database, org, identity_issuer, authenticator).await?;
    listen(Arc::new(delivery), server).await
}

async fn listen(
    delivery: Arc<HostRouteDelivery>,
    mut server: TestServer,
) -> anyhow::Result<(SocketAddr, TestServer)> {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let address = listener.local_addr()?;
    server.tasks.spawn(async move {
        loop {
            let (stream, _) = listener.accept().await?;
            let service = hyper::service::service_fn(|incoming| async {
                Ok::<_, std::convert::Infallible>(
                    delivery.http(crate::body::incoming(incoming)).await,
                )
            });
            hyper::server::conn::http1::Builder::new()
                .keep_alive(false)
                .serve_connection(hyper_util::rt::TokioIo::new(stream), service)
                .await?;
        }
    });
    Ok((address, server))
}

async fn control_delivery(
    database: String,
    org: OrgId,
    identity_issuer: &str,
    authenticator: ControlRouteAuthenticator,
) -> anyhow::Result<(HostRouteDelivery, TestServer)> {
    let control = wamn_postgres::pool(&database, 3).await?;
    let (kubernetes, server) = serve_kubernetes(&control, &org).await?;
    let project_logins = ProjectLogins::new(kubernetes.clone(), control.clone(), org.clone());
    let writer = wamn_postgres::connect(&database).await?;
    let identity = unused_identity_client(&database, identity_issuer)?;
    let delivery = HostRouteDelivery::new(HostRouteHandlers {
        logins: Arc::new(project_logins),
        log_reader: Arc::new(crate::log_read::Reader::new(
            crate::log_read::Settings::default(),
        )),
        log_store: None,
        retention: std::collections::BTreeMap::new(),
        org,
        control,
        writer: Writer::new(database, writer),
        identity,
        issuer: identity_issuer.into(),
        control_authenticator: authenticator,
        worker: wamn_kubernetes::job::Worker {
            image: "registry.invalid/wamn-control:test".into(),
            configuration: "control-test".into(),
            service_account: "control-test".into(),
        },
        worker_tracing: wamn_platform_install::org::TraceSettings {
            endpoint: "http://collector.example:4317".into(),
            sampler: "always_on".into(),
            sampling_ratio: "1".into(),
        },
        kubernetes,
        registry: crate::registry_token::Registry::new(
            "registry.invalid/org-acme".into(),
            None,
            None,
        ),
        registry_token_metadata: false,
        connection_health: crate::connection_health::ConnectionHealth::new(Arc::new(
            wamn_http::transport::HttpTransport::new()?,
        )),
        oauth: None,
    });
    Ok((delivery, server))
}

fn unused_identity_client(database: &str, issuer: &str) -> anyhow::Result<UserClient> {
    let database = url::Url::parse(database)?;
    let certificate = database
        .query_pairs()
        .find_map(|(name, value)| (name == "sslrootcert").then_some(value))
        .context("test database trust certificate")?;
    UserClient::new(issuer, Path::new(certificate.as_ref()))
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn recovery_ends_logins_and_password_tokens_once_per_archive() -> anyhow::Result<()> {
    use wamn_identity::identity::{
        create_or_reuse_user, org::invite_member, password::issue_reset,
        password_login::create_login,
    };
    use wamn_identity_protocol::records::MemberGrants;
    use wamn_platform_install::provision_system::recover_system;
    use wamn_postgres::provisioning_transaction::provisioning_transaction;
    use wamn_test_infrastructure::database;

    let system = database::system().await?;
    let mut admin = system.admin().await?;
    let org = "acme".parse()?;
    let mut tx = provisioning_transaction(&mut admin).await?;
    sqlx::raw_sql(
        "INSERT INTO registry.project (org, id) VALUES ('acme', 'alpha');
         SELECT registry.provision_env('acme', 'dev');
         INSERT INTO registry.project_env (org, env, project, instance_suffix)
         VALUES ('acme', 'dev', 'alpha', 'a1b2c3d4');",
    )
    .execute(&mut *tx)
    .await?;
    let email = "ann@example.invalid";
    let user = create_or_reuse_user(&mut tx, email, "Ann")
        .await?
        .principal_id;
    let pending = create_or_reuse_user(&mut tx, "bob@example.invalid", "Bob")
        .await?
        .principal_id;
    for id in [user, pending] {
        invite_member(&mut tx, &id, &org, &MemberGrants::default()).await?;
    }
    tx.commit().await?;
    let mut issuer = control_issuer(&system).await?;
    control_sessions(
        &mut admin,
        &mut issuer,
        &system.identity_issuer,
        &org,
        &[user],
    )
    .await?;
    issue_reset(&mut admin, PlatformComponent::Provisioning, &user, email).await?;
    issue_invitation(&mut admin, PlatformComponent::Provisioning, &pending).await?;

    let mut observer = database::observer(&system.postgres, &system.database).await?;
    let open = async |reader: &mut sqlx::PgConnection| {
        sqlx::query_as::<_, (bool, bool, bool)>(
            "SELECT EXISTS(SELECT FROM identity.password_login WHERE revoked_at IS NULL),
                    EXISTS(SELECT FROM identity.password_token WHERE purpose='reset' AND consumed_at IS NULL),
                    EXISTS(SELECT FROM identity.password_token WHERE purpose='invitation' AND consumed_at IS NULL)",
        )
        .fetch_one(reader)
        .await
    };
    assert_eq!(open(&mut observer).await?, (true, true, true));
    recover_system(&mut admin, "system-r2").await?;
    assert_eq!(open(&mut observer).await?, (false, false, false));

    let (loss, version): (i64, i64) = sqlx::query_as(
        "SELECT l.version, v.version FROM identity.project_access_loss l
         JOIN identity.project_authority_version v USING (principal_id, org)
         WHERE l.principal_id = $1 AND l.org = 'acme' AND l.project = 'alpha' AND l.env = 'dev'",
    )
    .bind(sqlx::types::Uuid::from(user))
    .fetch_one(&mut observer)
    .await?;
    assert_eq!(loss, version);
    assert!(loss >> 32 > 0);

    let mut tx = provisioning_transaction(&mut admin).await?;
    create_login(
        &mut tx,
        &user,
        &system.identity_issuer,
        &name::org_audience(&org),
    )
    .await?
    .context("new login")?;
    tx.commit().await?;
    issue_invitation(&mut admin, PlatformComponent::Provisioning, &pending).await?;
    recover_system(&mut admin, "system-r2").await?;
    assert_eq!(open(&mut observer).await?, (true, false, true));
    recover_system(&mut admin, "system-r3").await?;
    assert_eq!(open(&mut observer).await?, (false, false, false));
    Ok(())
}
