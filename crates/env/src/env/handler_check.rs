//! Validate event subscriptions against the packages effective after this deploy.

use super::{BTreeMap, PackageManifest, PackageName};
use anyhow::{Result, ensure};
use wamn_package::{event_topic::EventSource, package_schema::captured_models};

// The worker returns only the tail of its log. Repeat missing sources after migrations.
pub(super) struct Warnings(Vec<String>);

impl Drop for Warnings {
    fn drop(&mut self) {
        for warning in &self.0 {
            eprintln!("warning: {warning}");
        }
    }
}

pub(super) async fn check(
    client: &mut sqlx::PgConnection,
    incoming: &BTreeMap<PackageName, PackageManifest>,
    installed: &BTreeMap<&PackageName, &PackageManifest>,
) -> Result<Warnings> {
    let mut warnings = Warnings(Vec::new());
    let mut roles = BTreeMap::new();
    for (package, manifest) in incoming {
        for (name, operation) in &manifest.custom_operations {
            let Some(topics) = &operation.topics else {
                continue;
            };
            let role = operation.role.as_ref().expect("validated handler role");
            roles.insert(role.as_str(), (package, name));
            for topic in topics {
                let Some(source) = incoming
                    .get(&topic.package)
                    .or_else(|| installed.get(&topic.package).copied())
                else {
                    let warning = format!(
                        "handler {package}.{name} subscribes to {topic} but its source package is absent"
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
