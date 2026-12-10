//! One resolution of the guest login for both of its clients.
//!
//! The authorization client (SQLx) and the statement client (tokio-postgres)
//! take their options from the same [`GuestLogin`]. The resolution does not
//! use SQLx's URL parser or its password-file reader, because both log input
//! text: an unknown option value or a malformed password-file line.

use std::borrow::Cow;
use std::fmt;
use std::net::IpAddr;
use std::path::PathBuf;
use std::sync::Arc;

use percent_encoding::percent_decode_str;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, pem::PemObject as _};
use sqlx::ConnectOptions as _;
use sqlx::postgres::{PgConnectOptions, PgSslMode};
use tokio_postgres::{Config, config::SslMode};
use tokio_postgres_rustls::MakeRustlsConnect;

use crate::connection_options::{MountedSecret, configuration, mounted_login, url_login};
use crate::database::ConnectionConfig;

/// SQLx sends these as startup parameters. tokio-postgres sends them as options.
const STARTUP_OPTIONS: &str = "-c DateStyle=ISO,MDY -c TimeZone=UTC -c extra_float_digits=2";
const STATEMENT_CACHE_CAPACITY: usize = 100;

/// A certificate or key, inline PEM or a file read at each new connection.
#[derive(Clone)]
enum Pem {
    Inline(Vec<u8>),
    File(PathBuf),
}

impl Pem {
    /// SQLx's rule for an environment value: trimmed PEM armor is inline, other text is a path.
    fn from_environment(value: String) -> Self {
        let trimmed = value.trim();
        if trimmed.starts_with("-----BEGIN") && trimmed.ends_with("-----") {
            Self::Inline(value.into_bytes())
        } else {
            Self::File(value.into())
        }
    }

    async fn bytes(&self) -> std::io::Result<Cow<'_, [u8]>> {
        match self {
            Self::Inline(pem) => Ok(Cow::Borrowed(pem)),
            Self::File(path) => tokio::fs::read(path).await.map(Cow::Owned),
        }
    }

    fn apply(&self, options: PgConnectOptions, part: PemPart) -> PgConnectOptions {
        match (self, part) {
            (Self::Inline(pem), PemPart::Root) => options.ssl_root_cert_from_pem(pem.clone()),
            (Self::Inline(pem), PemPart::Certificate) => options.ssl_client_cert_from_pem(pem),
            (Self::Inline(pem), PemPart::Key) => options.ssl_client_key_from_pem(pem),
            (Self::File(path), PemPart::Root) => options.ssl_root_cert(path),
            (Self::File(path), PemPart::Certificate) => options.ssl_client_cert(path),
            (Self::File(path), PemPart::Key) => options.ssl_client_key(path),
        }
    }
}

#[derive(Clone, Copy)]
enum PemPart {
    Root,
    Certificate,
    Key,
}

/// The guest login, its server and its TLS inputs, in SQLx's precedence:
/// the `PG*` environment, then the URL or the mounted configuration.
pub(super) struct GuestLogin {
    host: String,
    socket: Option<PathBuf>,
    port: u16,
    hostaddr: Option<IpAddr>,
    username: wamn_role::LoginName,
    database: String,
    password: Option<String>,
    root: Option<Pem>,
    cert: Option<Pem>,
    key: Option<Pem>,
    application_name: Option<String>,
    options: Option<String>,
    pub(super) cache_capacity: usize,
}

impl fmt::Debug for GuestLogin {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GuestLogin").finish_non_exhaustive()
    }
}

/// A guest credential that cannot be resolved. It names no input text.
#[derive(Debug)]
pub(super) struct GuestLoginError {
    type_: GuestLoginErrorType,
    parameter: Option<&'static str>,
    source: Option<anyhow::Error>,
}

#[derive(Debug, Clone, Copy)]
enum GuestLoginErrorType {
    Configuration,
    Url,
    UnknownParameter,
    UnsupportedParameter,
    InvalidParameter,
    MissingLogin,
    MountedCredential,
}

impl GuestLoginError {
    fn new(type_: GuestLoginErrorType) -> Self {
        Self {
            type_,
            parameter: None,
            source: None,
        }
    }

