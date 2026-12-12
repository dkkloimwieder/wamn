//! Deploy-time NATS stream and capture reads.

use anyhow::{Context as _, ensure};
use async_nats::header::NATS_MESSAGE_ID;
use async_nats::jetstream::stream::{Config, RawMessageErrorKind};
use async_nats::{ConnectOptions, ServerAddr};
use std::time::Duration;
use std::{num::NonZeroU32, path::Path};
use tokio::time::{Instant, timeout, timeout_at};
use wamn_event::{CdcIdentity, SourceEvent, verified_source_event_id};
use wamn_registry::Triple;

use crate::{
    events::source_stream_config,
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
        if let Some(upgraded) = source_upgrade(current, &config) {
            streams::validate(&config, &upgraded)?;
            let updated = broker
                .update_stream(upgraded)
                .await
                .context("update CDC source stream")?;
            streams::validate(&config, &updated.config)?;
        } else {
            streams::validate(&config, current)?;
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

fn source_upgrade(current: &Config, expected: &Config) -> Option<Config> {
    let restore_age = current.max_age.is_zero() && current.allow_message_ttl;
    if !restore_age && !current.allow_atomic_publish {
        return None;
    }
    let mut upgraded = current.clone();
    if restore_age {
        upgraded.max_age = expected.max_age;
    }
    upgraded.allow_atomic_publish = expected.allow_atomic_publish;
    Some(upgraded)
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

async fn admin(url: &str, credentials: &str) -> anyhow::Result<async_nats::jetstream::Context> {
    let client =
        crate::nats::connect(admin_options(credentials)?, url, InitialConnect::Once).await?;
    Ok(async_nats::jetstream::new(client))
}

fn admin_options(credentials: &str) -> anyhow::Result<ConnectOptions> {
    let options = crate::nats::user_options(ConnectOptions::new(), credentials)?;
    Ok(crate::nats::tls_options(options, Some(Path::new(CA_FILE))))
}

/// Observe the highest retained event position. Earlier events can still be missing.
pub async fn highest_capture_event(
    source: &mut async_nats::jetstream::stream::Stream,
    target: &Triple,
) -> anyhow::Result<Option<CdcIdentity>> {
    let state = &timeout(DEPLOYMENT_TIMEOUT, source.info())
        .await
        .context("NATS deadline elapsed reading source stream information")??
        .state;
    let mut highest = None;
    let position = |id: CdcIdentity| (id.system_id, id.timeline, id.commit_lsn, id.row_ordinal);
    for sequence in state.first_sequence.max(1)..=state.last_sequence {
        match timeout(DEPLOYMENT_TIMEOUT, source.get_raw_message(sequence))
            .await
            .with_context(|| {
                format!("NATS deadline elapsed reading source stream at sequence {sequence}")
            })? {
            Ok(message) => {
                let ids = message
                    .headers
                    .get_all(NATS_MESSAGE_ID)
                    .map(async_nats::HeaderValue::as_str)
                    .collect::<Vec<_>>();
                // A record with an invalid CDC envelope or message ID does not establish a CDC position.
                if let Ok(SourceEvent::Cdc(envelope)) = SourceEvent::decode(&message.payload)
                    && verified_source_event_id(&target.project, &target.env, &envelope, &ids)
                        .is_some()
                    && highest.is_none_or(|id| position(envelope.identity) > position(id))
                {
                    highest = Some(envelope.identity);
                }
            }
            Err(error) if error.kind() == RawMessageErrorKind::NoMessageFound => {}
            Err(error) => {
                return Err(error)
                    .with_context(|| format!("read the source stream at sequence {sequence}"));
            }
        }
    }
    Ok(highest)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deployment_disables_atomic_publish_with_or_without_per_message_expiry() {
        let target = Triple::new(
            "acme".parse().unwrap(),
            "dev".parse().unwrap(),
            "widgets".parse().unwrap(),
        );
        let expected = source_stream_config(&target, NonZeroU32::MIN);
        for legacy_expiry in [false, true] {
            let mut current = expected.clone();
            current.allow_atomic_publish = true;
            if legacy_expiry {
                current.allow_message_ttl = true;
                current.max_age = Duration::ZERO;
            }
            let upgraded = source_upgrade(&current, &expected).unwrap();
            assert!(!upgraded.allow_atomic_publish);
            streams::validate(&expected, &upgraded).unwrap();
            assert!(source_upgrade(&upgraded, &expected).is_none());
        }
    }
}
