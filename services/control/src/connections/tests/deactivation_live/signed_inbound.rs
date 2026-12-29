//! Authenticate a published route with the credential written by control.

use super::{Outcome, command, logging_control, logging_target};
use anyhow::Context as _;
use futures_util::future::BoxFuture;
use hmac::{Hmac, KeyInit as _, Mac as _};
use serde_json::json;
use std::{collections::BTreeMap, sync::Arc};
use uuid::Uuid;
use wamn_app::{
    app_config::AppConfig,
    ingress::{
        Header, RoutePolicy, SignatureFailure, SignatureObservation, authenticate_policy,
        signature_unauthorized,
    },
};
use wamn_authentication::{
    authorization::Authorization, route_authentication::PlatformRouteAuthenticator,
};
use wamn_identity_protocol::AuthorityClass;
use wamn_postgres::{
    ClassCredentials, CredentialProvider, ProjectConfig, ResolvedCredential, WamnPostgres,
};
use wamn_registry::{ProjectEnvKey, ProjectId};
use wamn_release::publish_release::{deployment_routes, route_contracts};
use wamn_routes::{HostOperation, http_route_data::route_definition};
use wamn_test_infrastructure::{database, publish::source_manifest};

// Docker assigns a local port instead of the cluster database address.
struct LocalProject(ProjectConfig);