    fn parameter(type_: GuestLoginErrorType, parameter: &'static str) -> Self {
        Self {
            parameter: Some(parameter),
            ..Self::new(type_)
        }
    }

    fn source(type_: GuestLoginErrorType, source: impl Into<anyhow::Error>) -> Self {
        Self {
            source: Some(source.into()),
            ..Self::new(type_)
        }
    }
}

impl fmt::Display for GuestLoginError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self.type_ {
            GuestLoginErrorType::Configuration => "guest database configuration cannot be read",
            GuestLoginErrorType::Url => "guest database URL is invalid",
            GuestLoginErrorType::UnknownParameter => "guest database URL has an unknown parameter",
            GuestLoginErrorType::UnsupportedParameter => {
                "guest database URL has a parameter that the guest login does not support"
            }
            GuestLoginErrorType::InvalidParameter => "guest database URL has an invalid parameter",
            GuestLoginErrorType::MissingLogin => {
                "explicit database login and database are required"
            }
            GuestLoginErrorType::MountedCredential => "guest mounted credential is invalid",
        })?;
        if let Some(parameter) = self.parameter {
            write!(f, ": {parameter}")?;
        }
        Ok(())
    }
}

impl std::error::Error for GuestLoginError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        self.source.as_ref().map(|source| source.as_ref() as _)
    }
}

/// A guest credential before its mounted secret is read.
enum Input {
    Mounted(ConnectionConfig),
    Url(GuestLogin),
}

impl GuestLogin {
    /// Resolve a mounted configuration, a file that holds one, or a URL.
    pub(super) async fn resolve(input: &str) -> Result<Self, GuestLoginError> {
        match Self::parse(input).await? {
            Input::Mounted(config) => Self::mounted(&config).await,
            Input::Url(login) => Ok(login),
        }
    }

    /// The login that a guest credential names, without reading its secret.
    pub(super) async fn login_name(input: &str) -> Result<wamn_role::LoginName, GuestLoginError> {
        Ok(match Self::parse(input).await? {
            Input::Mounted(config) => config.username,
            Input::Url(login) => login.username,
        })
    }

    async fn parse(input: &str) -> Result<Input, GuestLoginError> {
        use GuestLoginErrorType as T;
        let input = configuration(input)
            .await
            .map_err(|error| GuestLoginError::source(T::Configuration, error))?;
        if input.trim_start().starts_with('{') {
            let config = serde_json::from_str(&input)
                .map_err(|error| GuestLoginError::source(T::Configuration, error))?;
            return Ok(Input::Mounted(config));
        }
        let url =
            url::Url::parse(&input).map_err(|error| GuestLoginError::source(T::Url, error))?;
        Self::from_url(&url).map(Input::Url)
    }

    /// The `PG*` environment values that SQLx reads before any explicit input.
    fn environment(username: wamn_role::LoginName, database: String) -> Self {
        let var = |name| std::env::var(name).ok();
        let port = var("PGPORT")
            .and_then(|port| port.parse().ok())
            .unwrap_or(5432);
        Self {
            host: var("PGHOST").unwrap_or_else(|| "localhost".into()),
            socket: None,
            port,
            hostaddr: var("PGHOSTADDR").and_then(|address| address.parse().ok()),
            username,
            database,
            password: var("PGPASSWORD"),
            root: var("PGSSLROOTCERT").map(Pem::from_environment),
            cert: var("PGSSLCERT").map(Pem::from_environment),
            key: var("PGSSLKEY").map(Pem::from_environment),
            application_name: var("PGAPPNAME"),
            options: var("PGOPTIONS"),
            cache_capacity: STATEMENT_CACHE_CAPACITY,
        }
    }

    async fn mounted(config: &ConnectionConfig) -> Result<Self, GuestLoginError> {
        let mounted = mounted_login(config).await.map_err(|error| {
            GuestLoginError::source(GuestLoginErrorType::MountedCredential, error)
        })?;
        let mut login = Self::environment(config.username.clone(), config.database.clone());
        login.host.clone_from(&config.host);
        login.port = config.port;
        login.root = Some(Pem::File(mounted.root));
        match mounted.secret {
            MountedSecret::Password(password) => login.password = Some(password),
            MountedSecret::Certificate { cert, key } => {
                login.cert = Some(Pem::File(cert));
                login.key = Some(Pem::File(key));
            }
        }
        Ok(login)
    }

