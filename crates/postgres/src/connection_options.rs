//! Verified PostgreSQL connection options and mounted credentials.

use std::borrow::Cow;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context as _, Result};
use sqlx::{
    ConnectOptions as _, Connection as _,
    postgres::{PgConnectOptions, PgSslMode},
};

use tokio::net::lookup_host;
use tokio::time::{Instant, timeout_at};

use crate::database::{ConnectionConfig, credential_directory};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);

/// The CA and the login secret that a mounted credential directory holds.
pub(crate) struct MountedLogin {
    pub(crate) root: PathBuf,
    pub(crate) secret: MountedSecret,
}

pub(crate) enum MountedSecret {
    Password(String),
    Certificate { cert: PathBuf, key: PathBuf },
}

/// Read the mounted login: a password, or a certificate and key without a password.
pub(crate) async fn mounted_login(config: &ConnectionConfig) -> anyhow::Result<MountedLogin> {
    let directory = credential_directory(&config.credential_root, &config.credentials.name)?;
    let root = directory.join("ca.crt");
    let cert = directory.join("tls.crt");
    let key = directory.join("tls.key");
    let has_cert = credential_exists(&cert).await?;
    let has_key = credential_exists(&key).await?;
    if !has_cert && !has_key {
        let password = read_password(&directory, &config.username).await?;
        return Ok(MountedLogin {
            root,
            secret: MountedSecret::Password(password),
        });
    }

    if !has_cert || !has_key || credential_exists(&directory.join("password")).await? {
        return Err(CertificateLayoutError { directory }.into());
    }
    Ok(MountedLogin {
        root,
        secret: MountedSecret::Certificate { cert, key },
    })
}

/// Open options using the credential directory in the connection configuration.
async fn credential_options(config: &ConnectionConfig) -> anyhow::Result<PgConnectOptions> {
    let login = mounted_login(config).await?;
    let options = PgConnectOptions::new_without_pgpass()
        .host(&config.host)
        .port(config.port)
        .database(&config.database)
        .username(config.username.as_str())
        .ssl_root_cert(login.root);
    Ok(match login.secret {
        MountedSecret::Password(password) => options.password(&password),
        // SQLx reads the files on each new connection, including after certificate renewal.
        MountedSecret::Certificate { cert, key } => {
            options.ssl_client_cert(cert).ssl_client_key(key)
        }
    })
}

/// Read a mounted component configuration or borrow an explicit command input.
pub(crate) async fn configuration(input: &str) -> anyhow::Result<Cow<'_, str>> {
    if input.starts_with('/') {
        Ok(Cow::Owned(tokio::fs::read_to_string(input).await?))
    } else {
        Ok(Cow::Borrowed(input))
    }
}

/// Resolve public identity without loading credentials or opening a session.
pub async fn identity(input: &str) -> anyhow::Result<(wamn_role::LoginName, String)> {
    let input = configuration(input).await?;
    if input.trim_start().starts_with('{') {
        let config: ConnectionConfig = serde_json::from_str(&input)?;
        Ok((config.username, config.database))
    } else {
        // SQLx's URL parser logs unknown option values and reads the password file.
        let (username, database) = url_login(&url::Url::parse(&input)?)?;
        Ok((username.parse()?, database.context("database is absent")?))
    }
}

/// The login and the database that a URL names, with SQLx's precedence:
/// `PGUSER` and `PGDATABASE`, then the URL, then its `user` and `dbname` parameters.
pub(crate) fn url_login(url: &url::Url) -> Result<(String, Option<String>), std::str::Utf8Error> {
    let decode = |text| percent_encoding::percent_decode_str(text).decode_utf8();
    let mut username = decode(url.username())?.into_owned();
    if username.is_empty() {
        username = std::env::var("PGUSER").unwrap_or_default();
    }
    let path = url.path().trim_start_matches('/');
    let mut database = if path.is_empty() {
        std::env::var("PGDATABASE").ok()
    } else {
        Some(decode(path)?.into_owned())
    };
    for (name, value) in url.query_pairs() {
        match &*name {
            "user" => username = value.into_owned(),
            "dbname" => database = Some(value.into_owned()),
            _ => {}
        }
    }
    Ok((username, database))
}

