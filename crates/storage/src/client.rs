//! S3 and GCS client construction and health checks.

use std::io;
use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use object_store::aws::AmazonS3Builder;
use object_store::client::{ClientConfigKey, HttpClient, HttpConnector};
use object_store::gcp::GoogleCloudStorageBuilder;
use object_store::{ClientOptions, RetryConfig};
use reqwest::dns::{Addrs, Name, Resolve, Resolving};
use reqwest::header::HeaderValue;
use secrecy::ExposeSecret as _;
use url::Host;
use wamn_connection_type::google::{GcsLogin, ServiceAccountCredential};
use wamn_connection_type::{
    BlobstoreDefinition, BlobstoreProvider, S3AddressingStyle, S3Definition,
};

use crate::store::{ObjectSigner, Objects};

/// Object operations and signing for a bucket. The caller holds binding authority.
#[derive(Debug)]
pub struct StoreClient {
    pub store: Objects,
    pub signer: ObjectSigner,
}

/// Open an S3 bucket with credentials from the connection.
///
/// Use the timeout for requests and for the retry window.
/// The caller supplies the address policy.
///
/// # Errors
/// Returns an error for invalid credentials or configuration, or a refused address.
pub fn s3(
    s3: &S3Definition,
    container: &str,
    secret: &str,
    timeout: Duration,
    permits_address: fn(IpAddr) -> bool,
) -> anyhow::Result<StoreClient> {
    let connector = S3Connector {
        dns: S3Dns { permits_address },
        resolved: None,
    };
    let client = Arc::new(s3_builder(s3, container, secret, timeout, connector)?.build()?);
    let store = Arc::clone(&client);
    Ok(StoreClient {
        store: Objects::new(store),
        signer: ObjectSigner::new(client),
    })
}

/// Open a GCS bucket with pod credentials.
///
/// Use the timeout for requests and for the retry window.
///
/// # Errors
/// Returns an error if the credential providers or client cannot be created.
pub fn gcs(container: &str, timeout: Duration) -> anyhow::Result<StoreClient> {
    gcs_with_login(container, timeout, GcsLogin::Host)
}

/// Open a GCS bucket and sign URLs with the selected account.
///
/// Use the timeout for requests and for the retry window.
///
/// # Errors
/// Returns an error for an invalid credential, or if the client cannot be created.
pub fn gcs_with_login(
    container: &str,
    timeout: Duration,
    login: GcsLogin<&str>,
) -> anyhow::Result<StoreClient> {
    let client = build_gcs_store(container, timeout, login)?;
    let store = Arc::clone(&client);
    Ok(StoreClient {
        store: Objects::new(store),
        signer: ObjectSigner::new(client),
    })
}

/// Pass the credential directly to the S3 signer.
fn s3_builder(
    s3: &S3Definition,
    container: &str,
    secret: &str,
    timeout: Duration,
    connector: S3Connector,
) -> anyhow::Result<AmazonS3Builder> {
    #[derive(serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Credential {
        #[serde(rename = "ACCESS_KEY_ID")]
        access_key: String,
        #[serde(rename = "ACCESS_SECRET_KEY")]
        secret_key: String,
    }

    let endpoint = &s3.endpoint;
    // The HTTP client does not resolve IP literals through S3Dns.
    match endpoint.host() {
        Some(Host::Domain(_)) => {}
        Some(Host::Ipv4(address)) if (connector.dns.permits_address)(address.into()) => {}
        Some(Host::Ipv6(address)) if (connector.dns.permits_address)(address.into()) => {}
        _ => anyhow::bail!("S3 endpoint address refused"),
    }
    let credential: Credential = serde_json::from_str(secret).map_err(|_| {
        anyhow::anyhow!("S3 credential must hold ACCESS_KEY_ID and ACCESS_SECRET_KEY strings")
    })?;
    Ok(AmazonS3Builder::new()
        .with_endpoint(endpoint.as_str().trim_end_matches('/'))
        .with_bucket_name(container)
        .with_access_key_id(credential.access_key)
        .with_secret_access_key(credential.secret_key)
        .with_region(&s3.region)
        // A refused single-object DELETE is reported as PermissionDenied.
        .with_disable_bulk_delete(true)
        .with_virtual_hosted_style_request(s3.addressing_style == S3AddressingStyle::VirtualHosted)
        .with_client_options(
            ClientOptions::new()
                .with_allow_http(endpoint.scheme() == "http")
                .with_user_agent(HeaderValue::from_static(concat!(
                    env!("CARGO_PKG_NAME"),
                    "/",
                    env!("CARGO_PKG_VERSION")
                )))
                .with_timeout(timeout),
        )
        .with_http_connector(connector)
        .with_retry(RetryConfig {
            retry_timeout: timeout,
            ..Default::default()
        }))
}