impl CredentialProvider for LocalProject {
    fn resolve<'a: 'call, 'b: 'call, 'c: 'call, 'call>(
        &'a self,
        _: &'b ProjectId,
        class: AuthorityClass,
        _: Option<&'c ProjectEnvKey>,
    ) -> BoxFuture<'call, anyhow::Result<Option<ResolvedCredential>>> {
        Box::pin(async move { Ok(self.0.select(class)) })
    }
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn published_signature_accepts_control_hmac_credential() -> anyhow::Result<()> {
    let project = database::project().await?;
    let system_url = database::bootstrap_system(&project.postgres).await?;
    let mut system = wamn_postgres::connect(system_url.as_str()).await?;
    wamn_platform_install::provision_system::install_system(
        &mut system,
        project.postgres.admin_url(),
        &"example.invalid".parse()?,
    )
    .await?;
    wamn_platform_install::provision_org::create_org_control_login(&mut system, &"acme".parse()?)
        .await?;
    let mut control = logging_control(&project, &mut system).await?;
    let envelope = Arc::new(wamn_key::from_secret(&wamn_digest::sha256(
        Uuid::new_v4().as_bytes(),
    ))?);
    let secret = Uuid::new_v4().to_string();
    let header = "X-Mac";
    let mut request = logging_target();
    request["integration_type"] = json!("http");
    request["auth_type"] = json!("hmac");
    request["log_level"] = json!("info");
    request["parameters"] = json!({
        "primary-authority": "https://api.example.invalid",
        "tls-verification": "verify-authority",
        "auth": {"algorithm": "sha256", "header": header}
    });
    request["credential"] = json!({"secret": secret}).to_string().into();
    let Outcome::Connection(saved) = command(
        &mut control,
        &mut system,
        &envelope,
        HostOperation::ConnectionWrite,
        request,
        None,
    )
    .await
    .map_err(|_| anyhow::anyhow!("connection.write refused the HMAC connection"))?
    else {
        anyhow::bail!("connection.write returned no connection")
    };

    let app = Arc::new(AppConfig {
        org: "acme".parse()?,
        project: "billing".parse()?,
        env: "dev".parse()?,
        app: "sales".parse()?,
        grant_cache_seconds: 0,
        screen_topics: std::collections::BTreeMap::new(),
        components: vec![],
        connections: vec![],
    });
    let mut manifest = source_manifest();
    let package = manifest.package.id.clone();
    let operation = &manifest
        .compiled_operations
        .values()
        .next()
        .context("fixture operation")?
        .operation
        .operation;
    let definition = json!({"route": {"path": "/hook"}});
    let digest = wamn_digest::canonical_json_sha256(&definition);
    manifest.deploy = Some(serde_json::from_value(json!({
        "routes": {"hook": {
            "package-id": package, "component": package, "operation": operation,
            "definition": definition, "definition-hash": digest,
            "auth-policy": {"modes": ["signature"], "header": header,
                            "credential": format!("org:{}:{}", app.org, saved.row.name)}
        }},
        "components": {(package.as_str()): {
            "image_digest": digest,
            "descriptor": {
                "component": package, "interface-version": "1.0.0",
                "component-digest": digest, "imports": [], "effects": [], "connections": [],
                "imports-fingerprint": wamn_digest::canonical_json_sha256(&json!([])),
                "operations": {(operation.as_str()): {
                    "input-ports": [], "output-ports": [], "parameters": []
                }}
            }
        }}
    }))?);
    let packages = BTreeMap::from([(package, manifest)]);
    let contracts = route_contracts(&packages);
    let routes = deployment_routes(&packages, &contracts, &app.app, &digest, 30000)?;
    let route = routes.first().context("published HTTP route")?;
    let attachment_id = route.attachment_id.parse()?;
    let ((_, operation), contract) = contracts.first_key_value().context("route contract")?;
    let (policy, projected) = route_definition(
        &attachment_id,
        &json!({"route": route}),
        &route.auth_policy,
        operation,
        contract.type_,
        contract.supports_changes,
        std::iter::empty(),
        None,
        None,
        false,
        &digest,
        route.operation_deadline_ms,
    )
    .context("published authentication policy")?;
    projected.context("published route definition")?;

    let provider = LocalProject(ProjectConfig {
        credentials: ClassCredentials::default()
            .with_class(
                AuthorityClass::GuestSql,
                project.login_url(wamn_role::APP_LOGIN)?,
            )
            .with_class(
                AuthorityClass::Platform,
                project.login_url(wamn_role::PLATFORM_LOGIN)?,
            ),
        guest_pool_max_size: 1,
        platform_pool_max_size: 2,
        wait_timeout_ms: 2000,
        statement_timeout_ms: 5000,
    });
    let store = Arc::new(
        Authorization::new(Arc::new(WamnPostgres::with_provider(Arc::new(provider))))
            .with_oauth_encryption(Some(envelope)),
    );
    store.bind_app("ingress", &app)?;
    let auth = PlatformRouteAuthenticator::new(store, None);
    let body = b"{}";
    let mut mac = Hmac::<sha2::Sha256>::new_from_slice(secret.as_bytes())?;
    mac.update(body);
    let signature = wamn_digest::format_sha256(&mac.finalize().into_bytes().into());
    let headers = [Header {
        name: header.into(),
        value: format!("sha256={}", signature.hex()),
    }];
    let mut observed = SignatureObservation::default();
    let caller = authenticate_policy(
        Some(&auth),
        &wamn_registry::project_env_key(&app.org, &app.project, &app.env),
        &attachment_id,
        RoutePolicy { policy: &policy },
        &headers,
        body,
        &mut observed,
    )
    .await;
    assert_eq!(observed.failure, None);
    assert_eq!(observed.connection_id, Some(saved.row.id));
    let caller = caller?.context("signed route requires a service caller")?;
    assert_eq!(
        Uuid::from(*caller.principal_id()),
        saved.row.service_principal_id
    );

    let mut changed_body = *body;
    changed_body[0] ^= 1;
    let mut observed = SignatureObservation::default();
    let result = authenticate_policy(
        Some(&auth),
        &wamn_registry::project_env_key(&app.org, &app.project, &app.env),
        &attachment_id,
        RoutePolicy { policy: &policy },
        &headers,
        &changed_body,
        &mut observed,
    )
    .await;
    assert_eq!(result.unwrap_err(), signature_unauthorized());
    assert_eq!(observed.failure, Some(SignatureFailure::InvalidSignature));
    Ok(())
}
