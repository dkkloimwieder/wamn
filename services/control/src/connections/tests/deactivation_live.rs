//! Connection administration against the installed project schema.

use std::sync::Arc;

use crate::connections::{
    administration::{ConnectionLookup, Outcome, configure, read_system_facts, request_target},
    project::{Administration, CopySource, SystemFacts, TestContext, copy_source},
};
use crate::control_route::integration::ProjectOperation;
use serde_json::{Value, json};
use sqlx::PgConnection;
use uuid::Uuid;
use wamn_app::native_routes::Refusal;
use wamn_connection::administration::ConnectionError;
use wamn_connection::connection_credentials::{decrypt_credential, read_encrypted_credential};
use wamn_envelope::encryption::Envelope;
use wamn_identity_protocol::PlatformComponent;
use wamn_postgres::advisory_lock::{try_env_lock, unlock_all_advisory_locks};
use wamn_postgres::provisioning_transaction::provisioning_transaction;
use wamn_registry::OrgId;
use wamn_routes::{HostOperation, HostRouteSet, host_wire::DeclaredRefusal};
use wamn_test_infrastructure::database;

pub(crate) async fn command(
    project: &mut PgConnection,
    system: &mut PgConnection,
    envelope: &Arc<Envelope>,
    operation: HostOperation,
    payload: Value,
    source: Option<CopySource>,
) -> Result<Outcome, Refusal> {
    command_with_envelope(project, system, operation, payload, source, async || {
        Ok(Arc::clone(envelope))
    })
    .await
}

async fn command_with_envelope(
    project: &mut PgConnection,
    system: &mut PgConnection,
    operation: HostOperation,
    payload: Value,
    source: Option<CopySource>,
    envelope: impl AsyncFnOnce() -> Result<Arc<Envelope>, Refusal>,
) -> Result<Outcome, Refusal> {
    let org = "acme".parse::<OrgId>().expect("fixture org");
    let target = request_target(operation, payload)?;
    let env = target
        .env
        .as_ref()
        .expect("connection routes name an environment");
    let attachment = HostRouteSet::Control
        .attachments()
        .find_map(|(_, attachment)| (attachment.route.operation == operation).then_some(attachment))
        .expect("control connection route");
    let caller = wamn_test_infrastructure::identity::platform_principal_id(
        system,
        &PlatformComponent::Provisioning.principal_name(),
    )
    .await
    .map_err(|error| Refusal::Failed(error.into()))?;
    ProjectOperation {
        attachment,
        caller: &caller,
        org: &org,
        env,
        name: target.name,
        before: target.before,
        write: target.write,
    }
    .execute(project, system, source, &mut None, envelope)
    .await
}

pub(crate) fn command_error(refusal: Refusal) -> anyhow::Error {
    match refusal {
        Refusal::Failed(error) => error.context("control connection operation"),
        refusal => anyhow::anyhow!("control connection operation: {refusal:?}"),
    }
}

async fn credentials(project: &mut PgConnection, id: Uuid) -> sqlx::Result<Vec<Uuid>> {
    sqlx::query_scalar("SELECT id FROM platform.credential WHERE connection_id=$1 ORDER BY id")
        .bind(id)
        .fetch_all(project)
        .await
}

async fn generations(
    project: &mut PgConnection,
    id: Uuid,
) -> sqlx::Result<Vec<(i64, Option<Uuid>)>> {
    sqlx::query_as(
        "SELECT generation,credential_id FROM platform.connection_generation
         WHERE connection_id=$1 ORDER BY generation",
    )
    .bind(id)
    .fetch_all(project)
    .await
}

async fn is_active(project: &mut PgConnection, id: Uuid) -> sqlx::Result<bool> {
    sqlx::query_scalar("SELECT active FROM platform.connection WHERE id=$1")
        .bind(id)
        .fetch_one(project)
        .await
}

