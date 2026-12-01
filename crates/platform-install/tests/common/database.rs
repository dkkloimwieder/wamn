use wamn_postgres::database::{ConnectionConfig, DATABASE_DIR, SecretRef};

use crate::org_install::PLATFORM;

pub(super) fn system_database() -> anyhow::Result<ConnectionConfig> {
    let credentials = SecretRef {
        namespace: PLATFORM.into(),
        name: "database-login".into(),
    };
    Ok(ConnectionConfig {
        host: "database".into(),
        port: 5432,
        database: "system".into(),
        username: "postgres".parse()?,
        credential_root: DATABASE_DIR.into(),
        server_ca: credentials.clone(),
        credentials,
    })
}
