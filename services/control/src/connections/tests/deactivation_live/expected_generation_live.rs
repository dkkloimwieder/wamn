use super::{command, command_error, command_with_envelope, logging_control, logging_write};
use crate::connections::administration::{Outcome, request_target};
use serde_json::{Value, json};
use sqlx::PgConnection;
use std::sync::Arc;
use uuid::Uuid;
use wamn_app::native_routes::Refusal;
use wamn_connection::connection_credentials::{decrypt_credential, read_encrypted_credential};
use wamn_postgres::provisioning_transaction::provisioning_transaction;
use wamn_routes::HostOperation::{ConnectionDeactivate, ConnectionWrite};
use wamn_routes::host_wire::DeclaredRefusal;
use wamn_test_infrastructure::database;

fn write(expected: Option<i64>) -> Value {
    let mut request = logging_write();
    request["auth_type"] = json!("oauth2_authorization_code");
    request["parameters"]["auth"] = json!({
        "client_id": "client",
        "authorize_url": "https://api.example.invalid/authorize",
        "token_url": "https://api.example.invalid/token",
        "scopes": []
    });
    if let Some(number) = expected {
        request["expected_generation"] = number.into();
    }
    request
}

fn replacement(expected: Option<i64>) -> Value {
    let mut request = write(expected);
    request["credential"] = json!({"client_secret": Uuid::new_v4()}).to_string().into();
    request
}

#[test]
fn negative_generation_is_invalid() {
    assert!(matches!(
        request_target(ConnectionWrite, write(Some(-1))),
        Err(Refusal::Declared(body)) if matches!(body.as_ref(), DeclaredRefusal::InvalidInput { field, .. } if field == "expected_generation")
    ));
}

async fn saved(reader: &mut PgConnection) -> sqlx::Result<Value> {
    sqlx::query_scalar(
        "SELECT jsonb_build_object(
             'generation', c.active_generation, 'parameters', g.parameters,
             'credential_id', g.credential_id, 'value', to_jsonb(v), 'token', to_jsonb(t),
             'level', c.log_level, 'payload', c.log_payload)
         FROM platform.connection c
         JOIN platform.connection_generation g ON (g.connection_id,g.generation)=(c.id,c.active_generation)
         LEFT JOIN platform.credential_value v ON v.credential_id=g.credential_id
         LEFT JOIN platform.oauth_token t ON t.connection_id=c.id
         WHERE c.name='server'",
    )
    .fetch_one(reader)
    .await
}

