use crate::registry::deployment::{self, Registration};
use wamn_platform_install::provision_org::create_env_worker_login;
use wamn_postgres::provisioning_transaction::provisioning_transaction;
use wamn_registry::Triple;
use wamn_test_infrastructure::database::System;

async fn provision_fixture_env(
    admin: &mut sqlx::PgConnection,
    triple: &Triple,
) -> anyhow::Result<()> {
    let mut transaction = provisioning_transaction(admin).await?;
    sqlx::query("SELECT registry.provision_env($1, $2)")
        .bind(triple.org.as_str())
        .bind(triple.env.as_str())
        .execute(&mut *transaction)
        .await?;
    transaction.commit().await?;
    Ok(())
}

async fn connect_env_worker(
    system: &System,
    triple: &Triple,
) -> anyhow::Result<sqlx::PgConnection> {
    let worker = create_env_worker_login(
        &mut system.admin().await?,
        &triple.org,
        &triple.env,
        false,
        None,
    )
    .await?;
    let url = system.login_url(worker.login.as_str(), &worker.password)?;
    wamn_postgres::connect(url.as_str()).await
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn environment_document_reads_only_applied_projects() -> anyhow::Result<()> {
    use crate::env::document::EnvFile;
    use crate::registry::configuration;
    use serde_json::json;
    use sqlx::Connection as _;
    use wamn_test_infrastructure::database;

    let system = database::system().await?;
    let declared: EnvFile = serde_json::from_value(json!({
        "org": "acme", "env": "dev", "target": "cloud", "disposable": true,
        "readiness_budget_seconds": 321, "drain_bound_seconds": 432, "revocation_seconds": 30,
        "host_pods": 2, "guest_pool_size": 32, "connections": {"orders": {"version": 3}},
        "projects": [{
            "name": "billing",
            "database": {"instances": 2, "storage": "20Gi", "cpu": "1", "memory": "2Gi",
                         "backup": {"cadence": "0 0 0 * * *", "retention": "1w"}},
            "schema": {"mode": "reset"},
            "apps": {"orders": {
                "client": {"package": "billing", "web": format!("sha256:{}", "a".repeat(64))},
                "connections": {"orders-api": "orders"}
            }}
        }]
    }))?;
    let applied_project = &declared.projects[0];
    let recorded = "recorded".parse()?;
    super::create_projects(&system, &declared.org, [&applied_project.name, &recorded]).await?;
    let triple = declared.triple(&applied_project.name);
    let mut worker = connect_env_worker(&system, &triple).await?;
    let mut observer = database::observer(&system.postgres, &system.database).await?;
    let mut reader = observer.begin_with("BEGIN READ ONLY").await?;
    let empty = configuration::read_document(&mut reader, &triple.org, &triple.env)
        .await?
        .expect("the environment was provisioned");
    reader.commit().await?;
    assert!(empty.projects.is_empty());
    assert_eq!(empty.target, declared.target);
    assert_eq!(
        empty.host_capacity(),
        crate::platform_env::HostCapacity::default()
    );

    let mut provision = provisioning_transaction(&mut worker).await?;
    for (project, instance) in [(&applied_project.name, "abcd1234"), (&recorded, "wxyz5678")] {
        crate::env_registry::record_project_env(
            &mut provision,
            &declared.triple(project),
            &declared.target,
            &instance.parse()?,
            declared.prod,
            declared.disposable,
        )
        .await?;
    }
    let applied = configuration::AppliedProjectSettings {
        archive: wamn_registry::name::project_cluster("fixture"),
        recovered_from: None,
        restoring: None,
        event_retention: applied_project.event_retention,
        pending_capacity: None,
        database: applied_project.database.clone(),
        postgres: serde_json::from_value(json!({"image": "example.invalid/postgres:test"}))?,
        nats_public_key: "fixture-public-key".into(),
        schemas: vec![],
        tables: Some(Vec::new()),
    };
    configuration::write_applied(&mut provision, &triple, Some(&applied)).await?;
    configuration::write_env(
        &mut provision,
        &triple.org,
        &triple.env,
        declared.readiness_budget_seconds,
        declared.drain_bound_seconds,
        declared.revocation_seconds,
        declared.host_capacity(),
    )
    .await?;
    let expected = serde_json::to_value(&declared)?;
    let project = declared.into_project(&triple.project)?;
    assert!(configuration::write(&mut provision, &project.configuration()).await?);
    provision.commit().await?;

    let mut reader = observer.begin_with("BEGIN READ ONLY").await?;
    let document = configuration::read_document(&mut reader, &triple.org, &triple.env)
        .await?
        .expect("the environment was provisioned");
    reader.commit().await?;
    let json = serde_json::to_value(document)?;
    assert_eq!(json, expected);
    serde_json::from_value::<EnvFile>(json)?.require_valid()?;
    Ok(())
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn system_schema_enforces_project_roots_and_app_slugs() -> anyhow::Result<()> {
    let system = wamn_test_infrastructure::database::system().await?;
    let mut client = system.admin().await?;
    let triple = Triple::new("acme".parse()?, "dev".parse()?, "inventory".parse()?);
    provision_fixture_env(&mut client, &triple).await?;
    super::create_projects(&system, &triple.org, [&triple.project]).await?;
    let mut transaction = provisioning_transaction(&mut client).await?;
    crate::env_registry::record_project_env(
        &mut transaction,
        &triple,
        "cloud",
        &"abcd1234".parse()?,
        false,
        false,
    )
    .await?;
    transaction.commit().await?;

    let max = "a".repeat(40);
    let too_long = "a".repeat(41);
    let projects = [
        ("api-v2", true),
        ("wamning", true),
        ("wamn", false),
        ("wamn-tools", false),
        ("api", false),
        ("password", false),
        ("oauth", false),
        ("assets", false),
        ("clients", false),
        ("platform-ui", false),
        ("healthz", false),
        ("invite", false),
        ("recover", false),
        ("reset", false),
    ];
    let apps = [
        ("api", true),
        ("wamn-orders", true),
        (max.as_str(), true),
        ("", false),
        (too_long.as_str(), false),
        ("Orders", false),
        ("orders_now", false),
        ("orders/now", false),
        ("é", false),
        ("-orders", false),
        ("orders-", false),
        ("orders--now", false),
    ];
    for (statement, cases) in [
        (
            "INSERT INTO registry.project (org, id) VALUES ('acme', $1)",
            projects.as_slice(),
        ),
        (
            "INSERT INTO registry.env_app (org, env, project, app)
             VALUES ('acme', 'dev', 'inventory', $1)",
            apps.as_slice(),
        ),
    ] {
        for &(name, allowed) in cases {
            let mut transaction = provisioning_transaction(&mut client).await?;
            let result = sqlx::query(statement)
                .bind(name)
                .execute(&mut *transaction)
                .await;
            if allowed {
                result?;
            } else {
                let error = result.expect_err(name);
                let code = error
                    .as_database_error()
                    .and_then(sqlx::error::DatabaseError::code);
                assert_eq!(code.as_deref(), Some("23514"), "{name:?}: {error}");
            }
            transaction.rollback().await?;
        }
    }
    Ok(())
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn applying_an_unprovisioned_env_refuses_the_reservation() -> anyhow::Result<()> {
    use wamn_test_infrastructure::database;

    let system = database::system().await?;
    let mut admin = system.admin().await?;
    let triple = Triple::new("acme".parse()?, "dev".parse()?, "inventory".parse()?);
    super::create_projects(&system, &triple.org, [&triple.project]).await?;
    let mut transaction = provisioning_transaction(&mut admin).await?;
    assert!(
        crate::env_registry::record_project_env(
            &mut transaction,
            &triple,
            "cloud",
            &"abcd1234".parse()?,
            false,
            false,
        )
        .await
        .is_err()
    );
    transaction.commit().await?;
    let mut observer = database::observer(&system.postgres, &system.database).await?;
    assert_eq!(
        deployment::instance_suffix(&mut observer, &triple).await?,
        None
    );
    let mut worker = connect_env_worker(&system, &triple).await?;
    let mut transaction = provisioning_transaction(&mut worker).await?;
    let candidate = "abcd1234".parse()?;
    let reserved = crate::env_registry::record_project_env(
        &mut transaction,
        &triple,
        "cloud",
        &candidate,
        false,
        false,
    )
    .await?;
    transaction.commit().await?;
    assert_eq!(reserved, candidate);
    Ok(())
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn env_apply_requires_a_project_and_leaves_no_changes_on_refusal() -> anyhow::Result<()> {
    use crate::env::{database::DatabaseConnection, document::EnvDocument};
    use crate::registry::lifecycle_lock::LifecycleLock;
    use wamn_test_infrastructure::database;

    let system = database::system().await?;
    let document = EnvDocument::from_json(
        br#"{"org":"acme","project":"inventory","env":"dev","target":"cloud",
             "revocation_seconds":60,"apps":{}}"#,
    )?;
    let triple = document.triple();
    let existing = "existing".parse()?;
    super::create_projects(&system, &triple.org, [&existing]).await?;
    let existing_document = EnvDocument::from_json(
        br#"{"org":"acme","project":"existing","env":"dev","target":"cloud",
             "revocation_seconds":60,"apps":{}}"#,
    )?;
    let mut admin = system.admin().await?;
    let worker = create_env_worker_login(&mut admin, &triple.org, &triple.env, false, None).await?;
    let worker_url = system.login_url(worker.login.as_str(), &worker.password)?;
    let mut transaction = provisioning_transaction(&mut admin).await?;
    let digest = wamn_digest::bytes_sha256(b"applied bundle");
    let inputs = wamn_digest::bytes_sha256(b"applied inputs");
    wamn_platform_install::env_install::record_applied_bundle(
        &mut transaction,
        &triple.org,
        &triple.env,
        Some((digest, inputs)),
    )
    .await?;
    transaction.commit().await?;
    let mut observer = database::observer(&system.postgres, &system.database).await?;
    let projects = [existing_document, document];
    let apply = || {
        LifecycleLock::hold(
            DatabaseConnection::Direct(worker_url.as_str()),
            &triple,
            async |lock| crate::env_sql_effects::reserve(lock, &projects, false, true).await,
        )
    };
    let error = apply()
        .await
        .expect_err("the second project was not created");
    assert_eq!(
        error.root_cause().to_string(),
        "project acme/inventory does not exist; create it with project.create first"
    );
    let deployment_written: bool =
        sqlx::query_scalar("SELECT EXISTS (SELECT FROM registry.project_env)")
            .fetch_one(&mut observer)
            .await?;
    assert!(!deployment_written);
    let project_written: bool =
        sqlx::query_scalar("SELECT EXISTS (SELECT FROM registry.project WHERE org=$1 AND id=$2)")
            .bind(triple.org.as_str())
            .bind(triple.project.as_str())
            .fetch_one(&mut observer)
            .await?;
    assert!(!project_written);
    let digest_unchanged: bool = sqlx::query_scalar(
        "SELECT applied_bundle_digest = $3 AND applied_inputs_digest = $4 AND NOT disposable
         FROM registry.env WHERE org=$1 AND env=$2",
    )
    .bind(triple.org.as_str())
    .bind(triple.env.as_str())
    .bind(digest.to_string())
    .bind(inputs.to_string())
    .fetch_one(&mut observer)
    .await?;
    assert!(digest_unchanged);
    super::create_projects(&system, &triple.org, [&triple.project]).await?;
    let reserved = apply().await?;
    let cleared: bool = sqlx::query_scalar(
        "SELECT applied_bundle_digest IS NULL AND applied_inputs_digest IS NULL
         FROM registry.env WHERE org=$1 AND env=$2",
    )
    .bind(triple.org.as_str())
    .bind(triple.env.as_str())
    .fetch_one(&mut observer)
    .await?;
    assert!(cleared);
    for (project, suffix) in projects.iter().zip(reserved) {
        assert_eq!(
            deployment::instance_suffix(&mut observer, &project.triple()).await?,
            Some(suffix)
        );
    }
    Ok(())
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn readding_a_deactivated_project_starts_a_new_generation() -> anyhow::Result<()> {
    use crate::{env::document::EnvDocument, registry::configuration};
    use wamn_identity::identity::{create_or_reuse_user, org};
    use wamn_identity_protocol::records::MemberGrants;
    let system = wamn_test_infrastructure::database::system().await?;
    let mut admin = system.admin().await?;
    let document = EnvDocument::from_json(
        br#"{"org":"acme","project":"inventory","env":"dev","target":"cloud",
             "revocation_seconds":60,"integrations":{"shared-erp":{"version":1}},
             "apps":{"inventory":{"connections":{"erp":"shared-erp"}}}}"#,
    )?;
    let triple = document.triple();
    let mut apply = connect_env_worker(&system, &triple).await?;
    let (org, project, env) = (&triple.org, &triple.project, &triple.env);
    super::create_projects(&system, org, [project]).await?;
    let original = "abcd1234".parse()?;
    let candidate = "efgh5678".parse()?;
    let target = deployment::target_id(&mut apply, &document.settings.target)
        .await?
        .expect("fixture deployment target");
    let mut registration = Registration {
        triple: &triple,
        instance_suffix: &original,
        prod: false,
        disposable: false,
        target_id: &target,
    };
    let mut tx = provisioning_transaction(&mut apply).await?;
    deployment::record(&mut tx, &registration).await?;
    assert!(configuration::write(&mut tx, &document.configuration()).await?);
    sqlx::raw_sql(
        "INSERT INTO registry.event_reader (org, project, env)
         VALUES ('acme', 'inventory', 'dev');
         INSERT INTO registry.capture_gap (org, project, env, slot, start_at, reason, end_lsn)
         VALUES ('acme', 'inventory', 'dev', 'capture', now(), 'lost', '0/1');",
    )
    .execute(&mut *tx)
    .await?;
    registration.instance_suffix = &candidate;
    assert_eq!(deployment::record(&mut tx, &registration).await?, original);
    tx.commit().await?;

    let mut tx = provisioning_transaction(&mut admin).await?;
    let email = "member@example.com";
    let member = create_or_reuse_user(&mut tx, email, "Member")
        .await?
        .principal_id;
    org::invite_member(&mut tx, &member, org, &MemberGrants::default()).await?;
    org::grant_member(&mut tx, &member, org, project, env).await?;
    tx.commit().await?;

    let reader = || {
        sqlx::query(crate::env_sql::select_event_reader_origin_sql())
            .bind(org.as_str())
            .bind(project.as_str())
            .bind(env.as_str())
    };
    let access = || {
        sqlx::query_scalar::<_, bool>("SELECT identity.has_project_access($1, $2, $3, $4)")
            .bind(sqlx::types::Uuid::from(member))
            .bind(org.as_str())
            .bind(env.as_str())
            .bind(project.as_str())
    };
    assert!(configuration::read(&mut apply, &triple).await?.is_some());
    assert!(reader().fetch_optional(&mut apply).await?.is_some());
    assert!(access().fetch_one(&mut admin).await?);

    let mut tx = provisioning_transaction(&mut apply).await?;
    deployment::clear_capture_registration(&mut tx, &triple).await?;
    tx.commit().await?;
    assert!(reader().fetch_optional(&mut apply).await?.is_none());

    let mut tx = provisioning_transaction(&mut apply).await?;
    deployment::clear_capture_registration(&mut tx, &triple).await?;
    deployment::deactivate(&mut tx, &triple).await?;
    tx.commit().await?;
    let active: bool = sqlx::query_scalar(
        "SELECT active FROM registry.project_env WHERE org='acme' AND project='inventory' AND env='dev'",
    )
    .fetch_one(&mut apply)
    .await?;
    assert!(!active);
    assert!(configuration::read(&mut apply, &triple).await?.is_none());
    assert!(reader().fetch_optional(&mut apply).await?.is_none());
    let revoked: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT FROM identity.project_env_membership_history
         WHERE type='delete' AND row_key->>'principal_id'=$1
         AND row_key->>'org'='acme' AND row_key->>'project'='inventory' AND row_key->>'env'='dev')",
    )
    .bind(member.to_string())
    .fetch_one(&mut admin)
    .await?;
    assert!(
        revoked,
        "deactivation records the revoked membership in history"
    );

    let mut tx = provisioning_transaction(&mut apply).await?;
    configuration::retain_integrations(&mut tx, org, env, &[]).await?;
    let reserved = deployment::record(&mut tx, &registration).await?;
    tx.commit().await?;
    assert_eq!(reserved, candidate);
    assert!(configuration::read(&mut apply, &triple).await?.is_none());
    assert!(
        reader().fetch_optional(&mut apply).await?.is_none(),
        "re-add must not restore the old reader registration"
    );
    assert!(!access().fetch_one(&mut admin).await?);
    Ok(())
}