    fn from_url(url: &url::Url) -> Result<Self, GuestLoginError> {
        use GuestLoginErrorType as T;
        let invalid = |parameter| GuestLoginError::parameter(T::InvalidParameter, parameter);
        // SQLx supplies a default login when the URL omits it.
        if url.username().is_empty() || url.path().trim_matches('/').is_empty() {
            return Err(GuestLoginError::new(T::MissingLogin));
        }
        let (username, database) = url_login(url).map_err(|_| invalid("user"))?;
        let username = username.parse().map_err(|_| invalid("user"))?;
        let mut login = Self::environment(username, database.unwrap_or_default());
        if let Some(host) = url.host_str() {
            let decoded = percent_decode_str(host)
                .decode_utf8()
                .map_err(|_| invalid("host"))?;
            if decoded.starts_with('/') {
                login.socket = Some(PathBuf::from(&*decoded));
            } else {
                host.clone_into(&mut login.host);
            }
        }
        if let Some(port) = url.port() {
            login.port = port;
        }
        if let Some(password) = url.password() {
            login.password = Some(
                percent_decode_str(password)
                    .decode_utf8()
                    .map_err(|_| invalid("password"))?
                    .into_owned(),
            );
        }
        for (name, value) in url.query_pairs() {
            match &*name {
                "sslmode" | "ssl-mode" => {
                    // Every guest connection verifies the server.
                    value.parse::<PgSslMode>().map_err(|_| invalid("sslmode"))?;
                }
                "sslrootcert" | "ssl-root-cert" | "ssl-ca" => {
                    login.root = Some(Pem::File(value.into_owned().into()));
                }
                "sslcert" | "ssl-cert" => login.cert = Some(Pem::File(value.into_owned().into())),
                "sslkey" | "ssl-key" => login.key = Some(Pem::File(value.into_owned().into())),
                "statement-cache-capacity" => {
                    login.cache_capacity = value
                        .parse()
                        .map_err(|_| invalid("statement-cache-capacity"))?;
                }
                "host" if value.starts_with('/') => {
                    login.socket = Some(value.into_owned().into());
                }
                "host" => login.host = value.into_owned(),
                "hostaddr" => {
                    login.hostaddr = Some(value.parse().map_err(|_| invalid("hostaddr"))?);
                }
                "port" => login.port = value.parse().map_err(|_| invalid("port"))?,
                // url_login reads the login and the database.
                "user" | "dbname" => {}
                "password" => login.password = Some(value.into_owned()),
                "application_name" => login.application_name = Some(value.into_owned()),
                "options" => {
                    return Err(GuestLoginError::parameter(
                        T::UnsupportedParameter,
                        "options",
                    ));
                }
                name if name.starts_with("options[") => {
                    return Err(GuestLoginError::parameter(
                        T::UnsupportedParameter,
                        "options",
                    ));
                }
                _ => return Err(GuestLoginError::new(T::UnknownParameter)),
            }
        }
        Ok(login)
    }

    pub(super) fn username(&self) -> &wamn_role::LoginName {
        &self.username
    }

    pub(super) fn database(&self) -> &str {
        &self.database
    }

    pub(super) fn host(&self) -> &str {
        &self.host
    }

    pub(super) fn port(&self) -> u16 {
        self.port
    }

    pub(super) fn is_socket(&self) -> bool {
        self.socket.is_some()
    }

