//! S3 and GCS client construction and health checks.

use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use object_store::aws::AmazonS3Builder;
use object_store::client::{ClientConfigKey, DnsFuture, DnsResolver, HttpClient, HttpConnector};
use object_store::gcp::GoogleCloudStorageBuilder;
use object_store::{ClientOptions, RetryConfig};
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
    let client =
        Arc::new(s3_builder(endpoint, container, secret, timeout, permits_address)?.build()?);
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
    permits_address: fn(IpAddr) -> bool,
) -> anyhow::Result<AmazonS3Builder> {
    #[derive(serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Credential {
        #[serde(rename = "ACCESS_KEY_ID")]
        access_key: String,
        #[serde(rename = "ACCESS_SECRET_KEY")]
        secret_key: String,
    }

    match endpoint.host() {
        Some(Host::Domain(_)) => {}
        Some(Host::Ipv4(address)) if permits_address(address.into()) => {}
        Some(Host::Ipv6(address)) if permits_address(address.into()) => {}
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
                .with_dns_resolver(Arc::new(S3Dns { permits_address }))
                .with_timeout(timeout),
        )
        .with_retry(RetryConfig {
            retry_timeout: timeout,
            ..Default::default()
        }))
}

#[derive(Debug)]
struct S3Dns {
    permits_address: fn(IpAddr) -> bool,
}

impl DnsResolver for S3Dns {
    fn resolve(&self, host: &str) -> DnsFuture {
        let host = host.to_owned();
        let permits_address = self.permits_address;
        Box::pin(async move {
            let addresses: Vec<_> = tokio::net::lookup_host((host.as_str(), 0))
                .await?
                .map(|address| address.ip())
                .filter(|address| permits_address(*address))
                .collect();
            if addresses.is_empty() {
                return Err("S3 endpoint has no allowed address".into());
            }
            Ok(addresses)
        })
    }
}

#[derive(Debug)]
struct ProbeConnector {
    resolution: Option<(String, Vec<SocketAddr>)>,
}

impl HttpConnector for ProbeConnector {
    fn connect(&self, options: &ClientOptions) -> object_store::Result<HttpClient> {
        let user_agent = options.get_config_value(&ClientConfigKey::UserAgent);
        let mut client = reqwest::Client::builder()
            .https_only(true)
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            // object_store keeps the default User-Agent private.
            .user_agent(user_agent.as_deref().unwrap_or("object_store/0.14.2"));
        if let Some(timeout) = options.get_config_value(&ClientConfigKey::ConnectTimeout) {
            let timeout = humantime::parse_duration(&timeout).map_err(probe_error)?;
            client = client.connect_timeout(timeout);
        }
        if let Some(timeout) = options.get_config_value(&ClientConfigKey::Timeout) {
            client = client.timeout(humantime::parse_duration(&timeout).map_err(probe_error)?);
        }
        if options
            .get_config_value(&ClientConfigKey::Http1Only)
            .is_some_and(|enabled| enabled == "true")
        {
            client = client.http1_only();
        }
        if let Some((host, addresses)) = &self.resolution {
            client = client.resolve_to_addrs(host, addresses);
        }
        Ok(HttpClient::new(client.build().map_err(probe_error)?))
    }
}

fn probe_error(source: impl std::error::Error + Send + Sync + 'static) -> object_store::Error {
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
            let resolution = match endpoint.host() {
                Some(Host::Domain(host)) => {
                    let port = endpoint.port().unwrap_or(443);
                    let addresses: Vec<_> =
                        tokio::time::timeout(timeout, tokio::net::lookup_host((host, port)))
                            .await??
                            .collect();
                    anyhow::ensure!(!addresses.is_empty(), "S3 probe endpoint has no address");
                    anyhow::ensure!(
                        addresses
                            .iter()
                            .all(|address| permits_address(address.ip())),
                        "S3 probe address refused"
                    );
                    Some((host.to_owned(), addresses))
                }
                Some(Host::Ipv4(address)) if permits_address(address.into()) => None,
                Some(Host::Ipv6(address)) if permits_address(address.into()) => None,
                _ => anyhow::bail!("S3 probe address refused"),
            };
            Arc::new(
                s3_builder(
                    endpoint,
                    &bound.container,
                    credential,
                    timeout,
                    permits_address,
                )?
                .with_http_connector(ProbeConnector { resolution })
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
