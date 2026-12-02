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
use url::{Host, Url};
use wamn_connection_type::{BlobstoreDefinition, BlobstoreProvider};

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
    endpoint: &Url,
    container: &str,
    secret: &str,
    timeout: Duration,
    permits_address: fn(IpAddr) -> bool,
) -> anyhow::Result<StoreClient> {
    let connector = S3Connector {
        dns: S3Dns { permits_address },
        resolved: None,
    };
    let client = Arc::new(s3_builder(endpoint, container, secret, timeout, connector)?.build()?);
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
    let client = build_gcs_store(container, timeout)?;
    let store = Arc::clone(&client);
    Ok(StoreClient {
        store: Objects::new(store),
        signer: ObjectSigner::new(client),
    })
}

/// Pass the credential directly to the S3 signer.
fn s3_builder(
    endpoint: &Url,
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
        .with_endpoint(endpoint.as_str())
        .with_bucket_name(container)
        .with_access_key_id(credential.access_key)
        .with_secret_access_key(credential.secret_key)
        .with_region("us-east-1")
        .with_virtual_hosted_style_request(false)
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

/// Build Cloud Storage with pod metadata credentials and IAM signing.
/// Explicit providers prevent fallback to stored ADC keys.
fn build_gcs_store(
    container: &str,
    timeout: Duration,
) -> anyhow::Result<Arc<object_store::gcp::GoogleCloudStorage>> {
    let (credentials, signing_credentials) = crate::pod_identity::providers()?;
    let store = GoogleCloudStorageBuilder::new()
        .with_credentials(credentials)
        .with_signing_credentials(signing_credentials)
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
    credential: Option<&str>,
    timeout: Duration,
    permits_address: fn(IpAddr) -> bool,
) -> anyhow::Result<()> {
    use object_store::list::{PaginatedListOptions, PaginatedListStore};

    let bound = BlobstoreDefinition::parse_for(parameters, integration_type)?;
    let prefix = object_store::path::Path::parse(&bound.prefix)?;
    let store: Arc<dyn PaginatedListStore> = match &bound.provider {
        BlobstoreProvider::Gcs => build_gcs_store(&bound.container, timeout)?,
        BlobstoreProvider::S3 { endpoint } => {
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
                    endpoint,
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

    use super::*;
    use crate::store::ObjectPath;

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
        let credentials = serde_json::json!({"ACCESS_KEY_ID": "", "ACCESS_SECRET_KEY": ""});
        let credentials = credentials.to_string();
        assert!(s3(&target, "bucket", &credentials, timeout, permits_address).is_err());
        let client = s3(&origin, "bucket", &credentials, timeout, permits_address).unwrap();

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
        let path = ObjectPath::new("item");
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