pub(crate) async fn check_edge_refusals(
    client: &mut PgConnection,
    admin: &mut PgConnection,
    envelope: &Arc<Envelope>,
) -> anyhow::Result<()> {
    use anyhow::Context as _;
    let device = || json!({"project":"billing","env":"dev","name":"printer"});
    let error = copy_source(client, "printer")
        .await
        .expect_err("edge copy source");
    assert!(
        matches!(crate::control_route::integration::connection_refusal(error),Refusal::Declared(error) if matches!(*error,DeclaredRefusal::InvalidInput{message:Some(_),..}))
    );
    let mut credential = device();
    credential["credential"] = json!("{}");
    let mut copy = device();
    copy["source_env"] = json!("other");
    for (route, input) in [
        (
            HostOperation::ConnectionWrite,
            json!({"project":"billing","env":"dev","name":"new","integration_type":"edge","auth_type":"none","parameters":{}}),
        ),
        (
            HostOperation::ConnectionWrite,
            json!({"project":"billing","env":"dev","name":"printer","integration_type":"http","auth_type":"none","parameters":{}}),
        ),
        (HostOperation::ConnectionCopy, copy),
        (HostOperation::ConnectionSetCredential, credential.clone()),
        (HostOperation::ConnectionActivate, credential),
    ] {
        let result = command(client, admin, envelope, route, input, None).await;
        assert!(
            matches!(result,Err(Refusal::Declared(error)) if matches!(*error,DeclaredRefusal::InvalidInput{..}))
        );
    }
    let error = candidate(client, admin, "dev", "printer")
        .await
        .err()
        .context("accepted edge test")?;
    assert!(
        matches!(crate::control_route::integration::connection_refusal(error.downcast()?),Refusal::Declared(error) if matches!(*error,DeclaredRefusal::InvalidInput{message:Some(_),..}))
    );
    Ok(())
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn deactivation_keeps_history_and_activation_writes_a_fresh_generation() -> anyhow::Result<()>
{
    let project = database::project().await?;
    let system = database::system().await?;
    let platform = project.login_url(wamn_role::PLATFORM_LOGIN)?;
    let mut platform = wamn_postgres::connect(platform.as_str()).await?;
    let mut project = project.admin().await?;
    let mut system = system.admin().await?;
    let envelope = Arc::new(wamn_key::from_secret(&[7; 32])?);
    let mut tx = provisioning_transaction(&mut project).await?;
    let id: Uuid = sqlx::query_scalar(
        "INSERT INTO platform.connection(name,integration_type,auth_type,target_id,active_generation,service_principal_id)
         VALUES ('invoices','http','oauth2_authorization_code',uuidv7(),1,uuidv7()) RETURNING id",
    )
    .fetch_one(&mut *tx)
    .await?;
    sqlx::query(
        "INSERT INTO platform.connection_generation(connection_id,generation,parameters)
         VALUES ($1,1,$2)",
    )
    .bind(id)
    .bind(json!({
        "primary-authority":"https://api.example.invalid",
        "tls-verification":"verify-authority",
        "auth":{"client_id":"test-client","authorize_url":"https://api.example.invalid/authorize","token_url":"https://api.example.invalid/token","scopes":[]}
    }))
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;

    let request = || json!({"project":"billing","env":"dev","name":"invoices"});
    for key in ["older fixture value", "current fixture value"] {
        let mut candidate = request();
        candidate["credential"] = json!(json!({"client_secret":key}).to_string());
        command(
            &mut project,
            &mut system,
            &envelope,
            HostOperation::ConnectionSetCredential,
            candidate,
            None,
        )
        .await
        .map_err(command_error)?;
    }
    let saved_credentials = credentials(&mut project, id).await?;
    for credential in &saved_credentials {
        assert!(
            read_encrypted_credential(&mut platform, *credential)
                .await?
                .is_some()
        );
    }
    let saved_generations = generations(&mut project, id).await?;
    let active_generation = saved_generations.last().unwrap().0;
    let mut tx = provisioning_transaction(&mut project).await?;
    sqlx::query(
        "INSERT INTO platform.oauth_token(connection_id,ciphertext,nonce,wrapped_key,key_id,expires_at,updated_at)
         VALUES ($1,decode('01','hex'),decode('02','hex'),decode('03','hex'),'fixture',now(),now())",
    )
    .bind(id)
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "INSERT INTO platform.oauth_authorization(state,connection_id,generation,code_verifier,wrapped_key,nonce,key_id,created_by,expires_at)
         VALUES ('fixture',$1,$2,decode('01','hex'),decode('02','hex'),decode('03','hex'),'fixture',wamn_authority.current_principal_id(),now())",
    )
    .bind(id)
    .bind(active_generation)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;

    command(
        &mut project,
        &mut system,
        &envelope,
        HostOperation::ConnectionDeactivate,
        request(),
        None,
    )
    .await
    .map_err(command_error)?;
    assert!(!is_active(&mut project, id).await?);
    assert_eq!(credentials(&mut project, id).await?, saved_credentials);
    for credential in &saved_credentials {
        assert!(
            read_encrypted_credential(&mut platform, *credential)
                .await?
                .is_none()
        );
    }
    assert_eq!(generations(&mut project, id).await?, saved_generations);
    let oauth_exists: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT FROM platform.oauth_token WHERE connection_id=$1)
             OR EXISTS (SELECT FROM platform.oauth_authorization WHERE connection_id=$1)",
    )
    .bind(id)
    .fetch_one(&mut project)
    .await?;
    assert!(!oauth_exists);

    let refused = command(
        &mut project,
        &mut system,
        &envelope,
        HostOperation::ConnectionActivate,
        request(),
        None,
    )
    .await
    .unwrap_err();
    assert!(matches!(
        refused,
        Refusal::Declared(refusal)
            if matches!(refusal.as_ref(), DeclaredRefusal::InvalidInput { field, .. } if field == "credential")
    ));

    let replacement = json!({"client_secret":"replacement fixture value"}).to_string();
    let mut candidate = request();
    candidate["credential"] = json!(replacement);
    command(
        &mut project,
        &mut system,
        &envelope,
        HostOperation::ConnectionActivate,
        candidate,
        None,
    )
    .await
    .map_err(command_error)?;
    assert!(is_active(&mut project, id).await?);
    let (generation, credential) = generations(&mut project, id).await?.pop().unwrap();
    let credential = credential.unwrap();
    assert_eq!(generation, active_generation + 1);
    assert!(!saved_credentials.contains(&credential));
    let encrypted = read_encrypted_credential(&mut platform, credential)
        .await?
        .expect("the host login can read the saved credential");
    let value = decrypt_credential(&envelope, credential, &encrypted).await?;
    let matches = value.expose() == replacement;
    assert!(matches, "decrypted credential differs from the saved value");
    let mut tx = provisioning_transaction(&mut project).await?;
    let mut administration = Administration::new(&mut tx);
    let Outcome::Events { events, .. } = configure(
        &mut administration,
        &SystemFacts::default(),
        HostOperation::ConnectionEvents,
        Some("invoices"),
        None,
    )
    .await?
    else {
        panic!("expected connection events");
    };
    assert_eq!(
        events
            .iter()
            .map(|event| (
                event.event_type.as_str(),
                event.outcome.as_str(),
                event.generation
            ))
            .collect::<Vec<_>>(),
        [
            ("activate", "succeeded", generation),
            ("deactivate", "succeeded", active_generation),
            ("credential_change", "succeeded", active_generation),
            ("credential_change", "succeeded", active_generation - 1),
        ]
    );
    let Outcome::Events { events: older, .. } = configure(
        &mut administration,
        &SystemFacts::default(),
        HostOperation::ConnectionEvents,
        Some("invoices"),
        Some(&events[1].id),
    )
    .await?
    else {
        panic!("expected the next page of connection events");
    };
    assert!(
        older
            .iter()
            .map(|event| &event.id)
            .eq(events[2..].iter().map(|event| &event.id))
    );
    tx.rollback().await?;

    let mut tx = provisioning_transaction(&mut project).await?;
    let plain_id: Uuid = sqlx::query_scalar(
        "INSERT INTO platform.connection(name,integration_type,auth_type,target_id,active_generation,service_principal_id)
         VALUES ('plain','http','none',uuidv7(),1,uuidv7()) RETURNING id",
    )
    .fetch_one(&mut *tx)
    .await?;
    sqlx::query("INSERT INTO platform.connection_generation(connection_id,generation,parameters) VALUES ($1,1,$2)")
        .bind(plain_id)
        .bind(json!({"primary-authority":"api.example.invalid","tls-verification":"verify-authority"}))
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;

    let plain = || json!({"project":"billing","env":"dev","name":"plain"});
    command(
        &mut project,
        &mut system,
        &envelope,
        HostOperation::ConnectionDeactivate,
        plain(),
        None,
    )
    .await
    .map_err(command_error)?;
    command(
        &mut project,
        &mut system,
        &envelope,
        HostOperation::ConnectionActivate,
        plain(),
        None,
    )
    .await
    .map_err(command_error)?;
    assert!(is_active(&mut project, plain_id).await?);
    let (generation, credential) = generations(&mut project, plain_id).await?.pop().unwrap();
    assert!(generation > 1 && credential.is_none());
    Ok(())
}

