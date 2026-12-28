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
        screen_topics: std::collections::BTreeMap::new(),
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

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn empty_publication_keeps_its_tables_on_retry() -> anyhow::Result<()> {
    use crate::capture_sql::ensure_publication;

    let project = database::project().await?;
    let mut owner = connect(project.login_url(wamn_role::MIGRATION_ROLE)?.as_str()).await?;
    let mut capture = connect(project.login_url(wamn_role::CDC_LOGIN)?.as_str()).await?;
    ensure_publication(&mut owner, &mut capture, &project.database, "changes").await?;
    assert!(cdc_in_place(&mut owner, "changes", &[]).await?);
    let isolated: bool = sqlx::query_scalar(
        "SELECT pubowner = current_user::regrole
            AND NOT has_database_privilege(current_database(), 'CREATE')
         FROM pg_publication WHERE pubname = 'changes'",
    )
    .fetch_one(&mut capture)
    .await?;
    assert!(isolated);

    sqlx::raw_sql(
        "CREATE TABLE public.item (id integer PRIMARY KEY);
         ALTER PUBLICATION changes SET TABLE ONLY public.item",
    )
    .execute(&mut project.admin().await?)
    .await?;
    ensure_publication(&mut owner, &mut capture, &project.database, "changes").await?;
    let tables = [PublicationTable {
        schema: "public".parse()?,
        name: "item".parse()?,
    }];
    assert!(cdc_in_place(&mut owner, "changes", &tables).await?);
    Ok(())
}

#[tokio::test]
#[ignore = "requires: docker"]
async fn publication_requires_a_primary_key_and_default_or_full_identity() -> anyhow::Result<()> {
    let postgres = wamn_test_infrastructure::containers::start_postgres().await?;
    let mut db = wamn_postgres::connect(postgres.admin_url()).await?;
    let tables = [wamn_package::package_schema::PublicationTable {
        schema: "public".parse()?,
        name: "item".parse()?,
    }];
    sqlx::raw_sql(
        "CREATE TABLE item (id integer PRIMARY KEY); ALTER TABLE item REPLICA IDENTITY NOTHING",
    )
    .execute(&mut db)
    .await?;
    assert!(require_replica_identity(&mut db, &tables).await.is_err());
    sqlx::query("ALTER TABLE item REPLICA IDENTITY DEFAULT")
        .execute(&mut db)
        .await?;
    require_replica_identity(&mut db, &tables).await?;
    sqlx::raw_sql(
        "ALTER TABLE item DROP CONSTRAINT item_pkey; CREATE UNIQUE INDEX item_id ON item(id)",
    )
    .execute(&mut db)
    .await?;
    assert!(require_replica_identity(&mut db, &tables).await.is_err());
    sqlx::query("ALTER TABLE item REPLICA IDENTITY USING INDEX item_id")
        .execute(&mut db)
        .await?;
    assert!(require_replica_identity(&mut db, &tables).await.is_err());
    sqlx::query("ALTER TABLE item REPLICA IDENTITY FULL")
        .execute(&mut db)
        .await?;
    assert!(require_replica_identity(&mut db, &tables).await.is_err());
    sqlx::raw_sql(
        "ALTER TABLE item ADD COLUMN derived integer GENERATED ALWAYS AS (id + 1) STORED;
         ALTER TABLE item ADD PRIMARY KEY (id, derived)",
    )
    .execute(&mut db)
    .await?;
    assert!(require_replica_identity(&mut db, &tables).await.is_err());
    sqlx::query("ALTER TABLE item DROP CONSTRAINT item_pkey")
        .execute(&mut db)
        .await?;
    sqlx::query("ALTER TABLE item ADD PRIMARY KEY (id) DEFERRABLE")
        .execute(&mut db)
        .await?;
    require_replica_identity(&mut db, &tables).await?;
    sqlx::query("ALTER TABLE item REPLICA IDENTITY DEFAULT")
        .execute(&mut db)
        .await?;
    assert!(require_replica_identity(&mut db, &tables).await.is_err());
    sqlx::query("ALTER TABLE item REPLICA IDENTITY USING INDEX item_id")
        .execute(&mut db)
        .await?;
    assert!(require_replica_identity(&mut db, &tables).await.is_err());
    Ok(())
}

#[tokio::test]
#[ignore = "requires: docker"]
async fn publication_refuses_a_table_with_a_parent() -> anyhow::Result<()> {
    let postgres = wamn_test_infrastructure::containers::start_postgres().await?;
    let mut db = wamn_postgres::connect(postgres.admin_url()).await?;
    sqlx::raw_sql(
        "CREATE TABLE normal (id integer PRIMARY KEY);
         CREATE TABLE inherited (PRIMARY KEY (id)) INHERITS (normal);
         CREATE TABLE partitioned (id integer PRIMARY KEY) PARTITION BY RANGE (id);
         CREATE TABLE part PARTITION OF partitioned FOR VALUES FROM (0) TO (10)",
    )
    .execute(&mut db)
    .await?;
    let [normal, inherited, part] = ["normal", "inherited", "part"].map(|name| PublicationTable {
        schema: "public".parse().unwrap(),
        name: name.parse().unwrap(),
    });
    require_replica_identity(&mut db, &[normal]).await?;
    for child in [&inherited, &part] {
        assert!(
            require_replica_identity(&mut db, std::slice::from_ref(child))
                .await
                .is_err()
        );
    }
    // The parent is the only cause of each refusal.
    sqlx::raw_sql(
        "ALTER TABLE inherited NO INHERIT normal;
         ALTER TABLE partitioned DETACH PARTITION part",
    )
    .execute(&mut db)
    .await?;
    require_replica_identity(&mut db, &[inherited, part]).await?;
    Ok(())
}

