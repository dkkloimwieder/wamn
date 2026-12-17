use super::{event::Binding, event::Event};
use crate::bound_http::inactive::{project_pools, store_fixture};
use crate::bound_http::tests::{answer, capture, fields};
use serde_json::json;
use std::sync::Arc;
use uuid::Uuid;
use wamn_authentication::authorization::Authorization;
use wamn_blobstore::store::{BackendError, ObjectErrorType, StoreError};
use wamn_log_event::Severity;
use wamn_postgres::provisioning_transaction::provisioning_transaction;
use wamn_postgres::{StaticCredentialProvider, WamnPostgres};

#[tokio::test]
async fn undeclared_probe_is_silent_only_with_valid_authority() -> anyhow::Result<()> {
    let database = Arc::new(WamnPostgres::with_provider(Arc::new(
        StaticCredentialProvider::default(),
    )));
    let plugin = store_fixture(Authorization::new(database), None, Uuid::new_v4())?;
    let alias = "missing".parse()?;
    let (_subscriber, lines) = crate::bound_http::tests::capture_calls(true);
    let mut probe = Event::new("container-exists", None);
    plugin.identify("scope", &mut probe);
    assert!(plugin.open("scope", &alias, &mut probe).await.is_err());
    drop(probe);
    assert!(lines.try_recv().is_err());

    for invocation_missing in [true, false] {
        let mut probe = Event::new("container-exists", None);
        plugin.identify("scope", &mut probe);
        if invocation_missing {
            probe.caller.invocation = None;
        } else {
            probe.caller.invocation.as_mut().unwrap().operation = "unknown".parse()?;
        }
        assert!(plugin.open("scope", &alias, &mut probe).await.is_err());
        drop(probe);
        let line = lines.try_recv()?;
        assert_eq!(line["severity"], "critical");
        assert_eq!(fields(&line)["failure"], "authority_denied");
        assert!(lines.try_recv().is_err());
    }
    Ok(())
}

#[tokio::test]
async fn refusal_after_metadata_dispatch() -> anyhow::Result<()> {
    use wamn_blobstore::observation::{Refusal, record};
    let (_subscriber, lines) = capture();
    for method in ["get-data", "clear"] {
        let mut event = Event::new(method, None);
        let result = event
            .run(async {
                record(|state| {
                    state.dispatched = true;
                    state.refusal = Some(Refusal::Disabled);
                });
                Ok(Err::<(), _>(StoreError::Refused {
                    verb: method,
                    reason: "",
                }))
            })
            .await?;
        assert!(result.is_err());
        drop(event);
        let data = fields(&lines.try_recv()?);
        assert_eq!(data["outcome"], "refused_after_dispatch");
        assert_eq!(data["failure"], "disabled");
        assert!(data.get("effect").is_none());
    }
    Ok(())
}

#[tokio::test]
async fn unbound_alias_emits_once() -> anyhow::Result<()> {
    let (_subscriber, lines) = capture();
    let database = Arc::new(WamnPostgres::with_provider(Arc::new(
        StaticCredentialProvider::default(),
    )));
    let plugin = store_fixture(Authorization::new(database), None, Uuid::new_v4())?;
    let mut open = Event::new("get-container", None);
    plugin.identify("scope", &mut open);
    assert!(
        plugin
            .open("scope", &"missing".parse()?, &mut open)
            .await
            .is_err()
    );
    drop(open);
    let line = lines.try_recv()?;
    assert!(line.get("connection_id").is_none());
    assert_eq!(line["severity"], "critical");
    let data = fields(&line);
    assert_eq!(data["target"], "missing");
    assert_eq!(data["failure"], "unbound");
    assert_eq!(data["policy"], "unresolved");
    assert!(lines.try_recv().is_err());
    Ok(())
}