async fn insert_file(tx: &mut sqlx::PgConnection, store: Uuid) -> sqlx::Result<()> {
    let id = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO platform.file(id,app,connection_id,name,media_type,size,sha256,blob_key)
         VALUES ($1,'probe',$2,'file','text/plain',0,$3,$4)",
    )
    .bind(id)
    .bind(store)
    .bind(wamn_digest::bytes_sha256(b"").to_string())
    .bind(format!("_wamn_files/live/{id}"))
    .execute(tx)
    .await?;
    Ok(())
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn deactivated_store_refuses_new_files() -> anyhow::Result<()> {
    let database = database::project().await?;
    let mut project = database.admin().await?;
    let mut system = database.admin().await?;
    let mut tx = provisioning_transaction(&mut project).await?;
    let store_id = sqlx::query_scalar(
        "WITH store AS (
             INSERT INTO platform.connection(name,integration_type,auth_type,target_id,active_generation,service_principal_id)
             VALUES ('files','gcs','none',uuidv7(),1,uuidv7()) RETURNING id
         )
         INSERT INTO platform.connection_generation(connection_id,generation,parameters)
         SELECT id,1,$1 FROM store RETURNING connection_id",
    )
    .bind(json!({"provider":"gcs","container":"wamn-test","prefix":"files"}))
    .fetch_one(&mut *tx)
    .await?;
    insert_file(&mut tx, store_id).await?;
    tx.commit().await?;

    command(
        &mut project,
        &mut system,
        &Arc::new(wamn_key::from_secret(&[7; 32])?),
        HostOperation::ConnectionDeactivate,
        json!({"project":"billing","env":"dev","name":"files"}),
        None,
    )
    .await
    .map_err(command_error)?;

    let mut tx = provisioning_transaction(&mut project).await?;
    let error = insert_file(&mut tx, store_id).await.unwrap_err();
    assert!(
        error
            .as_database_error()
            .is_some_and(sqlx::error::DatabaseError::is_check_violation)
    );
    tx.rollback().await?;
    Ok(())
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn connection_write_refuses_while_deployment_holds_env_lock() -> anyhow::Result<()> {
    let database = database::project().await?;
    let mut deployment = database.admin().await?;
    let mut setup = database.admin().await?;
    let login = database.login_url(wamn_role::PLATFORM_LOGIN)?;
    let mut control = wamn_postgres::connect(login.as_str()).await?;
    let mut observer = database::observer(&database.postgres, &database.database).await?;
    let system = database::system().await?;
    let mut system = system.admin().await?;
    let org = "acme".parse()?;
    let env = "dev".parse()?;
    let name = "server";
    let old_header = "X-Original-Key";
    let new_header = "X-Updated-Key";
    let envelope = Arc::new(wamn_key::from_secret(&[7; 32])?);
    api_key_connection(&mut setup, &mut system, &envelope, "dev", name, old_header).await?;

    let payload = || {
        json!({
            "project": "billing", "env": env, "name": name,
            "integration_type": "http", "auth_type": "api_key",
            "parameters": {
                "primary-authority": "https://api.example.invalid",
                "tls-verification": "verify-authority",
                "auth": {"in": "header", "name": new_header}
            }
        })
    };
    let saved_header = || {
        sqlx::query_scalar::<_, String>(
            "SELECT g.parameters #>> '{auth,name}'
               FROM platform.connection c
               JOIN platform.connection_generation g
                 ON (g.connection_id, g.generation) = (c.id, c.active_generation)
              WHERE c.name = $1",
        )
        .bind(name)
    };

    assert!(try_env_lock(&mut deployment, &org, &env).await?);
    let refusal = command(
        &mut control,
        &mut system,
        &envelope,
        HostOperation::ConnectionWrite,
        payload(),
        None,
    )
    .await
    .expect_err("the deployment holds the environment lock");
    assert!(matches!(
        refusal,
        Refusal::Declared(refusal)
            if matches!(refusal.as_ref(), DeclaredRefusal::DeploymentInProgress { field } if field == "env")
    ));
    assert_eq!(saved_header().fetch_one(&mut observer).await?, old_header);

    unlock_all_advisory_locks(&mut deployment).await?;
    command(
        &mut control,
        &mut system,
        &envelope,
        HostOperation::ConnectionWrite,
        payload(),
        None,
    )
    .await
    .map_err(command_error)?;
    assert_eq!(saved_header().fetch_one(&mut observer).await?, new_header);
    Ok(())
}