async fn save_token(project: &database::Project) -> anyhow::Result<()> {
    let mut admin = project.admin().await?;
    let mut tx = provisioning_transaction(&mut admin).await?;
    sqlx::query(
        "INSERT INTO platform.oauth_token(connection_id,ciphertext,nonce,wrapped_key,key_id,expires_at,updated_at)
         SELECT id,uuid_send(uuidv7()),uuid_send(uuidv7()),uuid_send(uuidv7()),'fixture',now()+interval '1 hour',now()
         FROM platform.connection WHERE name='server'",
    )
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(())
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn create_refuses_an_existing_edge_name() -> anyhow::Result<()> {
    let project = database::project().await?;
    let system = database::system().await?;
    let mut registry = system.admin().await?;
    let mut control = logging_control(&project, &mut registry).await?;
    let mut reader = database::observer(&project.postgres, &project.database).await?;
    let envelope = Arc::new(wamn_key::from_secret(&[7; 32])?);
    let mut admin = project.admin().await?;
    let mut tx = provisioning_transaction(&mut admin).await?;
    sqlx::query(
        "WITH device AS (
             INSERT INTO platform.connection(name,integration_type,auth_type,target_id,active_generation,service_principal_id)
             VALUES ('server','edge','none',uuidv7(),1,uuidv7()) RETURNING id
         )
         INSERT INTO platform.connection_generation(connection_id,generation)
         SELECT id,1 FROM device",
    )
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    let before = saved(&mut reader).await?;
    let result = command(
        &mut control,
        &mut registry,
        &envelope,
        ConnectionWrite,
        replacement(Some(0)),
        None,
    )
    .await;
    assert!(
        matches!(result, Err(Refusal::Declared(body)) if matches!(*body, DeclaredRefusal::ConnectionExists {}))
    );
    assert!(saved(&mut reader).await? == before);
    Ok(())
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn conditional_writes_preserve_the_saved_connection_on_refusal() -> anyhow::Result<()> {
    let project = database::project().await?;
    let system = database::system().await?;
    let mut registry = system.admin().await?;
    let mut control = logging_control(&project, &mut registry).await?;
    let mut reader = database::observer(&project.postgres, &project.database).await?;
    let envelope = Arc::new(wamn_key::from_secret(&[7; 32])?);
    let mut run = async |body| {
        command(
            &mut control,
            &mut registry,
            &envelope,
            ConnectionWrite,
            body,
            None,
        )
        .await
    };
    assert!(matches!(run(replacement(Some(1))).await,
        Err(Refusal::Declared(body)) if matches!(*body, DeclaredRefusal::ConnectionChanged {})));
    assert!(
        !sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS(SELECT FROM platform.connection WHERE name='server')"
        )
        .fetch_one(&mut reader)
        .await?
    );

    let mut unconditional = replacement(None);
    unconditional["name"] = json!("other");
    run(unconditional).await.map_err(command_error)?;
    run(replacement(Some(0))).await.map_err(command_error)?;
    run(write(Some(1))).await.map_err(command_error)?;
    run(write(None)).await.map_err(command_error)?;
    save_token(&project).await?;
    let before = saved(&mut reader).await?;
    assert!(
        before["generation"] == 3 && before["value"].is_object() && before["token"].is_object()
    );

    let mut duplicate = replacement(Some(0));
    duplicate["auth_type"] = json!("none");
    assert!(matches!(run(duplicate).await,
        Err(Refusal::Declared(body)) if matches!(*body, DeclaredRefusal::ConnectionExists {})));
    assert!(saved(&mut reader).await? == before);

    let mut changed = replacement(Some(2));
    changed["parameters"]["auth"]["scopes"] = json!(["read"]);
    let mut logging = write(Some(2));
    logging["log_level"] = json!("debug");
    logging["log_payload"] = json!(false);
    for request in [changed, replacement(Some(2)), logging] {
        assert!(matches!(run(request).await,
            Err(Refusal::Declared(body)) if matches!(*body, DeclaredRefusal::ConnectionChanged {})));
        assert!(saved(&mut reader).await? == before);
    }

    for level in ["debug", "critical"] {
        let mut request = write(Some(3));
        request["log_level"] = json!(level);
        run(request).await.map_err(command_error)?;
        let after = saved(&mut reader).await?;
        assert!(after["generation"] == 3 && after["level"] == level);
    }

    command(
        &mut control,
        &mut registry,
        &envelope,
        ConnectionDeactivate,
        super::logging_target(),
        None,
    )
    .await
    .map_err(command_error)?;
    let disabled = saved(&mut reader).await?;
    let result = command(
        &mut control,
        &mut registry,
        &envelope,
        ConnectionWrite,
        replacement(Some(3)),
        None,
    )
    .await;
    assert!(
        matches!(result, Err(Refusal::Declared(body)) if matches!(*body, DeclaredRefusal::ConnectionChanged {}))
    );
    assert!(saved(&mut reader).await? == disabled);
    Ok(())
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn publish_rechecks_the_row_after_preparation() -> anyhow::Result<()> {
    let project = database::project().await?;
    let system = database::system().await?;
    let mut registry = system.admin().await?;
    let mut control = logging_control(&project, &mut registry).await?;
    let mut reader = database::observer(&project.postgres, &project.database).await?;
    let mut other =
        wamn_postgres::connect(project.login_url(wamn_role::PLATFORM_LOGIN)?.as_str()).await?;
    let mut other_registry = system.admin().await?;
    let envelope = Arc::new(wamn_key::from_secret(&[7; 32])?);
    for expected in [Some(0), Some(1), None] {
        let mut committed = None;
        let result = command_with_envelope(
            &mut control,
            &mut registry,
            ConnectionWrite,
            replacement(expected),
            None,
            async || {
                let winner = if expected == Some(0) {
                    replacement(expected)
                } else {
                    write(expected)
                };
                command(
                    &mut other,
                    &mut other_registry,
                    &envelope,
                    ConnectionWrite,
                    winner,
                    None,
                )
                .await?;
                committed = Some(saved(&mut reader).await.map_err(anyhow::Error::from)?);
                Ok(Arc::clone(&envelope))
            },
        )
        .await;
        let Err(Refusal::Declared(body)) = result else {
            anyhow::bail!("expected a declared write conflict");
        };
        assert!(match (expected, *body) {
            (Some(0), DeclaredRefusal::ConnectionExists {})
            | (Some(1), DeclaredRefusal::ConnectionChanged {}) => true,
            (None, DeclaredRefusal::InvalidInput { field, .. }) => field == "connection",
            _ => false,
        });
        assert!(Some(saved(&mut reader).await?) == committed);
        // The next use of the connection sends the rollback, which frees the row for the token.
        sqlx::Connection::ping(&mut control).await?;
        if expected == Some(0) {
            save_token(&project).await?;
        }
    }
    Ok(())
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn simultaneous_writes_have_one_winner() -> anyhow::Result<()> {
    let project = database::project().await?;
    let system = database::system().await?;
    let mut registry = system.admin().await?;
    let mut control = logging_control(&project, &mut registry).await?;
    let mut other =
        wamn_postgres::connect(project.login_url(wamn_role::PLATFORM_LOGIN)?.as_str()).await?;
    let mut other_registry = system.admin().await?;
    let mut reader = database::observer(&project.postgres, &project.database).await?;
    let envelope = Arc::new(wamn_key::from_secret(&[7; 32])?);
    let mut previous = Value::Null;
    for number in [0, 1] {
        let keys = [Uuid::new_v4(), Uuid::new_v4()];
        let [first, second] = keys.map(|key| {
            let mut request = write(Some(number));
            if number == 0 {
                request["credential"] = json!({"client_secret": key}).to_string().into();
            }
            request
        });
        let (a, b) = tokio::join!(
            command(
                &mut control,
                &mut registry,
                &envelope,
                ConnectionWrite,
                first,
                None
            ),
            command(
                &mut other,
                &mut other_registry,
                &envelope,
                ConnectionWrite,
                second,
                None
            )
        );
        let (winner, loser, index) = match (a, b) {
            (Ok(Outcome::Connection(row)), Err(Refusal::Declared(body))) => (row, body, 0),
            (Err(Refusal::Declared(body)), Ok(Outcome::Connection(row))) => (row, body, 1),
            _ => anyhow::bail!("expected one successful write and one declared refusal"),
        };
        assert!(matches!(
            (number, *loser),
            (_, DeclaredRefusal::DeploymentInProgress { .. })
                | (0, DeclaredRefusal::ConnectionExists {})
                | (1, DeclaredRefusal::ConnectionChanged {})
        ));
        let after = saved(&mut reader).await?;
        assert!(
            after["generation"] == number + 1
                && after["parameters"] == winner.row.parameters
                && after["level"] == winner.row.log_level
                && after["payload"] == winner.row.log_payload
        );
        if number == 0 {
            let id: Uuid = Uuid::parse_str(after["credential_id"].as_str().unwrap())?;
            let encrypted = read_encrypted_credential(&mut reader, id).await?.unwrap();
            let secret = decrypt_credential(&envelope, id, &encrypted).await?;
            assert!(secret.expose() == json!({"client_secret": keys[index]}).to_string());
            assert!(after["token"].is_null());
            save_token(&project).await?;
            previous = saved(&mut reader).await?;
        } else {
            previous["generation"] = (number + 1).into();
            assert!(after == previous);
        }
    }
    Ok(())
}