    /// Options for the SQLx authorization client of this login.
    pub(super) fn sqlx_options(&self) -> PgConnectOptions {
        // The environment base is the one SQLx reads; every resolved value replaces it.
        let mut options = PgConnectOptions::new_without_pgpass()
            .host(&self.host)
            .port(self.port)
            .username(self.username.as_str())
            .database(&self.database)
            .statement_cache_capacity(self.cache_capacity);
        if let Some(socket) = &self.socket {
            options = options.socket(socket);
        }
        if let Some(address) = self.hostaddr {
            options = options.hostaddr(address);
        }
        if let Some(password) = &self.password {
            options = options.password(password);
        }
        if let Some(name) = &self.application_name {
            options = options.application_name(name);
        }
        for (pem, part) in [
            (&self.root, PemPart::Root),
            (&self.cert, PemPart::Certificate),
            (&self.key, PemPart::Key),
        ] {
            if let Some(pem) = pem {
                options = pem.apply(options, part);
            }
        }
        // A statement can contain data that must stay out of logs and traces.
        options
            .ssl_mode(PgSslMode::VerifyFull)
            .disable_statement_logging()
    }

    /// Configuration for the tokio-postgres statement client of this login.
    pub(super) fn driver_config(&self) -> Config {
        let mut config = Config::new();
        config
            .ssl_mode(SslMode::Require)
            .port(self.port)
            .user(self.username.as_str())
            .dbname(&self.database);
        match &self.socket {
            Some(socket) => config.host_path(socket),
            None => config.host(self.host.trim_start_matches('[').trim_end_matches(']')),
        };
        if let Some(address) = self.hostaddr {
            config.hostaddr(address);
        }
        if let Some(password) = &self.password {
            config.password(password);
        }
        if let Some(name) = &self.application_name {
            config.application_name(name);
        }
        match &self.options {
            Some(options) => config.options(format!("{STARTUP_OPTIONS} {options}")),
            None => config.options(STARTUP_OPTIONS),
        };
        config
    }

    /// The same server verification as SQLx: WebPKI roots, the configured CA and the host name.
    pub(super) async fn tls(&self) -> anyhow::Result<MakeRustlsConnect> {
        let mut roots = rustls::RootCertStore {
            roots: webpki_roots::TLS_SERVER_ROOTS.to_vec(),
        };
        if let Some(root) = &self.root {
            let pem = root.bytes().await?;
            for cert in CertificateDer::pem_slice_iter(&pem) {
                roots.add(cert?)?;
            }
        }
        let tls = rustls::ClientConfig::builder_with_provider(Arc::new(
            rustls::crypto::ring::default_provider(),
        ))
        .with_safe_default_protocol_versions()?
        .with_root_certificates(roots);
        let tls = match (&self.cert, &self.key) {
            (Some(cert), Some(key)) => {
                let cert = cert.bytes().await?;
                let certs = CertificateDer::pem_slice_iter(&cert).collect::<Result<_, _>>()?;
                let key = key.bytes().await?;
                tls.with_client_auth_cert(certs, PrivateKeyDer::from_pem_slice(&key)?)?
            }
            (None, None) => tls.with_no_client_auth(),
            _ => anyhow::bail!("guest credentials require both the certificate and key"),
        };
        Ok(MakeRustlsConnect::new(tls))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A misspelled option can hold a credential. Its refusal names no input text.
    #[tokio::test]
    async fn a_refused_parameter_keeps_its_value_out_of_the_error() {
        let secret = "s3cret-value";
        let login = wamn_role::APP_LOGIN;
        GuestLogin::resolve(&format!("postgres://{login}@db/project?port=5432"))
            .await
            .expect("a known parameter resolves");
        for input in [
            format!("postgres://{login}@db/project?pasword={secret}"),
            format!("postgres://{login}@db/project?port={secret}"),
            format!("postgres://{login}@db/project?options=-c%20x%3D{secret}"),
        ] {
            let error = GuestLogin::resolve(&input)
                .await
                .expect_err("the parameter is refused");
            let chain = format!("{:#}", anyhow::Error::new(error));
            assert!(
                !chain.contains(secret),
                "the refusal must not carry the value"
            );
        }
    }

    /// SQLx's rule: PEM armor in an environment value is inline, even after a newline.
    #[test]
    fn environment_pem_with_surrounding_whitespace_is_inline() {
        let pem = "\n-----BEGIN CERTIFICATE-----\nAAAA\n-----END CERTIFICATE-----\n";
        assert!(matches!(Pem::from_environment(pem.into()), Pem::Inline(_)));
        assert!(matches!(
            Pem::from_environment("/var/run/ca.crt".into()),
            Pem::File(_)
        ));
    }
}