async fn api_key_connection(
    project: &mut PgConnection,
    system: &mut PgConnection,
    envelope: &Arc<Envelope>,
    env: &str,
    name: &str,
    header: &str,
) -> anyhow::Result<()> {
    let mut tx = provisioning_transaction(project).await?;
    sqlx::query(
        "WITH saved AS (
             INSERT INTO platform.connection(name,integration_type,auth_type,target_id,active_generation,service_principal_id)
             VALUES ($1,'http','api_key',uuidv7(),1,uuidv7()) RETURNING id
         )
         INSERT INTO platform.connection_generation(connection_id,generation,parameters)
         SELECT id,1,$2 FROM saved",
    )
    .bind(name)
    .bind(json!({
        "primary-authority": "https://api.example.invalid",
        "tls-verification": "verify-authority",
        "auth": {"in": "header", "name": header}
    }))
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;

    command(
        project,
        system,
        envelope,
        HostOperation::ConnectionSetCredential,
        json!({
            "project": "billing", "env": env, "name": name,
            "credential": json!({"key": Uuid::new_v4()}).to_string()
        }),
        None,
    )
    .await
    .map_err(command_error)?;
    Ok(())
}

async fn candidate(
    project: &mut PgConnection,
    system: &mut PgConnection,
    env: &str,
    name: &str,
) -> anyhow::Result<TestContext> {
    let caller = wamn_test_infrastructure::identity::platform_principal_id(
        system,
        &PlatformComponent::Provisioning.principal_name(),
    )
    .await?;
    let facts = read_system_facts(
        system,
        project,
        caller,
        &"acme".parse()?,
        &env.parse()?,
        HostOperation::ConnectionTest,
        ConnectionLookup {
            name: Some(name),
            creation: None,
        },
    )
    .await?;
    let mut tx = wamn_identity::identity::transaction::read_connection(project, &caller).await?;
    let mut database = Administration::new(&mut tx);
    let outcome = configure(
        &mut database,
        &facts,
        HostOperation::ConnectionTest,
        Some(name),
        None,
    )
    .await;
    tx.rollback().await?;
    let Outcome::Test(context) = outcome? else {
        panic!("expected connection test context");
    };
    Ok(context)
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn connection_copy_keeps_the_destination_credential() -> anyhow::Result<()> {
    let source = database::project().await?;
    let destination = database::project().await?;
    let system = database::system().await?;
    let mut stored = database::observer(&destination.postgres, &destination.database).await?;
    let login = destination.login_url(wamn_role::PLATFORM_LOGIN)?;
    let mut observer = wamn_postgres::connect(login.as_str()).await?;
    let login = source.login_url(wamn_role::PLATFORM_LOGIN)?;
    let mut source_observer = wamn_postgres::connect(login.as_str()).await?;
    let mut source = source.admin().await?;
    let mut destination = destination.admin().await?;
    let mut system = system.admin().await?;
    let envelope = Arc::new(wamn_key::from_secret(&[7; 32])?);
    let name = "server";
    api_key_connection(
        &mut source,
        &mut system,
        &envelope,
        "alpha",
        name,
        "X-Alpha-Key",
    )
    .await?;
    api_key_connection(
        &mut destination,
        &mut system,
        &envelope,
        "beta",
        name,
        "X-Beta-Key",
    )
    .await?;

    let expected = candidate(&mut source_observer, &mut system, "alpha", name).await?;
    let before = candidate(&mut observer, &mut system, "beta", name).await?;
    let destination_id = before.credential_id.expect("destination credential");
    assert_ne!(
        expected.credential_id.expect("source credential"),
        destination_id
    );
    let caller = wamn_test_infrastructure::identity::platform_principal_id(
        &mut system,
        &PlatformComponent::Provisioning.principal_name(),
    )
    .await?;
    let mut tx =
        wamn_identity::identity::transaction::read_connection(&mut source_observer, &caller)
            .await?;
    let source = copy_source(&mut tx, name)
        .await?
        .expect("source generation");
    tx.rollback().await?;
    assert_ne!(before.parameters, expected.parameters);
    command(
        &mut observer,
        &mut system,
        &envelope,
        HostOperation::ConnectionCopy,
        json!({"project":"billing","env":"beta","name":name,"source_env":"alpha"}),
        Some(source),
    )
    .await
    .map_err(command_error)?;

    let copied = candidate(&mut observer, &mut system, "beta", name).await?;
    assert_eq!(copied.parameters, expected.parameters);
    assert_eq!(copied.credential_id, Some(destination_id));
    assert!(
        read_encrypted_credential(&mut stored, destination_id)
            .await?
            .is_some()
    );
    Ok(())
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn deactivation_refuses_only_the_selected_connection() -> anyhow::Result<()> {
    let project = database::project().await?;
    let system = database::system().await?;
    let mut stored = database::observer(&project.postgres, &project.database).await?;
    let login = project.login_url(wamn_role::PLATFORM_LOGIN)?;
    let mut observer = wamn_postgres::connect(login.as_str()).await?;
    let mut project = project.admin().await?;
    let mut system = system.admin().await?;
    let envelope = Arc::new(wamn_key::from_secret(&[7; 32])?);
    for name in ["retiring", "unrelated"] {
        api_key_connection(
            &mut project,
            &mut system,
            &envelope,
            "dev",
            name,
            "X-Test-Key",
        )
        .await?;
    }
    let previous = candidate(&mut observer, &mut system, "dev", "unrelated")
        .await?
        .credential_id
        .expect("unrelated credential");

    command(
        &mut observer,
        &mut system,
        &envelope,
        HostOperation::ConnectionDeactivate,
        json!({"project":"billing","env":"dev","name":"retiring"}),
        None,
    )
    .await
    .map_err(command_error)?;

    let refusal = candidate(&mut observer, &mut system, "dev", "retiring")
        .await
        .expect_err("the selected connection is inactive");
    let refusal = refusal.downcast_ref::<ConnectionError>().unwrap();
    assert_eq!(
        (refusal.code, refusal.field),
        ("connection_inactive", "connection")
    );
    let unrelated = candidate(&mut observer, &mut system, "dev", "unrelated").await?;
    assert_eq!(unrelated.credential_id, Some(previous));
    assert!(
        read_encrypted_credential(&mut stored, previous)
            .await?
            .is_some()
    );
    Ok(())
}

async fn logging_control(
    project: &database::Project,
    system: &mut PgConnection,
) -> anyhow::Result<PgConnection> {
    let mut tx = provisioning_transaction(system).await?;
    sqlx::query(
        "INSERT INTO registry.env(org,env,namespace,target_id)
         SELECT 'acme','dev','acme--dev',id FROM registry.target WHERE name='cloud'",
    )
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    let login = project.login_url(wamn_role::PLATFORM_LOGIN)?;
    wamn_postgres::connect(login.as_str()).await
}

fn logging_target() -> Value {
    json!({"project":"billing","env":"dev","name":"server"})
}

fn logging_write() -> Value {
    let mut request = logging_target();
    request["integration_type"] = json!("http");
    request["auth_type"] = json!("api_key");
    request["parameters"] = json!({
        "primary-authority":"https://api.example.invalid",
        "tls-verification":"verify-authority",
        "auth":{"in":"header","name":"X-Test-Key"}
    });
    request
}

fn logging_create() -> Value {
    let mut request = logging_write();
    request["credential"] = json!({"key": Uuid::new_v4()}).to_string().into();
    request
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn connection_logging_defaults_and_partial_writes() -> anyhow::Result<()> {
    let project = database::project().await?;
    let system = database::system().await?;
    let mut system = system.admin().await?;
    let mut control = logging_control(&project, &mut system).await?;
    let envelope = Arc::new(wamn_key::from_secret(&[7; 32])?);
    let mut run = async |operation, payload| {
        let Outcome::Connection(details) = command(
            &mut control,
            &mut system,
            &envelope,
            operation,
            payload,
            None,
        )
        .await
        .map_err(command_error)?
        else {
            anyhow::bail!("expected connection details")
        };
        Ok::<_, anyhow::Error>(details.row)
    };
    let created = run(HostOperation::ConnectionWrite, logging_create()).await?;
    assert_eq!(created.log_level, "warn");
    assert!(created.log_payload);

    let mut update = logging_write();
    update["log_level"] = json!("debug");
    run(HostOperation::ConnectionWrite, update).await?;
    let mut update = logging_write();
    update["log_payload"] = json!(false);
    run(HostOperation::ConnectionWrite, update).await?;
    run(HostOperation::ConnectionWrite, logging_write()).await?;
    let mut change = logging_target();
    change["credential"] = json!({"key": Uuid::new_v4()}).to_string().into();
    run(HostOperation::ConnectionSetCredential, change).await?;
    let saved = run(HostOperation::ConnectionGet, logging_target()).await?;
    assert_eq!(saved.log_level, "debug");
    assert!(!saved.log_payload);
    Ok(())
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn connection_logging_changes_apply_to_the_next_cached_call() -> anyhow::Result<()> {
    use wamn_authentication::authorization::Authorization;
    use wamn_connection::connection_facts::ConnectionSource;
    use wamn_log_event::Severity;
    use wamn_postgres::{StaticCredentialProvider, WamnPostgres};

    let database = database::project().await?;
    let system = database::system().await?;
    let mut system = system.admin().await?;
    let mut control = logging_control(&database, &mut system).await?;
    let mut reader = database::observer(&database.postgres, &database.database).await?;
    let envelope = Arc::new(wamn_key::from_secret(&[7; 32])?);
    let mut write = async |request| {
        let Outcome::Connection(details) = command(
            &mut control,
            &mut system,
            &envelope,
            HostOperation::ConnectionWrite,
            request,
            None,
        )
        .await
        .map_err(command_error)?
        else {
            anyhow::bail!("expected connection details")
        };
        Ok::<_, anyhow::Error>(details.row)
    };
    let id = write(logging_create()).await?.id;
    let postgres = WamnPostgres::with_provider(Arc::new(StaticCredentialProvider::default()));
    let facts = Arc::new(Authorization::new(Arc::new(postgres))).facts(Arc::new(
        wamn_app::app_config::AppConfig {
            org: "acme".parse()?,
            project: "billing".parse()?,
            env: "dev".parse()?,
            app: "sales".parse()?,
            grant_cache_seconds: 60,
            screen_topics: std::collections::BTreeMap::new(),
            connections: vec![],
            components: vec![],
        },
    ))?;
    let mut source = ConnectionSource::Session(&mut reader);
    let mut read = async || {
        facts
            .answer_from(&id, &mut source)
            .await?
            .ok_or_else(|| anyhow::anyhow!("connection missing"))
    };
    let first = read().await?;
    assert!(Arc::ptr_eq(&first, &read().await?));

    let mut update = logging_write();
    update["log_level"] = json!("critical");
    let saved = write(update).await?;
    assert_eq!(saved.log_level, "critical");
    let changed = read().await?;
    assert_eq!(changed.fact.log_level, Severity::Critical);
    assert!(changed.fact.log_payload);
    assert!(Arc::ptr_eq(&changed, &read().await?));

    let mut update = logging_write();
    update["log_payload"] = json!(false);
    let saved = write(update).await?;
    assert!(!saved.log_payload);
    let changed = read().await?;
    assert!(!changed.fact.log_payload);
    assert_eq!(changed.fact.log_level, Severity::Critical);
    Ok(())
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn logging_only_level_preserves_pending_oauth() -> anyhow::Result<()> {
    check_logging_write("log_level", json!("debug"), "debug", true, false).await
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn logging_and_scope_write_replaces_generation_and_clears_oauth() -> anyhow::Result<()> {
    check_logging_write("log_level", json!("debug"), "debug", true, true).await
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn logging_only_payload_preserves_pending_oauth() -> anyhow::Result<()> {
    check_logging_write("log_payload", json!(false), "warn", false, false).await
}

async fn check_logging_write(
    field: &str,
    value: Value,
    level: &str,
    payload: bool,
    change_scopes: bool,
) -> anyhow::Result<()> {
    use wamn_test_infrastructure::identity;

    let project = database::project().await?;
    let system = database::system().await?;
    let mut system = system.admin().await?;
    let mut control = logging_control(&project, &mut system).await?;
    let mut reader = database::observer(&project.postgres, &project.database).await?;
    let envelope = Arc::new(wamn_key::from_secret(&[7; 32])?);
    let caller = identity::platform_principal_id(
        &mut system,
        &PlatformComponent::Provisioning.principal_name(),
    )
    .await?;
    let mut request = logging_write();
    request["auth_type"] = json!("oauth2_authorization_code");
    request["parameters"]["auth"] = json!({
        "client_id": "client",
        "authorize_url": "https://api.example.invalid/authorize",
        "token_url": "https://api.example.invalid/token",
        "scopes": []
    });
    let mut create = request.clone();
    create["credential"] = json!({"client_secret": Uuid::new_v4()}).to_string().into();
    let mut run = async |operation, body| {
        command(&mut control, &mut system, &envelope, operation, body, None)
            .await
            .map_err(command_error)
    };
    run(HostOperation::ConnectionWrite, create).await?;
    let Outcome::Authorize(before) =
        run(HostOperation::ConnectionAuthorize, logging_target()).await?
    else {
        anyhow::bail!("expected authorization context")
    };
    let mut writer = project.admin().await?;
    crate::control_route::integration::start_pending_authorization(
        &mut writer,
        &envelope,
        &before,
        caller,
    )
    .await?;
    let mut pending = async || {
        sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS (SELECT FROM platform.oauth_authorization
             WHERE connection_id=$1 AND generation=$2)",
        )
        .bind(before.id)
        .bind(before.active_generation)
        .fetch_one(&mut reader)
        .await
    };
    assert!(pending().await?);
    request[field] = value;
    if change_scopes {
        request["parameters"]["auth"]["scopes"] = json!(["read"]);
    }
    run(HostOperation::ConnectionWrite, request).await?;
    let Outcome::Connection(details) = run(HostOperation::ConnectionGet, logging_target()).await?
    else {
        anyhow::bail!("expected connection details")
    };
    let after = details.row;
    assert_eq!(
        (
            after.active_generation,
            pending().await?,
            after.log_level.as_str(),
            after.log_payload
        ),
        (
            before.active_generation + i64::from(change_scopes),
            !change_scopes,
            level,
            payload
        )
    );
    Ok(())
}

mod expected_generation_live;
mod signed_inbound;
