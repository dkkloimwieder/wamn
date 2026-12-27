//! Validate event subscriptions against the packages effective after this deploy.

use super::{BTreeMap, PackageManifest, PackageName};
use anyhow::{Context as _, Result, ensure};
use wamn_component_policy::{PLATFORM_IMPORT_REGISTRY, platform_import_row};
use wamn_package::{
    event_topic::EventSource, manifest::canonical_operation_identity,
    package_schema::captured_models,
};

// The worker returns only the tail of its log. Repeat missing sources after migrations.
pub(super) struct Warnings(Vec<String>);

impl Drop for Warnings {
    fn drop(&mut self) {
        for warning in &self.0 {
            eprintln!("warning: {warning}");
        }
    }
}

/// Refuse a handler that was not built with the current event package.
///
/// The host passes the current event record, so such a handler fails on each message.
pub(super) fn require_event_package(
    incoming: &BTreeMap<PackageName, PackageManifest>,
) -> Result<()> {
    let event = PLATFORM_IMPORT_REGISTRY
        .iter()
        .find(|row| row.package == "wamn:event")
        .context("wamn:event missing from platform imports")?;
    for (package, manifest) in incoming {
        for (name, operation) in &manifest.custom_operations {
            if operation.type_ != wamn_package::OperationType::EventHandler {
                continue;
            }
            let export = canonical_operation_identity(&manifest.package, name)?;
            let component = manifest
                .deploy
                .iter()
                .flat_map(|deploy| deploy.components.values())
                .map(|component| &component.descriptor)
                .find(|descriptor| descriptor.operations.contains_key(export.as_str()));
            ensure!(
                component.is_some_and(|descriptor| {
                    descriptor
                        .imports
                        .iter()
                        .any(|import| platform_import_row(import) == Some(event))
                }),
                "handler {package}.{name} is not built with {}@{}. \
                 Build and publish package {package} again",
                event.package,
                event.version,
            );
        }
    }
    Ok(())
}

pub(super) async fn check(
    client: &mut sqlx::PgConnection,
    incoming: &BTreeMap<PackageName, PackageManifest>,
    installed: &BTreeMap<&PackageName, &PackageManifest>,
) -> Result<Warnings> {
    let mut roles = BTreeMap::new();
    let warnings = check_sources(incoming, installed, &mut roles)?;
    if !roles.is_empty() {
        // The first package creates admin after its migrations.
        let invalid: Option<String> = sqlx::query_scalar(
            "SELECT requested.name FROM unnest($1::text[]) AS requested(name)
             LEFT JOIN platform.role AS r USING (name)
             WHERE NOT COALESCE(r.active, requested.name = 'admin') LIMIT 1",
        )
        .bind(roles.keys().copied().collect::<Vec<_>>())
        .fetch_optional(client)
        .await?;
        if let Some(role) = invalid {
            let (package, name) = roles[role.as_str()];
            anyhow::bail!("handler {package}.{name} requires an active role {role}");
        }
    }
    Ok(warnings)
}

fn check_sources<'a>(
    incoming: &'a BTreeMap<PackageName, PackageManifest>,
    installed: &BTreeMap<&PackageName, &PackageManifest>,
    roles: &mut BTreeMap<
        &'a str,
        (
            &'a PackageName,
            &'a wamn_package::local_operation::LocalOperation,
        ),
    >,
) -> Result<Warnings> {
    let mut warnings = Warnings(Vec::new());
    for (package, manifest) in incoming {
        for (name, operation) in &manifest.custom_operations {
            let Some(topics) = &operation.topics else {
                continue;
            };
            let subscription = if let Some(role) = &operation.role {
                roles.insert(role.as_str(), (package, name));
                "handler"
            } else {
                "screen topic"
            };
            for topic in topics {
                let Some(source) = incoming
                    .get(&topic.package)
                    .or_else(|| installed.get(&topic.package).copied())
                else {
                    let hint = match topic.source {
                        EventSource::DataChange { .. } => "",
                        EventSource::Topic(_) => ". The source can also be an edge device",
                    };
                    let warning = format!(
                        "{subscription} {package}.{name} subscribes to {topic} but its source package is absent{hint}"
                    );
                    tracing::warn!("{warning}");
                    warnings.0.push(warning);
                    continue;
                };
                if let EventSource::DataChange { model, .. } = &topic.source {
                    ensure!(
                        captured_models(source).any(|(name, _)| name == model),
                        "handler {package}.{name} requires a captured model for {topic}"
                    );
                }
            }
        }
    }
    Ok(warnings)
}

#[cfg(test)]
#[test]
fn screen_topic_warns_for_an_absent_source_without_requiring_a_handler() -> Result<()> {
    let manifest: PackageManifest = serde_json::from_value(serde_json::json!({
        "package":{"id":"overlay","version":"1.0.0"},
        "models":{}, "connections":{}, "components":{},
        "custom_operations":{"reading.live":{
            "type":"screen_topic","visibility":"public","permission":"reading.live",
            "input":{"fields":[]},"topics":["device.reading.*"]
        }}
    }))?;
    let incoming = BTreeMap::from([(manifest.package.id.clone(), manifest)]);
    require_event_package(&incoming)?;
    let mut roles = BTreeMap::new();
    let warnings = check_sources(&incoming, &BTreeMap::new(), &mut roles)?;
    assert!(roles.is_empty());
    assert!(warnings.0.iter().any(
        |warning| warning.contains("screen topic overlay.reading.live")
            && warning.contains("device.reading.*")
    ));
    Ok(())
}

