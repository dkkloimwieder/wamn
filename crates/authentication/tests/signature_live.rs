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
    let mut ids = std::collections::HashMap::new();
    for name in ["mismatch", "disabled", "missing", "api-key"] {
        let id: Uuid = sqlx::query_scalar(
            "INSERT INTO platform.connection(name,integration_type,auth_type,target_id,
            active_generation,service_principal_id,active,log_level,log_payload)
             VALUES($1,'http',$4,uuidv7(),1,$2,$3,'info',true) RETURNING id",
        )
        .bind(name)
        .bind(Uuid::new_v4())
        .bind(name != "disabled")
        .bind(if name == "api-key" { "api_key" } else { "hmac" })
        .fetch_one(&mut *tx)
        .await?;
        ids.insert(name, id);
        let credential = Uuid::new_v4();
        sqlx::query("INSERT INTO platform.credential(id,connection_id) VALUES ($1,$2)")
            .bind(credential)
            .bind(id)
            .execute(&mut *tx)
            .await?;
        let auth = if name == "api-key" {
            json!({"in": "header", "name": "X-Mac"})
        } else if name == "missing" {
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
        screen_topics: std::collections::BTreeMap::new(),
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
    let store = Arc::new(Authorization::new(Arc::new(WamnPostgres::with_provider(
        Arc::new(provider),
    ))));
    store.bind_app("ingress", &app)?;
    let auth = PlatformRouteAuthenticator::new(store, None);
    let attachment_id = "hook".parse()?;
    let signature = format!("sha256={}", "0".repeat(64));
    let signed = Some(signature.as_str());
    for (name, value, failure) in [
        ("mismatch", None, MissingSignature),
        ("mismatch", signed, InvalidSignature),
        ("disabled", signed, InactiveConnection),
        ("missing", signed, UnreadableSecret),
        ("api-key", signed, UnreadableSecret),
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
        assert_eq!(observed.failure, Some(failure));
        assert_eq!(observed.connection_id, value.map(|_| ids[name]));
        if value.is_some() {
            let connection = observed.connection.unwrap();
            assert_eq!(connection.integration_type.as_str(), "http");
            assert_eq!(connection.log_level, wamn_log_event::Severity::Info);
            assert!(connection.log_payload);
            let expected = if name == "missing" {
                CredentialHeader::Unreadable
            } else if name == "api-key" {
                CredentialHeader::Named("x-mac".into())
            } else {
                CredentialHeader::Named("x-stamp".into())
            };
            assert_eq!(connection.credential_header, expected);
        } else {
            assert!(observed.connection.is_none());
        }
        assert_eq!(result.unwrap_err(), signature_unauthorized());
    }
    Ok(())
}
