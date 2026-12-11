//! Deploy-time NATS stream and capture reads.

use anyhow::{Context as _, ensure};
use async_nats::header::NATS_MESSAGE_ID;
use async_nats::jetstream::stream::RawMessageErrorKind;
use async_nats::{ConnectOptions, ServerAddr};
use chrono::{DateTime, Utc};
use std::time::Duration;
use std::{num::NonZeroU32, path::Path};
use tokio::time::{Instant, timeout, timeout_at};
use wamn_event::{SourceEvent, verified_source_event_id};
use wamn_registry::Triple;

use crate::{
    events::{SOURCE_EVENT_LIFETIME, source_stream_config},
    nats::{CA_FILE, InitialConnect},
    streams,
};

#[cfg(test)]
mod nats_member_chart;

/// Bound connection setup and stream requests under the environment lock.
const DEPLOYMENT_TIMEOUT: Duration = Duration::from_secs(30);

/// Validate an existing source stream or connect to every NATS member before creating it.
pub async fn provision(
    url: &str,
    credentials: &str,
    triple: &Triple,
    nats_members: NonZeroU32,
) -> anyhow::Result<()> {
    let deadline = Instant::now() + DEPLOYMENT_TIMEOUT;
    let config = source_stream_config(triple, nats_members);
    let existing = timeout_at(deadline, async {
        let broker = admin(url, credentials).await?;
        let Some(source) = streams::lookup(&broker, &config.name).await? else {
            return Ok::<_, anyhow::Error>(false);
        };
        let current = &source.cached_info().config;
        if current.allow_atomic_publish && current.allow_message_ttl && current.max_age.is_zero() {
            streams::validate(&config, current)?;
        } else {
            // Upgrade only the settings needed by the reader. First refuse any
            // other difference from the stream declaration.
            let mut upgraded = current.clone();
            if upgraded.max_age == SOURCE_EVENT_LIFETIME {
                upgraded.max_age = Duration::ZERO;
            }
            upgraded.allow_atomic_publish = true;
            upgraded.allow_message_ttl = true;
            streams::validate(&config, &upgraded)?;
            let updated = broker
                .update_stream(upgraded)
                .await
                .context("enable CDC atomic publish and per-event lifetime")?;
            streams::validate(&config, &updated.config)?;
        }
        Ok(true)
    })
    .await
    .with_context(|| {
        format!(
            "NATS deadline elapsed looking up source stream {}",
            config.name
        )
    })??;
    if existing {
        return Ok(());
    }

    let service = url.parse().context("parse the platform NATS URL")?;
    let options = admin_options(credentials)?
        .ignore_discovered_servers()
        .max_reconnects(1);
    let mut clients = Vec::new();
    for (name, address) in member_addresses(&service, nats_members)? {
        let client = timeout_at(
            deadline,
            crate::nats::connect(options.clone(), &address, InitialConnect::Once),
        )
        .await
        .with_context(|| format!("NATS deadline elapsed connecting to member {name}"))?
        .with_context(|| format!("connect to NATS member {name} at {address}"))?;
        let actual = client.server_info().server_name;
        ensure!(
            actual == name,
            "NATS member {name} at {address} answered as {actual:?}"
        );
        clients.push(client);
    }
    let client = clients.pop().expect("the NATS member count is nonzero");
    let broker = async_nats::jetstream::new(client);
    // Keep each connection open until the request returns so the member keeps the
    // account in memory with JetStream enabled.
    let source = timeout_at(deadline, broker.get_or_create_stream(&config))
        .await
        .with_context(|| {
            format!(
                "NATS deadline elapsed provisioning source stream {}",
                config.name
            )
        })?
        .with_context(|| format!("provision source stream {}", config.name))?;
    drop(clients);
    streams::validate(&config, &source.cached_info().config)
}

/// Derive each NATS member's name and URL from the chart's client Service URL.
///
/// # Errors
///
/// Returns an error if the URL does not use a Kubernetes Service DNS name.
fn member_addresses(
    service: &ServerAddr,
    count: NonZeroU32,
) -> anyhow::Result<impl Iterator<Item = (String, String)> + '_> {
    // The NATS subchart gives the Service and StatefulSet the same base name.
    let (base, domain) = service
        .host()
        .split_once('.')
        .filter(|(base, domain)| !base.is_empty() && domain.contains(".svc."))
        .context("expected a Kubernetes Service DNS name in the platform NATS URL")?;
    Ok((0..count.get()).map(move |ordinal| {
        let name = format!("{base}-{ordinal}");
        let address = format!(
            "{}://{name}.{base}-headless.{domain}:{}",
            service.scheme(),
            service.port()
        );
        (name, address)
    }))
}

