//! Project deployment chart values.

use std::collections::BTreeMap;

use crate::app_chart::plan::workload_name;
use serde_json::{Value, json};
use wamn_event::reader::CDC_PUBLISH;
use wamn_platform_install::{org::SYSTEM_DATABASE_CA, provision_org::APPLY_SECRET};
use wamn_postgres::database::{ConnectionConfig, capture_configuration};
use wamn_registry::{
    AppName, Triple, instance_suffix::InstanceSuffix, name, resource_names::app_release_name,
};

use anyhow::Context as _;

use super::{Platform, document::Client, lifecycle::reader_values};
use crate::{
    platform_env::database_values, provision_project_env::workload,
    registry::configuration::AppliedProjectSettings,
};

struct ReaderChart<'a> {
    image: &'a str,
    nats_url: &'a str,
    registry_token_metadata: bool,
}

pub(super) fn project_values<'a>(
    platform: &Platform,
    triple: &Triple,
    instance: &InstanceSuffix,
    connection: &ConnectionConfig,
    applied: &AppliedProjectSettings,
    capacity: crate::platform_env::HostCapacity,
    apps: impl Iterator<Item = (&'a AppName, &'a Option<Client>)>,
) -> anyhow::Result<Value> {
    let image = platform
        .selected_chart
        .as_ref()
        .context("release chart is not selected")?
        .image("host")?;
    let mut values = render_project_values(
        triple,
        instance,
        connection,
        applied,
        capacity,
        apps,
        &ReaderChart {
            image,
            nats_url: &platform.nats_url,
            registry_token_metadata: platform.packages.registry_token_metadata,
        },
        platform.node_roles,
    )?;
    set_backup_egress(&mut values, platform.object_store.as_ref())?;
    Ok(values)
}

/// Allow the database to reach storage only for backup or recovery.
///
/// # Errors
/// Returns an error when S3 has no egress rules, or when the list is empty.
pub fn set_backup_egress(values: &mut Value, store: Option<&Value>) -> anyhow::Result<()> {
    let backup = &values["cluster"]["backup"];
    if backup.is_null() {
        return Ok(());
    }
    values["networkPolicy"]["objectStorage"] = match store
        .and_then(|store| store["egress"].as_array())
    {
        Some(rules) if !rules.is_empty() => json!(rules),
        None if backup["provider"] == "gcs" => wamn_platform_install::org::gcp_api_destinations(),
        _ => anyhow::bail!("PostgreSQL backup requires objectStore.egress"),
    };
    Ok(())
}

#[expect(clippy::too_many_arguments, reason = "resolved inputs for one chart")]
fn render_project_values<'a>(
    triple: &Triple,
    instance: &InstanceSuffix,
    connection: &ConnectionConfig,
    applied: &AppliedProjectSettings,
    capacity: crate::platform_env::HostCapacity,
    apps: impl Iterator<Item = (&'a AppName, &'a Option<Client>)>,
    reader: &ReaderChart<'_>,
    node_roles: bool,
) -> anyhow::Result<Value> {
    let mut values = database_values(
        connection,
        capacity,
        &applied.database,
        &applied.postgres,
        node_roles,
    )?;
    values["cluster"]["archive"] = applied.archive.as_str().into();
    if let Some(source) = &applied.recovered_from {
        let cluster = &mut values["cluster"];
        cluster["recovery"] = json!({"archive":source.archive,"targetTime":source.target_time});
        if cluster["backup"].is_null() {
            cluster["backup"] = json!({"enabled":false});
            crate::platform_env::add_destination(cluster, &applied.postgres)?;
        }
    }
    let cluster = name::project_cluster(&connection.database);
    let publication = name::cdc_object_name(&triple.org, &triple.project, &triple.env, instance);
    set_operation_values(&mut values, triple, &cluster, &connection.database, apps)?;
    values["publication"] = publication_values(
        triple,
        instance,
        &cluster,
        &publication,
        &applied.schemas,
        applied.tables.as_deref().unwrap_or_default(),
    )["publication"]
        .take();
    values["databaseConfig"] =
        workload::configuration_values(triple, instance, &workload::connections(connection)?)?;
    values["cdcReader"] = reader_values(
        triple,
        &capture_configuration(connection.clone())?,
        reader.image,
        reader.nats_url,
        reader.registry_token_metadata,
    );
    values["cdcReader"]["natsPublicKey"] = json!(applied.nats_public_key);
    Ok(values)
}