#[cfg(test)]
#[test]
fn deploy_refuses_a_handler_without_the_current_event_package() -> Result<()> {
    use serde_json::json;

    const EXPORT: &str = "sink:events/track@1.0.0";
    let packages = |operations: serde_json::Value, import: &str| -> Result<_> {
        let digest = wamn_digest::bytes_sha256(b"sink");
        let manifest: PackageManifest = serde_json::from_value(json!({
            "package": {"id": "sink", "version": "1.0.0"},
            "models": {}, "connections": {}, "components": {"sink": {}},
            "custom_operations": operations,
            "deploy": {"routes": {}, "components": {"sink": {
                "image_digest": digest,
                "descriptor": {
                    "component": "sink", "interface-version": "0.1.0",
                    "component-digest": digest,
                    "operations": {EXPORT: {
                        "input-ports": [], "output-ports": [], "parameters": []
                    }},
                    "imports": ["wamn:node/types@0.2.0", import],
                    "imports-fingerprint": digest, "effects": [], "connections": []
                }
            }}}
        }))?;
        Ok(BTreeMap::from([(manifest.package.id.clone(), manifest)]))
    };
    let handler = json!({"events.track": {
        "type": "event_handler", "visibility": "private", "input": {"fields": []},
        "topics": ["source.wamn.cdc.item.*"], "role": "admin"
    }});
    let current = PLATFORM_IMPORT_REGISTRY
        .iter()
        .find(|row| row.package == "wamn:event")
        .unwrap();
    require_event_package(&packages(
        handler.clone(),
        &format!("wamn:event/event@{}", current.version),
    )?)?;
    for old in ["wamn:node/event@0.2.0", "wamn:event/event@0.0.1"] {
        let refusal = require_event_package(&packages(handler.clone(), old)?)
            .unwrap_err()
            .to_string();
        assert!(refusal.contains("handler sink.events.track"), "{refusal}");
        assert!(refusal.contains("package sink again"), "{refusal}");
        require_event_package(&packages(json!({}), old)?)?;
    }
    Ok(())
}

#[cfg(test)]
#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn handler_sources_and_roles() -> Result<()> {
    use sqlx::Connection as _;
    use wamn_test_infrastructure::{containers, identity};

    let postgres = containers::start_postgres().await?;
    let database = identity::project(&postgres, "project").await;
    let mut client = wamn_postgres::connect(database.as_str()).await?;
    let handler: PackageManifest = serde_json::from_value(serde_json::json!({
        "package":{"id":"sink","version":"1.0.0"},
        "models":{}, "connections":{}, "components":{"sink":{}},
        "custom_operations":{"events.track":{
            "type":"event_handler","visibility":"private","input":{"fields":[]},
            "topics":["source.wamn.cdc.item.*"],"role":"admin"
        }}
    }))?;
    let source: PackageManifest = serde_json::from_value(serde_json::json!({
        "package":{"id":"source","version":"1.0.0"},
        "models":{"item":{"schema":"catalog","table":"item","owner":"source",
            "default_sort":{"field":"id","direction":"ascending"},
            "audit_log":{"columns":[],"retention":"none"},"operations":{}}},
        "connections":{}, "components":{}
    }))?;
    let mut incoming = BTreeMap::from([(handler.package.id.clone(), handler)]);
    assert!(
        !check(&mut client, &incoming, &BTreeMap::new())
            .await?
            .0
            .is_empty()
    );
    let installed = BTreeMap::from([(&source.package.id, &source)]);
    assert!(
        check(&mut client, &incoming, &installed)
            .await?
            .0
            .is_empty()
    );
    let mut changed = source.clone();
    changed.models.get_mut("item").unwrap().cdc =
        Some(wamn_package::manifest::CdcDisposition::Excluded);
    incoming.insert(source.package.id.clone(), changed);
    assert!(check(&mut client, &incoming, &installed).await.is_err());
    incoming.get_mut(&source.package.id).unwrap().models.clear();
    assert!(check(&mut client, &incoming, &installed).await.is_err());
    let mut topic_only = incoming.clone();
    topic_only
        .get_mut("sink")
        .unwrap()
        .custom_operations
        .get_mut("events.track")
        .unwrap()
        .topics = Some(vec!["source.item.*".parse()?]);
    assert!(
        check(&mut client, &topic_only, &BTreeMap::new())
            .await?
            .0
            .is_empty()
    );
    topic_only.remove(&source.package.id);
    assert_eq!(
        check(&mut client, &topic_only, &BTreeMap::new())
            .await?
            .0
            .len(),
        1
    );
    incoming.remove(&source.package.id);
    let role = |incoming: &mut BTreeMap<PackageName, PackageManifest>, name: &str| {
        incoming
            .get_mut("sink")
            .unwrap()
            .custom_operations
            .get_mut("events.track")
            .unwrap()
            .role = Some(name.parse().unwrap());
    };
    role(&mut incoming, "clerk");
    assert!(check(&mut client, &incoming, &installed).await.is_err());
    let mut tx = client.begin().await?;
    sqlx::raw_sql(sqlx::AssertSqlSafe(
        wamn_postgres::bind_platform_principal_sql(wamn_principal::PlatformComponent::Provisioning),
    ))
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "INSERT INTO platform.role (name, active) VALUES ('clerk', true), ('admin', false)",
    )
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    check(&mut client, &incoming, &installed).await?;
    role(&mut incoming, "admin");
    assert!(check(&mut client, &incoming, &installed).await.is_err());
    Ok(())
}
