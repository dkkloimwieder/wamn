//! Connection administration against the installed project schema.

use std::collections::BTreeMap;
use std::sync::Mutex;

use crate::connections::{
    administration::{Outcome, configure, prepare_write, read_system_facts, request_target},
    credentials::{StoreVersion, WriteCredentials},
    project::{Administration, SystemFacts},
};
use serde_json::{Value, json};
use sqlx::PgConnection;
use uuid::Uuid;
use wamn_connection::administration::ConnectionError;
use wamn_identity_protocol::PlatformComponent;
use wamn_kubernetes_client::kubernetes::CredentialSecret;
use wamn_postgres::provisioning_transaction::provisioning_transaction;
use wamn_registry::OrgId;
use wamn_routes::HostOperation;
use wamn_test_infrastructure::database;

#[derive(Debug, Default)]
struct Secrets(Mutex<BTreeMap<(String, String), Vec<u8>>>);

#[async_trait::async_trait]
impl WriteCredentials for Secrets {
    async fn put(
        &self,
        target: CredentialSecret<'_>,
        id: Uuid,
        value: &[u8],
    ) -> anyhow::Result<StoreVersion> {
        let version = id.to_string();
        self.0
            .lock()
            .unwrap()
            .insert((target.name.clone(), version.clone()), value.to_vec());
        Ok(StoreVersion {
            reference: target.name,
            version,
        })
    }

    async fn destroy(&self, reference: &str, version: &str) -> anyhow::Result<()> {
        self.0
            .lock()
            .unwrap()
            .remove(&(reference.to_owned(), version.to_owned()));
        Ok(())
    }
}

async fn command(
    project: &mut PgConnection,
    system: &mut PgConnection,
    secrets: &Secrets,
    operation: HostOperation,
    payload: Value,
) -> anyhow::Result<()> {
    let org = "acme".parse::<OrgId>()?;
    let target =
        request_target(operation, payload).map_err(|error| anyhow::anyhow!("{error:?}"))?;
    let env = target
        .env
        .as_ref()
        .expect("connection routes name an environment");
    let mut facts = read_system_facts(
        system,
        project,
        PlatformComponent::Provisioning.principal_id(),
        &org,
        env,
        operation,
        target.write.lookup(target.name.as_deref()),
    )
    .await?;
    let mut transaction = provisioning_transaction(project).await?;
    let mut database = Administration::new(&mut transaction);
    if operation == HostOperation::ConnectionDeactivate {
        configure(
            &mut database,
            &facts,
            operation,
            target.name.as_deref(),
            None,
        )
        .await?;
        transaction.commit().await?;
        return Ok(());
    }
    let write = prepare_write(
        &mut database,
        operation,
        target.name.unwrap(),
        target.write,
        &mut facts,
        None,
    )
    .await;
    transaction.rollback().await?;
    let staged = write?.stage(secrets, &org, &target.project, env).await?;
    let mut transaction = provisioning_transaction(project).await?;
    let mut database = Administration::new(&mut transaction);
    staged.publish(&mut database, env, &mut facts).await?;
    transaction.commit().await?;
    Ok(())
}

async fn credentials(
    project: &mut PgConnection,
    id: Uuid,
) -> sqlx::Result<Vec<(Uuid, String, String)>> {
    sqlx::query_as(
        "SELECT id,ref,version FROM platform.credential WHERE connection_id=$1 ORDER BY id",
    )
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

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn deactivation_keeps_history_and_activation_writes_a_fresh_generation() -> anyhow::Result<()>
{
    let project = database::project().await?;
    let system = database::system().await?;
    let mut project = project.admin().await?;
    let mut system = system.admin().await?;
    let secrets = Secrets::default();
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
        "primary-authority":"api.example.invalid",
        "tls-verification":"verify-authority",
        "auth":{"client_id":"test-client","authorize_url":"https://api.example.invalid/authorize","token_url":"/token","scopes":[]}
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
            &secrets,
            HostOperation::ConnectionSetCredential,
            candidate,
        )
        .await?;
    }
    let saved_credentials = credentials(&mut project, id).await?;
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
        &secrets,
        HostOperation::ConnectionDeactivate,
        request(),
    )
    .await?;
    assert!(!is_active(&mut project, id).await?);
    assert_eq!(credentials(&mut project, id).await?, saved_credentials);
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
        &secrets,
        HostOperation::ConnectionActivate,
        request(),
    )
    .await
    .unwrap_err();
    let refusal = refused.downcast_ref::<ConnectionError>().unwrap();
    assert_eq!(
        (refusal.code, refusal.field),
        ("invalid_input", "credential")
    );

    let replacement = json!({"client_secret":"replacement fixture value"}).to_string();
    let mut candidate = request();
    candidate["credential"] = json!(replacement);
    command(
        &mut project,
        &mut system,
        &secrets,
        HostOperation::ConnectionActivate,
        candidate,
    )
    .await?;
    assert!(is_active(&mut project, id).await?);
    let (generation, credential) = generations(&mut project, id).await?.pop().unwrap();
    let credential = credential.unwrap();
    assert_eq!(generation, active_generation + 1);
    assert!(!saved_credentials.iter().any(|(id, _, _)| *id == credential));
    let (_, reference, version) = credentials(&mut project, id)
        .await?
        .into_iter()
        .find(|(id, _, _)| *id == credential)
        .unwrap();
    assert_eq!(
        secrets
            .0
            .lock()
            .unwrap()
            .get(&(reference, version))
            .unwrap(),
        replacement.as_bytes()
    );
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
        &secrets,
        HostOperation::ConnectionDeactivate,
        plain(),
    )
    .await?;
    command(
        &mut project,
        &mut system,
        &secrets,
        HostOperation::ConnectionActivate,
        plain(),
    )
    .await?;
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
        &Secrets::default(),
        HostOperation::ConnectionDeactivate,
        json!({"project":"billing","env":"dev","name":"files"}),
    )
    .await?;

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