#[cfg(test)]
mod tests;

/// Select a retained database generation for deletion.
pub fn delete_values(namespace: &str, cluster: &str, database: &str) -> Value {
    json!({"namespace": namespace, "deleteData": {"database": database, "cluster": cluster}})
}

/// Set worker and control login values on the project release.
///
/// # Errors
/// Returns an error when the coordinates cannot name an environment resource.
pub fn set_operation_values<'a>(
    values: &mut Value,
    triple: &Triple,
    cluster: &str,
    database: &str,
    apps: impl Iterator<Item = (&'a AppName, &'a Option<Client>)>,
) -> anyhow::Result<()> {
    let name = {
        wamn_registry::name::validate_project_env(&triple.org, &triple.project, &triple.env)?;
        name::project_env_resource_name(&triple.org, &triple.project, &triple.env)
    };
    let capture = name::cdc_reader_name(&triple.org, &triple.project, &triple.env);
    let mut workloads = Vec::new();
    let mut policies = Vec::new();
    let mut clients = BTreeMap::new();
    for (app, client) in apps {
        if let Some(client) = client {
            clients.insert(app, client);
        }
        let release = app_release_name(&triple.org, &triple.project, &triple.env, app);
        workloads.push(workload_name(&release));
        policies.push(format!("{release}-allow-public-integration-ports"));
    }
    values["webClients"] = json!({
        "name": name::web_clients_service(&triple.org, &triple.project, &triple.env),
        "project": triple.project,
        "apps": clients,
    });
    let login_secrets = [
        APPLY_SECRET.into(),
        name::project_login_certificate(database, wamn_role::MIGRATION_ROLE),
        name::project_login_certificate(database, wamn_role::CDC_LOGIN),
    ];
    values["operations"] = json!({
        "name":name,"cluster":cluster,
        "capture":capture,
        "hostGroup":wamn_registry::name::env_host_name(&triple.org, &triple.env),
        "hostAccount":name::env_service_account(&triple.org, &triple.env),
        "workflowSecret":name::env_nats_secret(&triple.org, &triple.env, "workflow"),
        "controlNamespace":triple.org,
        "controlDeployment":wamn_registry::name::control_resource(&triple.org),
        "workloads":workloads,
        "appNetworkPolicies":policies,
        "loginSecrets":login_secrets,
        "systemCa":SYSTEM_DATABASE_CA,
        "publication":database,
    });
    values["controlLogin"] = json!({
        "name":format!("{name}-platform-login"),
        "controlNamespace":triple.org,
        "controlAccount":wamn_registry::name::control_service_account(&triple.org),
        "platformLogin":wamn_registry::name::project_login_certificate(database, wamn_role::PLATFORM_LOGIN),
    });
    Ok(())
}

pub fn publication_values(
    triple: &wamn_registry::Triple,
    instance: &wamn_registry::instance_suffix::InstanceSuffix,
    cluster: &str,
    name: &str,
    schemas: &[wamn_package::canonical_name::CanonicalName],
    tables: &[wamn_package::package_schema::PublicationTable],
) -> Value {
    json!({"publication":{"name":name,"cluster":cluster,"org":triple.org,"project":triple.project,"env":triple.env,
        "database":name::project_env_database_name(&triple.org,&triple.project,&triple.env,instance),
        "schemas":schemas,"tables":tables,"publish":CDC_PUBLISH}})
}
