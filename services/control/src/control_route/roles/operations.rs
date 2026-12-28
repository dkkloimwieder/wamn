//! Discover the operations available to roles in one environment.
use super::{ADMIN_ROLE, AppConfig, DeclaredRefusal, EnvTarget, OrgId, Refusal};
use crate::env_status::{read_workloads, workload_data};
use std::collections::{BTreeMap, BTreeSet};
use wamn_app::app_config::APP_CONFIG;
use wamn_authentication::administration::permission_is_grantable;
use wamn_env::status::{Workload, project_workloads};
use wamn_kubernetes_client::client::KubernetesApi;
use wamn_routes::host_wire::{PermissionListResult, PermissionListResultOperation};
use wamn_routes::{HostRouteAuthority, HostRouteSet};

fn unavailable(message: String) -> Refusal {
    DeclaredRefusal::AppOperationsUnavailable {
        field: "env".into(),
        message,
    }
    .into()
}

pub(super) async fn read(
    api: &KubernetesApi,
    namespace: &str,
    org: &OrgId,
    target: &EnvTarget,
) -> Result<Vec<AppConfig>, Refusal> {
    let items = read_workloads(api, namespace).await.map_err(|error| {
        tracing::warn!(%error, namespace, "could not list environment workloads");
        unavailable("Kubernetes did not return the environment workloads.".into())
    })?;
    let mut apps = Vec::new();
    for workload in project_workloads(
        org,
        &target.project,
        &target.env,
        items.iter().map(workload_data),
    ) {
        decode(&workload, org, target, &mut apps)?;
    }
    Ok(apps)
}

fn decode(
    workload: &Workload<'_>,
    org: &OrgId,
    target: &EnvTarget,
    apps: &mut Vec<AppConfig>,
) -> Result<(), Refusal> {
    let name = workload.name.unwrap_or("<unnamed>");
    let invalid = |cause: &str| {
        tracing::warn!(workload = name, cause, "unreadable app configuration");
        unavailable(format!(
            "The configuration of workload {name} is not readable."
        ))
    };
    let components = workload.data["spec"]["template"]["spec"]["components"]
        .as_array()
        .ok_or_else(|| invalid("missing components"))?;
    let before = apps.len();
    for component in components {
        let Some(value) = component["localResources"]["config"].get(APP_CONFIG) else {
            continue;
        };
        let text = value
            .as_str()
            .ok_or_else(|| invalid("expected configuration text"))?;
        let app: AppConfig = serde_json::from_str(text).map_err(|error| {
            invalid(&format!(
                "{:?} at line {}, column {}",
                error.classify(),
                error.line(),
                error.column()
            ))
        })?;
        if &app.org != org || app.project != target.project || app.env != target.env {
            return Err(invalid("wrong project environment"));
        }
        apps.push(app);
    }
    if apps.len() == before {
        return Err(invalid("missing wamn.app"));
    }
    Ok(())
}