#[tokio::test]
async fn store_result_levels() -> anyhow::Result<()> {
    use wamn_blobstore::confinement::KeyRefusal;
    use wamn_blobstore::observation::Refusal;
    let (_subscriber, lines) = capture();
    let backend = |t| {
        StoreError::Backend(BackendError::new(
            t,
            std::io::Error::from(std::io::ErrorKind::Other),
        ))
    };
    let id = Uuid::new_v4();
    for (error, refusal, level, failure) in [
        (None, None, "info", None),
        (
            Some(StoreError::NoSuchObject),
            None,
            "info",
            Some("object_absent"),
        ),
        (
            Some(StoreError::Confinement(KeyRefusal::Empty)),
            None,
            "warn",
            Some("invalid_key"),
        ),
        (
            Some(StoreError::ListingTooLarge),
            None,
            "warn",
            Some("listing_too_large"),
        ),
        (
            Some(backend(ObjectErrorType::AlreadyExists)),
            None,
            "warn",
            Some("already_exists"),
        ),
        (Some(StoreError::Deadline), None, "error", Some("deadline")),
        (
            Some(backend(ObjectErrorType::Timeout)),
            None,
            "error",
            Some("backend_timeout"),
        ),
        (
            Some(backend(ObjectErrorType::Other)),
            None,
            "error",
            Some("transport"),
        ),
        (
            Some(StoreError::ResponseLost(
                std::io::Error::from(std::io::ErrorKind::UnexpectedEof).into(),
            )),
            None,
            "error",
            Some("response_lost"),
        ),
        (
            Some(backend(ObjectErrorType::AccessDenied)),
            None,
            "critical",
            Some("access_denied"),
        ),
        (None, Some(Refusal::ReadOnly), "warn", Some("read_only")),
        (None, Some(Refusal::Disabled), "critical", Some("disabled")),
        (
            None,
            Some(Refusal::GenerationChanged),
            "critical",
            Some("generation_changed"),
        ),
        (
            None,
            Some(Refusal::Unavailable),
            "critical",
            Some("unusable"),
        ),
    ] {
        let mut event = Event::new("delete-object", Some("record"));
        event.binding = Arc::new(Binding {
            alias: "files".into(),
            id: Some(id),
            integration: Some("s3".into()),
        });
        event.state().answer = Some(answer(Severity::Info, true));
        event.state().refusal = refusal;
        let error = error.or_else(|| {
            refusal.map(|_| StoreError::Refused {
                verb: "delete",
                reason: "",
            })
        });
        let _ = event.run(async { Ok(error.map_or(Ok(()), Err)) }).await?;
        drop(event);
        let line = lines.try_recv()?;
        assert_eq!(line["severity"], level);
        let data = fields(&line);
        assert_eq!(data["failure"].as_str(), failure);
        assert!(data.get("status").is_none());
    }
    let mut event = Event::new("info", None);
    event.refuse(super::event::Failure::Unsupported);
    drop(event);
    let line = lines.try_recv()?;
    assert_eq!(line["severity"], "warn");
    assert_eq!(fields(&line)["failure"], "unsupported_verb");
    Ok(())
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn blobstore_live_policy_and_content() -> anyhow::Result<()> {
    use wamn_connection::connection_credentials::credential_context;
    use wamn_test_infrastructure::containers::{OBJECT_STORE_PORT, start_object_store};
    let database = wamn_test_infrastructure::database::project().await?;
    let bucket = "wamn-test";
    let (store, _, secret) = start_object_store(bucket).await?;
    // Use the private bridge address because host egress rejects loopback.
    let endpoint = url::Url::parse(&format!(
        "http://{}",
        std::net::SocketAddr::new(store.get_bridge_ip_address().await?, OBJECT_STORE_PORT)
    ))?;
    let credential = Uuid::new_v4();
    let envelope = wamn_key::from_secret(&[7; 32])?;
    let encrypted = envelope
        .encrypt(secret.as_bytes(), &credential_context(credential))
        .await?;
    let mut project = database.admin().await?;
    let mut tx = provisioning_transaction(&mut project).await?;
    let id: Uuid = sqlx::query_scalar(
        "INSERT INTO platform.connection(name,integration_type,auth_type,target_id,active_generation,service_principal_id,log_level,log_payload)
         VALUES ('files','s3','none',uuidv7(),1,uuidv7(),'info',true) RETURNING id")
        .fetch_one(&mut *tx).await?;
    sqlx::query("INSERT INTO platform.credential(id,connection_id) VALUES ($1,$2)")
        .bind(credential)
        .bind(id)
        .execute(&mut *tx)
        .await?;
    sqlx::query(
        "INSERT INTO platform.credential_value(credential_id,ciphertext,nonce,wrapped_key,key_id)
         VALUES ($1,$2,$3,$4,$5)",
    )
    .bind(credential)
    .bind(encrypted.ciphertext)
    .bind(encrypted.nonce)
    .bind(encrypted.wrapped_key)
    .bind(encrypted.key_id)
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "INSERT INTO platform.connection_generation(connection_id,generation,parameters,credential_id)
         VALUES ($1,1,$2,$3)",
    )
    .bind(id)
    .bind(json!({
        "endpoint": endpoint.as_str(),
        "container": bucket,
        "prefix": Uuid::new_v4().to_string(),
    }))
    .bind(credential)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    let plugin = store_fixture(
        Authorization::new(project_pools(&database)?)
            .with_oauth_encryption(Some(Arc::new(envelope))),
        Some(endpoint),
        id,
    )?;
    let (_subscriber, lines) = capture();
    let mut open = Event::new("get-container", None);
    plugin.identify("scope", &mut open);
    let container = plugin.open("scope", &"files".parse()?, &mut open).await?;
    let binding = Arc::clone(&open.binding);
    drop(open);
    assert_eq!(fields(&lines.try_recv()?)["method"], "get-container");
    let key = "record";
    let content = Uuid::new_v4().to_string();
    let call = |method| {
        let mut event = Event::new(method, Some(key));
        plugin.identify("scope", &mut event);
        event.binding = Arc::clone(&binding);
        event
    };
    let mut write = call("write-data");
    write.write_body(None);
    let body = super::host::intake(
        &mut write,
        std::future::ready(Ok(Ok(content.as_bytes().to_vec()))),
    )
    .await??;
    write
        .run(async { Ok(container.put(key, body).await) })
        .await?
        .map_err(|_| anyhow::anyhow!("store write failed"))?;
    drop(write);
    let read = || async {
        let mut event = call("get-data");
        let bytes = event
            .run(async { Ok(container.get_range(key, 0, u64::MAX).await) })
            .await?
            .map_err(|_| anyhow::anyhow!("store read failed"))?;
        event.read(bytes.len());
        assert!(bytes == content.as_bytes());
        Ok::<_, anyhow::Error>(())
    };
    read().await?;
    for (method, body) in [
        ("write-data", "request_body"),
        ("get-data", "response_body"),
    ] {
        let line = lines.try_recv()?;
        assert!(!line.to_string().contains(&content));
        assert_eq!(line["connection_id"], id.to_string());
        assert_eq!(line["audience"], "application");
        assert_eq!(line["org"], "acme");
        assert_eq!(line["env"], "dev");
        assert_eq!(line["project"], "billing");
        for field in ["app", "component", "package", "operation"] {
            assert_eq!(line[field], "probe");
        }
        assert_eq!(
            line["digest"],
            wamn_digest::bytes_sha256(b"probe").to_string()
        );
        assert_eq!(line[body], "__wamn_nope");
        let data = fields(&line);
        assert_eq!(data["method"], method);
        assert_eq!(data["target"], key);
        assert_eq!(data["requirement"], "files");
        assert_eq!(data["integration_type"], "s3");
        assert_eq!(data[format!("{body}_size")], content.len());
        assert_eq!(data[format!("{body}_disposition")], "object-content");
    }
    let mut tx = provisioning_transaction(&mut project).await?;
    sqlx::query("UPDATE platform.connection SET log_level='warn' WHERE id=$1")
        .bind(id)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    read().await?;
    assert!(lines.try_recv().is_err());
    Ok(())
}