#[tokio::test]
#[ignore = "requires: docker"]
async fn removing_the_last_model_keeps_capture_until_its_table_is_dropped() -> anyhow::Result<()> {
    let postgres = wamn_test_infrastructure::containers::start_postgres().await?;
    let url = postgres.admin_url();
    let mut db = wamn_postgres::connect(url).await?;
    sqlx::raw_sql(
        "CREATE TABLE item (id integer PRIMARY KEY);
        CREATE PUBLICATION changes FOR TABLE ONLY item WITH (publish='insert,update,delete')",
    )
    .execute(&mut db)
    .await?;
    let previous = [wamn_package::package_schema::PublicationTable {
        schema: "public".parse()?,
        name: "item".parse()?,
    }];
    let tables = published_tables(url, "changes").await?;
    assert_eq!(tables, previous);
    sqlx::query("ALTER TABLE item REPLICA IDENTITY NOTHING")
        .execute(&mut db)
        .await?;
    assert!(require_replica_identity(&mut db, &[]).await.is_err());
    sqlx::query("ALTER TABLE item RENAME TO renamed")
        .execute(&mut db)
        .await?;
    let renamed = [PublicationTable {
        schema: "public".parse()?,
        name: "renamed".parse()?,
    }];
    let tables = published_tables(url, "changes").await?;
    assert_eq!(tables, renamed);
    let tables = published_tables(url, "changes").await?;
    assert_eq!(tables, renamed);
    sqlx::query("DROP TABLE renamed").execute(&mut db).await?;
    let empty = published_tables(url, "changes").await?;
    assert!(empty.is_empty());
    assert!(cdc_in_place(&mut db, "changes", &empty).await?);
    Ok(())
}

#[tokio::test]
#[ignore = "requires: docker"]
async fn failed_migration_skips_only_invalid_additions() -> anyhow::Result<()> {
    let postgres = wamn_test_infrastructure::containers::start_postgres().await?;
    let url = postgres.admin_url();
    let mut db = wamn_postgres::connect(url).await?;
    sqlx::raw_sql(
        "CREATE TABLE added (id integer PRIMARY KEY);
         CREATE TABLE missing_key (id integer);
         CREATE TABLE removed (id integer PRIMARY KEY);
         CREATE TABLE retained (id integer PRIMARY KEY);
         CREATE TABLE other (id integer PRIMARY KEY);
         CREATE PUBLICATION changes FOR TABLE removed, retained, other;
         ALTER TABLE other DROP CONSTRAINT other_pkey;
         DROP TABLE removed;
         ALTER TABLE retained REPLICA IDENTITY NOTHING",
    )
    .execute(&mut db)
    .await?;
    let table = |name: &str| PublicationTable {
        schema: "public".parse().unwrap(),
        name: name.parse().unwrap(),
    };
    let mut tables = vec![
        table("added"),
        table("removed"),
        table("missing_key"),
        table("retained"),
    ];
    let published = published_tables(url, "changes").await?;
    tables.extend_from_slice(&published);
    tables.sort_unstable();
    tables.dedup();
    let invalid = retain_publishable_tables(url, &published, &mut tables).await?;
    assert_eq!(tables, [table("added"), table("other"), table("retained")]);
    assert_eq!(invalid, ["public.other", "public.retained"]);
    sqlx::query("DROP TABLE retained, other")
        .execute(&mut db)
        .await?;
    require_replica_identity(&mut db, &[table("added")]).await?;
    assert!(
        require_replica_identity(&mut db, &[table("removed")])
            .await
            .is_err()
    );
    Ok(())
}

#[tokio::test]
#[ignore = "requires: docker"]
async fn capture_requires_refresh_before_package_migrations() -> anyhow::Result<()> {
    let postgres = wamn_test_infrastructure::containers::start_postgres().await?;
    let mut db = wamn_postgres::connect(postgres.admin_url()).await?;
    let empty = BTreeMap::new();
    require_published_capture(&mut db, "changes", &empty).await?;
    let manifest = source_manifest();
    let incoming = BTreeMap::from([(manifest.package.id.clone(), manifest)]);
    assert!(
        require_published_capture(&mut db, "changes", &incoming)
            .await
            .is_err()
    );
    sqlx::raw_sql(
        "CREATE TABLE item (id integer PRIMARY KEY); CREATE PUBLICATION changes FOR TABLE item",
    )
    .execute(&mut db)
    .await?;
    assert!(
        require_published_capture(&mut db, "changes", &empty)
            .await
            .is_err()
    );
    Ok(())
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn excluded_model_can_return_only_after_the_published_table_is_gone() -> anyhow::Result<()> {
    let project = database::project().await?;
    let mut db = project.admin().await?;
    sqlx::raw_sql(
        "CREATE SCHEMA inventory;
         CREATE TABLE inventory.item (id integer PRIMARY KEY);
         CREATE PUBLICATION changes FOR TABLE inventory.item",
    )
    .execute(&mut db)
    .await?;
    let mut manifest = source_manifest();
    manifest.models.values_mut().next().unwrap().cdc = Some(CdcDisposition::Excluded);
    let manifests = BTreeMap::from([(manifest.package.id.clone(), manifest)]);
    assert!(
        require_published_capture(&mut db, "changes", &manifests)
            .await
            .is_err()
    );
    sqlx::query("DROP TABLE inventory.item")
        .execute(&mut db)
        .await?;
    require_published_capture(&mut db, "changes", &manifests).await?;
    Ok(())
}