#[derive(Clone, Copy, Debug)]
struct S3Dns {
    permits_address: fn(IpAddr) -> bool,
}

impl S3Dns {
    async fn lookup(self, host: &str) -> io::Result<Vec<SocketAddr>> {
        let addresses: Vec<_> = tokio::net::lookup_host((host, 0)).await?.collect();
        if addresses.is_empty() {
            return Err(io::Error::other("S3 endpoint has no address"));
        }
        if !addresses
            .iter()
            .all(|address| (self.permits_address)(address.ip()))
        {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "S3 endpoint address refused",
            ));
        }
        Ok(addresses)
    }
}

impl Resolve for S3Dns {
    fn resolve(&self, host: Name) -> Resolving {
        let dns = *self;
        Box::pin(async move {
            let addresses = dns.lookup(host.as_str()).await?;
            Ok(Box::new(addresses.into_iter()) as Addrs)
        })
    }
}

#[derive(Debug)]
struct S3Connector {
    dns: S3Dns,
    resolved: Option<(String, Vec<SocketAddr>)>,
}

impl HttpConnector for S3Connector {
    fn connect(&self, options: &ClientOptions) -> object_store::Result<HttpClient> {
        let user_agent = options
            .get_config_value(&ClientConfigKey::UserAgent)
            .expect("S3 client options include a User-Agent");
        let mut client = reqwest::Client::builder()
            .https_only(
                options
                    .get_config_value(&ClientConfigKey::AllowHttp)
                    .as_deref()
                    != Some("true"),
            )
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            // Object metadata uses the stored byte length.
            .no_gzip()
            .no_brotli()
            .no_zstd()
            .no_deflate()
            .dns_resolver(self.dns)
            .user_agent(user_agent);
        if let Some((host, addresses)) = &self.resolved {
            client = client.resolve_to_addrs(host, addresses);
        }
        if let Some(timeout) = options.get_config_value(&ClientConfigKey::ConnectTimeout) {
            let timeout = humantime::parse_duration(&timeout).map_err(s3_http_error)?;
            client = client.connect_timeout(timeout);
        }
        if let Some(timeout) = options.get_config_value(&ClientConfigKey::Timeout) {
            client = client.timeout(humantime::parse_duration(&timeout).map_err(s3_http_error)?);
        }
        if options
            .get_config_value(&ClientConfigKey::Http1Only)
            .is_some_and(|enabled| enabled == "true")
        {
            client = client.http1_only();
        }
        Ok(HttpClient::new(client.build().map_err(s3_http_error)?))
    }
}

fn s3_http_error(source: impl std::error::Error + Send + Sync + 'static) -> object_store::Error {
    object_store::Error::Generic {
        store: "S3",
        source: Box::new(source),
    }
}

/// Parse the client's credential and its signing key.
/// The dropped error sources can quote credential text.
fn service_account(secret: &str) -> anyhow::Result<ServiceAccountCredential> {
    let account: ServiceAccountCredential = serde_json::from_str(secret)
        .map_err(|_| anyhow::anyhow!("invalid GCS service account credential"))?;
    anyhow::ensure!(
        !account.client_email.is_empty() && !account.private_key_id.is_empty(),
        "missing GCS service account email or key ID"
    );
    object_store::gcp::ServiceAccountKey::from_pem(account.private_key.expose_secret().as_bytes())
        .map_err(|_| anyhow::anyhow!("invalid GCS private key"))?;
    Ok(account)
}

/// Check the client's credential without a network connection.
///
/// # Errors
/// Returns an error for a missing, extra or empty field, or an invalid private key.
pub fn validate_gcs_credential(secret: &str) -> anyhow::Result<()> {
    service_account(secret).map(drop)
}

