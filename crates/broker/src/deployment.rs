//! Deploy-time NATS stream provisioning and removal.

use anyhow::{Context as _, ensure};
use async_nats::jetstream::stream::{Config, RetentionPolicy};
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
    data_change: Option<Duration>,
    topic: Option<Duration>,
) -> anyhow::Result<()> {
    let deadline = Instant::now() + DEPLOYMENT_TIMEOUT;
    let missing = timeout_at(deadline, async {
        let broker = admin(url, credentials).await?;
        let mut missing = Vec::new();
        for config in [
            source_stream_config(triple, nats_members, data_change),
            topic_stream_config(triple, nats_members, topic),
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
        let mut updated = broker
            .update_stream(upgraded)
            .await
            .context("update event stream")?;
        // Replicated streams use Limits until the consumers share the stream's peers.
        while expected.num_replicas > 1
            && expected.retention == RetentionPolicy::Interest
            && updated.config.retention == RetentionPolicy::Limits
        {
            updated.config.retention = expected.retention;
            streams::validate(expected, &updated.config)?;
            tokio::time::sleep(Duration::from_millis(100)).await;
            updated = broker
                .get_stream_no_info(&expected.name)
                .await?
                .get_info()
                .await?;
        }
        streams::validate(expected, &updated.config)?;
    } else {
        streams::validate(expected, current)?;
    }
    Ok(())
}

fn source_upgrade(current: &Config, expected: &Config) -> Option<Config> {
    if current.retention == RetentionPolicy::WorkQueue
        || (current.max_age == expected.max_age
            && current.retention == expected.retention
            && !current.allow_atomic_publish)
    {
        return None;
    }
    let mut upgraded = current.clone();
    upgraded.max_age = expected.max_age;
    upgraded.retention = expected.retention;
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

/// Purge only Data changes. Wait for old message IDs to expire before the reader
/// resumes unless the stream has never held a message.
pub async fn purge_changes(url: &str, credentials: &str, triple: &Triple) -> anyhow::Result<()> {
    let name = wamn_registry::name::stream_name(&triple.org, &triple.project, &triple.env);
    let deadline = Instant::now() + DEPLOYMENT_TIMEOUT;
    let broker = timeout_at(deadline, admin(url, credentials))
        .await
        .context("NATS deadline elapsed purging Data changes")??;
    purge_change_stream(&broker, &name, deadline).await
}

async fn purge_change_stream(
    broker: &async_nats::jetstream::Context,
    name: &str,
    deadline: Instant,
) -> anyhow::Result<()> {
    let window = timeout_at(deadline, async {
        let stream = broker
            .get_stream(name)
            .await
            .context("read the Data change stream")?;
        let info = stream.cached_info();
        let window = (info.state.last_sequence != 0).then_some(info.config.duplicate_window);
        stream.purge().await.context("purge Data changes")?;
        anyhow::Ok(window)
    })
    .await
    .context("NATS deadline elapsed purging Data changes")??;
    if let Some(window) = window {
        tokio::time::sleep(window).await;
    }
    Ok(())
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
    fn retention_upgrade_preserves_other_checks() -> anyhow::Result<()> {
        let target = Triple::new("acme".parse()?, "dev".parse()?, "billing".parse()?);
        let expected = source_stream_config(&target, NonZeroU32::MIN, None);
        let mut current =
            source_stream_config(&target, NonZeroU32::MIN, Some(Duration::from_hours(24)));
        current.max_bytes -= 1;
        let upgraded = source_upgrade(&current, &expected).unwrap();
        assert!(streams::validate(&expected, &upgraded).is_err());
        current.max_bytes = expected.max_bytes;
        current.retention = RetentionPolicy::WorkQueue;
        assert!(source_upgrade(&current, &expected).is_none());
        assert!(streams::validate(&expected, &current).is_err());
        Ok(())
    }

    #[tokio::test]
    #[ignore = "requires: docker, bin:helm"]
    async fn purge_waits_only_if_the_stream_has_held_messages() -> anyhow::Result<()> {
        use async_nats::jetstream::message::PublishMessage;
        use wamn_test_infrastructure::containers;

        let rendered = containers::render_platform_with(
            serde_json::json!({"nats":{"config":{"resolver":{"enabled":false},"cluster":{"enabled":false}}}}),
            &[],
        )?;
        let server = containers::start_nats(&rendered, "").await?;
        let client = server.connect_options().connect(server.url()).await?;
        let broker = async_nats::jetstream::new(client);
        let window = Duration::from_secs(2);
        let stream = broker
            .create_stream(Config {
                name: "changes".into(),
                subjects: vec!["changes".into()],
                duplicate_window: window,
                ..Default::default()
            })
            .await?;

        let start = Instant::now();
        purge_change_stream(&broker, "changes", start + DEPLOYMENT_TIMEOUT).await?;
        assert!(start.elapsed() < window);

        let send = || broker.send_publish("changes", PublishMessage::build().message_id("order"));
        send().await?.await?;
        assert_eq!(stream.get_info().await?.state.messages, 1);

        let start = Instant::now();
        purge_change_stream(&broker, "changes", start + DEPLOYMENT_TIMEOUT).await?;
        assert!(start.elapsed() >= window);
        assert_eq!(stream.get_info().await?.state.messages, 0);
        let repeated = send().await?.await?;
        assert!(!repeated.duplicate);
        assert_eq!(stream.get_info().await?.state.messages, 1);

        stream.purge().await?;
        let state = stream.get_info().await?.state;
        assert_eq!(state.messages, 0);
        assert_eq!(state.last_sequence, repeated.sequence);

        let start = Instant::now();
        purge_change_stream(&broker, "changes", start + DEPLOYMENT_TIMEOUT).await?;
        assert!(start.elapsed() >= window);
        assert!(!send().await?.await?.duplicate);
        assert_eq!(stream.get_info().await?.state.messages, 1);
        Ok(())
    }

    #[tokio::test]
    #[ignore = "requires: docker, bin:helm"]
    async fn replicated_retention_keeps_pending_messages() -> anyhow::Result<()> {
        for (count, project) in [(1, "billing"), (3, "shipping")] {
            retention_keeps_pending_messages(count, project).await?;
        }
        Ok(())
    }

    async fn retention_keeps_pending_messages(count: u32, project: &str) -> anyhow::Result<()> {
        use wamn_test_infrastructure::containers;
        let rendered = containers::render_platform_with(
            serde_json::json!({"nats":{"config":{"resolver":{"enabled":false},"cluster":{"enabled":count > 1}}}}),
            &[],
        )?;
        let server = containers::start_nats(&rendered, "").await?;
        let client = server.connect_options().connect(server.url()).await?;
        let broker = async_nats::jetstream::new(client);
        let target = Triple::new("acme".parse()?, "dev".parse()?, project.parse()?);
        let members = NonZeroU32::new(count).unwrap();
        let days = source_stream_config(&target, members, Some(Duration::from_hours(168)));
        let interest = source_stream_config(&target, members, None);
        let stream = timeout(DEPLOYMENT_TIMEOUT, async {
            loop {
                match broker.get_or_create_stream(&days).await {
                    Ok(stream) => return stream,
                    Err(_) => tokio::time::sleep(Duration::from_millis(200)).await,
                }
            }
        })
        .await?;
        let subject = |op| {
            wamn_registry::name::event_subject(
                &target.org,
                &target.project,
                &target.env,
                &format!("shop.orders.{op}"),
            )
        };
        let consumer = stream
            .create_consumer(crate::events::event_consumer_config(
                "orders",
                &subject("insert"),
                Duration::from_secs(30),
                5,
            ))
            .await?;
        let send = async |op: &'static str, id: &'static str| {
            let mut headers = async_nats::HeaderMap::new();
            headers.insert("Nats-Msg-Id", id);
            anyhow::Ok(
                broker
                    .publish_with_headers(subject(op), headers, bytes::Bytes::new())
                    .await?
                    .await?,
            )
        };
        let ack = send("insert", "order").await?;
        for expected in [&interest, &days] {
            timeout(
                DEPLOYMENT_TIMEOUT,
                apply_config(&broker, &stream.get_info().await?.config, expected),
            )
            .await??;
            if expected.retention == RetentionPolicy::Interest {
                let skipped = send("delete", "delete").await?;
                assert_eq!(
                    stream.get_info().await?.state.last_sequence,
                    skipped.sequence
                );
                assert!(send("delete", "delete").await?.duplicate);
                let repeated = send("insert", "order").await?;
                assert!(repeated.duplicate);
                assert_eq!(repeated.sequence, ack.sequence);
            }
            let info = stream.get_info().await?;
            streams::validate(expected, &info.config)?;
            assert_eq!(info.state.messages, 1);
            assert_eq!(info.state.first_sequence, ack.sequence);
            assert_eq!(consumer.get_info().await?.num_pending, 1);
        }
        Ok(())
    }

    #[test]
    fn deployment_disables_atomic_publish_with_or_without_per_message_expiry() {
        let target = Triple::new(
            "acme".parse().unwrap(),
            "dev".parse().unwrap(),
            "widgets".parse().unwrap(),
        );
        let expected = source_stream_config(&target, NonZeroU32::MIN, None);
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
