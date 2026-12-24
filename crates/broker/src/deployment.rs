//! Deploy-time NATS stream provisioning and removal.

use anyhow::{Context as _, ensure};
use async_nats::jetstream::stream::Config;
use async_nats::{ConnectOptions, ServerAddr};
use std::time::Duration;
use std::{num::NonZeroU32, path::Path};
use tokio::time::{Instant, timeout, timeout_at};
use wamn_registry::Triple;

use crate::{
    events::{source_stream_config, topic_stream_config},
    nats::{CA_FILE, InitialConnect},
    streams,
};

#[cfg(test)]
mod nats_member_chart;

/// Bound connection setup and stream requests under the environment lock.
const DEPLOYMENT_TIMEOUT: Duration = Duration::from_secs(30);
const MEMBER_LOGIN_RETRY_DELAY: Duration = Duration::from_millis(1100);

/// Validate the existing event streams. Connect to every NATS member before creating a missing one.
pub async fn provision(
    url: &str,
    credentials: &str,
    triple: &Triple,
    nats_members: NonZeroU32,
) -> anyhow::Result<()> {
    let deadline = Instant::now() + DEPLOYMENT_TIMEOUT;
    let missing = timeout_at(deadline, async {
        let broker = admin(url, credentials).await?;
        let mut missing = Vec::new();
        for config in [
            source_stream_config(triple, nats_members),
            topic_stream_config(triple, nats_members),
        ] {
            match streams::lookup(&broker, &config.name).await? {
                Some(stream) => {
                    apply_config(&broker, &stream.cached_info().config, &config).await?;
                }
                None => missing.push(config),
            }
        }
        Ok::<_, anyhow::Error>(missing)
    })
    .await
    .with_context(|| format!("NATS deadline elapsed looking up event streams of {triple}"))??;
    if missing.is_empty() {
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
            connect_member(&name, &address, || {
                crate::nats::connect(options.clone(), &address, InitialConnect::Once)
            }),
        )
        .await
        .with_context(|| format!("NATS deadline elapsed connecting to member {name}"))??;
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
    timeout_at(deadline, async {
        for config in &missing {
            let stream = broker
                .get_or_create_stream(config)
                .await
                .with_context(|| format!("provision event stream {}", config.name))?;
            apply_config(&broker, &stream.cached_info().config, config).await?;
        }
        Ok(())
    })
    .await
    .with_context(|| format!("NATS deadline elapsed provisioning event streams of {triple}"))?
}

async fn connect_member<T, F>(
    name: &str,
    address: &str,
    mut connect: impl FnMut() -> F,
) -> anyhow::Result<T>
where
    F: Future<Output = anyhow::Result<T>>,
{
    match connect().await {
        Err(error) if should_retry_member_login(&error) => {
            // wamn-nthaf: A NATS route that sees the account first registers an expired
            // placeholder (route.go). updateAccount (server.go) rejects a refresh within
            // one second as "too soon", so the first login after a claim update can fail.
            tokio::time::sleep(MEMBER_LOGIN_RETRY_DELAY).await;
            connect().await
        }
        result => result,
    }
    .with_context(|| format!("connect to NATS member {name} at {address}"))
}

fn should_retry_member_login(error: &anyhow::Error) -> bool {
    error
        .chain()
        .find_map(|cause| cause.downcast_ref::<async_nats::ConnectError>())
        .is_some_and(|error| error.kind() == async_nats::ConnectErrorKind::AuthorizationViolation)
}

async fn apply_config(
    broker: &async_nats::jetstream::Context,
    current: &Config,
    expected: &Config,
) -> anyhow::Result<()> {
    if let Some(upgraded) = source_upgrade(current, expected) {
        streams::validate(expected, &upgraded)?;
        let updated = broker
            .update_stream(upgraded)
            .await
            .context("update event stream")?;
        streams::validate(expected, &updated.config)?;
    } else {
        streams::validate(expected, current)?;
    }
    Ok(())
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

/// Delete the project's event streams and return the names of the deleted streams.
pub async fn remove(url: &str, credentials: &str, triple: &Triple) -> anyhow::Result<Vec<String>> {
    timeout(DEPLOYMENT_TIMEOUT, async {
        streams::delete_project(&admin(url, credentials).await?, triple).await
    })
    .await
    .with_context(|| format!("NATS deadline elapsed deleting event streams of {triple}"))?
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

#[cfg(test)]
mod tests {
    use super::*;

    use std::future::ready;

    fn denied_login() -> anyhow::Error {
        use async_nats::{ConnectError, ConnectErrorKind};

        anyhow::Error::new(ConnectError::new(ConnectErrorKind::AuthorizationViolation))
            .context("connect to NATS")
    }

    #[tokio::test(start_paused = true)]
    async fn member_login_succeeds_after_one_retry_delay() {
        let mut attempts = 0;
        let start = Instant::now();
        let result = connect_member("nats-0", "nats://nats-0:4222", || {
            attempts += 1;
            ready(if attempts == 1 {
                Err(denied_login())
            } else {
                Ok(attempts)
            })
        })
        .await;

        assert_eq!(result.unwrap(), 2);
        assert_eq!(attempts, 2);
        assert_eq!(start.elapsed(), MEMBER_LOGIN_RETRY_DELAY);
    }

    #[tokio::test(start_paused = true)]
    async fn member_login_names_member_after_second_denial() {
        let mut attempts = 0;
        let result = connect_member("nats-1", "nats://nats-1:4222", || {
            attempts += 1;
            ready(Err::<(), _>(denied_login()))
        })
        .await;

        assert_eq!(attempts, 2);
        assert_eq!(
            result.unwrap_err().to_string(),
            "connect to NATS member nats-1 at nats://nats-1:4222"
        );
    }

    #[test]
    fn member_login_retries_authorization_violation_but_not_io() {
        use async_nats::{ConnectError, ConnectErrorKind};

        let denied =
            anyhow::Error::new(ConnectError::new(ConnectErrorKind::AuthorizationViolation))
                .context("connect to NATS");
        let io =
            anyhow::Error::new(ConnectError::new(ConnectErrorKind::Io)).context("connect to NATS");
        assert!(should_retry_member_login(&denied));
        assert!(!should_retry_member_login(&io));
    }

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
            assert_eq!(upgraded.allow_message_ttl, legacy_expiry);
            assert_eq!(upgraded.max_age, Duration::from_hours(168));
            assert_eq!(upgraded.max_bytes, 256 * 1024 * 1024);
            streams::validate(&expected, &upgraded).unwrap();
            assert!(source_upgrade(&upgraded, &expected).is_none());
        }
    }
}
