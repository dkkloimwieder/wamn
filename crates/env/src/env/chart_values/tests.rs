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
    document::{Client, EnvDocument, EnvFile, EventRetention},
    ensure::{empty_host_values, host_values, read_host_projects},
    lifecycle,
    refresh::{self, HostSizing},
    worker,
};
use crate::platform_env::{ConnectionBudgetError, HostCapacity};
use crate::registry::{configuration, lifecycle_lock::LifecycleLock};

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn configure_and_refresh_render_the_same_project_values() -> anyhow::Result<()> {
    let database = json!({"instances": 1, "storage": "2Gi", "cpu": "100m", "memory": "256Mi"});
    let client = json!({"package": "billing", "web": wamn_digest::bytes_sha256(b"billing web")});
    let file: EnvFile = serde_json::from_value(json!({
        "org": "acme", "env": "preview", "target": "cloud", "drain_bound_seconds": 83,
        "revocation_seconds": 30,
        "projects": [
            {"name": "billing", "apps": {"reports": {}, "billing": {"client": client}},
             "database": database},
            {"name": "shipping", "apps": {"dispatch": {}},
             "database": database}
        ]
    }))?;
    let sizing = HostSizing::deployed(file.host_capacity());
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
            archive: name::project_cluster(
                &connection_for(&triple, &instance, &namespace).database,
            ),
            recovered_from: None,
            restoring: None,
            event_retention: document.event_retention,
            pending_capacity: None,
            database: document.database.clone().unwrap(),
            postgres: old_settings.clone(),
            nats_public_key: reader_key.into(),
            schemas: vec![triple.project.as_str().parse()?],
            tables: Some(vec![wamn_package::package_schema::PublicationTable {
                schema: triple.project.as_str().parse()?,
                name: "record".parse()?,
            }]),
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
    let selected = lifecycle::reserve_projects(
        &lock,
        &documents,
        &settings,
        sizing.requested,
        None,
        false,
        false,
    )
    .await?;
    for project in selected.apply {
        let refresh::Source::Selected(document, _) = project.source else {
            anyhow::bail!("unexpected unselected project");
        };
        let triple = project.triple;
        let applied = project.apply.with_reader_key(reader_key.into());
        let values = render(
            &triple,
            &project.instance,
            &namespace,
            &applied,
            sizing.requested,
            document.app_clients(),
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

    assert_eq!(
        configured[&first.project]["webClients"]["apps"],
        json!({"billing": client})
    );
    assert_eq!(
        configured[&documents[1].settings.project]["webClients"]["apps"],
        json!({})
    );

    let mut refreshed = BTreeMap::new();
    for project in refresh::active_projects(&lock, org, env, &settings, sizing)
        .await?
        .apply
    {
        let refresh::Source::Saved(apps) = project.source else {
            anyhow::bail!("unexpected selection during refresh");
        };
        let applied = project.apply.with_reader_key(reader_key.into());
        let values = render(
            &project.triple,
            &project.instance,
            &namespace,
            &applied,
            sizing.requested,
            apps.iter(),
        )?;
        refreshed.insert(project.triple.project, values);
    }
    assert_eq!(refreshed, configured);

    let selected = &documents[1..];
    let deployed = crate::env_sql_effects::host_capacity(&lock, org, env).await?;
    let ordinary =
        lifecycle::reserve_projects(&lock, selected, &settings, deployed, None, false, false)
            .await?;
    assert!(
        matches!(ordinary.apply.as_slice(), [project] if project.triple == selected[0].triple())
    );

    let requested = HostCapacity {
        guest_pool_size: deployed.guest_pool_size + 1,
        ..deployed
    };
    let resized =
        lifecycle::reserve_projects(&lock, selected, &settings, requested, None, false, false)
            .await?;
    assert_eq!(
        resized
            .apply
            .iter()
            .map(|p| &p.triple.project)
            .collect::<Vec<_>>(),
        documents
            .iter()
            .rev()
            .map(|d| &d.settings.project)
            .collect::<Vec<_>>()
    );
    for project in resized.apply {
        assert_eq!(project.apply.sizing.deployed, deployed);
        assert_eq!(project.apply.sizing.requested, requested);
    }
    assert!(crate::env_sql_effects::env_active(&lock, org, env).await?);
    let mut admin = system.admin().await?;
    let mut transaction = provisioning_transaction(&mut admin).await?;
    sqlx::query("UPDATE registry.env SET active=false WHERE org=$1 AND env=$2")
        .bind(org.as_str())
        .bind(env.as_str())
        .execute(&mut *transaction)
        .await?;
    transaction.commit().await?;
    assert!(!crate::env_sql_effects::env_active(&lock, org, env).await?);
    // App deploy, capture changes, stop and restore read the apps and clients here.
    for document in &documents {
        let apps = crate::env_sql_effects::active_apps(&lock, &document.triple()).await?;
        assert!(apps.iter().eq(document.app_clients()));
    }
    let saved = configuration::active_applied(&mut *lock.client().await, org, env).await?;
    assert_eq!(
        saved
            .into_iter()
            .map(|saved| saved.project)
            .collect::<BTreeSet<_>>(),
        configured.into_keys().collect::<BTreeSet<_>>()
    );
    lock.release().await;
    Ok(())
}

fn render<'a>(
    triple: &Triple,
    instance: &InstanceSuffix,
    namespace: &str,
    applied: &AppliedProjectSettings,
    capacity: HostCapacity,
    apps: impl Iterator<Item = (&'a AppName, &'a Option<Client>)>,
) -> anyhow::Result<Value> {
    render_project_values(
        triple,
        instance,
        &connection_for(triple, instance, namespace),
        applied,
        capacity,
        apps,
        &ReaderChart {
            image: "registry.example/host:current",
            nats_url: "tls://nats.example",
            registry_token_metadata: false,
        },
        false,
    )
}

fn unchanged_host_projects() -> anyhow::Result<(HostCapacity, Vec<EnvDocument>)> {
    let database = json!({"instances": 1, "storage": "2Gi", "cpu": "100m", "memory": "1Gi"});
    let file: EnvFile = serde_json::from_value(json!({
        "org": "acme", "env": "preview", "target": "cloud",
        "revocation_seconds": 30, "host_pods": 1, "guest_pool_size": 300,
        "projects": [{"name": "billing", "database": database, "apps": {"billing": {}}},
                     {"name": "reports", "database": database, "apps": {"reports": {}}}]
    }))?;
    Ok((file.host_capacity(), file.into_projects().collect()))
}

#[test]
fn unchanged_host_refuses_lowered_database_memory() -> anyhow::Result<()> {
    let (capacity, mut selected) = unchanged_host_projects()?;
    selected[0].database.as_mut().unwrap().memory = "256Mi".into();
    let error = lifecycle::check_project_memory(&selected, &[], capacity)
        .expect_err("accepted reduced database memory")
        .downcast::<ConnectionBudgetError>()?;
    assert_eq!(error.project, selected[0].settings.project);
    Ok(())
}

#[test]
fn unchanged_host_refuses_undersized_new_project() -> anyhow::Result<()> {
    let (capacity, mut selected) = unchanged_host_projects()?;
    selected[1].database.as_mut().unwrap().memory = "256Mi".into();
    let error = lifecycle::check_project_memory(&selected, &[], capacity)
        .expect_err("accepted undersized new project")
        .downcast::<ConnectionBudgetError>()?;
    assert_eq!(error.project, selected[1].settings.project);
    Ok(())
}

#[test]
fn unchanged_host_accepts_sufficient_database_memory() -> anyhow::Result<()> {
    let (capacity, selected) = unchanged_host_projects()?;
    lifecycle::check_project_memory(&selected, &[], capacity)
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn refresh_applies_only_projects_whose_reader_login_identity_allows() -> anyhow::Result<()> {
    use wamn_identity::workload_identity;
    use wamn_identity_protocol::nats::{SignUser, UserPurpose};
    use wamn_test_infrastructure::database;

    let system = database::system().await?;
    let (capacity, documents) = unchanged_host_projects()?;
    let inactive = &documents[0].settings;
    let sibling = &documents[1].settings.project;
    let (org, env) = (&inactive.org, &inactive.env);
    crate::tests::create_projects(
        &system,
        org,
        documents.iter().map(|doc| &doc.settings.project),
    )
    .await?;
    let mut admin = system.admin().await?;
    let worker = wamn_platform_install::provision_org::create_env_worker_login(
        &mut admin, org, env, false, None,
    )
    .await?;
    let url = system.login_url(worker.login.as_str(), &worker.password)?;
    let lock = LifecycleLock::open(DatabaseConnection::Direct(url.as_str()), org, env).await?;
    let settings = PostgresSettings {
        image: "registry.example/postgres:current".into(),
        backup: None,
    };
    let reserved =
        lifecycle::reserve_projects(&lock, &documents, &settings, capacity, None, false, false)
            .await?;
    for project in reserved.apply {
        let applied = project.apply.with_reader_key(String::new());
        crate::env_sql_effects::save_project_applied(&lock, &project.triple, &applied).await?;
    }
    let mut transaction = provisioning_transaction(&mut admin).await?;
    sqlx::query("UPDATE registry.project SET active=false WHERE org=$1 AND id=$2 RETURNING id")
        .bind(org.as_str())
        .bind(inactive.project.as_str())
        .fetch_one(&mut *transaction)
        .await?;
    transaction.commit().await?;

    let projects =
        refresh::active_projects(&lock, org, env, &settings, HostSizing::deployed(capacity))
            .await?;
    lock.release().await;
    assert!(projects.apply.iter().any(|p| &p.triple.project == sibling));
    let mut observer = database::observer(&system.postgres, &system.database).await?;
    let mapping = workload_identity::mapped_env(&mut observer, &name::env_key(org, env))
        .await?
        .expect("provisioned environment");
    for project in projects.apply {
        let Triple { org, env, project } = project.triple;
        let active = workload_identity::project_active(&mut observer, &mapping, &project).await?;
        let request = SignUser {
            org,
            env,
            purpose: UserPurpose::Cdc { project },
            public_key: String::new(),
        };
        assert!(workload_identity::user_allowed(
            &mapping,
            name::ENV_WORKER_ACCOUNT,
            &request,
            active,
        ));
    }
    Ok(())
}

async fn set_project_active(
    admin: &mut sqlx::PgConnection,
    triple: &Triple,
    active: bool,
) -> anyhow::Result<()> {
    let mut transaction = provisioning_transaction(admin).await?;
    sqlx::query("UPDATE registry.project SET active=$3 WHERE org=$1 AND id=$2 RETURNING id")
        .bind(triple.org.as_str())
        .bind(triple.project.as_str())
        .bind(active)
        .fetch_one(&mut *transaction)
        .await?;
    transaction.commit().await?;
    Ok(())
}

async fn project_worker(
    system: &wamn_test_infrastructure::database::System,
    documents: &[EnvDocument],
) -> anyhow::Result<(LifecycleLock, PostgresSettings, sqlx::PgConnection)> {
    let first = &documents[0].settings;
    let (org, env) = (&first.org, &first.env);
    crate::tests::create_projects(
        system,
        org,
        documents.iter().map(|doc| &doc.settings.project),
    )
    .await?;
    let mut admin = system.admin().await?;
    let login = wamn_platform_install::provision_org::create_env_worker_login(
        &mut admin, org, env, false, None,
    )
    .await?;
    let url = system.login_url(login.login.as_str(), &login.password)?;
    let lock = LifecycleLock::open(DatabaseConnection::Direct(url.as_str()), org, env).await?;
    let settings = PostgresSettings {
        image: "registry.example/postgres:current".into(),
        backup: None,
    };
    Ok((lock, settings, admin))
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn registered_database_and_restore_state_control_project_selection() -> anyhow::Result<()> {
    use crate::env::restore::{check_clusters, finishing_projects, missing_clusters, status};
    use crate::env_sql_effects as sql;
    use crate::registry::configuration::{Recovery, RestorePhase, Restoring};

    let system = wamn_test_infrastructure::database::system().await?;
    let (capacity, documents) = unchanged_host_projects()?;
    let triple = documents[0].triple();
    let (org, env) = (&triple.org, &triple.env);
    let (lock, settings, _) = project_worker(&system, &documents).await?;
    let projects =
        lifecycle::reserve_projects(&lock, &documents, &settings, capacity, None, false, false)
            .await?;
    for project in projects.apply {
        let applied = project.apply.with_reader_key(String::new());
        sql::save_project_applied(&lock, &project.triple, &applied).await?;
    }
    let selected = [triple.project.as_str()];
    check_clusters(&lock, org, env, &selected, async |_| Ok(false)).await?;
    for document in &documents {
        sql::save_deployment(&lock, &document.triple(), Some(&document.configuration())).await?;
    }
    let mut observer =
        wamn_test_infrastructure::database::observer(&system.postgres, &system.database).await?;
    let (_, mut applied) = configuration::read_applied(&mut observer, &triple).await?.unwrap();
    let missing = applied.archive.as_str();
    let exists = async |cluster: &str| Ok(cluster != missing);
    assert!(check_clusters(&lock, org, env, &[], &exists).await.is_err());
    let (hosted, _) = sql::host_projects(&lock, org, env, &[], None).await?;
    assert!(hosted.contains(&triple.project));
    let archive = format!("{}-r20261229t195000000000", applied.archive);
    applied.restoring = Some(Restoring {
        source: Recovery { archive: applied.archive.clone(), target_time: None },
        first_unfinished_archive: archive.clone(),
        archive,
        phase: RestorePhase::Live,
        writes_at_risk: false,
    });
    sql::save_project_applied(&lock, &triple, &applied).await?;
    let (_, saved) = configuration::read_applied(&mut observer, &triple).await?.unwrap();
    assert_eq!(saved.restoring, applied.restoring);
    check_clusters(&lock, org, env, &[], &exists).await?;
    assert!(check_clusters(&lock, org, env, &selected, async |_| Ok(true)).await.is_err());
    let (hosted, _) = sql::host_projects(&lock, org, env, &[], None).await?;
    assert!(!hosted.contains(&triple.project));
    assert!(hosted.contains(&documents[1].settings.project));
    let active = configuration::active_applied(&mut observer, org, env).await?;
    assert!(active.iter().all(|p| p.project != triple.project));

    // Both Clusters are absent. Suspend the first project, then start it alone.
    let other = &documents[1].settings.project;
    let lost = missing_clusters(&lock, org, env, &[], Some(triple.project.as_str()), async |_| {
        Ok(false)
    })
    .await?;
    let excluded: Vec<_> = lost.iter().map(String::as_str).collect();
    assert_eq!(excluded, [other.as_str()]);
    assert!(check_clusters(&lock, org, env, &[], async |_| Ok(false)).await.is_err());
    let (hosted, _) = sql::host_projects(&lock, org, env, &excluded, None).await?;
    assert!(hosted.is_empty());

    let mut recovered = saved;
    let state = recovered.restoring.as_mut().unwrap();
    recovered.archive.clone_from(&state.archive);
    state.phase = RestorePhase::Recovering;
    state.writes_at_risk = true;
    state.archive = format!("{missing}-r20261229t200000000000");
    sql::save_project_applied(&lock, &triple, &recovered).await?;
    let (_, retry) = configuration::read_applied(&mut observer, &triple).await?.unwrap();
    assert_eq!(retry.restoring, recovered.restoring);
    assert_ne!(retry.archive, retry.restoring.unwrap().archive);

    for phase in [RestorePhase::AwaitingDeploy, RestorePhase::Finishing] {
        let state = recovered.restoring.as_mut().unwrap();
        recovered.archive.clone_from(&state.archive);
        state.phase = phase;
        sql::save_project_applied(&lock, &triple, &recovered).await?;
        let (_, retry) = configuration::read_applied(&mut observer, &triple).await?.unwrap();
        assert_eq!(retry.restoring, recovered.restoring);
        let (hosted, _) = sql::host_projects(&lock, org, env, &excluded, None).await?;
        assert!(hosted.is_empty());
    }
    let (starting, _) = finishing_projects(&lock, &triple, &excluded).await?;
    assert!(starting.contains_key(triple.project.as_str()));
    assert!(!starting.contains_key(other.as_str()));

    applied.restoring = None;
    sql::save_project_applied(&lock, &triple, &applied).await?;
    let (hosted, _) = sql::host_projects(&lock, org, env, &excluded, None).await?;
    assert_eq!(hosted.as_slice(), std::slice::from_ref(&triple.project));

    let lost = missing_clusters(&lock, org, env, &[], Some(other.as_str()), async |cluster| {
        Ok(cluster == missing)
    })
    .await?;
    let excluded: Vec<_> = lost.iter().map(String::as_str).collect();
    let (hosted, _) = sql::host_projects(&lock, org, env, &excluded, None).await?;
    assert!(hosted.contains(&triple.project));
    assert!(hosted.contains(other));

    sql::deactivate_registry_row(&lock, &triple, false).await?;
    assert!(check_clusters(&lock, org, env, &selected, exists).await.is_err());
    assert!(!status(&lock, &triple).await?.0);
    sql::save_project_applied(&lock, &triple, &recovered).await?;
    assert!(sql::capture_registration(&lock, &triple).await?.is_some());
    let retained = sql::require_project_applied(&lock, &triple).await?;
    assert_eq!(retained.restoring, recovered.restoring);
    recovered.restoring = None;
    sql::save_project_applied(&lock, &triple, &recovered).await?;
    let (_, retained) = configuration::read_applied(&mut observer, &triple).await?.unwrap();
    assert_eq!(retained.archive, recovered.archive);
    assert!(retained.restoring.is_none());
    let (hosted, _) = sql::host_projects(&lock, org, env, &[], None).await?;
    assert!(!hosted.contains(&triple.project));
    lock.release().await;
    Ok(())
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn worker_refuses_inactive_projects_before_reservation_and_operations() -> anyhow::Result<()>
{
    let system = wamn_test_infrastructure::database::system().await?;
    let (_, documents) = unchanged_host_projects()?;
    let first = documents[0].triple();
    let second = documents[1].triple();
    let (org, env) = (&first.org, &first.env);
    let (lock, settings, mut admin) = project_worker(&system, &documents).await?;
    let deployed = crate::env_sql_effects::host_capacity(&lock, org, env).await?;
    set_project_active(&mut admin, &second, false).await?;
    let refusal = crate::env_registry::check_project_activity(&second.project, false)
        .unwrap_err()
        .to_string();
    worker::require_active_operation(&lock, &first).await?;
    assert_eq!(
        worker::require_active_operation(&lock, &second)
            .await
            .unwrap_err()
            .to_string(),
        refusal
    );
    let error =
        lifecycle::reserve_projects(&lock, &documents, &settings, deployed, None, false, false)
            .await
            .err()
            .expect("accepted inactive project");
    assert_eq!(error.to_string(), refusal);
    for triple in [&first, &second] {
        assert!(
            crate::registry::deployment::instance_suffix(&mut *lock.client().await, triple)
                .await?
                .is_none()
        );
    }

    lock.release().await;
    Ok(())
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn inactive_projects_keep_pending_limits_and_leave_the_host_until_reactivation()
-> anyhow::Result<()> {
    let system = wamn_test_infrastructure::database::system().await?;
    let (requested, documents) = unchanged_host_projects()?;
    let first = documents[0].triple();
    let second = documents[1].triple();
    let (org, env) = (&first.org, &first.env);
    let (lock, settings, mut admin) = project_worker(&system, &documents).await?;
    let deployed = crate::env_sql_effects::host_capacity(&lock, org, env).await?;
    let reserved =
        lifecycle::reserve_projects(&lock, &documents, &settings, deployed, None, false, false)
            .await?;
    let mut client = lock.client().await;
    let mut transaction = provisioning_transaction(&mut client).await?;
    for document in &documents {
        assert!(configuration::write(&mut transaction, &document.configuration()).await?);
    }
    transaction.commit().await?;
    drop(client);
    set_project_active(&mut admin, &second, false).await?;
    // The host also filters configured projects that have no saved chart settings.
    let (hosted, _) = read_host_projects(&lock, org, env, &[], None).await?;
    assert!(hosted.keys().eq([first.project.as_str()]));
    for project in reserved.apply {
        let mut applied = project.apply.with_reader_key(String::new());
        applied.pending_capacity = None;
        crate::env_sql_effects::save_project_applied(&lock, &project.triple, &applied).await?;
    }

    let mut observer =
        wamn_test_infrastructure::database::observer(&system.postgres, &system.database).await?;
    let (_, mut expected) = configuration::read_applied(&mut observer, &second)
        .await?
        .expect("the second project has saved settings");
    let mut resized = lifecycle::reserve_projects(
        &lock,
        &documents[..1],
        &settings,
        requested,
        None,
        false,
        false,
    )
    .await?;
    assert!(matches!(resized.apply.as_slice(), [p] if p.triple == first));
    let project = resized.apply.pop().unwrap();
    let applied = project.apply.with_reader_key(String::new());
    crate::env_sql_effects::save_project_applied(&lock, &project.triple, &applied).await?;
    let [saved] = resized.stop.as_mut_slice() else {
        anyhow::bail!("expected one paused project")
    };
    assert_eq!(saved.project, second.project);
    refresh::save_pending_capacity(&lock, &second, &mut saved.applied, resized.sizing).await?;
    let omitted = configuration::active_applied(&mut observer, org, env)
        .await?
        .into_iter()
        .find(|project| project.project == second.project)
        .expect("the omitted project keeps its deployment");
    assert!(!omitted.active);
    expected.pending_capacity = Some(requested);
    assert_eq!(omitted.applied, expected);
    // A flag change during the Job must leave the original stop decision in effect.
    set_project_active(&mut admin, &second, true).await?;
    let (hosted, _) = read_host_projects(&lock, org, env, &[saved.project.as_str()], None).await?;
    assert!(hosted.keys().eq([first.project.as_str()]));
    let mut client = lock.client().await;
    let mut transaction = provisioning_transaction(&mut client).await?;
    configuration::finish_project_applies(
        &mut transaction,
        org,
        env,
        requested,
        std::slice::from_ref(&saved.project),
    )
    .await?;
    transaction.commit().await?;
    drop(client);
    assert!(
        crate::env_sql_effects::require_project_applied(&lock, &first)
            .await?
            .pending_capacity
            .is_none()
    );
    assert_eq!(
        crate::env_sql_effects::require_project_applied(&lock, &second)
            .await?
            .pending_capacity,
        Some(requested)
    );

    set_project_active(&mut admin, &second, false).await?;
    let sizing = HostSizing::deployed(requested);
    for active in [true, false, true] {
        let mut transaction = provisioning_transaction(&mut admin).await?;
        sqlx::query("UPDATE registry.env SET active=$3 WHERE org=$1 AND env=$2 RETURNING env")
            .bind(org.as_str())
            .bind(env.as_str())
            .bind(active)
            .fetch_one(&mut *transaction)
            .await?;
        transaction.commit().await?;
        assert_eq!(
            crate::env_sql_effects::env_active(&lock, org, env).await?,
            active
        );
        if active {
            let projects = refresh::active_projects(&lock, org, env, &settings, sizing).await?;
            assert!(matches!(projects.apply.as_slice(), [p] if p.triple == first));
            assert!(matches!(projects.stop.as_slice(), [p] if p.project == second.project));
            let (hosted, _) = read_host_projects(&lock, org, env, &[], None).await?;
            assert!(hosted.keys().eq([first.project.as_str()]));
        } else {
            let saved = configuration::active_applied(&mut *lock.client().await, org, env).await?;
            assert!(saved.iter().any(|p| p.project == first.project));
            assert!(saved.iter().any(|p| p.project == second.project));
        }
    }
    set_project_active(&mut admin, &first, false).await?;
    let projects = refresh::active_projects(&lock, org, env, &settings, sizing).await?;
    assert!(projects.apply.is_empty());
    let (hosted, _) = read_host_projects(&lock, org, env, &[], None).await?;
    let values = empty_host_values(org, env, &hosted).expect("all projects are inactive");
    let objects = template_chart(
        "env",
        &name::env_host_name(org, env),
        &name::env_key(org, env),
        &values,
    )?;
    assert!(!objects.iter().any(|object| object["kind"] == "Deployment"));

    set_project_active(&mut admin, &second, true).await?;
    let projects = refresh::active_projects(&lock, org, env, &settings, sizing).await?;
    assert!(
        matches!(projects.apply.as_slice(), [p] if p.triple == second && p.apply.pending_capacity == Some(requested))
    );
    let (hosted, _) = read_host_projects(&lock, org, env, &[], None).await?;
    assert!(hosted.keys().eq([second.project.as_str()]));
    lock.release().await;
    Ok(())
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn retry_refuses_pending_project_after_interrupted_host_reduction() -> anyhow::Result<()> {
    let system = wamn_test_infrastructure::database::system().await?;
    let (requested, mut documents) = unchanged_host_projects()?;
    documents[0].database.as_mut().unwrap().memory = "256Mi".into();
    let reduced = HostCapacity {
        guest_pool_size: 1,
        ..requested
    };
    let existing = &documents[0];
    let triple = existing.triple();
    let (org, env) = (&triple.org, &triple.env);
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
    crate::env_registry::record_project_env(
        &mut transaction,
        &triple,
        &existing.settings.target,
        &"abcd1234".parse()?,
        false,
        false,
    )
    .await?;
    assert!(configuration::write(&mut transaction, &existing.configuration()).await?);
    configuration::write_env(
        &mut transaction,
        org,
        env,
        existing.readiness_budget_seconds,
        existing.drain_bound_seconds,
        existing.revocation_seconds,
        requested,
    )
    .await?;
    transaction.commit().await?;
    let lock = LifecycleLock::open(DatabaseConnection::Direct(url.as_str()), org, env).await?;
    let settings = PostgresSettings {
        image: "registry.example/postgres:current".into(),
        backup: None,
    };
    let mut projects = lifecycle::reserve_projects(
        &lock,
        &documents[..1],
        &settings,
        reduced,
        None,
        false,
        false,
    )
    .await?;
    let applied = projects
        .apply
        .pop()
        .unwrap()
        .apply
        .with_reader_key(String::new());
    crate::env_sql_effects::save_project_applied(&lock, &triple, &applied).await?;

    let result = lifecycle::reserve_projects(
        &lock,
        &documents[1..],
        &settings,
        requested,
        None,
        false,
        false,
    )
    .await;
    let saved = crate::env_sql_effects::require_project_applied(&lock, &triple).await?;
    let capacity = crate::env_sql_effects::host_capacity(&lock, org, env).await?;
    lock.release().await;
    let error = result
        .err()
        .expect("accepted pending project with insufficient memory")
        .downcast::<ConnectionBudgetError>()?;
    assert_eq!(error.project, triple.project);
    assert_eq!(saved, applied);
    assert_eq!(capacity, requested);
    Ok(())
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
        archive: name::project_cluster("fixture"),
        recovered_from: None,
        restoring: None,
        event_retention: EventRetention::default(),
        pending_capacity: None,
        database: serde_json::from_value(database)?,
        postgres: PostgresSettings {
            image: "registry.example/postgres:current".into(),
            backup: None,
        },
        nats_public_key: "reader-key".into(),
        schemas: Vec::new(),
        tables: Some(Vec::new()),
    };
    let readiness_budget_seconds = file.readiness_budget_seconds;
    let drain_bound_seconds = file.drain_bound_seconds;
    let revocation_seconds = file.revocation_seconds;
    let capacity = file.host_capacity();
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
        capacity,
    )
    .await?;
    transaction.commit().await?;

    let lock = LifecycleLock::open(DatabaseConnection::Direct(url.as_str()), org, env).await?;
    let selected = &documents[..documents.len() - 1];
    let stored = crate::env_sql_effects::host_capacity(&lock, org, env).await?;
    lifecycle::validate_project_sizing(&lock, org, env, selected, HostSizing::deployed(stored))
        .await?;
    let changed_pool = HostSizing {
        requested: HostCapacity {
            guest_pool_size: 48,
            ..stored
        },
        deployed: stored,
    };
    let error = lifecycle::validate_project_sizing(&lock, org, env, selected, changed_pool)
        .await
        .expect_err("an omitted host project has no database sizing");
    assert!(error.to_string().contains(&format!(
        "project {} has no saved database sizing",
        documents.last().unwrap().triple()
    )));
    lifecycle::validate_project_sizing(&lock, org, env, &documents, changed_pool).await?;
    let oversized_pool = HostSizing {
        requested: HostCapacity {
            guest_pool_size: 300,
            ..stored
        },
        deployed: stored,
    };
    let error = lifecycle::validate_project_sizing(&lock, org, env, &documents, oversized_pool)
        .await
        .expect_err("selected project database capacity exceeded");
    let message = error.to_string();
    assert!(message.contains("guest_pool_size 300"), "{message}");
    assert!(message.contains("above limit 128"), "{message}");
    assert!(message.contains("database memory 256Mi"), "{message}");

    let (configured_projects, configured_drain) =
        read_host_projects(&lock, org, env, &[], Some(drain_bound_seconds)).await?;
    let (refreshed_projects, refreshed_drain) =
        read_host_projects(&lock, org, env, &[], None).await?;
    lock.release().await;
    let render_host = |drain_bound_seconds, capacity, projects: &Map<String, Value>| {
        host_values(
            org,
            env,
            &namespace,
            "registry.example/host:current",
            drain_bound_seconds,
            capacity,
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
            false,
            None,
            None,
        )
    };
    let configure = render_host(configured_drain, capacity, &configured_projects);
    let refreshed = render_host(refreshed_drain, stored, &refreshed_projects);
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

#[test]
#[ignore = "requires: bin:helm"]
fn host_settings_select_only_the_environment_kms_key() -> anyhow::Result<()> {
    let org = "sample".parse()?;
    let projects = json!({"reports": {"stream": "reports-events", "logins": {}}});
    let gcp = json!({"provider":"gcp","project":"test","region":"us-central1"});
    let local = json!({"provider":"local"});
    for (env, encryption, expected) in [
        ("dev", &gcp, Some("sample--dev")),
        ("prod", &gcp, Some("sample--prod")),
        ("dev", &local, None),
    ] {
        let env = env.parse()?;
        let namespace = name::env_key(&org, &env);
        let values = host_values(
            &org,
            &env,
            &namespace,
            &format!("registry.example/host:test@sha256:{}", "a".repeat(64)),
            30,
            HostCapacity {
                host_pods: 1,
                guest_pool_size: 32,
            },
            projects.as_object().unwrap(),
            "tls://nats.example",
            "https://identity.example",
            NonZeroU16::new(8080).unwrap(),
            false,
            false,
            &[],
            encryption,
            "workflow-inbox",
            &wamn_platform_install::org::TraceSettings {
                endpoint: "http://collector.example:4317".into(),
                sampler: "always_on".into(),
                sampling_ratio: "1".into(),
            },
            None,
            false,
            None,
            None,
        );
        let release = name::env_host_name(&org, &env);
        let objects = template_chart("env", &release, &namespace, &values)?;
        let settings: Value = serde_json::from_str(
            objects
                .iter()
                .find_map(|object| object["data"]["settings.json"].as_str())
                .unwrap(),
        )?;
        assert_eq!(&settings["oauth_encryption"], encryption);
        assert_eq!(settings["oauth_key_name"].as_str(), expected);
    }
    Ok(())
}

#[test]
#[ignore = "requires: bin:helm"]
fn node_roles_place_only_the_host_pods() -> anyhow::Result<()> {
    let (org, env) = ("sample".parse()?, "dev".parse()?);
    let namespace = name::env_key(&org, &env);
    let projects =
        json!({"reports": {"cluster": "reports-db", "stream": "reports-events", "logins": {}}});
    for node_roles in [false, true] {
        let mut values = host_values(
            &org,
            &env,
            &namespace,
            &format!("registry.example/host:test@sha256:{}", "a".repeat(64)),
            30,
            HostCapacity {
                host_pods: 1,
                guest_pool_size: 32,
            },
            projects.as_object().unwrap(),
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
            node_roles,
            None,
            None,
        );
        let release = name::env_host_name(&org, &env);
        let objects = template_chart("env", &release, &namespace, &values)?;
        let expected = if node_roles {
            role_placement("Deployment", "host")
        } else {
            Vec::new()
        };
        assert_eq!(node_placements(&objects), expected);
        values["placement"]["replicas"] = 0.into();
        let stopped = template_chart("env", &release, &namespace, &values)?;
        let host = stopped
            .iter()
            .find(|object| object["kind"] == "Deployment")
            .expect("host Deployment");
        assert_eq!(host["spec"]["replicas"], 0);
    }
    Ok(())
}

/// The platform's core instance setting reaches the host command, and an
/// unset one leaves the host default.
#[test]
#[ignore = "requires: bin:helm"]
fn core_instances_reach_the_host_command() -> anyhow::Result<()> {
    let (org, env) = ("sample".parse()?, "dev".parse()?);
    let namespace = name::env_key(&org, &env);
    let projects =
        json!({"reports": {"cluster": "reports-db", "stream": "reports-events", "logins": {}}});
    let throttle = json!({"startPercent": 35, "stopPercent": 65, "intervalMs": 250});
    for core_instances in [None, std::num::NonZeroU32::new(768)] {
        let values = host_values(
            &org,
            &env,
            &namespace,
            &format!("registry.example/host:test@sha256:{}", "a".repeat(64)),
            30,
            HostCapacity {
                host_pods: 1,
                guest_pool_size: 32,
            },
            projects.as_object().unwrap(),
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
            false,
            core_instances,
            core_instances.map(|_| &throttle),
        );
        let release = name::env_host_name(&org, &env);
        let objects = template_chart("env", &release, &namespace, &values)?;
        let settings: Value = serde_json::from_str(
            objects
                .iter()
                .find_map(|object| object["data"]["settings.json"].as_str())
                .unwrap(),
        )?;
        assert_eq!(
            settings.get("capture_throttle"),
            core_instances.map(|_| &throttle)
        );
        let flags: Vec<&str> = objects
            .iter()
            .filter(|object| object["kind"] == "Deployment")
            .flat_map(|deployment| {
                deployment["spec"]["template"]["spec"]["containers"]
                    .as_array()
                    .into_iter()
                    .flatten()
            })
            .flat_map(|container| container["args"].as_array().into_iter().flatten())
            .filter_map(Value::as_str)
            .filter(|arg| arg.starts_with("--core-instances"))
            .collect();
        let expected: Vec<String> = core_instances
            .map(|count| format!("--core-instances={count}"))
            .into_iter()
            .collect();
        assert_eq!(flags, expected);
    }
    Ok(())
}

#[test]
#[ignore = "requires: bin:helm"]
fn node_roles_place_only_the_database_instances() -> anyhow::Result<()> {
    let triple = Triple::new("acme".parse()?, "preview".parse()?, "billing".parse()?);
    let namespace = name::env_key(&triple.org, &triple.env);
    let release = name::project_env_resource_name(&triple.org, &triple.project, &triple.env);
    let instance = "abcd1234".parse()?;
    let apps = BTreeMap::from([("billing".parse()?, None)]);
    for instances in [1, 2] {
        let applied = AppliedProjectSettings {
            archive: name::project_cluster("fixture"),
            recovered_from: None,
            restoring: None,
            event_retention: EventRetention::default(),
            pending_capacity: None,
            database: serde_json::from_value(
                json!({"instances": instances, "storage": "2Gi", "cpu": "100m", "memory": "256Mi"}),
            )?,
            postgres: PostgresSettings {
                image: "registry.example/postgres:current".into(),
                backup: None,
            },
            nats_public_key: "reader-key".into(),
            schemas: vec![triple.project.as_str().parse()?],
            tables: Some(vec![wamn_package::package_schema::PublicationTable {
                schema: triple.project.as_str().parse()?,
                name: "record".parse()?,
            }]),
        };
        for node_roles in [false, true] {
            let values = render_project_values(
                &triple,
                &instance,
                &connection_for(&triple, &instance, &namespace),
                &applied,
                HostCapacity {
                    host_pods: 1,
                    guest_pool_size: 32,
                },
                apps.iter(),
                &ReaderChart {
                    image: "registry.example/host:current",
                    nats_url: "tls://nats.example",
                    registry_token_metadata: false,
                },
                node_roles,
            )?;
            let mut objects = template_chart("project", &release, &namespace, &values)?;
            let cluster = objects
                .iter()
                .find(|object| object["kind"] == "Cluster")
                .unwrap();
            // The role keeps the anti-affinity of a database with more than one instance.
            assert_eq!(
                cluster["spec"]["affinity"]["enablePodAntiAffinity"].as_bool(),
                (instances > 1).then_some(true)
            );
            let reader_name = name::cdc_reader_name(&triple.org, &triple.project, &triple.env);
            let reader = objects
                .iter_mut()
                .find(|object| {
                    object["kind"] == "Deployment" && object["metadata"]["name"] == reader_name
                })
                .expect("reader Deployment");
            // Remove only the expected tolerations so every other placement is still checked.
            let tolerations = reader["spec"]["template"]["spec"]
                .as_object_mut()
                .unwrap()
                .remove("tolerations")
                .unwrap();
            let tolerations = tolerations.as_array().unwrap();
            assert_eq!(tolerations.len(), 2);
            for reason in ["unreachable", "not-ready"] {
                assert!(tolerations.contains(&json!({
                    "key": format!("node.kubernetes.io/{reason}"),
                    "operator": "Exists",
                    "effect": "NoExecute",
                    "tolerationSeconds": 30,
                })));
            }
            let expected = if node_roles {
                role_placement("Cluster", "database")
            } else {
                Vec::new()
            };
            assert_eq!(node_placements(&objects), expected);
        }
    }
    Ok(())
}

#[test]
#[ignore = "requires: bin:helm"]
fn project_service_publishes_configured_web_clients() -> anyhow::Result<()> {
    use wamn_kubernetes::web_release::{
        ClientsAnnotation, WEB_CLIENTS_ANNOTATION, WEB_RELEASE_ANNOTATION,
    };

    let triple = Triple::new("acme".parse()?, "preview".parse()?, "billing".parse()?);
    let namespace = name::env_key(&triple.org, &triple.env);
    let release = name::project_env_resource_name(&triple.org, &triple.project, &triple.env);
    let service = name::web_clients_service(&triple.org, &triple.project, &triple.env);
    let operation = name::project_operation_account(&triple.org, &triple.project, &triple.env);
    let owner = connection_for(&triple, &"abcd1234".parse()?, &namespace);
    let cluster = name::project_cluster(&owner.database);
    let app: AppName = "reports".parse()?;
    for client in [
        None,
        Some(Client {
            package: "reports".parse()?,
            web: wamn_digest::bytes_sha256(b"reports web"),
        }),
    ] {
        let mut values = json!({"namespace": namespace});
        super::set_operation_values(
            &mut values,
            &triple,
            &cluster,
            &owner.database,
            std::iter::once((&app, &client)),
        )?;
        let objects = template_chart("project", &release, &namespace, &values)?;
        let mut services = objects.iter().filter(|o| o["kind"] == "Service");
        let object = services.next().unwrap();
        assert!(services.next().is_none());
        let metadata = &object["metadata"];
        assert_eq!(metadata["name"], service);
        assert_eq!(metadata["namespace"], namespace);
        assert_eq!(metadata["labels"][WEB_CLIENTS_ANNOTATION], "true");
        assert!(metadata["labels"].get(WEB_RELEASE_ANNOTATION).is_none());
        let record: ClientsAnnotation = serde_json::from_str(
            metadata["annotations"][WEB_CLIENTS_ANNOTATION]
                .as_str()
                .unwrap(),
        )?;
        assert_eq!(record.project, triple.project);
        assert!(
            record
                .apps
                .iter()
                .eq(client.iter().map(|client| (&app, client)))
        );
        let spec = &object["spec"];
        assert_eq!(spec["type"], "ClusterIP");
        assert_eq!(spec["clusterIP"], "None");
        assert!(spec.get("ports").is_none());
        assert!(spec.get("selector").is_none());

        let role = objects
            .iter()
            .find(|o| o["kind"] == "Role" && o["metadata"]["name"] == operation)
            .unwrap();
        assert!(role["rules"].as_array().unwrap().iter().any(|rule| {
            rule["apiGroups"] == json!([""])
                && rule["resources"] == json!(["services"])
                && rule["resourceNames"] == json!([service])
                && rule["verbs"] == json!(["get", "patch"])
        }));

        if client.is_some() {
            let mut deletion = super::delete_values(&namespace, &cluster, &owner.database);
            deletion["webClients"] = values["webClients"].take();
            let deleted = template_chart("project", &release, &namespace, &deletion)?;
            assert!(!deleted.iter().any(|o| o["kind"] == "Service"));
        }
    }
    Ok(())
}

#[test]
#[ignore = "requires: bin:helm"]
fn project_reader_deployment_probes_liveness() -> anyhow::Result<()> {
    let triple = Triple::new("acme".parse()?, "preview".parse()?, "billing".parse()?);
    let namespace = name::env_key(&triple.org, &triple.env);
    let instance = "abcd1234".parse()?;
    let app = triple.project.as_str().parse()?;
    let applied = AppliedProjectSettings {
        archive: name::project_cluster("fixture"),
        recovered_from: None,
        restoring: None,
        event_retention: EventRetention::default(),
        pending_capacity: None,
        database: serde_json::from_value(
            json!({"instances": 1, "storage": "2Gi", "cpu": "100m", "memory": "256Mi"}),
        )?,
        postgres: PostgresSettings {
            image: "registry.example/postgres:current".into(),
            backup: None,
        },
        nats_public_key: "reader-key".into(),
        schemas: vec![],
        tables: Some(vec![]),
    };
    let mut values = render_project_values(
        &triple,
        &instance,
        &connection_for(&triple, &instance, &namespace),
        &applied,
        HostCapacity::default(),
        std::iter::once((&app, &None)),
        &ReaderChart {
            image: "registry.example/host:current",
            nats_url: "tls://nats.example",
            registry_token_metadata: false,
        },
        false,
    )?;
    let release = name::project_env_resource_name(&triple.org, &triple.project, &triple.env);
    let objects = template_chart("project", &release, &namespace, &values)?;
    let reader_name = name::cdc_reader_name(&triple.org, &triple.project, &triple.env);
    let deployment = objects
        .iter()
        .find(|object| object["kind"] == "Deployment" && object["metadata"]["name"] == reader_name)
        .expect("the chart renders the reader Deployment");
    let containers = deployment["spec"]["template"]["spec"]["containers"]
        .as_array()
        .expect("the reader Deployment has containers");
    let reader = containers
        .iter()
        .find(|container| container.get("readinessProbe").is_some())
        .expect("the reader container has a readiness probe");
    let liveness = &reader["livenessProbe"]["httpGet"];
    assert_eq!(liveness["path"], "/livez");
    assert_eq!(
        liveness["port"],
        reader["readinessProbe"]["httpGet"]["port"]
    );
    assert_eq!(reader["readinessProbe"]["failureThreshold"], 1);
    assert_eq!(
        reader["readinessProbe"]["periodSeconds"],
        reader["livenessProbe"]["periodSeconds"]
    );
    assert!(
        reader["ports"]
            .as_array()
            .expect("the reader exposes its probe port")
            .iter()
            .any(|port| port["name"] == liveness["port"])
    );
    assert_eq!(deployment["spec"]["replicas"], 1);
    assert_eq!(deployment["spec"]["strategy"]["type"], "Recreate");
    let tolerations = deployment["spec"]["template"]["spec"]["tolerations"]
        .as_array()
        .expect("reader tolerations");
    for key in [
        "node.kubernetes.io/unreachable",
        "node.kubernetes.io/not-ready",
    ] {
        assert!(tolerations.iter().any(|t| {
            t["key"] == key
                && t["operator"] == "Exists"
                && t["effect"] == "NoExecute"
                && t["tolerationSeconds"] == 30
        }));
    }
    values["cdcReader"]["pause"] = true.into();
    let paused = template_chart("project", &release, &namespace, &values)?;
    let reader = paused
        .iter()
        .find(|object| object["kind"] == "Deployment" && object["metadata"]["name"] == reader_name)
        .expect("paused reader Deployment");
    assert_eq!(reader["spec"]["replicas"], 0);
    Ok(())
}

#[test]
#[ignore = "requires: bin:helm"]
fn project_storage_sets_the_volume_and_wal_limits() -> anyhow::Result<()> {
    let settings = PostgresSettings {
        image: "registry.example/postgres:current".into(),
        backup: None,
    };
    for (size, class, checkpoint, allowance, memory, overrides) in [
        ("1Gi", None, "128MB", "1024MB", "512Mi", ""),
        ("10Gi", None, "1024MB", "1024MB", "8Gi", ""),
        ("100Gi", Some("premium-rwo"), "1024MB", "6400MB", "64Gi", ""),
        ("500Gi", None, "1024MB", "32000MB", "256Mi", ""),
        (
            "10Gi",
            None,
            "2GB",
            "1024MB",
            "8Gi",
            ", parameters: {max_wal_size: '2GB', shared_buffers: '1GB'}",
        ),
    ] {
        let storage_class = class.unwrap_or("null");
        let file: EnvFile = serde_saphyr::from_str(&format!(
            "org: acme\nenv: preview\ntarget: cloud\nrevocation_seconds: 30\nprojects:\n  - name: billing\n    database: {{instances: 1, storage: {size}, storage_class: {storage_class}, cpu: 100m, memory: {memory}{overrides}}}\n    apps: {{}}\n"
        ))?;
        file.require_valid()?;
        let project = &file.projects[0];
        let triple = file.triple(&project.name);
        let namespace = name::env_key(&triple.org, &triple.env);
        let release = name::project_env_resource_name(&triple.org, &triple.project, &triple.env);
        let connection = connection_for(&triple, &"abcd1234".parse()?, &namespace);
        let values = crate::platform_env::database_values(
            &connection,
            file.host_capacity(),
            &project.database,
            &settings,
            false,
        )?;
        let objects = template_chart("project", &release, &namespace, &values)?;
        let cluster = objects
            .iter()
            .find(|object| object["kind"] == "Cluster")
            .expect("the project chart renders a Cluster");
        let storage = &cluster["spec"]["storage"];
        assert_eq!(storage["size"], project.database.storage);
        assert_eq!(storage.get("storageClass"), class.map(Value::from).as_ref());
        let parameters = &cluster["spec"]["postgresql"]["parameters"];
        assert_eq!(parameters, &values["cluster"]["parameters"]);
        for (name, value) in &project.database.parameters {
            assert_eq!(parameters[name], *value);
        }
        assert_eq!(parameters["max_slot_wal_keep_size"], allowance);
        assert_eq!(parameters["max_wal_size"], checkpoint);
        assert_eq!(parameters["wal_keep_size"], "512MB");
    }
    Ok(())
}

#[test]
#[ignore = "requires: bin:helm"]
fn publication_targets_only_captured_model_tables() -> anyhow::Result<()> {
    use wamn_package::manifest::CdcDisposition;
    use wamn_package::package_schema::captured_tables;

    let triple = Triple::new("acme".parse()?, "preview".parse()?, "billing".parse()?);
    let instance = "abcd1234".parse()?;
    let mut manifest = wamn_test_infrastructure::publish::source_manifest();
    let original = manifest.models.values().next().unwrap();
    let schema = original.schema.clone();
    let expected = json!([{"table": {"name": original.table, "schema": schema, "only": true}}]);
    let mut excluded = original.clone();
    excluded.table = "uncaptured".parse()?;
    excluded.cdc = Some(CdcDisposition::Excluded);
    manifest.models.insert("uncaptured".parse()?, excluded);
    manifest.internal_relations.insert(
        "internal_state".parse()?,
        serde_json::from_value(json!({
            "schema": schema, "table": "internal_state", "cdc": "excluded",
        }))?,
    );

    for expected in [Some(json!({"objects": expected})), None] {
        let tables: Vec<_> = captured_tables(&manifest).collect();
        let namespace = name::env_key(&triple.org, &triple.env);
        let mut values = super::publication_values(
            &triple,
            &instance,
            "billing",
            "billing_cdc",
            &[schema.clone().into()],
            &tables,
        );
        values["namespace"] = json!(namespace);
        let objects = template_chart("project", "billing", &namespace, &values)?;
        let publication = objects
            .iter()
            .find(|object| object["kind"] == "Publication");
        assert_eq!(
            publication.map(|object| &object["spec"]["target"]).cloned(),
            expected
        );
        for model in manifest.models.values_mut() {
            model.cdc = Some(CdcDisposition::Excluded);
        }
    }
    Ok(())
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn reader_restart_omits_replaced_table_without_mapping() -> anyhow::Result<()> {
    use crate::apply_package::{ApplyPackageRequest, apply_package};
    use std::fs;
    use wamn_component_policy::PackageManifest;
    use wamn_release::package_source::PackageRoot;
    use wamn_test_infrastructure::database;

    let project = database::project().await?;
    let triple = Triple::new("acme".parse()?, "dev".parse()?, "billing".parse()?);
    let instance = "a1b2c3d4".parse()?;
    let namespace = name::env_key(&triple.org, &triple.env);
    let scratch = tempfile::tempdir()?;
    let root = scratch.path();
    fs::create_dir(root.join("generated"))?;
    fs::create_dir(root.join("migrations"))?;
    fs::write(
        root.join("migrations/0001_create.sql"),
        "CREATE TABLE fixture_app.item(id int PRIMARY KEY)",
    )?;
    let installed: PackageManifest = serde_json::from_value(json!({
        "package":{"id":"fixture","version":"1.0.0"},
        "models":{"item":{"schema":"fixture_app","table":"item","owner":"fixture",
            "default_sort":{"field":"id","direction":"ascending"},
            "audit_log":{"columns":[],"retention":"none"},"operations":{}}},
        "connections":{},"components":{}
    }))?;
    let apply = async |manifest: &PackageManifest, previous| {
        let bytes = serde_json::to_vec(manifest)?;
        fs::write(root.join(wamn_build_output::COMPILED_MANIFEST), &bytes)?;
        apply_package(ApplyPackageRequest {
            previous,
            package: PackageRoot {
                path: root.to_owned(),
                artifact_digest: Some(wamn_digest::bytes_sha256(&bytes)),
            },
            database_url: database::database_admin_url(&project.postgres, &project.database)?
                .into(),
            migration_database_url: project.login_url(wamn_role::MIGRATION_ROLE)?.into(),
            org: triple.org.clone(),
            project: triple.project.clone(),
            env: triple.env.clone(),
        })
        .await
    };
    apply(&installed, None).await?;
    let publication = name::cdc_object_name(&triple.org, &triple.project, &triple.env, &instance);
    database::execute(
        &mut project.admin().await?,
        &format!(
            "ALTER PUBLICATION {} ADD TABLE ONLY fixture_app.item",
            postgres_protocol::escape::escape_identifier(&publication),
        ),
    )
    .await?;
    let tables = crate::env_sql_effects::published_tables(
        project.login_url(wamn_role::MIGRATION_ROLE)?.as_str(),
        &publication,
    )
    .await?;
    assert!(!tables.is_empty());
    let mut saved = AppliedProjectSettings {
        archive: name::project_cluster("fixture"),
        recovered_from: None,
        restoring: None,
        event_retention: EventRetention::default(),
        pending_capacity: None,
        database: serde_json::from_value(
            json!({"instances": 1, "storage": "2Gi", "cpu": "100m", "memory": "1Gi"}),
        )?,
        postgres: PostgresSettings {
            image: "registry.example/postgres:current".into(),
            backup: None,
        },
        nats_public_key: String::new(),
        schemas: vec![installed.models["item"].schema.clone().into()],
        tables: Some(tables),
    };
    fs::write(
        root.join("migrations/0002_replace.sql"),
        "DROP TABLE fixture_app.item; CREATE TABLE fixture_app.item(id int PRIMARY KEY)",
    )?;
    fs::write(root.join("migrations/0003_fail.sql"), "SELECT 1 / 0")?;
    let mut next = installed.clone();
    next.package.version = "2.0.0".parse()?;
    let error = apply(&next, Some(&installed)).await.unwrap_err();
    assert!(matches!(
        error.downcast_ref::<sqlx::migrate::MigrateError>(),
        Some(sqlx::migrate::MigrateError::ExecuteMigration(_, 3))
    ));
    let observer_url = database::observer_url(&project.postgres, &project.database).await?;
    let mut observer = wamn_postgres::connect(observer_url.as_str()).await?;
    let mapped: bool = sqlx::query_scalar(
        "SELECT relation_oid = 'fixture_app.item'::regclass::oid
         FROM fixture_app.wamn_entity WHERE package_id='fixture' AND entity_id='item'",
    )
    .fetch_one(&mut observer)
    .await?;
    assert!(!mapped);

    // The failed upgrade left the previous manifest installed and its settings saved.
    let owner = project.login_url(wamn_role::MIGRATION_ROLE)?;
    let selection = crate::env::operation::PublicationSelection::from_manifests(
        owner.as_str(),
        &publication,
        [&installed],
    )
    .await?;
    saved.schemas = selection.schemas;
    saved.tables = Some(selection.tables);
    let mut values = render(
        &triple,
        &instance,
        &namespace,
        &saved,
        HostCapacity::default(),
        std::iter::empty(),
    )?;
    values["cdcReader"]["pause"] = false.into();
    let objects = template_chart("project", "billing", &namespace, &values)?;
    assert!(!objects.iter().any(|object| object["kind"] == "Publication"));
    apply_rendered_publication(&mut project.admin().await?, &objects).await?;
    let members =
        crate::env_sql_effects::published_tables(observer_url.as_str(), &publication).await?;
    assert!(
        members.is_empty(),
        "members after reader restart: {members:?}"
    );
    Ok(())
}

/// Apply the project chart's ALTER statements as CloudNativePG 1.30.3 does.
async fn apply_rendered_publication(
    admin: &mut sqlx::PgConnection,
    objects: &[Value],
) -> anyhow::Result<()> {
    use postgres_protocol::escape::{escape_identifier, escape_literal};
    use wamn_test_infrastructure::database;

    let Some(object) = objects
        .iter()
        .find(|object| object["kind"] == "Publication")
    else {
        return Ok(());
    };
    let spec = &object["spec"];
    let members = spec["target"]["objects"].as_array();
    let name = escape_identifier(spec["name"].as_str().unwrap());
    if let Some(entries) = members.filter(|entries| !entries.is_empty()) {
        let tables = entries
            .iter()
            .map(|entry| {
                let table = &entry["table"];
                assert_eq!(table["only"], true);
                format!(
                    "ONLY {}.{}",
                    escape_identifier(table["schema"].as_str().unwrap()),
                    escape_identifier(table["name"].as_str().unwrap()),
                )
            })
            .collect::<Vec<_>>();
        database::execute(
            admin,
            &format!("ALTER PUBLICATION {name} SET TABLE {}", tables.join(", ")),
        )
        .await?;
    }
    let publish = escape_literal(spec["parameters"]["publish"].as_str().unwrap());
    database::execute(
        admin,
        &format!("ALTER PUBLICATION {name} SET (\"publish\" = {publish})"),
    )
    .await?;
    Ok(())
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn publication_keeps_mapped_table_after_model_removal() -> anyhow::Result<()> {
    use crate::apply_package::{ApplyPackageRequest, apply_package};
    use crate::env::operation::PublicationSelection;
    use crate::env_sql_effects::published_tables;
    use postgres_protocol::escape::escape_identifier;
    use std::fs;
    use wamn_component_policy::PackageManifest;
    use wamn_release::package_source::PackageRoot;
    use wamn_test_infrastructure::database;

    let project = database::project().await?;
    let triple = Triple::new("acme".parse()?, "dev".parse()?, "billing".parse()?);
    let instance = "a1b2c3d4".parse()?;
    let namespace = name::env_key(&triple.org, &triple.env);
    let publication = name::cdc_object_name(&triple.org, &triple.project, &triple.env, &instance);
    let owner = project.login_url(wamn_role::MIGRATION_ROLE)?;
    let scratch = tempfile::tempdir()?;
    let root = scratch.path();
    fs::create_dir(root.join("generated"))?;
    fs::create_dir(root.join("migrations"))?;
    fs::write(
        root.join("migrations/0001_create.sql"),
        "CREATE TABLE fixture_app.item(id int PRIMARY KEY);
         CREATE TABLE fixture_app.other(id int PRIMARY KEY)",
    )?;
    let mut installed: PackageManifest = serde_json::from_value(json!({
        "package":{"id":"fixture","version":"1.0.0"},
        "models":{"item":{"schema":"fixture_app","table":"item","owner":"fixture",
            "default_sort":{"field":"id","direction":"ascending"},
            "audit_log":{"columns":[],"retention":"none"},"operations":{}}},
        "connections":{},"components":{}
    }))?;
    let mut other = installed.models["item"].clone();
    other.table = "other".parse()?;
    installed.models.insert(other.table.clone(), other);
    let apply = async |manifest: &PackageManifest, previous| {
        let bytes = serde_json::to_vec(manifest)?;
        fs::write(root.join(wamn_build_output::COMPILED_MANIFEST), &bytes)?;
        apply_package(ApplyPackageRequest {
            previous,
            package: PackageRoot {
                path: root.to_owned(),
                artifact_digest: Some(wamn_digest::bytes_sha256(&bytes)),
            },
            database_url: database::database_admin_url(&project.postgres, &project.database)?
                .into(),
            migration_database_url: project.login_url(wamn_role::MIGRATION_ROLE)?.into(),
            org: triple.org.clone(),
            project: triple.project.clone(),
            env: triple.env.clone(),
        })
        .await
    };
    apply(&installed, None).await?;
    database::execute(
        &mut project.admin().await?,
        &format!(
            "ALTER PUBLICATION {} ADD TABLE ONLY fixture_app.item, ONLY fixture_app.other",
            postgres_protocol::escape::escape_identifier(&publication),
        ),
    )
    .await?;
    let observer_url = database::observer_url(&project.postgres, &project.database).await?;
    let published = published_tables(observer_url.as_str(), &publication).await?;
    let mut next = installed.clone();
    next.package.version = "2.0.0".parse()?;
    let removed = next.models.remove("item").unwrap();
    apply(&next, Some(&installed)).await?;
    let mut admin = project.admin().await?;
    database::execute(
        &mut admin,
        "CREATE TABLE fixture_app.unmapped(id int PRIMARY KEY)",
    )
    .await?;
    let mut observer = wamn_postgres::connect(observer_url.as_str()).await?;
    let mapped: bool = sqlx::query_scalar(
        "SELECT relation_oid = 'fixture_app.item'::regclass::oid
         FROM fixture_app.wamn_entity WHERE package_id='fixture' AND entity_id='item'",
    )
    .fetch_one(&mut observer)
    .await?;
    assert!(mapped);

    let mut saved = AppliedProjectSettings {
        archive: name::project_cluster("fixture"),
        recovered_from: None,
        restoring: None,
        event_retention: EventRetention::default(),
        pending_capacity: None,
        database: serde_json::from_value(
            json!({"instances": 1, "storage": "2Gi", "cpu": "100m", "memory": "1Gi"}),
        )?,
        postgres: PostgresSettings {
            image: "registry.example/postgres:current".into(),
            backup: None,
        },
        nats_public_key: String::new(),
        schemas: vec![removed.schema.clone().into()],
        tables: None,
    };
    let mut missing = Vec::new();
    let mut unmapped = Vec::new();
    for (path, paused, retain) in [
        ("schema apply and refresh", false, false),
        ("reader restart", false, false),
        ("capture gap recovery and stop/pause", true, false),
        ("retain", true, true),
    ] {
        database::execute(
            &mut admin,
            &format!(
                "ALTER PUBLICATION {} ADD TABLE ONLY fixture_app.unmapped",
                escape_identifier(&publication),
            ),
        )
        .await?;
        let selection =
            PublicationSelection::from_manifests(owner.as_str(), &publication, [&next]).await?;
        saved.schemas = selection.schemas;
        saved.tables = Some(selection.tables);
        let mut values = render(
            &triple,
            &instance,
            &namespace,
            &saved,
            HostCapacity::default(),
            std::iter::empty(),
        )?;
        values["cdcReader"]["pause"] = paused.into();
        if retain {
            values["databaseConfig"] = Value::Null;
            values["controlLogin"] = Value::Null;
        }
        let objects = template_chart("project", "billing", &namespace, &values)?;
        let rendered = objects
            .iter()
            .find(|object| object["kind"] == "Publication");
        let members = rendered.and_then(|object| object["spec"]["target"]["objects"].as_array());
        let contains = |name: &str| {
            members.is_some_and(|tables| {
                tables.iter().any(|entry| {
                    entry["table"]["schema"] == removed.schema.as_str()
                        && entry["table"]["name"] == name
                })
            })
        };
        if !contains(removed.table.as_str()) {
            missing.push(path);
        }
        if contains("unmapped") {
            unmapped.push(path);
        }

        apply_rendered_publication(&mut admin, &objects).await?;
        let actual = published_tables(observer_url.as_str(), &publication).await?;
        assert_eq!(actual, published, "{path}");
    }
    assert!(
        missing.is_empty() && unmapped.is_empty(),
        "surviving table omitted by {missing:?}, unmapped table kept by {unmapped:?}"
    );
    Ok(())
}

#[test]
fn disabled_backups_use_storage_only_for_recovery() -> anyhow::Result<()> {
    let triple = Triple::new("sample".parse()?, "dev".parse()?, "billing".parse()?);
    let namespace = name::env_key(&triple.org, &triple.env);
    let instance = "abcd1234".parse()?;
    let cluster = name::project_cluster(&connection_for(&triple, &instance, &namespace).database);
    let mut applied: AppliedProjectSettings = serde_json::from_value(json!({
        "database":{"instances":1,"storage":"10Gi","memory":"1Gi","cpu":"1","backup":{"enabled":false}},
        "postgres":{"image":"example.invalid/postgres:test","backup":{"provider":"gcs","bucket":"example"}},
        "archive":cluster,"schemas":[],"nats_public_key":""
    }))?;
    let store = json!({"egress":[{"cidr":"192.0.2.1/32","port":443}]});
    let values = |settings: &AppliedProjectSettings| -> anyhow::Result<Value> {
        let mut values = render(
            &triple,
            &instance,
            &namespace,
            settings,
            HostCapacity::default(),
            std::iter::empty(),
        )?;
        super::set_backup_egress(&mut values, Some(&store))?;
        Ok(values)
    };
    let fresh = values(&applied)?;
    assert!(fresh["cluster"]["backup"].is_null());
    assert!(fresh["networkPolicy"]["objectStorage"].is_null());
    applied.archive = format!("{cluster}-r20261229t195000000000");
    applied.recovered_from = Some(configuration::Recovery {
        archive: cluster,
        target_time: Some("2026-11-18T12:00:00Z".parse()?),
    });
    let restored = values(&applied)?;
    assert_eq!(restored["cluster"]["archive"], applied.archive);
    assert_eq!(
        restored["cluster"]["recovery"]["archive"],
        fresh["cluster"]["name"]
    );
    assert_eq!(
        restored["cluster"]["recovery"]["targetTime"],
        "2026-11-18T12:00:00Z"
    );
    assert_eq!(restored["cluster"]["backup"]["enabled"], false);
    assert_eq!(restored["cluster"]["backup"]["bucket"], "example");
    assert_eq!(restored["networkPolicy"]["objectStorage"], store["egress"]);
    Ok(())
}

/// Render a chart of this repository at its own version.
fn template_chart(
    chart: &str,
    release: &str,
    namespace: &str,
    values: &Value,
) -> anyhow::Result<Vec<Value>> {
    let chart = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../deploy/charts")
        .join(chart);
    let metadata: Value = serde_saphyr::from_slice(&std::fs::read(chart.join("Chart.yaml"))?)?;
    wamn_test_infrastructure::helm::template(
        &json!({
            "chart": chart, "version": metadata["version"], "name": release,
            "namespace": wamn_kubernetes::helm::org_release_namespace(namespace),
            "values": values,
        }),
        &[],
    )
}

/// The object type, node selector and tolerations of each rendered field set that has either.
fn node_placements(objects: &[Value]) -> Vec<(Value, Value, Value)> {
    fn visit(kind: &Value, value: &Value, found: &mut Vec<(Value, Value, Value)>) {
        match value {
            Value::Object(fields) => {
                if fields.contains_key("nodeSelector") || fields.contains_key("tolerations") {
                    found.push((
                        kind.clone(),
                        value["nodeSelector"].clone(),
                        value["tolerations"].clone(),
                    ));
                }
                for field in fields.values() {
                    visit(kind, field, found);
                }
            }
            Value::Array(items) => {
                for item in items {
                    visit(kind, item, found);
                }
            }
            _ => {}
        }
    }
    let mut found = Vec::new();
    for object in objects {
        visit(&object["kind"], object, &mut found);
    }
    found
}

/// The placement that the node role contract gives one object.
fn role_placement(kind: &str, role: &str) -> Vec<(Value, Value, Value)> {
    vec![(
        json!(kind),
        json!({"wamn.dev/role": role}),
        json!([{"key": "wamn.dev/role", "operator": "Equal", "value": role, "effect": "NoSchedule"}]),
    )]
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn rollback_refuses_an_unmapped_replacement() -> anyhow::Result<()> {
    use crate::apply_package::{ApplyPackageRequest, apply_package};
    use crate::env::release::{UnmappedRollbackTable, require_rollback_mappings};
    use std::fs;
    use wamn_release::package_source::PackageRoot;
    use wamn_test_infrastructure::database;

    let project = database::project().await?;
    let triple = Triple::new("acme".parse()?, "dev".parse()?, "billing".parse()?);
    let instance = "a1b2c3d4".parse()?;
    let namespace = name::env_key(&triple.org, &triple.env);
    let publication = name::cdc_object_name(&triple.org, &triple.project, &triple.env, &instance);
    let owner = project.login_url(wamn_role::MIGRATION_ROLE)?;
    let scratch = tempfile::tempdir()?;
    let root = scratch.path();
    fs::create_dir(root.join("generated"))?;
    fs::create_dir(root.join("migrations"))?;
    let create = "CREATE TABLE fixture_app.item(id int PRIMARY KEY)";
    fs::write(root.join("migrations/0001_create.sql"), create)?;
    let bytes = serde_json::to_vec(&json!({
        "package":{"id":"fixture","version":"1.0.0"},
        "models":{"item":{"schema":"fixture_app","table":"item","owner":"fixture",
            "default_sort":{"field":"id","direction":"ascending"},
            "audit_log":{"columns":[],"retention":"none"},"operations":{}}},
        "connections":{},"components":{}
    }))?;
    fs::write(root.join(wamn_build_output::COMPILED_MANIFEST), &bytes)?;
    apply_package(ApplyPackageRequest {
        previous: None,
        package: PackageRoot {
            path: root.to_owned(),
            artifact_digest: Some(wamn_digest::bytes_sha256(&bytes)),
        },
        database_url: database::database_admin_url(&project.postgres, &project.database)?.into(),
        migration_database_url: project.login_url(wamn_role::MIGRATION_ROLE)?.into(),
        org: triple.org.clone(),
        project: triple.project.clone(),
        env: triple.env.clone(),
    })
    .await?;
    database::execute(
        &mut project.admin().await?,
        &format!(
            "ALTER PUBLICATION {} ADD TABLE ONLY fixture_app.item",
            postgres_protocol::escape::escape_identifier(&publication),
        ),
    )
    .await?;
    let tables = crate::env::operation::PublicationSelection::from_manifests(
        owner.as_str(),
        &publication,
        std::iter::empty(),
    )
    .await?
    .tables;
    let mut connection = wamn_postgres::connect(owner.as_str()).await?;
    database::execute(
        &mut connection,
        &format!("DROP TABLE fixture_app.item; {create}"),
    )
    .await?;

    let mut values = super::publication_values(
        &triple,
        &instance,
        &name::project_cluster(&project.database),
        &publication,
        &["fixture_app".parse()?],
        &tables,
    );
    values["namespace"] = json!(namespace);
    let objects = template_chart("project", "billing", &namespace, &values)?;
    assert!(objects.iter().any(|object| object["kind"] == "Publication"));
    let previous = serde_saphyr::to_string_multiple(&objects)?;
    let error = require_rollback_mappings(&mut connection, previous.as_bytes())
        .await
        .unwrap_err();
    assert!(error.downcast_ref::<UnmappedRollbackTable>().is_some());
    Ok(())
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn submit_restores_publication_member_removed_by_rollback() -> anyhow::Result<()> {
    use crate::apply_package::{ApplyPackageRequest, apply_package};
    use crate::env::operation::PublicationSelection;
    use crate::env::release::require_rollback_mappings;
    use postgres_protocol::escape::escape_identifier;
    use std::fmt::Write;
    use std::fs;
    use wamn_component_policy::PackageManifest;
    use wamn_release::package_source::PackageRoot;
    use wamn_test_infrastructure::database;

    let project = database::project().await?;
    let triple = Triple::new("acme".parse()?, "dev".parse()?, "billing".parse()?);
    let instance = "a1b2c3d4".parse()?;
    let namespace = name::env_key(&triple.org, &triple.env);
    let publication = name::cdc_object_name(&triple.org, &triple.project, &triple.env, &instance);
    let owner = project.login_url(wamn_role::MIGRATION_ROLE)?;
    let mut manifest: PackageManifest = serde_json::from_value(json!({
        "package":{"id":"fixture","version":"1.0.0"},
        "models":{"item":{"schema":"fixture_app","table":"item","owner":"fixture",
            "default_sort":{"field":"id","direction":"ascending"},
            "audit_log":{"columns":[],"retention":"none"},"operations":{}}},
        "connections":{},"components":{}
    }))?;
    // Keep a second table so the rollback still renders a Publication.
    let mut other = manifest.models["item"].clone();
    other.table = "other".parse()?;
    manifest.models.insert(other.table.clone(), other);
    let scratch = tempfile::tempdir()?;
    let root = scratch.path();
    fs::create_dir(root.join("generated"))?;
    fs::create_dir(root.join("migrations"))?;
    let mut migration = String::new();
    for model in manifest.models.values() {
        writeln!(
            migration,
            "CREATE TABLE {}.{}(id int PRIMARY KEY);",
            escape_identifier(model.schema.as_str()),
            escape_identifier(model.table.as_str()),
        )?;
    }
    fs::write(root.join("migrations/0001_create.sql"), migration)?;
    let bytes = serde_json::to_vec(&manifest)?;
    fs::write(root.join(wamn_build_output::COMPILED_MANIFEST), &bytes)?;
    apply_package(ApplyPackageRequest {
        previous: None,
        package: PackageRoot {
            path: root.to_owned(),
            artifact_digest: Some(wamn_digest::bytes_sha256(&bytes)),
        },
        database_url: database::database_admin_url(&project.postgres, &project.database)?.into(),
        migration_database_url: project.login_url(wamn_role::MIGRATION_ROLE)?.into(),
        org: triple.org.clone(),
        project: triple.project.clone(),
        env: triple.env.clone(),
    })
    .await?;

    let item = &manifest.models["item"];
    let is_item = |table: &wamn_package::package_schema::PublicationTable| {
        table.schema.as_str() == item.schema.as_str() && table.name.as_str() == item.table.as_str()
    };
    let mut admin = project.admin().await?;
    let observer = database::observer_url(&project.postgres, &project.database).await?;
    for (phase, rollback) in [("install", false), ("rollback", true), ("submit", false)] {
        let mut selection =
            PublicationSelection::from_manifests(owner.as_str(), &publication, [&manifest]).await?;
        if rollback {
            selection.tables.retain(|table| !is_item(table));
        }
        let mut values = super::publication_values(
            &triple,
            &instance,
            &name::project_cluster(&project.database),
            &publication,
            &selection.schemas,
            &selection.tables,
        );
        values["namespace"] = json!(namespace);
        let objects = template_chart("project", "billing", &namespace, &values)?;
        if rollback {
            let previous = serde_saphyr::to_string_multiple(&objects)?;
            let mut connection = wamn_postgres::connect(owner.as_str()).await?;
            require_rollback_mappings(&mut connection, previous.as_bytes()).await?;
        }

        apply_rendered_publication(&mut admin, &objects).await?;
        let members =
            crate::env_sql_effects::published_tables(observer.as_str(), &publication).await?;
        assert_eq!(members.iter().any(is_item), !rollback, "{phase}");
    }
    Ok(())
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn empty_selection_removes_last_unmapped_member() -> anyhow::Result<()> {
    use crate::env::operation::PublicationSelection;
    use crate::env_sql_effects::published_tables;
    use wamn_test_infrastructure::database;

    let project = database::project().await?;
    let triple = Triple::new("acme".parse()?, "dev".parse()?, "billing".parse()?);
    let instance = "a1b2c3d4".parse()?;
    let namespace = name::env_key(&triple.org, &triple.env);
    let publication = name::cdc_object_name(&triple.org, &triple.project, &triple.env, &instance);
    let owner = project.login_url(wamn_role::MIGRATION_ROLE)?;
    database::execute(
        &mut project.admin().await?,
        &format!(
            "CREATE TABLE acme_model.unmapped(id int PRIMARY KEY);
             ALTER PUBLICATION {} ADD TABLE ONLY acme_model.unmapped",
            postgres_protocol::escape::escape_identifier(&publication),
        ),
    )
    .await?;
    let observer = database::observer_url(&project.postgres, &project.database).await?;
    let before = published_tables(observer.as_str(), &publication).await?;
    assert_eq!(before.len(), 1);
    assert_eq!(before[0].name.as_str(), "unmapped");
    let selection = PublicationSelection::from_manifests(owner.as_str(), &publication, []).await?;
    assert!(selection.tables.is_empty());
    let mut values = super::publication_values(
        &triple,
        &instance,
        "billing",
        &publication,
        &selection.schemas,
        &selection.tables,
    );
    values["namespace"] = json!(namespace);
    let objects = template_chart("project", "billing", &namespace, &values)?;
    let rendered = objects.iter().find(|object| object["kind"] == "Publication");
    assert_eq!(
        rendered.map(|object| &object["spec"]["target"]["objects"]),
        None
    );

    let capture = project.login_url(wamn_role::CDC_LOGIN)?;
    crate::capture_sql::apply_cdc_sql(
        owner.as_str(),
        capture.as_str(),
        &selection.schemas,
        &publication,
        &project.database,
        &selection.tables,
    )
    .await?;
    let after = published_tables(observer.as_str(), &publication).await?;
    assert!(after.is_empty(), "members after empty selection: {after:?}");
    let mut reader = wamn_postgres::connect(observer.as_str()).await?;
    assert!(crate::capture_sql::publication_exists(&mut reader, &publication).await?);
    let slot_exists: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT FROM pg_replication_slots
         WHERE slot_name = $1 AND database = current_database() AND plugin = 'pgoutput')",
    )
    .bind(&publication)
    .fetch_one(&mut reader)
    .await?;
    assert!(slot_exists);

    database::execute(
        &mut project.admin().await?,
        "INSERT INTO acme_model.unmapped (id) VALUES (1)",
    )
    .await?;
    let mut capture = wamn_postgres::connect(capture.as_str()).await?;
    sqlx::query(
        "SELECT FROM pg_logical_slot_peek_binary_changes(
            $1, NULL, NULL, 'proto_version', '1', 'publication_names', $2)",
    )
    .bind(&publication)
    .bind(&publication)
    .execute(&mut capture)
    .await
    .expect("pgoutput can decode with the empty publication");
    Ok(())
}
