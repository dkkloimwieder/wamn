use super::*;
use serde_json::json;
use wamn_package::manifest::CdcDisposition;
use wamn_test_infrastructure::{database, identity, publish::source_manifest};
use wamn_workflow_graph::GraphNode;

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn package_apply_refuses_excluding_an_enabled_data_change_source() -> anyhow::Result<()> {
    let project = database::project().await?;
    let url = project.login_url(wamn_role::MIGRATION_ROLE)?;
    let app = AppConfig {
        org: "acme".parse()?,
        project: "billing".parse()?,
        env: "dev".parse()?,
        app: "consumer".parse()?,
        grant_cache_seconds: 0,
        connections: Vec::new(),
        components: Vec::new(),
    };
    let manifest = source_manifest();
    let package = manifest.package.id.clone();
    let model = manifest.models.first_key_value().unwrap().0.clone();
    let graph = WorkflowGraph::parse(&json!({
        "format-version": "0.3", "graph-id": "process_source", "version": 1,
        "nodes": {
            "entry": {"entry": {"data-change": {
                "package": package, "entity": model, "ops": ["insert"]
            }}},
            "handler": {"call": {"sibling": "consumer", "export": "consumer:handlers/change@1.0.0"}}
        },
        "edges": [{"from": "entry", "to": "handler"}]
    }))?;
    let entry_node: wamn_package::canonical_name::CanonicalName = "entry".parse()?;
    let GraphNode::Entry(entry) = &graph.nodes[&entry_node] else {
        unreachable!("the workflow fixture has a data-change entry");
    };
    let mut admin = project.admin().await?;
    let principal = identity::platform_principal_id(&mut admin, "wamn:apply-package").await?;
    let mut transaction =
        identity::transaction(&mut admin, &principal, "admin:seed-workflow").await?;
    let inserted = wamn_plugin::workflow::insert_version(
        &mut transaction,
        &app,
        &graph,
        1,
        entry,
        Some("worker"),
        &principal,
    )
    .await?;
    assert!(inserted.is_some());
    wamn_plugin::workflow::enable_version(&mut transaction, &app, &graph.graph_id, 1).await?;
    transaction.commit().await?;

    let mut manifests = BTreeMap::from([(package.clone(), manifest)]);
    check_capture_workflows(url.as_str(), &app.env, &manifests).await?;
    manifests
        .get_mut(&package)
        .unwrap()
        .models
        .get_mut(&model)
        .unwrap()
        .cdc = Some(CdcDisposition::Excluded);
    let refusal = check_capture_workflows(url.as_str(), &app.env, &manifests)
        .await
        .unwrap_err();
    assert!(refusal.to_string().contains(&format!("{package}/{model}")));
    manifests.get_mut(&package).unwrap().models.remove(&model);
    let refusal = check_capture_workflows(url.as_str(), &app.env, &manifests)
        .await
        .unwrap_err();
    assert!(refusal.to_string().contains(&format!("{package}/{model}")));
    Ok(())
}
