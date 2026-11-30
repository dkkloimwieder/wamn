use std::collections::{HashMap, HashSet};
use std::io::Write as _;
use std::net::SocketAddr;
use std::path::Path;
use std::pin::Pin;
use std::process::Command;
use std::time::Duration;
use wamn_routes::host_wire::DeclaredRefusal;

use anyhow::Context as _;
use serde_json::Value;
use sqlx::{Connection as _, postgres::PgConnectOptions};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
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
use wamn_identity_protocol::{PlatformComponent, PrincipalId};
use wamn_registry::{OrgId, Triple};
use wamn_test_infrastructure::containers::Postgres;
use wamn_test_infrastructure::database::{PASSWORD, System, database_admin_url};

mod identity;

use wamn_identity_client::{TOKEN_PATH, users::UserClient};

use super::{Arc, HostRouteDelivery, HostRouteHandlers, Writer};

#[derive(Debug)]
struct PublicKeys(Value);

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

async fn request(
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
         INSERT INTO registry.project_env (org, env, project, secret_name, instance_suffix)
           SELECT org, env, 'alpha', 'fixture-only', 'a1b2c3d4'
           FROM registry.env WHERE org = 'acme';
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
         INSERT INTO identity.project_role (principal_id, org, project, role) VALUES
           ('00000000-0000-0000-0000-000000000003', 'acme', 'alpha', 'project-admin');",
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
    let (address, _server) =
        serve_control_http(database, org, identity_issuer, authenticator).await?;

    let cases = [
        (
            0,
            "GET /wamn_control/control/mine",
            "",
            200,
            r#"[{"value":{"org_admin":true,"projects":[{"project":"alpha","project_admin":true},{"project":"beta","project_admin":true}],"next_cursor":null,"total":2}}]"#,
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
         INSERT INTO registry.project_env (org, env, project, secret_name, instance_suffix)
           SELECT org, env, 'stock', 'fixture-only', 'a1b2c3d4'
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
            project_admins: vec!["billing".parse()?],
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
    let directory = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../apps/platform_ui");
    let status = tokio::task::spawn_blocking(move || {
        Command::new("pnpm")
            .current_dir(directory)
            .args([
                "exec",
                "vitest",
                "run",
                "test/control-org-client.live.test.ts",
            ])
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
    })
    .await?
    .context("run the generated org client test")?;
    anyhow::ensure!(status.success(), "Vitest exited with {status}");
    Ok(())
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
    let login = create_org_control_login(&mut admin, org, database_name).await?;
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
#[ignore = "requires: docker"]
async fn project_admin_grant_distinguishes_missing_and_inactive_projects() -> anyhow::Result<()> {
    use crate::control_route::Refusal;
    use wamn_app::ingress::{AuthenticatedCaller, CredentialType};
    use wamn_app::native_routes::DeliveryError;
    use wamn_platform_install::provision_org::{OrgActivity, set_activity};
    use wamn_registry::name::SYSTEM_DATABASE;
    use wamn_routes::{HostHandler, HostRouteSet};

    let postgres = wamn_test_infrastructure::containers::start_postgres().await?;
    let mut cluster = wamn_postgres::connect(postgres.admin_url()).await?;
    sqlx::raw_sql("CREATE ROLE wamn_apply NOLOGIN NOINHERIT")
        .execute(&mut cluster)
        .await?;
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
    let identity = unused_identity_client(&control_url, identity_issuer)?;
    let delivery = control_delivery(
        control_url,
        org.clone(),
        identity_issuer,
        ControlRouteAuthenticator::new(verifier),
        identity,
        HashMap::new(),
    )
    .await?;
    let (id, attachment) = HostRouteSet::Control
        .attachments()
        .find(|(_, attachment)| attachment.route.handler == HostHandler::ProjectAdminGrant)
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
        let payload = serde_json::json!({"project": project, "principal_id": principal});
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
async fn org_activity_controls_new_commands_and_password_logins() -> anyhow::Result<()> {
    use wamn_identity::session_exchange::ExchangeFailure;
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

    let email = "owner@example.invalid";
    let work = password_work();
    let envelope = control_session_envelope()?;
    let audience = wamn_registry::name::org_audience(&org);
    let exchange = || Exchange {
        issuer: identity_issuer,
        audience: &audience,
        started_at: session_exchange::unix_seconds().expect("current Unix time"),
        envelope: &envelope,
    };

    set_activity(database.as_str(), &org, OrgActivity::Inactive).await?;
    let command = "POST /wamn_control/project/create";
    let input = r#"[{"request_id":"create","value":{"project":"widgets"}}]"#;
    let (status, _) = request(address, &tokens[0], command, input).await?;
    assert_eq!(status, 403);
    assert!(matches!(
        session_exchange::login(
            &mut Issuer(&mut issuer),
            exchange(),
            &work,
            email,
            control_session_password(),
            None,
        )
        .await,
        Err(ExchangeFailure::Unauthorized)
    ));

    set_activity(database.as_str(), &org, OrgActivity::Active).await?;
    let session = session_exchange::login(
        &mut Issuer(&mut issuer),
        exchange(),
        &work,
        email,
        control_session_password(),
        None,
    )
    .await
    .map_err(|error| anyhow::anyhow!("password login after activation failed: {error:?}"))?;
    let (status, result) = request(address, session.token.token(), command, input).await?;
    assert_eq!(status, 200);
    assert_eq!(result[0]["value"]["project"], "widgets");
    Ok(())
}

async fn mirror_databases(
    postgres: &wamn_test_infrastructure::containers::Postgres,
    principal: PrincipalId,
) -> anyhow::Result<[PgConnectOptions; 2]> {
    let alpha = postgres.create_project_database("activity_alpha").await?;
    let mut cluster = wamn_postgres::connect(postgres.admin_url()).await?;
    sqlx::raw_sql("CREATE DATABASE activity_beta OWNER wamn_migration")
        .execute(&mut cluster)
        .await?;
    sqlx::raw_sql("CREATE ROLE activity_platform LOGIN PASSWORD 'fixture' IN ROLE wamn_platform")
        .execute(&mut cluster)
        .await?;
    let alpha: PgConnectOptions = alpha.as_str().parse()?;
    let beta = alpha.clone().database("activity_beta");
    for options in [alpha, beta] {
        let mut migration = wamn_postgres::connect(options).await?;
        wamn_env::project_setup::install_project(&mut migration).await?;
        let mut transaction =
            wamn_postgres::provisioning_transaction::provisioning_transaction(&mut migration)
                .await?;
        sqlx::query(
            r#"INSERT INTO platform."user" (id, issuer, sub, type, email)
               VALUES ($1, 'https://fixture.invalid', 'mirror-admin', 'user', 'mirror-admin@fixture.invalid')"#,
        )
        .bind(uuid::Uuid::from(principal))
        .execute(&mut *transaction)
        .await?;
        transaction.commit().await?;
    }
    Ok([
        postgres
            .database_url("activity_alpha", "activity_platform", "fixture")?
            .as_str()
            .parse()?,
        postgres
            .database_url("activity_beta", "activity_platform", "fixture")?
            .as_str()
            .parse()?,
    ])
}

async fn command_status(
    address: SocketAddr,
    token: &str,
    route: &str,
    input: &str,
    expected: &str,
) -> anyhow::Result<()> {
    let (status, result) = request(address, token, route, input).await?;
    assert_eq!(status, 200, "{route}: {result}");
    assert_eq!(result[0]["value"]["status"], expected, "{route}: {result}");
    Ok(())
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn connection_write_refuses_while_worker_holds_env_lock() -> anyhow::Result<()> {
    let system = wamn_test_infrastructure::database::system().await?;
    let org = "connection-lock".parse::<OrgId>()?;
    let (database, control_url, principal) =
        activity_test_org(&system.postgres, &system.database, &org).await?;
    let mut worker = wamn_postgres::connect(database.as_str()).await?;
    let mut seed =
        wamn_postgres::provisioning_transaction::provisioning_transaction(&mut worker).await?;
    sqlx::query("INSERT INTO registry.project (org, id) VALUES ($1, 'alpha')")
        .bind(org.as_str())
        .execute(&mut *seed)
        .await?;
    sqlx::query("SELECT registry.provision_env($1, 'dev')")
        .bind(org.as_str())
        .execute(&mut *seed)
        .await?;
    sqlx::query(
        "INSERT INTO registry.project_env (org, project, env, secret_name, instance_suffix)
         VALUES ($1, 'alpha', 'dev', 'fixture-only', 'a1b2c3d4')",
    )
    .bind(org.as_str())
    .execute(&mut *seed)
    .await?;
    sqlx::query("UPDATE registry.meta SET platform_domain = 'example.invalid'")
        .execute(&mut *seed)
        .await?;
    seed.commit().await?;

    let mut issuer = control_issuer(&system).await?;
    let identity_issuer = &system.identity_issuer;
    let (authenticator, tokens) = control_sessions(
        &mut worker,
        &mut issuer,
        identity_issuer,
        &org,
        &[principal],
    )
    .await?;
    let [project, _] = mirror_databases(&system.postgres, principal).await?;
    let target = Triple::new(org.clone(), "dev".parse()?, "alpha".parse()?);
    let held: bool = sqlx::query_scalar(wamn_postgres::ENV_LOCK_SQL)
        .bind(target.org.as_str())
        .bind(target.env.as_str())
        .fetch_one(&mut worker)
        .await?;
    anyhow::ensure!(
        held,
        "the fixture worker could not acquire the environment lock"
    );
    let identity = unused_identity_client(&control_url, identity_issuer)?;
    let (address, _server) = serve_control_http_with_projects(
        control_url,
        org,
        identity_issuer,
        authenticator,
        identity,
        HashMap::from([(target, project)]),
    )
    .await?;
    let route = "POST /wamn_control/connection/write";
    let input = r#"[{"request_id":"connection-lock","value":{
        "project":"alpha","env":"dev","name":"upstream","integration_type":"http","auth_type":"none",
        "parameters":{"primary-authority":"api.example.invalid","tls-verification":"verify-authority"}
    }}]"#;
    let (_, refused) = request(address, &tokens[0], route, input).await?;
    assert_eq!(refused[0]["error"]["code"], "deployment_in_progress");

    wamn_postgres::advisory_lock::unlock_all_advisory_locks(&mut worker).await?;
    let (_, retried) = request(address, &tokens[0], route, input).await?;
    assert_ne!(retried[0]["error"]["code"], "deployment_in_progress");
    Ok(())
}

async fn assert_mirrors(
    databases: &mut [sqlx::PgConnection; 2],
    expected: [bool; 2],
) -> anyhow::Result<()> {
    for (database, expected) in databases.iter_mut().zip(expected) {
        let active: bool = sqlx::query_scalar("SELECT active FROM platform.env")
            .fetch_one(database)
            .await?;
        assert_eq!(active, expected);
    }
    Ok(())
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn project_deactivation_refuses_access_and_preserves_its_sibling() -> anyhow::Result<()> {
    let system = wamn_test_infrastructure::database::system().await?;
    let org = "activity-projects".parse::<OrgId>()?;
    let (database, control_url, principal) =
        activity_test_org(&system.postgres, &system.database, &org).await?;
    let mut admin = wamn_postgres::connect(database.as_str()).await?;
    let mut seed =
        wamn_postgres::provisioning_transaction::provisioning_transaction(&mut admin).await?;
    sqlx::query("INSERT INTO registry.project (org, id) VALUES ($1, 'alpha'), ($1, 'beta')")
        .bind(org.as_str())
        .execute(&mut *seed)
        .await?;
    sqlx::query("SELECT registry.provision_env($1, 'dev')")
        .bind(org.as_str())
        .execute(&mut *seed)
        .await?;
    sqlx::query(
        "INSERT INTO registry.project_env (org, project, env, secret_name, instance_suffix)
         SELECT org, id, 'dev', 'fixture-only', 'a1b2c3d4' FROM registry.project WHERE org=$1",
    )
    .bind(org.as_str())
    .execute(&mut *seed)
    .await?;
    seed.commit().await?;

    let mut issuer = control_issuer(&system).await?;
    let identity_issuer = &system.identity_issuer;
    let (authenticator, tokens) =
        control_sessions(&mut admin, &mut issuer, identity_issuer, &org, &[principal]).await?;
    let mut projection = wamn_postgres::connect(&control_url).await?;
    let alpha_target = Triple::new(org.clone(), "dev".parse()?, "alpha".parse()?);
    let beta_target = Triple::new(org.clone(), "dev".parse()?, "beta".parse()?);
    let [alpha_db, beta_db] = mirror_databases(&system.postgres, principal).await?;
    let mut mirrors = [
        wamn_postgres::connect(alpha_db.clone()).await?,
        wamn_postgres::connect(beta_db.clone()).await?,
    ];
    let logins = HashMap::from([(alpha_target.clone(), alpha_db), (beta_target, beta_db)]);
    let (client, identity) = identity::start().await?;
    let (address, _server) = serve_control_http_with_projects(
        control_url,
        org,
        identity_issuer,
        authenticator,
        client,
        logins,
    )
    .await?;
    let token = &tokens[0];
    let project_input = r#"[{"request_id":"project-status","value":{"project":"alpha"}}]"#;
    let env_input = r#"[{"request_id":"env-status","value":{"project":"beta","env":"dev"}}]"#;
    let project_deactivate = "POST /wamn_control/project/deactivate";
    let project_activate = "POST /wamn_control/project/activate";
    let env_activate = "POST /wamn_control/env/activate";
    let env_deactivate = "POST /wamn_control/env/deactivate";

    command_status(address, token, env_activate, env_input, "active").await?;
    command_status(
        address,
        token,
        project_deactivate,
        project_input,
        "inactive",
    )
    .await?;
    assert_mirrors(&mut mirrors, [false, true]).await?;

    let alpha = "GET /wamn_control/env/list?project=%22alpha%22";
    let beta = "GET /wamn_control/env/list?project=%22beta%22";
    assert_eq!(request(address, token, alpha, "").await?.0, 403);
    let (status, result) = request(address, token, beta, "").await?;
    assert_eq!(status, 200);
    let envs = result[0]["value"]["envs"]
        .as_array()
        .context("sibling envs")?;
    let dev = envs
        .iter()
        .find(|env| env["name"] == "dev")
        .context("sibling dev env")?;
    assert_eq!(dev["state"], "active");

    let authority = wamn_authentication::administration::read_project_authority(
        &mut projection,
        wamn_authentication::administration::AppTarget {
            org: &alpha_target.org,
            project: &alpha_target.project,
            env: &alpha_target.env,
        },
        &principal,
    )
    .await?
    .context("retained project authority")?;
    assert!(authority.admin);

    command_status(address, token, env_deactivate, env_input, "inactive").await?;
    command_status(address, token, env_activate, env_input, "active").await?;
    assert_mirrors(&mut mirrors, [false, true]).await?;

    command_status(address, token, env_deactivate, env_input, "inactive").await?;
    command_status(address, token, project_activate, project_input, "active").await?;
    assert_mirrors(&mut mirrors, [false, false]).await?;
    assert_eq!(request(address, token, alpha, "").await?.0, 200);
    command_status(address, token, env_activate, env_input, "active").await?;
    assert_mirrors(&mut mirrors, [true, true]).await?;
    identity.finish().await
}

fn control_session_envelope() -> anyhow::Result<wamn_envelope::encryption::Envelope> {
    let mut key = tempfile::NamedTempFile::new_in(env!("CARGO_MANIFEST_DIR"))?;
    key.write_all(&[7; 32])?;
    Ok(wamn_key::from_file(key.path())?)
}

fn control_session_password() -> Password {
    Password::new("control session fixture passphrase".to_owned()).expect("valid fixture password")
}

async fn control_issuer(system: &System) -> anyhow::Result<sqlx::PgConnection> {
    let login = system.declared_login(wamn_role::IDENTITY_ISSUER_ROLE)?;
    let url = system.login_url(login, PASSWORD)?;
    wamn_postgres::connect(url.as_str()).await
}

async fn control_sessions(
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
    let provisioning = PlatformComponent::Provisioning.principal_id();
    let mut tokens = Vec::with_capacity(principals.len());
    for principal in principals {
        let email: String =
            sqlx::query_scalar("SELECT email FROM identity.principal WHERE id = $1")
                .bind(uuid::Uuid::from(*principal))
                .fetch_one(&mut *admin)
                .await?;
        let invitation = issue_invitation(admin, &provisioning, principal).await?;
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
                started_at: session_exchange::unix_seconds().context("current Unix time")?,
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

async fn serve_control_http(
    database: String,
    org: wamn_registry::OrgId,
    identity_issuer: &str,
    authenticator: ControlRouteAuthenticator,
) -> anyhow::Result<(SocketAddr, JoinSet<anyhow::Result<()>>)> {
    let identity = unused_identity_client(&database, identity_issuer)?;
    serve_control_http_with_projects(
        database,
        org,
        identity_issuer,
        authenticator,
        identity,
        HashMap::new(),
    )
    .await
}

async fn serve_control_http_with_projects(
    database: String,
    org: OrgId,
    identity_issuer: &str,
    authenticator: ControlRouteAuthenticator,
    identity: UserClient,
    logins: HashMap<Triple, PgConnectOptions>,
) -> anyhow::Result<(SocketAddr, JoinSet<anyhow::Result<()>>)> {
    let delivery = Arc::new(
        control_delivery(
            database,
            org,
            identity_issuer,
            authenticator,
            identity,
            logins,
        )
        .await?,
    );
    let mut server = JoinSet::new();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let address = listener.local_addr()?;
    server.spawn(async move {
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
    identity: UserClient,
    logins: HashMap<Triple, PgConnectOptions>,
) -> anyhow::Result<HostRouteDelivery> {
    let control = wamn_postgres::pool(&database, 3).await?;
    let kubernetes = wamn_kubernetes_client::client::KubernetesApi::from_config(
        kube::Config::new("http://127.0.0.1:1".parse()?),
    )?;
    let mut project_logins =
        crate::project_login::ProjectLogins::new(kubernetes.clone(), control.clone(), org.clone());
    project_logins.test_logins = logins;
    let writer = wamn_postgres::connect(&database).await?;
    Ok(HostRouteDelivery::new(HostRouteHandlers {
        logins: Arc::new(project_logins),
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
        operation_jobs: kubernetes,
        registry_token_metadata: false,
        connection_health: crate::connection_health::ConnectionHealth::new(Arc::new(
            wamn_http::transport::HttpTransport::new()?,
        )),
        oauth: None,
    }))
}

fn unused_identity_client(database: &str, issuer: &str) -> anyhow::Result<UserClient> {
    let database = url::Url::parse(database)?;
    let certificate = database
        .query_pairs()
        .find_map(|(name, value)| (name == "sslrootcert").then_some(value))
        .context("test database trust certificate")?;
    UserClient::new(
        issuer,
        Path::new(certificate.as_ref()),
        Path::new(TOKEN_PATH),
    )
}

struct OAuthRefreshFixture {
    database: wamn_test_infrastructure::database::Project,
    connection: uuid::Uuid,
    principal: PrincipalId,
}

impl OAuthRefreshFixture {
    async fn install() -> anyhow::Result<Self> {
        let database = wamn_test_infrastructure::database::project().await?;
        let mut admin = database.admin().await?;
        let mut tx =
            wamn_postgres::provisioning_transaction::provisioning_transaction(&mut admin).await?;
        let principal: uuid::Uuid = sqlx::query_scalar(
            r#"INSERT INTO platform."user" (id, issuer, sub, type, email)
               VALUES (uuidv7(), 'wamn', 'oauth-refresh', 'service', 'oauth-refresh@fixture.invalid')
               RETURNING id"#,
        )
        .fetch_one(&mut *tx)
        .await?;
        let connection = sqlx::query_scalar(
            "INSERT INTO platform.connection(name,integration_type,auth_type,target_id,active_generation,service_principal_id)
             VALUES ('billing','http','oauth2_client_credentials',uuidv7(),1,$1)
             RETURNING id",
        )
        .bind(principal)
        .fetch_one(&mut *tx)
        .await?;
        sqlx::query(
            "INSERT INTO platform.connection_generation(connection_id,generation) VALUES ($1,1),($1,2)",
        )
        .bind(connection)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(Self {
            database,
            connection,
            principal: PrincipalId::from(principal),
        })
    }

    fn host(
        &self,
    ) -> anyhow::Result<(
        Arc<wamn_postgres::WamnPostgres>,
        wamn_connection::connection_facts::ConnectionFacts,
    )> {
        use wamn_connection::{
            connection_credentials::ConnectionCredentials, connection_facts::ConnectionFacts,
        };
        use wamn_identity_protocol::AuthorityClass;
        use wamn_postgres::{
            ClassCredentials, ProjectConfig, StaticCredentialProvider, WamnPostgres,
        };

        let project: wamn_registry::ProjectId = "billing".parse()?;
        let env = "dev".parse()?;
        let org = "acme".parse()?;
        let key = wamn_registry::name::project_env_key(&org, &project, &env);
        let url = self.database.login_url(wamn_role::PLATFORM_LOGIN)?;
        let mut provider = StaticCredentialProvider::default();
        provider.insert(
            project.clone(),
            ProjectConfig {
                credentials: ClassCredentials::default()
                    .with_class(AuthorityClass::Platform, url.as_str()),
                guest_pool_max_size: 1,
                platform_pool_max_size: 1,
                wait_timeout_ms: 5_000,
                statement_timeout_ms: 5_000,
            },
        );
        let database = Arc::new(WamnPostgres::with_provider(Arc::new(provider)));
        let facts = ConnectionFacts::new(
            Arc::new(ConnectionCredentials::for_org(&org, None)),
            &database,
            &key,
            &project,
            &env,
        );
        Ok((database, facts))
    }

    fn request<'a>(
        &self,
        facts: &'a wamn_connection::connection_facts::ConnectionFacts,
        generation: i64,
    ) -> wamn_connection::oauth_token::Request<'a> {
        wamn_connection::oauth_token::Request {
            reader: facts.reader(),
            principal: self.principal,
            project: facts.project(),
            env: facts.env(),
            connection: self.connection,
            generation,
            authorization_code: false,
            deadline: tokio::time::Instant::now() + Duration::from_secs(5),
            rejected: None,
        }
    }

    async fn elapse_lease(&self) -> anyhow::Result<()> {
        let mut admin = self.database.admin().await?;
        let result = sqlx::query(
            "UPDATE platform.oauth_token SET refresh_lease_until=clock_timestamp()-interval '1 second'
             WHERE connection_id=$1 AND refresh_lease_until>clock_timestamp()",
        )
        .bind(self.connection)
        .execute(&mut admin)
        .await?;
        anyhow::ensure!(
            result.rows_affected() == 1,
            "the provider's lease committed"
        );
        Ok(())
    }
}

#[derive(Default)]
struct OAuthProvider(std::sync::atomic::AtomicUsize);

impl OAuthProvider {
    fn fetch(&self) -> wamn_connection::oauth_token::Fetched {
        let call = self.0.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        wamn_connection::oauth_token::Fetched {
            token: wamn_connection::oauth_token::Token {
                access_token: Some(format!("fixture-access-token-{call}")),
                refresh_token: None,
            },
            expires_in: Some(600),
        }
    }

    fn calls(&self) -> usize {
        self.0.load(std::sync::atomic::Ordering::Relaxed)
    }
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn oauth_refresh_records_attempts_and_serializes_hosts() -> anyhow::Result<()> {
    use wamn_connection::oauth_token;
    use wamn_identity_protocol::AuthorityClass;

    let fixture = OAuthRefreshFixture::install().await?;
    let (first_db, first) = fixture.host()?;
    let (_second_db, second) = fixture.host()?;
    let first_key = control_session_envelope()?;
    let second_key = control_session_envelope()?;

    let failed = oauth_token::get(fixture.request(&first, 1), &first_key, |_| async {
        anyhow::bail!("provider refused the fixture request");
    })
    .await;
    assert!(failed.is_err());
    let cooling = oauth_token::get(fixture.request(&second, 1), &second_key, |_| async {
        panic!("the second host called the provider during back-off");
    })
    .await;
    assert!(cooling.is_err());

    let mut admin = fixture.database.admin().await?;
    let mut tx =
        wamn_postgres::provisioning_transaction::provisioning_transaction(&mut admin).await?;
    sqlx::query("UPDATE platform.connection SET active_generation=2 WHERE id=$1")
        .bind(fixture.connection)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;

    let provider = OAuthProvider::default();
    let (entered, waiting) = tokio::sync::oneshot::channel();
    let (resume, blocked) = tokio::sync::oneshot::channel();
    let first_refresh = oauth_token::get(fixture.request(&first, 2), &first_key, |_| async {
        let token = provider.fetch();
        // The provider can use the only connection in the host's platform pool during a refresh.
        let (mut pool_slot, _) = tokio::time::timeout(
            Duration::from_secs(1),
            first_db.checkout_platform(first.project(), AuthorityClass::Platform),
        )
        .await??;
        sqlx::query("SELECT id FROM platform.connection WHERE id=$1 FOR NO KEY UPDATE NOWAIT")
            .bind(fixture.connection)
            .fetch_one(&mut *pool_slot)
            .await?;
        drop(pool_slot);
        entered.send(()).expect("second host is waiting to start");
        blocked.await?;
        Ok(token)
    });
    let second_refresh = async {
        waiting.await.context("first host reached provider work")?;
        let mut refresh = std::pin::pin!(oauth_token::get(
            fixture.request(&second, 2),
            &second_key,
            |_| async { Ok(provider.fetch()) },
        ));
        tokio::select! {
            result = &mut refresh => anyhow::bail!("second host completed before the first: {result:?}"),
            () = tokio::time::sleep(Duration::from_millis(250)) => {},
        }
        resume.send(()).expect("first provider is still in flight");
        Ok::<_, anyhow::Error>(refresh.await?)
    };
    let (first_token, second_token) = tokio::join!(first_refresh, second_refresh);
    assert_eq!(first_token?.token, second_token?.token);
    assert_eq!(provider.calls(), 1);
    let events: Vec<(i64, String)> = sqlx::query_as(
        "SELECT generation,outcome FROM platform.connection_event
         WHERE connection_id=$1 AND event_type='token_refresh' ORDER BY id",
    )
    .bind(fixture.connection)
    .fetch_all(&mut admin)
    .await?;
    assert_eq!(events, [(1, "failed".into()), (2, "succeeded".into())]);
    Ok(())
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn oauth_refresh_recovers_after_a_claimant_crashes() -> anyhow::Result<()> {
    use wamn_connection::oauth_token;

    let fixture = OAuthRefreshFixture::install().await?;
    let (_first_db, first) = fixture.host()?;
    let (_second_db, second) = fixture.host()?;
    let envelope = control_session_envelope()?;
    let provider = OAuthProvider::default();
    let (entered, waiting) = tokio::sync::oneshot::channel();
    {
        let mut crashing = std::pin::pin!(oauth_token::get(
            fixture.request(&first, 1),
            &envelope,
            |_| async {
                provider.fetch();
                entered.send(()).expect("test is waiting for the claim");
                std::future::pending().await
            },
        ));
        tokio::select! {
            result = &mut crashing => anyhow::bail!("first provider should be in flight: {result:?}"),
            ready = waiting => ready?,
        }
    }
    // Advance the stored expiry to avoid waiting through the full production lease.
    fixture.elapse_lease().await?;
    let result = oauth_token::get(fixture.request(&second, 1), &envelope, |_| async {
        Ok(provider.fetch())
    })
    .await?;
    assert_eq!(result.token, "fixture-access-token-1");
    Ok(())
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn oauth_refresh_stale_lease_cannot_overwrite_a_newer_token() -> anyhow::Result<()> {
    use wamn_connection::oauth_token;

    let fixture = OAuthRefreshFixture::install().await?;
    let (_first_db, first) = fixture.host()?;
    let (_second_db, second) = fixture.host()?;
    let envelope = control_session_envelope()?;
    let provider = OAuthProvider::default();
    let (entered, waiting) = tokio::sync::oneshot::channel();
    let (resume, blocked) = tokio::sync::oneshot::channel();
    let stale = oauth_token::get(fixture.request(&first, 1), &envelope, |_| async {
        let token = provider.fetch();
        entered.send(()).expect("successor is waiting to start");
        blocked.await?;
        Ok(token)
    });
    let successor = async {
        waiting.await?;
        fixture.elapse_lease().await?;
        let token = oauth_token::get(fixture.request(&second, 1), &envelope, |_| async {
            Ok(provider.fetch())
        })
        .await?;
        resume.send(()).expect("first provider is still in flight");
        Ok::<_, anyhow::Error>(token)
    };
    let (stale, newer) = tokio::join!(stale, successor);
    let newer = newer?;
    assert!(stale.is_err());
    let kept = oauth_token::get(fixture.request(&second, 1), &envelope, |_| async {
        panic!("the stored successor token should still be usable");
    })
    .await?;
    assert_eq!(kept.token, newer.token);
    Ok(())
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn oauth_callback_records_a_provider_refusal_without_consuming_state() -> anyhow::Result<()> {
    use crate::control_route::oauth_authorization::Authorization;

    let fixture = wamn_test_infrastructure::database::project().await?;
    let mut admin = fixture.admin().await?;
    let mut tx =
        wamn_postgres::provisioning_transaction::provisioning_transaction(&mut admin).await?;
    let connection: uuid::Uuid = sqlx::query_scalar(
        "INSERT INTO platform.connection(name,integration_type,auth_type,target_id,active_generation,service_principal_id)
         VALUES ('orders','http','oauth2_authorization_code',uuidv7(),1,uuidv7())
         RETURNING id",
    )
    .fetch_one(&mut *tx)
    .await?;
    sqlx::query(
        "INSERT INTO platform.connection_generation(connection_id,generation) VALUES ($1,1)",
    )
    .bind(connection)
    .execute(&mut *tx)
    .await?;
    let state = "billing/dev/fixture-state";
    let principal: uuid::Uuid = sqlx::query_scalar(
        r#"INSERT INTO platform."user" (id, issuer, sub, type, email)
           VALUES (uuidv7(), 'https://fixture.invalid', 'oauth-owner', 'user', 'oauth-owner@fixture.invalid')
           RETURNING id"#,
    )
    .fetch_one(&mut *tx)
    .await?;
    sqlx::query(
        "INSERT INTO platform.oauth_authorization
             (state,connection_id,generation,code_verifier,wrapped_key,nonce,key_id,created_by,expires_at)
         VALUES ($1,$2,1,'fixture','fixture','fixture','fixture',$3,clock_timestamp()+interval '10 minutes')",
    )
    .bind(state)
    .bind(connection)
    .bind(principal)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;

    let authorization = Authorization::new("https://control.example.invalid", None)?;
    let envelope = control_session_envelope()?;
    let login = fixture.login_url(wamn_role::PLATFORM_LOGIN)?;
    let login = wamn_postgres::connect_options(login.as_str()).await?;
    let platform = sqlx::PgConnection::connect_with(&login).await?;
    let reply = authorization
        .callback(
            &login,
            platform,
            &envelope,
            "acme--dev",
            &format!("state={state}&error=access_denied&error_description=provider+details"),
        )
        .await;
    assert!(reply.is_err());

    let mut platform = sqlx::PgConnection::connect_with(&login).await?;
    let row: (String, uuid::Uuid) = sqlx::query_as(
        "SELECT outcome,principal_id FROM platform.connection_event
         WHERE connection_id=$1 AND event_type='oauth_callback'",
    )
    .bind(connection)
    .fetch_one(&mut platform)
    .await?;
    assert_eq!(row, ("refused".into(), principal));
    let pending: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT FROM platform.oauth_authorization WHERE state=$1)",
    )
    .bind(state)
    .fetch_one(&mut platform)
    .await?;
    assert!(pending);
    Ok(())
}
