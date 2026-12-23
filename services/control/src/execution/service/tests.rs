//! Project token rotation and the committed handoff to identity.

use std::{num::NonZeroU32, sync::Arc};

use anyhow::{Context as _, Result, ensure};
use wamn_authentication::authorization::Authorization;
use wamn_identity::identity::nats::{self, DeviceChange};
use wamn_identity_protocol::{AuthorityClass, secret::PatToken};
use wamn_postgres::{
    ClassCredentials, ProjectConfig, StaticCredentialProvider, WamnPostgres,
    provisioning_transaction::provisioning_transaction,
};
use wamn_routes::{HostOperation, HostRouteSet};
use wamn_test_infrastructure::database;

use super::{
    ApiServiceCreateRequest, EdgeDeviceCreateResult, EdgeDeviceRevokeRequest, ProjectService,
    Request, ServiceError, ServiceErrorType, SignedDevice, Triple,
};
use crate::host_route::tests::control_issuer;

fn authorization(triple: &Triple, login: &url::Url) -> Result<Authorization> {
    let mut provider = StaticCredentialProvider::default();
    provider.insert(
        triple.project.clone(),
        ProjectConfig {
            credentials: ClassCredentials::default()
                .with_class(AuthorityClass::Platform, login.as_str()),
            guest_pool_max_size: 1,
            platform_pool_max_size: 1,
            wait_timeout_ms: 2000,
            statement_timeout_ms: 5000,
        },
    );
    let auth = Authorization::new(Arc::new(WamnPostgres::with_provider(Arc::new(provider))));
    auth.configure_app(&wamn_app::app_config::AppConfig {
        org: triple.org.clone(),
        project: triple.project.clone(),
        env: triple.env.clone(),
        app: "shop".parse()?,
        grant_cache_seconds: 0,
        connections: vec![],
        components: vec![],
    })?;
    Ok(auth)
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn edge_device_rotation_and_retry() -> Result<()> {
    let system = database::system().await?;
    let issuer = &system.identity_issuer;
    let caller = uuid::Uuid::new_v4().into();
    let project = database::project().await?;
    let mut admin = project.admin().await?;
    let mut seed = provisioning_transaction(&mut admin).await?;
    wamn_identity::identity::app::write_user(
        &mut seed,
        issuer,
        wamn_authentication::administration::AppUser {
            principal_id: &caller,
            email: "admin@example.invalid",
            display_name: "Admin",
        },
    )
    .await?;
    wamn_authentication::administration::create_role(&mut seed, "reader").await?;
    seed.commit().await?;
    let login = project.login_url(wamn_role::PLATFORM_LOGIN)?;
    let connect = || wamn_postgres::connect(login.as_str());
    let mut admin = system.admin().await?;
    let mut seed = provisioning_transaction(&mut admin).await?;
    sqlx::raw_sql("INSERT INTO registry.project (org, id) VALUES ('acme','billing');
        SELECT registry.provision_env('acme','dev');
        INSERT INTO registry.project_env (org,env,project,instance_suffix) VALUES ('acme','dev','billing','a1b2c3d4');")
        .execute(&mut *seed).await?;
    seed.commit().await?;

    let triple = Triple::new("acme".parse()?, "dev".parse()?, "billing".parse()?);
    let envelope = wamn_key::from_secret(&[7; 32])?;
    let mut db = control_issuer(&system).await?;
    let bootstrap = nats::bootstrap(&mut db, issuer, &envelope, i64::MAX, NonZeroU32::MIN).await?;
    // NATS isolation tests observe the server. Here identity commits to PostgreSQL.
    let lookup = |_, _, _| async { Ok::<_, std::io::Error>(vec![&b""[..]]) };
    nats::ensure_env(
        &bootstrap.authority,
        db,
        &envelope,
        (issuer, &triple.org, &triple.env),
        Some(1),
        lookup,
        async |_, _, _| Ok(()),
    )
    .await?;
    let change = async |change| -> Result<Option<String>> {
        Ok(nats::change_device(
            &bootstrap.authority,
            control_issuer(&system).await?,
            &envelope,
            (issuer, &triple.org),
            change,
            lookup,
            async |_, _, _| Ok(()),
        )
        .await?)
    };
    let sign = async |request| {
        Ok(SignedDevice {
            jwt: change(DeviceChange::Sign(request))
                .await?
                .context("missing account")?,
        })
    };
    let revoke = async |request| {
        change(DeviceChange::Revoke(request)).await?;
        Ok(())
    };
    let domain = "example.invalid".parse()?;
    let operation = |route| {
        HostRouteSet::Control
            .attachments()
            .find(|(_, attachment)| attachment.route.operation == route)
            .map(|(_, attachment)| attachment.operation.as_str())
            .context("missing device route")
    };
    let create = ProjectService {
        triple: &triple,
        operation: operation(HostOperation::EdgeDeviceCreate)?,
        caller: &caller,
        domain: Some(&domain),
    };
    let disable = ProjectService {
        operation: operation(HostOperation::EdgeDeviceRevoke)?,
        domain: None,
        ..create
    };
    let request = |name: &str, key| {
        Request::CreateApiService(
            ApiServiceCreateRequest {
                name: name.into(),
                project: triple.project.to_string(),
                env: triple.env.to_string(),
                display_name: "Printer".into(),
                roles: vec!["reader".parse().unwrap()],
                lifetime_seconds: 3600,
            },
            Some(key),
        )
    };
    let key = || nkeys::KeyPair::new_user().public_key();
    let failed = create
        .run(
            request("printer", key()),
            connect,
            async |_| Err(anyhow::Error::msg(std::io::ErrorKind::ConnectionRefused)),
            revoke,
        )
        .await;
    let error = failed.err().context("expected identity failure")?;
    if error.downcast_ref::<std::io::ErrorKind>() != Some(&std::io::ErrorKind::ConnectionRefused) {
        return Err(error);
    }
    let mut observer = database::observer(&project.postgres, &project.database).await?;
    ensure!(
        sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS(SELECT FROM platform.pat WHERE revoked_at IS NULL)"
        )
        .fetch_one(&mut observer)
        .await?
    );

    let issue = async |key| -> Result<PatToken> {
        let answer = create
            .run(request("printer", key), connect, sign, revoke)
            .await?;
        let result: EdgeDeviceCreateResult = serde_json::from_value(answer)?;
        Ok(result.service.token.parse()?)
    };
    let auth = authorization(&triple, &login)?;
    let target = wamn_registry::project_env_key(&triple.org, &triple.project, &triple.env);
    let first_key = key();
    let first = issue(first_key.clone()).await?;
    ensure!(
        auth.route_pat(&triple.project, &target, &first)
            .await?
            .is_some()
    );
    let second = issue(key()).await?;
    ensure!(
        auth.route_pat(&triple.project, &target, &first)
            .await?
            .is_none()
    );
    ensure!(
        auth.route_pat(&triple.project, &target, &second)
            .await?
            .is_some()
    );
    let mut observer = database::observer(&system.postgres, &system.database).await?;
    let check_revoked = async |observer: &mut sqlx::PgConnection, key: String| -> Result<()> {
        ensure!(
            sqlx::query_scalar::<_, bool>(
                "SELECT revoked_at IS NOT NULL FROM identity.nats_user WHERE public_key=$1"
            )
            .bind(key)
            .fetch_one(observer)
            .await?
        );
        Ok(())
    };
    check_revoked(&mut observer, first_key).await?;
    let disable_device = async |name: &str| -> Result<()> {
        disable
            .run(
                Request::RevokeDevice(EdgeDeviceRevokeRequest {
                    name: name.into(),
                    project: triple.project.to_string(),
                    env: triple.env.to_string(),
                }),
                connect,
                sign,
                revoke,
            )
            .await?;
        Ok(())
    };
    for _ in 0..2 {
        disable_device("printer").await?;
    }
    ensure!(
        auth.route_pat(&triple.project, &target, &second)
            .await?
            .is_none()
    );
    let refused = |result: anyhow::Result<serde_json::Value>| -> Result<()> {
        let error = result.err().context("create accepted a revoked device")?;
        if !matches!(
            error
                .downcast_ref::<ServiceError>()
                .map(|error| error.type_),
            Some(ServiceErrorType::NotFound("name"))
        ) {
            return Err(error);
        }
        Ok(())
    };
    refused(
        create
            .run(request("printer", key()), connect, sign, revoke)
            .await,
    )?;

    // Keep the committed token in memory so we can try it even though create refuses.
    let racing_key = key();
    let committed = create
        .commit(request("scanner", racing_key.clone()), connect().await?)
        .await?;
    let super::Committed::Sign(token, _) = &committed else {
        anyhow::bail!("expected a device to sign");
    };
    let racing_token = token.token.parse()?;
    disable_device("scanner").await?;
    refused(create.finish(committed, connect, sign, revoke).await)?;
    check_revoked(&mut observer, racing_key).await?;
    ensure!(
        auth.route_pat(&triple.project, &target, &racing_token)
            .await?
            .is_none()
    );
    Ok(())
}
