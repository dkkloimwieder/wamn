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
use crate::connections::{command, command_error};
use crate::host_route::tests::control_issuer;
use serde_json::json;
use uuid::Uuid;
use wamn_app::native_routes::Refusal;
use wamn_routes::host_wire::{ConnectionAppRequest, DeclaredRefusal};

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
        screen_topics: std::collections::BTreeMap::new(),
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
    let envelope = Arc::new(wamn_key::from_secret(&[7; 32])?);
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
        target: Some(Uuid::new_v4()),
    };
    let disable = ProjectService {
        operation: operation(HostOperation::EdgeDeviceRevoke)?,
        domain: None,
        ..create
    };
    let request = |name: &str, key, allowed_apps| {
        Request::CreateApiService(
            ApiServiceCreateRequest {
                name: name.into(),
                project: triple.project.to_string(),
                env: triple.env.to_string(),
                display_name: "Printer".into(),
                roles: vec!["reader".parse().unwrap()],
                lifetime_seconds: 3600,
            },
            Some(super::Device {
                public_key: key,
                allowed_apps,
            }),
        )
    };
    let key = || nkeys::KeyPair::new_user().public_key();
    let failed = create
        .run(
            request("printer", key(), vec![]),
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

    let id: Uuid = sqlx::query_scalar(
        "SELECT c.id FROM platform.connection c JOIN platform.connection_generation g
         ON g.connection_id=c.id AND g.generation=c.active_generation
         WHERE c.name='printer' AND c.integration_type='edge' AND c.auth_type='none'
           AND c.active AND c.active_generation=1 AND c.log_level='info' AND NOT c.log_payload
           AND g.parameters='{}' AND g.credential_id IS NULL
           AND NOT EXISTS (SELECT FROM platform.connection_app WHERE connection=c.id)",
    )
    .fetch_one(&mut observer)
    .await?;
    let principal: Uuid =
        sqlx::query_scalar("SELECT service_principal_id FROM platform.connection WHERE id=$1")
            .bind(id)
            .fetch_one(&mut observer)
            .await?;
    let error = ProjectService {
        operation: operation(HostOperation::ServicePrincipalDisable)?,
        ..disable
    }
    .commit(
        Request::DisablePrincipal(super::PatListRequest {
            project: triple.project.to_string(),
            env: triple.env.to_string(),
            principal_id: principal.into(),
        }),
        connect().await?,
    )
    .await
    .err()
    .context("generic disable accepted a device user")?;
    ensure!(
        error
            .downcast_ref::<wamn_connection::administration::ConnectionError>()
            .is_some_and(|error| error.code == "edge_device")
    );
    ensure!(matches!(
        crate::control_route::operation_refusal(error),
        Refusal::Declared(error) if matches!(&*error,
            DeclaredRefusal::InvalidInput { field, message: Some(message) }
            if field == "principal_id" && message.contains("wamn edge-device revoke"))
    ));
    ensure!(
        sqlx::query_scalar::<_, bool>(
            r#"SELECT c.active AND u.active FROM platform.connection c
               JOIN platform."user" u ON c.service_principal_id=u.id
               WHERE c.id=$1 AND u.id=$2"#,
        )
        .bind(id)
        .bind(principal)
        .fetch_one(&mut observer)
        .await?
    );
    let issue_pat = async |user: Uuid| {
        ProjectService {
            operation: operation(HostOperation::PatIssue)?,
            ..disable
        }
        .commit(
            Request::IssuePat(super::PatIssueRequest {
                project: triple.project.to_string(),
                env: triple.env.to_string(),
                principal_id: user.into(),
                label: "reports".into(),
                lifetime_seconds: 3600,
            }),
            connect().await?,
        )
        .await
    };
    let pat_count = async |db: &mut sqlx::PgConnection, user: Uuid| {
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM platform.pat WHERE user_id=$1")
            .bind(user)
            .fetch_one(db)
            .await
    };
    let refuse_device_pat = async |db: &mut sqlx::PgConnection| -> Result<()> {
        let before = pat_count(db, principal).await?;
        let error = issue_pat(principal)
            .await
            .err()
            .context("pat.issue accepted a device user")?;
        ensure!(matches!(
            crate::control_route::operation_refusal(error),
            Refusal::Declared(error) if matches!(&*error,
                DeclaredRefusal::InvalidInput { field, message: Some(message) }
                if field == "principal_id" && message == "A device user cannot get a token here. Run wamn edge-device create to renew the login.")
        ));
        ensure!(pat_count(db, principal).await? == before);
        Ok(())
    };
    refuse_device_pat(&mut observer).await?;
    let mut client = connect().await?;
    let device = || json!({"project":"billing","env":"dev","name":"printer"});
    command(
        &mut client,
        &mut admin,
        &envelope,
        HostOperation::ConnectionDeactivate,
        device(),
        None,
    )
    .await
    .map_err(command_error)?;
    refuse_device_pat(&mut observer).await?;
    let permission = async |name: &str, grant: bool| {
        let input = ConnectionAppRequest {
            project: triple.project.to_string(),
            env: triple.env.to_string(),
            name: name.into(),
            app: "shop".parse()?,
        };
        let (route, request) = if grant {
            (HostOperation::ConnectionAppGrant, Request::GrantApp(input))
        } else {
            (
                HostOperation::ConnectionAppRevoke,
                Request::RevokeApp(input),
            )
        };
        ProjectService {
            operation: operation(route)?,
            ..create
        }
        .commit(request, connect().await?)
        .await
    };
    for _ in 0..2 {
        permission("printer", true).await?;
    }
    ensure!(
        sqlx::query_scalar::<_, bool>(
            "SELECT created_by=$1 AND updated_by=$1 AND created_at=updated_at
        FROM platform.connection_app WHERE connection=$2 AND app='shop'"
        )
        .bind(Uuid::from(caller))
        .bind(id)
        .fetch_one(&mut observer)
        .await?
    );
    let issue = async |key| -> Result<(PatToken, String)> {
        let input = request("printer", key, vec!["orders".parse()?]);
        let answer = create.run(input, connect, sign, revoke).await?;
        let result: EdgeDeviceCreateResult = serde_json::from_value(answer)?;
        Ok((result.service.token.parse()?, result.service.expires_at))
    };
    let auth = authorization(&triple, &login)?;
    let target = wamn_registry::project_env_key(&triple.org, &triple.project, &triple.env);
    let first_key = key();
    let (first, _) = issue(first_key.clone()).await?;
    ensure!(
        auth.route_pat(&triple.project, &target, &first)
            .await?
            .is_some()
    );
    let (second, second_expiry) = issue(key()).await?;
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
    ensure!(sqlx::query_scalar::<_,bool>("SELECT NOT active AND active_generation=1 AND
        (SELECT array_agg(app ORDER BY app) FROM platform.connection_app WHERE connection=$1)=ARRAY['orders','shop']
        FROM platform.connection WHERE id=$1").bind(id).fetch_one(&mut observer).await?);
    for _ in 0..2 {
        permission("printer", false).await?;
    }
    let changes:Vec<String> = sqlx::query_scalar("SELECT type FROM platform.connection_app_history
        WHERE row_key=jsonb_build_object('connection',$1::uuid,'app','shop') AND changed_by=$2 ORDER BY position")
        .bind(id).bind(Uuid::from(caller)).fetch_all(&mut observer).await?;
    ensure!(changes == ["insert", "delete"]);
    crate::connections::check_edge_refusals(&mut client, &mut admin, &envelope).await?;
    command(
        &mut client,
        &mut admin,
        &envelope,
        HostOperation::ConnectionActivate,
        device(),
        None,
    )
    .await
    .map_err(command_error)?;
    ensure!(
        sqlx::query_scalar::<_, bool>(
            "SELECT active AND active_generation=2 FROM platform.connection WHERE id=$1"
        )
        .bind(id)
        .fetch_one(&mut observer)
        .await?
    );

    let mut project_admin = project.admin().await?;
    let mut seed = provisioning_transaction(&mut project_admin).await?;
    sqlx::raw_sql("INSERT INTO platform.connection(name,integration_type,auth_type,target_id,active_generation,service_principal_id)
        VALUES ('other','http','none',uuidv7(),1,uuidv7());
        INSERT INTO platform.connection_generation(connection_id,generation)
        SELECT id,1 FROM platform.connection WHERE name='other'").execute(&mut *seed).await?;
    seed.commit().await?;
    let collision = create
        .commit(request("other", key(), vec![]), connect().await?)
        .await
        .err()
        .context("accepted duplicate name")?;
    ensure!(
        matches!(crate::control_route::operation_refusal(collision),Refusal::Declared(error) if matches!(*error,DeclaredRefusal::InvalidInput{..}))
    );
    ensure!(
        sqlx::query_scalar::<_, bool>(
            r#"SELECT integration_type='http' AND active_generation=1 AND active AND
        NOT EXISTS (SELECT FROM platform."user" WHERE sub='edge.acme.billing.other')
        FROM platform.connection WHERE name='other'"#
        )
        .fetch_one(&mut observer)
        .await?
    );
    for grant in [true, false] {
        let wrong = permission("other", grant)
            .await
            .err()
            .context("accepted http permission")?;
        ensure!(
            matches!(crate::control_route::operation_refusal(wrong),Refusal::Declared(error) if matches!(*error,DeclaredRefusal::InvalidInput{message:Some(_),..}))
        );
        let missing = permission("missing", grant)
            .await
            .err()
            .context("accepted missing connection")?;
        ensure!(
            matches!(crate::control_route::operation_refusal(missing),Refusal::Declared(error) if matches!(*error,DeclaredRefusal::NotFound{..}))
        );
    }
    let mut stored = observer;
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
    ensure!(sqlx::query_scalar::<_,bool>(r#"SELECT NOT c.active AND NOT u.active AND
        EXISTS (SELECT FROM platform.connection_app WHERE connection=c.id AND app='orders') AND
        EXISTS (SELECT FROM platform.connection_history ch JOIN platform.user_history uh USING(transaction_id)
                WHERE ch.row_key=jsonb_build_object('id',c.id) AND uh.row_key=jsonb_build_object('id',u.id)
                AND ch.type='update' AND uh.type='update' AND ch.operation=$2)
        FROM platform.connection c JOIN platform."user" u ON c.service_principal_id=u.id WHERE c.id=$1"#)
        .bind(id).bind(disable.operation).fetch_one(&mut stored).await?);
    let activated = command(
        &mut client,
        &mut admin,
        &envelope,
        HostOperation::ConnectionActivate,
        device(),
        None,
    )
    .await;
    ensure!(
        matches!(activated,Err(Refusal::Declared(error)) if matches!(*error,DeclaredRefusal::InvalidInput{..}))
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
            .run(request("printer", key(), vec![]), connect, sign, revoke)
            .await,
    )?;

    // Keep the committed token in memory so we can try it even though create refuses.
    let racing_key = key();
    let committed = create
        .commit(
            request("1scanner", racing_key.clone(), vec![]),
            connect().await?,
        )
        .await?;
    let super::Committed::Sign(token, _) = &committed else {
        anyhow::bail!("expected a device to sign");
    };
    let racing_token = token.token.parse()?;
    let mut scanner = device();
    scanner["name"] = json!("1scanner");
    command(
        &mut client,
        &mut admin,
        &envelope,
        HostOperation::ConnectionDeactivate,
        scanner.clone(),
        None,
    )
    .await
    .map_err(command_error)?;
    // A connection of another type with a service user is not a device.
    let mut seed = provisioning_transaction(&mut project_admin).await?;
    sqlx::raw_sql(
        r#"WITH service AS (
               INSERT INTO platform."user"(id,issuer,sub,type,email,display_name)
               VALUES (uuidv7(),'wamn','connection.server','service','server@example.invalid','Server') RETURNING id)
           INSERT INTO platform.connection(name,integration_type,auth_type,target_id,active_generation,service_principal_id)
           SELECT 'server','http','none',uuidv7(),1,id FROM service;
           INSERT INTO platform.connection_generation(connection_id,generation)
           SELECT id,1 FROM platform.connection WHERE name='server'"#,
    )
    .execute(&mut *seed)
    .await?;
    seed.commit().await?;
    let server: Uuid = sqlx::query_scalar(
        "SELECT service_principal_id FROM platform.connection WHERE name='server'",
    )
    .fetch_one(&mut stored)
    .await?;
    let before = pat_count(&mut stored, server).await?;
    issue_pat(server).await?;
    ensure!(pat_count(&mut stored, server).await? == before + 1);
    create
        .commit(request("tablet", key(), vec![]), connect().await?)
        .await?;
    permission("tablet", true).await?;
    // Renew with a shorter lifetime so the previous expiry cannot win.
    let mut renewal = request("tablet", key(), vec!["orders".parse()?]);
    let Request::CreateApiService(input, _) = &mut renewal else {
        unreachable!()
    };
    input.lifetime_seconds = 1;
    let super::Committed::Sign(renewed, _) = create.commit(renewal, connect().await?).await? else {
        anyhow::bail!("expected a renewed device");
    };
    sqlx::query(
        "SELECT pg_sleep_until(expires_at) FROM platform.pat
         WHERE user_id=$1 AND revoked_at IS NULL AND expires_at <= now() + interval '1 second'",
    )
    .bind(Uuid::from(renewed.principal_id))
    .fetch_one(&mut stored)
    .await?;
    let listed = ProjectService {
        operation: operation(HostOperation::EdgeDeviceList)?,
        ..disable
    }
    .run(
        Request::ListDevices(super::CaptureGapCloseRequest {
            project: triple.project.clone(),
            env: triple.env.clone(),
        }),
        connect,
        sign,
        revoke,
    )
    .await?;
    assert_eq!(
        listed,
        json!({"devices":[
            {"name":"1scanner","display_name":"Printer","state":"inactive",
             "allowed_apps":[],"expires_at":token.expires_at},
            {"name":"printer","display_name":"Printer","state":"revoked",
             "allowed_apps":["orders"],"expires_at":second_expiry},
            {"name":"tablet","display_name":"Printer","state":"active",
             "allowed_apps":["orders","shop"],"expires_at":renewed.expires_at}
        ]})
    );
    let (disabled, activated) = tokio::join!(
        disable_device("1scanner"),
        command(
            &mut client,
            &mut admin,
            &envelope,
            HostOperation::ConnectionActivate,
            scanner,
            None
        )
    );
    disabled?;
    if let Err(error) = activated {
        ensure!(
            matches!(error,Refusal::Declared(error) if matches!(*error,DeclaredRefusal::InvalidInput{..}))
        );
    }
    ensure!(
        !sqlx::query_scalar::<_, bool>(
            "SELECT active FROM platform.connection WHERE name='1scanner'"
        )
        .fetch_one(&mut stored)
        .await?
    );
    refused(create.finish(committed, connect, sign, revoke).await)?;
    check_revoked(&mut observer, racing_key).await?;
    ensure!(
        auth.route_pat(&triple.project, &target, &racing_token)
            .await?
            .is_none()
    );
    Ok(())
}
