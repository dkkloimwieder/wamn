use std::{
    collections::{BTreeMap, BTreeSet},
    num::NonZeroU16,
};

use serde_json::{Map, Value, json};
use wamn_kubernetes::deployment_components::PostgresSettings;
use wamn_postgres::database::connection_for;
use wamn_postgres::provisioning_transaction::provisioning_transaction;
use wamn_registry::{
    AppName, Triple, instance_suffix::InstanceSuffix, name, resource_names::app_release_name,
};

use super::{AppliedProjectSettings, ReaderChart, render_project_values};
use crate::env::{
    database::DatabaseConnection,
    document::EnvFile,
    ensure::host_values,
    lifecycle,
    refresh::{self, GuestPoolSize, read_host_projects},
};
use crate::registry::{configuration, lifecycle_lock::LifecycleLock};

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn configure_and_refresh_render_the_same_project_values() -> anyhow::Result<()> {
    let database = json!({"instances": 1, "storage": "2Gi", "cpu": "100m", "memory": "256Mi"});
    let file: EnvFile = serde_json::from_value(json!({
        "org": "acme", "env": "preview", "target": "cloud", "drain_bound_seconds": 83,
        "revocation_seconds": 30,
        "projects": [
            {"name": "billing", "apps": {"reports": {}, "billing": {}},
             "database": database},
            {"name": "shipping", "apps": {"dispatch": {}},
             "database": database}
        ]
    }))?;
    let pool = GuestPoolSize::deployed(file.guest_pool_size);
    let documents: Vec<_> = file.into_projects().collect();
    let first = &documents[0].settings;
    let (org, env) = (&first.org, &first.env);
    let namespace = name::env_key(org, env);
    let instance = "abcd1234".parse()?;
    let settings = PostgresSettings {
        image: "registry.example/postgres:current".into(),
        backup: None,
    };
    let old_settings = PostgresSettings {
        image: "registry.example/postgres:old".into(),
        backup: None,
    };
    let reader_key = "reader-key";

    let system = wamn_test_infrastructure::database::system().await?;
    crate::tests::create_projects(
        &system,
        org,
        documents.iter().map(|doc| &doc.settings.project),
    )
    .await?;
    let worker = wamn_platform_install::provision_org::create_env_worker_login(
        &mut system.admin().await?,
        org,
        env,
        false,
        None,
    )
    .await?;
    let url = system.login_url(worker.login.as_str(), &worker.password)?;
    let mut connection = wamn_postgres::connect(url.as_str()).await?;
    let mut transaction = provisioning_transaction(&mut connection).await?;
    for document in &documents {
        let triple = document.triple();
        let applied = AppliedProjectSettings {
            database: document.database.clone().unwrap(),
            postgres: old_settings.clone(),
            nats_public_key: reader_key.into(),
            schemas: vec![triple.project.as_str().parse()?],
        };
        crate::env_registry::record_project_env(
            &mut transaction,
            &triple,
            &document.settings.target,
            &instance,
            false,
            false,
        )
        .await?;
        assert!(configuration::write(&mut transaction, &document.configuration()).await?);
        configuration::write_applied(&mut transaction, &triple, Some(&applied)).await?;
    }
    transaction.commit().await?;

    let lock = LifecycleLock::open(DatabaseConnection::Direct(url.as_str()), org, env).await?;
    let mut configured = BTreeMap::new();
    for document in &documents {
        let triple = document.triple();
        let (project, apps) =
            lifecycle::read_project(&lock, document, &triple, &instance, &settings, pool).await?;
        let applied = project.with_reader_key(reader_key.into());
        let values = render(
            &triple,
            &instance,
            &namespace,
            &applied,
            pool.requested,
            apps,
        )?;
        let workloads: Vec<_> = document
            .apps
            .keys()
            .map(|app| {
                let release = app_release_name(org, &triple.project, env, app);
                crate::app_chart::plan::workload_name(&release)
            })
            .collect();
        assert_eq!(values["operations"]["workloads"], json!(workloads));
        assert_eq!(values["cluster"]["image"], settings.image);
        assert_eq!(values["cluster"]["storage"], database["storage"]);
        assert_eq!(
            values["publication"]["schemas"],
            json!([triple.project.as_str()])
        );
        configured.insert(triple.project, values);
    }

    let mut refreshed = BTreeMap::new();
    for project in refresh::read_projects(&lock, org, env, &settings, pool).await? {
        let applied = project.apply.with_reader_key(reader_key.into());
        let values = render(
            &project.triple,
            &project.instance,
            &namespace,
            &applied,
            pool.requested,
            project.apps.iter(),
        )?;
        refreshed.insert(project.triple.project, values);
    }
    lock.release().await;
    assert_eq!(refreshed, configured);
    Ok(())
}

