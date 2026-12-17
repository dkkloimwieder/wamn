//! Signed route authentication against project connections.
use serde_json::json;
use std::sync::Arc;
use uuid::Uuid;
use wamn_app::app_config::AppConfig;
use wamn_app::ingress::{
    AuthenticationRequest, CredentialHeader, Header, RouteAuthenticator, SignatureFailure,
    SignatureObservation, signature_unauthorized,
};
use wamn_authentication::{
    authorization::Authorization, route_authentication::PlatformRouteAuthenticator,
};
use wamn_connection::connection_credentials::credential_context;
use wamn_identity_protocol::{AuthorityClass, workload_role::WorkloadRoleFamily};
use wamn_package::AttachmentAuthPolicy;
use wamn_postgres::{ClassCredentials, ProjectConfig, StaticCredentialProvider, WamnPostgres};

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn signature_observations_preserve_the_public_refusal() -> anyhow::Result<()> {
    use SignatureFailure::{
        InactiveConnection, InvalidSignature, MissingSignature, UnreadableSecret,
    };
    let database = wamn_test_infrastructure::database::project().await?;
    let mut admin = database.admin().await?;
    let mut tx =
        wamn_postgres::provisioning_transaction::provisioning_transaction(&mut admin).await?;
    let principal: Uuid = sqlx::query_scalar(
        r#"INSERT INTO platform."user"(id,issuer,sub,type,email)
         VALUES(uuidv7(),'wamn','webhook','service','hook@fixture.invalid') RETURNING id"#,
    )
    .fetch_one(&mut *tx)
    .await?;
    let envelope = wamn_key::from_secret(&[7; 32])?;
    let mut ids = std::collections::HashMap::new();
    for name in ["webhook", "disabled", "missing"] {
        let id: Uuid = sqlx::query_scalar(
            "INSERT INTO platform.connection(name,integration_type,auth_type,target_id,
            active_generation,service_principal_id,active,log_level,log_payload)
             VALUES($1,'http','hmac',uuidv7(),1,$2,$3,'info',true) RETURNING id",
        )
        .bind(name)
        .bind(if name == "webhook" {
            principal
        } else {
            Uuid::new_v4()
        })
        .bind(name != "disabled")
        .fetch_one(&mut *tx)
        .await?;
        ids.insert(name, id);
        let credential = Uuid::new_v4();
        sqlx::query("INSERT INTO platform.credential(id,connection_id) VALUES ($1,$2)")
            .bind(credential)
            .bind(id)
            .execute(&mut *tx)
            .await?;
        if name == "webhook" {
            let encrypted = envelope
                .encrypt(
                    br#"{"hmac":{"algorithm":"sha256","secret":"example"}}"#,
                    &credential_context(credential),
                )
                .await?;
            sqlx::query(
                "INSERT INTO platform.credential_value
                 (credential_id,ciphertext,nonce,wrapped_key,key_id) VALUES($1,$2,$3,$4,$5)",
            )
            .bind(credential)
            .bind(encrypted.ciphertext)
            .bind(encrypted.nonce)
            .bind(encrypted.wrapped_key)
            .bind(encrypted.key_id)
            .execute(&mut *tx)
            .await?;
        }
        let auth = if name == "missing" {
            json!({"algorithm": "sha256"})
        } else {
            json!({"algorithm": "sha256", "header": "X-Stamp"})
        };
        sqlx::query(
            "INSERT INTO platform.connection_generation(connection_id,generation,credential_id,parameters)
             VALUES ($1,1,$2,$3)",
        )
        .bind(id)
        .bind(credential)
        .bind(json!({
            "primary-authority": "https://hooks.example.test/",
            "tls-verification": "verify-authority",
            "auth": auth,
        }))
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await?;
    let app = Arc::new(AppConfig {
        org: "acme".parse()?,
        project: "billing".parse()?,
        env: "dev".parse()?,
        app: "shop".parse()?,
        grant_cache_seconds: 0,
        components: vec![],
        connections: vec![],
    });
    let target = wamn_registry::name::project_env_key(&app.org, &app.project, &app.env);
    let mut provider = StaticCredentialProvider::default();
    provider.insert(
        app.project.clone(),
        ProjectConfig {
            credentials: ClassCredentials::default().with_class(
                AuthorityClass::Platform,
                database.login_url(WorkloadRoleFamily::Platform.login_name())?,
            ),
            guest_pool_max_size: 1,
            platform_pool_max_size: 2,
            wait_timeout_ms: 2000,
            statement_timeout_ms: 5000,
        },
    );
    let store = Arc::new(
        Authorization::new(Arc::new(WamnPostgres::with_provider(Arc::new(provider))))
            .with_oauth_encryption(Some(Arc::new(envelope))),
    );
    store.bind_app("ingress", &app)?;
    let auth = PlatformRouteAuthenticator::new(store, None);
    let attachment_id = "hook".parse()?;
    let valid = "sha256=e55ba12c0364b93c381c50374c77498ac699feb75286298269fbcc45e28553ab";
    let invalid = format!("sha256={}", "0".repeat(64));
    for (name, value, failure) in [
        ("webhook", None, Some(MissingSignature)),
        ("webhook", Some(invalid.as_str()), Some(InvalidSignature)),
        ("disabled", Some(valid), Some(InactiveConnection)),
        ("missing", Some(valid), Some(UnreadableSecret)),
        ("webhook", Some(valid), None),
    ] {
        let mut observed = SignatureObservation::default();
        let header = value.map(|value| Header {
            name: "X-Mac".into(),
            value: value.into(),
        });
        let result = auth
            .authenticate(
                AuthenticationRequest {
                    target: &target,
                    attachment_id: &attachment_id,
                    policy: &AttachmentAuthPolicy::Signature {
                        header: "x-mac".into(),
                        credential: format!("org:acme:{name}").into(),
                    },
                    headers: header.as_slice(),
                    body: b"{}",
                },
                &mut observed,
            )
            .await;
        assert_eq!(observed.failure, failure);
        assert_eq!(observed.connection_id, value.map(|_| ids[name]));
        if value.is_some() {
            let connection = observed.connection.unwrap();
            assert_eq!(connection.integration_type.as_str(), "http");
            assert_eq!(connection.log_level, wamn_log_event::Severity::Info);
            assert!(connection.log_payload);
            let expected = if name == "missing" {
                CredentialHeader::Unreadable
            } else {
                CredentialHeader::Named("x-stamp".into())
            };
            assert_eq!(connection.credential_header, expected);
        } else {
            assert!(observed.connection.is_none());
        }
        if failure.is_some() {
            assert_eq!(result.unwrap_err(), signature_unauthorized());
        } else {
            assert_eq!(
                result?.unwrap().principal_id().to_string(),
                principal.to_string()
            );
        }
    }
    Ok(())
}