pub(super) fn list(
    apps: &[AppConfig],
    role: String,
    rows: Vec<String>,
    workflows: Vec<(String, String)>,
) -> anyhow::Result<PermissionListResult> {
    #[derive(Default)]
    struct Operation<'a> {
        apps: BTreeSet<&'a str>,
        host: Option<(HostRouteSet, HostRouteAuthority)>,
        selected: bool,
    }
    let deployed: BTreeSet<_> = apps.iter().map(|app| app.app.as_str()).collect();
    let mut references: BTreeMap<String, Operation<'_>> = BTreeMap::new();
    for app in apps {
        for reference in app.public_references() {
            references
                .entry(reference.to_owned())
                .or_default()
                .apps
                .insert(app.app.as_str());
        }
    }
    for (app, id) in workflows {
        let app = wamn_registry::AppName::try_from(app)?;
        let reference = wamn_routes::workflow_permission(&app, &id);
        let names = &mut references.entry(reference).or_default().apps;
        if let Some(name) = deployed.get(app.as_str()) {
            names.insert(name);
        }
    }
    for set in [HostRouteSet::App, HostRouteSet::Control] {
        for (_, route) in set.attachments() {
            let authority = route.route.authority;
            if set == HostRouteSet::Control && authority != HostRouteAuthority::Granted {
                continue;
            }
            let entry = references.entry(route.reference.clone()).or_default();
            entry.host = Some((set, authority));
            if set == HostRouteSet::App {
                entry.apps.extend(&deployed);
            }
        }
    }
    for row in rows {
        references.entry(row).or_default().selected = true;
    }
    let operations = references
        .into_iter()
        .map(|(operation, entry)| PermissionListResultOperation {
            served: !entry.apps.is_empty()
                || matches!(entry.host, Some((HostRouteSet::Control, _))),
            host_route: entry.host.is_some(),
            admin_only: matches!(entry.host, Some((_, HostRouteAuthority::Admin))),
            grantable: permission_is_grantable(&operation),
            selected: entry.selected,
            operation,
            apps: entry.apps.into_iter().map(str::to_owned).collect(),
        })
        .collect();
    Ok(PermissionListResult {
        admin: role == ADMIN_ROLE,
        role,
        operations,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config(name: &str) -> anyhow::Result<AppConfig> {
        Ok(AppConfig {
            org: "acme".parse()?,
            project: "billing".parse()?,
            env: "dev".parse()?,
            app: name.parse()?,
            grant_cache_seconds: 0,
            connections: Vec::new(),
            components: Vec::new(),
            screen_topics: BTreeMap::from([(
                "overlay:reading/live@1.0.0".parse()?,
                vec!["device.reading.*".parse()?],
            )]),
        })
    }
    #[test]
    fn screen_topic_is_served_and_grantable() -> anyhow::Result<()> {
        let list = list(&[config("receiving")?], "reader".into(), vec![], vec![])?;
        assert!(
            list.operations
                .iter()
                .any(|op| op.operation == "overlay:reading/live" && op.served && op.grantable)
        );
        Ok(())
    }

    #[test]
    fn operations_merge_apps_workflows_and_stored_permissions() -> anyhow::Result<()> {
        let apps = [config("shipping")?, config("receiving")?];
        let workflow = wamn_routes::workflow_permission(&apps[0].app, "dispatch");
        let missing = wamn_routes::workflow_permission(&"offline".parse()?, "dispatch");
        let result = list(
            &apps,
            "reader".into(),
            vec!["old:orders/show".into(), "overlay:reading/live".into()],
            vec![
                ("shipping".into(), "dispatch".into()),
                ("offline".into(), "dispatch".into()),
            ],
        )?;
        assert!(
            result
                .operations
                .windows(2)
                .all(|pair| pair[0].operation < pair[1].operation)
        );
        let get = |reference: &str| {
            result
                .operations
                .iter()
                .find(|op| op.operation == reference)
                .expect("listed operation")
        };
        let shared = get("overlay:reading/live");
        assert_eq!(shared.apps, ["receiving", "shipping"]);
        assert!(shared.selected && !shared.host_route);
        assert_eq!(get(&workflow).apps, ["shipping"]);
        assert!(!get(&missing).served);
        let old = get("old:orders/show");
        assert!(old.selected && !old.served);
        for (_, route) in HostRouteSet::App.attachments() {
            let op = get(&route.reference);
            assert!(op.host_route && op.served);
            assert_eq!(op.apps, shared.apps);
            assert_eq!(
                op.admin_only,
                route.route.authority == HostRouteAuthority::Admin
            );
        }
        let empty = list(&[], "admin".into(), vec![], vec![])?;
        for op in empty.operations {
            assert!(op.host_route && op.apps.is_empty());
            assert_eq!(
                op.served,
                HostRouteSet::Control
                    .attachments()
                    .any(|(_, route)| route.reference == op.operation
                        && route.route.authority == HostRouteAuthority::Granted)
            );
        }
        for (_, route) in HostRouteSet::Control
            .attachments()
            .filter(|(_, route)| route.route.authority == HostRouteAuthority::Granted)
        {
            let op = get(&route.reference);
            assert!(op.host_route && op.served && op.grantable && op.apps.is_empty());
        }
        Ok(())
    }

    #[test]
    fn workload_requires_readable_configs_for_this_environment() -> anyhow::Result<()> {
        use serde_json::{Value, json};
        let target: EnvTarget = serde_json::from_value(json!({"project":"billing","env":"dev"}))?;
        let org = "acme".parse()?;
        let read = |components: Value| {
            let mut apps = Vec::new();
            decode(
                &Workload {
                    name: Some("orders"),
                    annotations: None,
                    data: &json!({"spec":{"template":{"spec":{"components":components}}}}),
                },
                &org,
                &target,
                &mut apps,
            )?;
            Ok::<_, Refusal>(apps)
        };
        let component = |text: &str| json!({"localResources":{"config":{(APP_CONFIG):text}}});
        let mut app = config("receiving")?;
        let valid = component(&serde_json::to_string(&app)?);
        assert_eq!(
            read(json!([{}, valid])).expect("ingress config"),
            std::slice::from_ref(&app)
        );
        app.env = "prod".parse()?;
        for components in [
            json!([{}]),
            json!([valid, component("{")]),
            json!([component(&serde_json::to_string(&app)?)]),
        ] {
            assert!(
                matches!(read(components), Err(Refusal::Declared(error))
                    if matches!(*error, DeclaredRefusal::AppOperationsUnavailable { .. }))
            );
        }
        Ok(())
    }
}