fn render<'a>(
    triple: &Triple,
    instance: &InstanceSuffix,
    namespace: &str,
    applied: &AppliedProjectSettings,
    guest_pool_size: i32,
    apps: impl Iterator<Item = &'a AppName>,
) -> anyhow::Result<Value> {
    render_project_values(
        triple,
        instance,
        &connection_for(triple, instance, namespace),
        applied,
        guest_pool_size,
        apps,
        ReaderChart {
            image: "registry.example/host:current",
            nats_url: "tls://nats.example",
            registry_token_metadata: false,
        },
    )
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn configure_and_refresh_render_all_active_host_projects() -> anyhow::Result<()> {
    let database = json!({"instances": 1, "storage": "2Gi", "cpu": "100m", "memory": "256Mi"});
    let file: EnvFile = serde_json::from_value(json!({
        "org": "acme", "env": "preview", "target": "cloud", "drain_bound_seconds": 83,
        "revocation_seconds": 30, "guest_pool_size": 32,
        "projects": [{"name": "billing", "database": database, "apps": {"billing": {}}},
                     {"name": "reports", "database": database, "apps": {"reports": {}}},
                     {"name": "support", "database": database, "apps": {"support": {}}}]
    }))?;
    let applied = AppliedProjectSettings {
        database: serde_json::from_value(database)?,
        postgres: PostgresSettings {
            image: "registry.example/postgres:current".into(),
            backup: None,
        },
        nats_public_key: "reader-key".into(),
        schemas: Vec::new(),
    };
    let readiness_budget_seconds = file.readiness_budget_seconds;
    let drain_bound_seconds = file.drain_bound_seconds;
    let revocation_seconds = file.revocation_seconds;
    let guest_pool_size = file.guest_pool_size;
    let documents: Vec<_> = file.into_projects().collect();
    let first = &documents[0].settings;
    let (org, env) = (&first.org, &first.env);
    let namespace = name::env_key(org, env);
    let system = wamn_test_infrastructure::database::system().await?;
    crate::tests::create_projects(
        &system,
        org,
        documents.iter().map(|doc| &doc.settings.project),
    )
    .await?;
    let worker = wamn_platform_install::provision_org::create_env_worker_login(
        &mut system.admin().await?,
        org,
        env,
        false,
        None,
    )
    .await?;
    let url = system.login_url(worker.login.as_str(), &worker.password)?;
    let mut connection = wamn_postgres::connect(url.as_str()).await?;
    let mut transaction = provisioning_transaction(&mut connection).await?;
    let instance = "abcd1234".parse()?;
    for document in &documents {
        let triple = document.triple();
        crate::env_registry::record_project_env(
            &mut transaction,
            &triple,
            &document.settings.target,
            &instance,
            false,
            false,
        )
        .await?;
        assert!(configuration::write(&mut transaction, &document.configuration()).await?);
        // Host routing includes configured projects without applied chart settings.
        if triple.project.as_str() != "support" {
            configuration::write_applied(&mut transaction, &triple, Some(&applied)).await?;
        }
    }
    configuration::write_env(
        &mut transaction,
        org,
        env,
        readiness_budget_seconds,
        drain_bound_seconds,
        revocation_seconds,
        guest_pool_size,
    )
    .await?;
    transaction.commit().await?;

    let lock = LifecycleLock::open(DatabaseConnection::Direct(url.as_str()), org, env).await?;
    let selected = &documents[..documents.len() - 1];
    let stored_pool = crate::env_sql_effects::guest_pool_size(&lock, org, env).await?;
    lifecycle::validate_project_sizing(
        &lock,
        org,
        env,
        selected,
        GuestPoolSize::deployed(stored_pool),
    )
    .await?;
    let changed_pool = GuestPoolSize {
        requested: 48,
        deployed: stored_pool,
    };
    let error = lifecycle::validate_project_sizing(&lock, org, env, selected, changed_pool)
        .await
        .expect_err("an omitted host project has no database sizing");
    assert!(error.to_string().contains(&format!(
        "project {} has no saved database sizing",
        documents.last().unwrap().triple()
    )));
    lifecycle::validate_project_sizing(&lock, org, env, &documents, changed_pool).await?;
    let oversized_pool = GuestPoolSize {
        requested: 300,
        deployed: stored_pool,
    };
    let error = lifecycle::validate_project_sizing(&lock, org, env, &documents, oversized_pool)
        .await
        .expect_err("selected project database capacity exceeded");
    let message = error.to_string();
    assert!(message.contains("guest_pool_size 300"), "{message}");
    assert!(message.contains("above limit 128"), "{message}");
    assert!(message.contains("database memory 256Mi"), "{message}");

    let (configured_projects, configured_drain) =
        read_host_projects(&lock, org, env, Some(drain_bound_seconds)).await?;
    let (refreshed_projects, refreshed_drain) = read_host_projects(&lock, org, env, None).await?;
    lock.release().await;
    let render_host = |drain_bound_seconds, pool, projects: &Map<String, Value>| {
        host_values(
            org,
            env,
            &namespace,
            "registry.example/host:current",
            drain_bound_seconds,
            pool,
            projects,
            "tls://nats.example",
            "https://identity.example",
            NonZeroU16::new(8080).unwrap(),
            false,
            false,
            &[],
            &Value::Null,
            "workflow-inbox",
            &wamn_platform_install::org::TraceSettings {
                endpoint: "http://collector.example:4317".into(),
                sampler: "always_on".into(),
                sampling_ratio: "1".into(),
            },
            None,
        )
    };
    let configure = render_host(configured_drain, guest_pool_size, &configured_projects);
    let refreshed = render_host(refreshed_drain, stored_pool, &refreshed_projects);
    assert_eq!(configure, refreshed);
    assert_eq!(refreshed["drainBoundSeconds"], drain_bound_seconds);
    let expected: BTreeSet<_> = documents
        .iter()
        .map(|document| document.settings.project.as_str())
        .collect();
    let rendered = refreshed["projects"].as_object().unwrap();
    assert_eq!(
        rendered.keys().map(String::as_str).collect::<BTreeSet<_>>(),
        expected
    );
    Ok(())
}