/// Delete the stream and report whether it existed.
pub async fn remove(url: &str, credentials: &str, stream: &str) -> anyhow::Result<bool> {
    timeout(DEPLOYMENT_TIMEOUT, async {
        crate::streams::delete(&admin(url, credentials).await?, stream).await
    })
    .await
    .with_context(|| format!("NATS deadline elapsed deleting stream {stream}"))?
}

/// Read the LSN and commit time of the last capture event on the stream.
pub async fn last_capture_event(
    url: &str,
    credentials: &str,
    stream: &str,
    triple: &Triple,
) -> anyhow::Result<Option<(u64, DateTime<Utc>)>> {
    let broker = timeout(DEPLOYMENT_TIMEOUT, admin(url, credentials))
        .await
        .context("NATS deadline elapsed connecting the event observer")?
        .context("connect the event observer credential")?;
    last_cdc_event(&broker, stream, &triple.project, &triple.env).await
}

/// Read and complete reader recovery on one project stream.
#[derive(Debug)]
pub struct CaptureRecovery {
    publisher: crate::publisher::JetStreamPublisher,
}

impl CaptureRecovery {
    pub async fn connect(url: &str, credentials: &str, stream: String) -> anyhow::Result<Self> {
        let client = timeout(
            DEPLOYMENT_TIMEOUT,
            crate::nats::connect(admin_options(credentials)?, url, InitialConnect::Once),
        )
        .await
        .context("NATS deadline elapsed connecting the capture recovery client")??;
        Ok(Self {
            publisher: crate::publisher::JetStreamPublisher::new(client, stream),
        })
    }

    pub async fn gap_sequence(&self, triple: &Triple) -> anyhow::Result<Option<u64>> {
        timeout(DEPLOYMENT_TIMEOUT, self.publisher.gap_sequence(triple))
            .await
            .context("NATS deadline elapsed reading the capture gap")?
    }

    pub async fn recovered(&self, triple: &Triple, position: &str) -> anyhow::Result<()> {
        let (high, low) = position
            .split_once('/')
            .context("invalid PostgreSQL WAL position")?;
        let high = u32::from_str_radix(high, 16)?;
        let low = u32::from_str_radix(low, 16)?;
        let position = (u64::from(high) << 32) | u64::from(low);
        timeout(
            DEPLOYMENT_TIMEOUT,
            self.publisher.recovered(triple, position),
        )
        .await
        .context("NATS deadline elapsed recording the repaired position")?
    }
}

async fn admin(url: &str, credentials: &str) -> anyhow::Result<async_nats::jetstream::Context> {
    let client =
        crate::nats::connect(admin_options(credentials)?, url, InitialConnect::Once).await?;
    Ok(async_nats::jetstream::new(client))
}

fn admin_options(credentials: &str) -> anyhow::Result<ConnectOptions> {
    let options = crate::nats::user_options(ConnectOptions::new(), credentials)?;
    Ok(crate::nats::tls_options(options, Some(Path::new(CA_FILE))))
}

/// The LSN and `commit_ts` of the newest CDC event on the source stream. `None`
/// when the stream holds no CDC event.
async fn last_cdc_event(
    broker: &async_nats::jetstream::Context,
    stream: &str,
    project: &wamn_registry::ProjectId,
    env: &wamn_registry::EnvName,
) -> anyhow::Result<Option<(u64, DateTime<Utc>)>> {
    let source = timeout(DEPLOYMENT_TIMEOUT, broker.get_stream(stream))
        .await
        .with_context(|| format!("NATS deadline elapsed reading stream {stream}"))?
        .with_context(|| format!("read the source stream {stream}"))?;
    let state = &source.cached_info().state;
    if state.messages == 0 {
        return Ok(None);
    }
    let mut sequence = state.last_sequence;
    while sequence >= state.first_sequence.max(1) {
        match timeout(DEPLOYMENT_TIMEOUT, source.get_raw_message(sequence))
            .await
            .with_context(|| {
                format!("NATS deadline elapsed reading {stream} at sequence {sequence}")
            })? {
            Ok(message) => {
                let ids = message
                    .headers
                    .get_all(NATS_MESSAGE_ID)
                    .map(async_nats::HeaderValue::as_str)
                    .collect::<Vec<_>>();
                // A record with an invalid CDC envelope or message ID does not establish a CDC position.
                if let Ok(SourceEvent::Cdc(envelope)) = SourceEvent::decode(&message.payload)
                    && verified_source_event_id(project, env, &envelope, &ids).is_some()
                {
                    return Ok(Some((envelope.identity.commit_lsn, envelope.commit_ts)));
                }
            }
            Err(error) if error.kind() == RawMessageErrorKind::NoMessageFound => {}
            Err(error) => {
                return Err(error)
                    .with_context(|| format!("read the source stream at sequence {sequence}"));
            }
        }
        sequence -= 1;
    }
    Ok(None)
}