/// Build Cloud Storage for the host's account or the client's account.
/// Explicit credentials prevent fallback to stored ADC keys.
fn build_gcs_store(
    container: &str,
    timeout: Duration,
    login: GcsLogin<&str>,
) -> anyhow::Result<Arc<object_store::gcp::GoogleCloudStorage>> {
    let builder = GoogleCloudStorageBuilder::new();
    let builder = match login {
        GcsLogin::Host => {
            let (credentials, signing_credentials) = crate::pod_identity::providers()?;
            builder
                .with_credentials(credentials)
                .with_signing_credentials(signing_credentials)
        }
        GcsLogin::Client(secret) => {
            let account = service_account(secret)?;
            builder.with_service_account_key(account.to_secret().expose_secret())
        }
    };
    let store = builder
        .with_bucket_name(container)
        .with_client_options(ClientOptions::new().with_timeout(timeout))
        .with_retry(RetryConfig {
            retry_timeout: timeout,
            ..Default::default()
        })
        .build()?;
    Ok(Arc::new(store))
}

/// Try to list one object at the proposed storage location.
///
/// Use the timeout for DNS, requests, and the retry window.
/// The caller supplies the address policy for S3 probes.
///
/// # Errors
/// Returns an error if the connection is invalid or the store cannot list objects.
pub async fn health(
    integration_type: &wamn_registry::integration_code::IntegrationCode,
    parameters: &serde_json::Value,
    auth_type: &str,
    credential: Option<&str>,
    timeout: Duration,
    permits_address: fn(IpAddr) -> bool,
) -> anyhow::Result<()> {
    use object_store::list::{PaginatedListOptions, PaginatedListStore};

    let bound = BlobstoreDefinition::parse_for(parameters, integration_type)?;
    let prefix = object_store::path::Path::parse(&bound.prefix)?;
    let store: Arc<dyn PaginatedListStore> = match &bound.provider {
        BlobstoreProvider::Gcs => build_gcs_store(
            &bound.container,
            timeout,
            GcsLogin::parse(auth_type, credential).map_err(anyhow::Error::msg)?,
        )?,
        BlobstoreProvider::S3(s3) => {
            let endpoint = &s3.endpoint;
            let credential =
                credential.ok_or_else(|| anyhow::anyhow!("storage credential unavailable"))?;
            anyhow::ensure!(endpoint.scheme() == "https", "S3 probes require HTTPS");
            let dns = S3Dns { permits_address };
            // Resolve once so a refusal ends the probe before the HTTP client can retry.
            let resolved = if let Some(Host::Domain(host)) = endpoint.host() {
                let addresses = tokio::time::timeout(timeout, dns.lookup(host)).await??;
                Some((host.to_owned(), addresses))
            } else {
                None
            };
            Arc::new(
                s3_builder(
                    s3,
                    &bound.container,
                    credential,
                    timeout,
                    S3Connector { dns, resolved },
                )?
                .build()?,
            )
        }
    };
    let prefix = format!("{}/", prefix.as_ref().trim_end_matches('/'));
    store
        .list_paginated(
            Some(&prefix),
            PaginatedListOptions {
                max_keys: Some(1),
                ..PaginatedListOptions::default()
            },
        )
        .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::net::Ipv4Addr;

    use tokio::io::{AsyncBufReadExt as _, AsyncWriteExt as _, BufReader};
    use tokio::net::TcpListener;

    use url::Url;

    use super::*;
    use crate::store::ObjectPath;

    fn gcs_account(email: &str) -> serde_json::Value {
        let key =
            rcgen::KeyPair::generate_rsa_for(&rcgen::PKCS_RSA_SHA256, rcgen::RsaKeySize::_2048)
                .unwrap()
                .serialize_pem();
        serde_json::json!({"client_email":email,"private_key_id":"id","private_key":key})
    }

    #[test]
    fn rejects_invalid_gcs_keys_and_client_options() {
        let mut account = gcs_account("service@example.org");
        validate_gcs_credential(&account.to_string()).unwrap();
        for (name, value) in [
            ("gcs_base_url", serde_json::json!("https://example.org")),
            ("disable_oauth", true.into()),
        ] {
            account[name] = value;
            assert!(validate_gcs_credential(&account.to_string()).is_err());
            account.as_object_mut().unwrap().remove(name);
        }
        account["private_key"] = "invalid".into();
        assert!(validate_gcs_credential(&account.to_string()).is_err());
    }

    #[tokio::test]
    async fn gcs_signs_locally_as_the_client() {
        let email = "service@example.org";
        let secret = gcs_account(email).to_string();
        let timeout = Duration::from_secs(60);
        let client = gcs_with_login("bucket", timeout, GcsLogin::Client(&secret)).unwrap();
        assert!(!format!("{client:?}").contains("PRIVATE KEY"));
        let signed = client
            .signer
            .signed_get(&ObjectPath::new("item").unwrap(), timeout)
            .await
            .unwrap();
        let url = Url::parse(&signed).unwrap();
        assert_eq!(url.host_str(), Some("storage.googleapis.com"));
        assert!(url.query_pairs().any(|(key, value)| {
            key.eq_ignore_ascii_case("X-Goog-Credential") && value.starts_with(&format!("{email}/"))
        }));
    }

    #[tokio::test]
    async fn gcs_health_refuses_mismatched_credentials() {
        let parameters = serde_json::json!({"provider":"gcs","container":"bucket","prefix":"app"});
        let integration = "gcs".parse().unwrap();
        BlobstoreDefinition::parse_for(&parameters, &integration).unwrap();
        for (auth, secret) in [("none", Some("{}")), ("google_service_account", None)] {
            assert!(
                health(
                    &integration,
                    &parameters,
                    auth,
                    secret,
                    Duration::from_secs(1),
                    |_| true
                )
                .await
                .is_err()
            );
        }
    }

    #[tokio::test]
    async fn s3_signs_for_the_connection_region_and_bucket_address() {
        let defaults = serde_json::json!({
            "endpoint": "https://store.example.com", "container": "bucket", "prefix": "app"
        });
        let mut custom = defaults.clone();
        custom["region"] = "eu-west-1".into();
        custom["addressing_style"] = "virtual-hosted".into();
        let timeout = Duration::from_secs(60);
        let credentials =
            serde_json::json!({"ACCESS_KEY_ID": "", "ACCESS_SECRET_KEY": ""}).to_string();
        for (parameters, host, path, region) in [
            (defaults, "store.example.com", "/bucket/item", "us-east-1"),
            (custom, "bucket.store.example.com", "/item", "eu-west-1"),
        ] {
            let bound =
                BlobstoreDefinition::parse_for(&parameters, &"s3".parse().unwrap()).unwrap();
            let BlobstoreProvider::S3(config) = bound.provider else {
                panic!()
            };
            let client = s3(&config, &bound.container, &credentials, timeout, |_| true).unwrap();
            let signed = client
                .signer
                .signed_get(&ObjectPath::new("item").unwrap(), timeout)
                .await
                .unwrap();
            let url = Url::parse(&signed).unwrap();
            assert_eq!(url.host_str(), Some(host));
            assert_eq!(url.path(), path);
            assert!(url.query_pairs().any(|(key, value)| {
                key.eq_ignore_ascii_case("X-Amz-Credential")
                    && value.contains(&format!("/{region}/s3/"))
            }));
        }
    }

    #[tokio::test]
    async fn s3_refuses_a_blocked_ip_and_does_not_follow_redirects() {
        let permits_address = |address| address == IpAddr::V4(Ipv4Addr::LOCALHOST);
        let timeout = Duration::from_secs(2);
        let endpoint = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let blocked = TcpListener::bind((Ipv4Addr::new(127, 0, 0, 2), 0))
            .await
            .unwrap();
        let origin = Url::parse(&format!("http://{}", endpoint.local_addr().unwrap())).unwrap();
        let target = Url::parse(&format!("http://{}", blocked.local_addr().unwrap())).unwrap();
        let origin = S3Definition::from(origin);
        let target = S3Definition::from(target);
        let credentials = serde_json::json!({"ACCESS_KEY_ID": "", "ACCESS_SECRET_KEY": ""});
        let credentials = credentials.to_string();
        assert!(s3(&target, "bucket", &credentials, timeout, permits_address).is_err());
        let client = s3(&origin, "bucket", &credentials, timeout, permits_address).unwrap();
        let target = target.endpoint;

        let serve_redirect = async {
            let (stream, _) = endpoint.accept().await.unwrap();
            let mut stream = BufReader::new(stream);
            let mut line = String::new();
            loop {
                assert_ne!(stream.read_line(&mut line).await.unwrap(), 0);
                if line == "\r\n" {
                    break;
                }
                line.clear();
            }
            stream
                .get_mut()
                .write_all(format!("HTTP/1.1 307 Temporary Redirect\r\nLocation: {target}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").as_bytes())
                .await
                .unwrap();
        };
        let path = ObjectPath::new("item").expect("valid key");
        let read = client.store.head(&path);
        tokio::select! {
            biased;
            _ = blocked.accept() => panic!("S3 connected to the redirect destination"),
            outcome = tokio::time::timeout(timeout, async { tokio::join!(serve_redirect, read) }) => {
                let ((), result) = outcome.expect("redirect request must finish");
                assert!(result.is_err());
            }
        }
    }
}
