//! Migration observations consumed by deploy and status.

/// A migration version and its SQLx checksum.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct MigrationFile {
    pub version: i64,
    pub checksum: String,
}

/// SQLx history compared with the selected immutable migration files.
#[derive(Debug, Default, Clone, PartialEq, Eq, serde::Serialize)]
pub struct SchemaReport {
    pub installed: Vec<MigrationFile>,
    pub pending: Vec<MigrationFile>,
    pub missing: Vec<MigrationFile>,
    pub warnings: Vec<String>,
}

/// Read applied migrations without creating a history table.
pub(crate) async fn observe_history(
    client: &mut sqlx::PgConnection,
    table: &str,
    sources: &[sqlx::migrate::Migration],
) -> anyhow::Result<SchemaReport> {
    use sqlx::migrate::Migrate as _;
    let exists: bool = sqlx::query_scalar("SELECT to_regclass($1) IS NOT NULL")
        .bind(table)
        .fetch_one(&mut *client)
        .await?;
    let applied = if exists {
        client.list_applied_migrations(table).await?
    } else {
        Vec::new()
    };
    let mut report = SchemaReport::default();
    for row in &applied {
        let file = MigrationFile {
            version: row.version,
            checksum: hex::encode(&row.checksum),
        };
        if !sources
            .iter()
            .any(|source| source.migration_type.is_up_migration() && source.version == row.version)
        {
            report.missing.push(file.clone());
        }
        report.installed.push(file);
    }
    for source in sources
        .iter()
        .filter(|source| source.migration_type.is_up_migration())
    {
        match applied.iter().find(|row| row.version == source.version) {
            None => report.pending.push(MigrationFile {
                version: source.version,
                checksum: hex::encode(&source.checksum),
            }),
            Some(row) if row.checksum != source.checksum => report.warnings.push(format!(
                "SQLx migration {} checksum differs",
                source.version
            )),
            Some(_) => {}
        }
    }
    if exists && let Some(version) = client.dirty_version(table).await? {
        report
            .warnings
            .push(format!("SQLx migration {version} is incomplete"));
    }
    Ok(report)
}