/// Applying an edited env file deactivates the omitted app and can reactivate it.
#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn env_apply_deactivates_and_reactivates_an_app() -> anyhow::Result<()> {
    use crate::{env::document::EnvFile, registry::configuration};
    use wamn_test_infrastructure::database;

    let scratch = tempfile::tempdir()?;
    let path = scratch.path().join("env.yaml");
    let declared = "org: acme
env: dev
target: cloud
revocation_seconds: 45
connections: {erp: {version: 1}}
projects:
  - name: inventory
    database: {instances: 1, storage: 1Gi, cpu: '1', memory: 256Mi}
    apps:
      stock: {connections: {backend: erp}}
";
    std::fs::write(&path, declared)?;
    let mut omitted = EnvFile::compile(&path)?;
    let (app, selection) = omitted.projects[0]
        .apps
        .pop_first()
        .expect("the file declares one app");
    let triple = omitted.triple(&omitted.projects[0].name);
    let omitted = serde_saphyr::to_string(&omitted)?;

    let system = database::system().await?;
    super::create_projects(&system, &triple.org, [&triple.project]).await?;
    let mut client = connect_env_worker(&system, &triple).await?;
    let mut transaction = provisioning_transaction(&mut client).await?;
    crate::env_registry::record_project_env(
        &mut transaction,
        &triple,
        "cloud",
        &"abcd1234".parse()?,
        false,
        false,
    )
    .await?;
    transaction.commit().await?;

    for (file, active) in [
        (declared, true),
        (omitted.as_str(), false),
        (declared, true),
    ] {
        std::fs::write(&path, file)?;
        let document = EnvFile::compile(&path)?.into_project(&triple.project)?;
        let mut transaction = provisioning_transaction(&mut client).await?;
        assert!(configuration::write(&mut transaction, &document.configuration()).await?);
        transaction.commit().await?;

        let stored_active: bool = sqlx::query_scalar(
            "SELECT active FROM registry.env_app
             WHERE org=$1 AND env=$2 AND project=$3 AND app=$4",
        )
        .bind(triple.org.as_str())
        .bind(triple.env.as_str())
        .bind(triple.project.as_str())
        .bind(app.as_str())
        .fetch_one(&mut client)
        .await?;
        assert_eq!(stored_active, active);
        let applied = configuration::read(&mut client, &triple)
            .await?
            .expect("the project was configured");
        assert_eq!(
            applied.apps.get(&app).map(|app| &app.connections),
            active.then_some(&selection.connections)
        );
    }
    Ok(())
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn provisioning_starts_with_only_org_admins() -> anyhow::Result<()> {
    use sqlx::Connection as _;
    use wamn_identity::identity::{create_or_reuse_user, org};
    use wamn_identity_protocol::records::MemberGrants;

    let system = wamn_test_infrastructure::database::system().await?;
    let mut admin = system.admin().await?;
    let dev = Triple::new("acme".parse()?, "dev".parse()?, "alpha".parse()?);
    let prod = Triple::new(dev.org.clone(), "prod".parse()?, dev.project.clone());
    super::create_projects(&system, &dev.org, [&dev.project]).await?;
    let mut worker = connect_env_worker(&system, &prod).await?;
    let target = deployment::target_id(&mut worker, "cloud")
        .await?
        .expect("cloud target");
    let mut tx = provisioning_transaction(&mut admin).await?;
    sqlx::raw_sql(
        "SELECT registry.provision_env('acme','dev');
        INSERT INTO registry.project_env (org,project,env,instance_suffix)
        VALUES ('acme','alpha','dev','aaaaaaa1')",
    )
    .execute(&mut *tx)
    .await?;
    let member = create_or_reuse_user(&mut tx, "member@example.invalid", "Member")
        .await?
        .principal_id;
    let owner = create_or_reuse_user(&mut tx, "owner@example.invalid", "Owner")
        .await?
        .principal_id;
    org::invite_member(&mut tx, &member, &dev.org, &MemberGrants::default()).await?;
    org::invite_member(
        &mut tx,
        &owner,
        &dev.org,
        &MemberGrants {
            org_admin: true,
            ..Default::default()
        },
    )
    .await?;
    org::grant_project_admin(&mut tx, &member, &dev.org, &dev.project, &dev.env).await?;
    tx.commit().await?;

    let check = async |admin: &mut sqlx::PgConnection, granted: bool| -> anyhow::Result<()> {
        let mut reader = admin.begin_with("BEGIN READ ONLY").await?;
        let rights: (bool,bool,bool,bool) = sqlx::query_as(
            "SELECT EXISTS (SELECT FROM identity.project_role WHERE org='acme' AND project='alpha' AND env='prod'),
                    identity.is_project_admin($1,'acme','prod','alpha'),
                    identity.is_project_admin($2,'acme','prod','alpha'),
                    identity.is_project_admin($1,'acme','dev','alpha')"
        ).bind(sqlx::types::Uuid::from(member)).bind(sqlx::types::Uuid::from(owner)).fetch_one(&mut *reader).await?;
        assert_eq!(rights, (granted, granted, true, true));
        Ok(())
    };
    for suffix in ["aaaaaaa2", "aaaaaaa3"] {
        let mut tx = provisioning_transaction(&mut worker).await?;
        deployment::record(
            &mut tx,
            &Registration {
                triple: &prod,
                instance_suffix: &suffix.parse()?,
                prod: false,
                disposable: false,
                target_id: &target,
            },
        )
        .await?;
        tx.commit().await?;
        check(&mut admin, false).await?;
        if suffix == "aaaaaaa2" {
            let mut tx = provisioning_transaction(&mut admin).await?;
            org::grant_project_admin(&mut tx, &member, &prod.org, &prod.project, &prod.env).await?;
            tx.commit().await?;
            let mut tx = provisioning_transaction(&mut worker).await?;
            deployment::deactivate(&mut tx, &prod).await?;
            tx.commit().await?;
            check(&mut admin, true).await?;
        }
    }
    Ok(())
}