/// Read a mounted password after checking the login name.
pub(crate) async fn read_password(
    directory: &Path,
    expected: &wamn_role::LoginName,
) -> anyhow::Result<String> {
    let username: wamn_role::LoginName = read_text(&directory.join("username")).await?.parse()?;
    if &username != expected {
        return Err(CredentialMismatch {
            directory: directory.to_owned(),
        }
        .into());
    }
    Ok(read_text(&directory.join("password")).await?)
}

async fn credential_exists(path: &Path) -> Result<bool, CredentialReadError> {
    tokio::fs::try_exists(path)
        .await
        .map_err(|source| CredentialReadError {
            path: path.to_owned(),
            source,
        })
}

async fn read_text(path: &Path) -> Result<String, CredentialReadError> {
    tokio::fs::read_to_string(path)
        .await
        .map_err(|source| CredentialReadError {
            path: path.to_owned(),
            source,
        })
}

#[derive(Debug)]
struct CredentialReadError {
    path: PathBuf,
    source: std::io::Error,
}

impl std::fmt::Display for CredentialReadError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "read database credential {}", self.path.display())
    }
}

impl std::error::Error for CredentialReadError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.source)
    }
}

#[derive(Debug)]
struct CredentialMismatch {
    directory: PathBuf,
}

impl std::fmt::Display for CredentialMismatch {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "database credential {} names another login",
            self.directory.display()
        )
    }
}

impl std::error::Error for CredentialMismatch {}

#[derive(Debug)]
struct CertificateLayoutError {
    directory: PathBuf,
}

impl std::fmt::Display for CertificateLayoutError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "database credential {} requires tls.crt and tls.key together without a password file",
            self.directory.display()
        )
    }
}

impl std::error::Error for CertificateLayoutError {}

/// Resolve verified options from database configuration or explicit operator input.
pub async fn connect_options<'a>(
    input: impl Into<ConnectionInput<'a>>,
) -> anyhow::Result<PgConnectOptions> {
    let options = match input.into() {
        ConnectionInput::Options(options) => {
            let username: wamn_role::LoginName = options.get_username().parse()?;
            (*options).username(username.as_str())
        }
        ConnectionInput::Mounted(config) => credential_options(config).await?,
        ConnectionInput::Configuration(input) => {
            let input = configuration(input).await?;
            if input.trim_start().starts_with('{') {
                let config: ConnectionConfig = serde_json::from_str(&input)?;
                credential_options(&config).await?
            } else {
                let explicit = url::Url::parse(&input)?;
                // SQLx supplies a default login when the URL omits it.
                anyhow::ensure!(
                    !explicit.username().is_empty()
                        && !explicit.path().trim_matches('/').is_empty(),
                    "explicit database login and database are required"
                );
                let options: PgConnectOptions = input.parse()?;
                let username: wamn_role::LoginName = options.get_username().parse()?;
                options.username(username.as_str())
            }
        }
    };
    // A statement can contain data that must stay out of logs and traces.
    Ok(options
        .ssl_mode(PgSslMode::VerifyFull)
        .disable_statement_logging())
}

/// Open a dedicated session with the same verified options as pooled sessions.
pub async fn connect<'a>(
    input: impl Into<ConnectionInput<'a>>,
) -> anyhow::Result<sqlx::PgConnection> {
    let deadline = Instant::now() + CONNECT_TIMEOUT;
    let options = timeout_at(deadline, connect_options(input))
        .await
        .with_context(|| {
            format!("database connection options timed out after {CONNECT_TIMEOUT:?}")
        })??;
    let host = options.get_host();
    let port = options.get_port();
    if options.get_socket().is_none() && !host.starts_with('/') {
        // SQLx reports a failed lookup.
        let _ = timeout_at(deadline, lookup_host((host, port)))
            .await
            .with_context(|| {
                format!("database name lookup of {host}:{port} timed out after {CONNECT_TIMEOUT:?}")
            })?;
    }
    Ok(timeout_at(deadline, sqlx::PgConnection::connect_with(&options))
        .await
        .with_context(|| format!("database connect and login to {host}:{port} timed out after {CONNECT_TIMEOUT:?}"))??)
}

/// Construct one initially idle pool for a role and database.
pub async fn pool(input: &str, max_connections: u32) -> anyhow::Result<sqlx::PgPool> {
    Ok(sqlx::postgres::PgPoolOptions::new()
        .max_connections(max_connections)
        .acquire_timeout(CONNECT_TIMEOUT)
        .connect_lazy_with(connect_options(input).await?))
}

/// Explicit connection input for component configuration or database administration.
pub enum ConnectionInput<'a> {
    Configuration(&'a str),
    Mounted(&'a ConnectionConfig),
    Options(Box<PgConnectOptions>),
}
impl<'a> From<&'a str> for ConnectionInput<'a> {
    fn from(value: &'a str) -> Self {
        Self::Configuration(value)
    }
}

/// Select another database while retaining the explicit login and TLS references.
pub async fn database_configuration(input: &str, database: &str) -> anyhow::Result<String> {
    let input = configuration(input).await?;
    if input.trim_start().starts_with('{') {
        let mut config: ConnectionConfig = serde_json::from_str(&input)?;
        config.database = database.into();
        config.to_json()
    } else {
        let mut coordinate = url::Url::parse(&input)?;
        coordinate.set_path(database);
        Ok(coordinate.into())
    }
}

/// Read public connection configuration from a file.
pub async fn read_connection_config(path: &Path) -> anyhow::Result<ConnectionConfig> {
    let contents = tokio::fs::read(path)
        .await
        .with_context(|| format!("read database configuration {}", path.display()))?;
    serde_json::from_slice(&contents)
        .with_context(|| format!("decode database configuration {}", path.display()))
}

impl std::fmt::Debug for ConnectionInput<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ConnectionInput").finish_non_exhaustive()
    }
}
impl<'a> From<&'a String> for ConnectionInput<'a> {
    fn from(value: &'a String) -> Self {
        Self::Configuration(value)
    }
}
impl<'a> From<&'a ConnectionConfig> for ConnectionInput<'a> {
    fn from(value: &'a ConnectionConfig) -> Self {
        Self::Mounted(value)
    }
}
impl From<PgConnectOptions> for ConnectionInput<'_> {
    fn from(value: PgConnectOptions) -> Self {
        Self::Options(Box::new(value))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn host_connection_disables_statement_logging() {
        let input = format!(
            "postgres://{}@localhost/project?sslrootcert=ca.crt&sslcert=tls.crt&sslkey=tls.key",
            wamn_role::APP_LOGIN
        );
        let options = connect_options(&input).await.unwrap().password("");
        // SQLx exposes the levels through Debug but has no getters.
        let debug = format!("{options:#?}");
        for field in ["statements_level: ", "slow_statements_level: "] {
            let level = debug
                .lines()
                .find_map(|line| line.trim().strip_prefix(field))
                .map(|value| value.trim_end_matches(','));
            assert!(level == Some("Off"), "{field}expected Off");
        }
    }

    #[tokio::test]
    async fn explicit_connections_require_identity_and_verified_tls() {
        for input in [
            "postgres://localhost/database",
            "postgres://user@localhost/",
        ] {
            assert!(connect_options(input).await.is_err());
        }
        let options =
            connect_options("postgres://user:password@localhost/database?sslmode=disable")
                .await
                .unwrap();
        assert!(matches!(options.get_ssl_mode(), PgSslMode::VerifyFull));
    }
}
