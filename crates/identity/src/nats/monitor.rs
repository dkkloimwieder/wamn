//! Read platform NATS usage before publishing a lower account limit.

use std::{collections::HashMap, time::Duration};

use serde::Deserialize;
use tokio::time::{sleep, timeout};

use super::{Error, JSZ_SUBJECT, Limits, Replies, STATZ_SUBJECT};

// NATS JetStream error JSNotEnabledForAccountErr.
const JETSTREAM_NOT_ENABLED_FOR_ACCOUNT: u16 = 10039;
// NATS JetStream error JSNoAccountErr.
const ACCOUNT_NOT_FOUND: u16 = 10035;
// Deleted streams can still contribute to the usage reported by NATS.
const USAGE_CHECK_TIMEOUT: Duration = Duration::from_secs(3);

#[derive(Deserialize)]
struct Reply<T> {
    data: Option<T>,
    error: Option<ReplyError>,
}

#[derive(Deserialize)]
struct ReplyError {
    code: u16,
    err_code: Option<u16>,
    #[serde(default)]
    description: String,
}

impl ReplyError {
    fn jetstream_disabled(&self, account: &str) -> bool {
        match self.err_code {
            Some(code) => code == JETSTREAM_NOT_ENABLED_FOR_ACCOUNT,
            // JSZ can wrap this error in a generic 500 without a JetStream code.
            None => self.code == 500
                && self.description == format!("account {account:?} not jetstream enabled"),
        }
    }
}

#[derive(Deserialize)]
struct AccountStats {
    account_statz: Vec<CoreUsage>,
}

#[derive(Deserialize)]
struct CoreUsage {
    acc: String,
    total_conns: i64,
    num_subscriptions: i64,
}

#[derive(Deserialize)]
struct JetStreamUsage {
    id: String,
    storage: i64,
    #[serde(default)]
    stream_detail: Vec<Stream>,
}

#[derive(Deserialize)]
struct Stream {
    name: String,
    config: StreamConfig,
    state: StreamState,
}

#[derive(Deserialize)]
struct StreamConfig {
    max_bytes: i64,
    num_replicas: i64,
}

#[derive(Deserialize)]
struct StreamState {
    consumer_count: i64,
}

pub(crate) async fn check_shrink<B, E, F>(
    subject: &str,
    current: Limits,
    desired: Limits,
    request: &(impl Fn(String, &'static [u8], Replies) -> F + Sync),
) -> Result<(), Error>
where
    B: AsRef<[u8]>,
    F: Future<Output = Result<Vec<B>, E>> + Send,
    E: std::error::Error + Send + Sync + 'static,
{
    let mut refusal = None;
    timeout(USAGE_CHECK_TIMEOUT, async {
        loop {
            match check_usage(subject, current, desired, request).await {
                Err(error) if error.is_limit_refused() => refusal = Some(error),
                result => return result,
            }
            sleep(Duration::from_millis(500)).await;
        }
    })
    .await
    .map_err(|elapsed| {
        refusal.unwrap_or_else(|| Error::new("read NATS environment usage", elapsed))
    })?
}

async fn check_usage<B, E, F>(
    subject: &str,
    current: Limits,
    desired: Limits,
    request: &(impl Fn(String, &'static [u8], Replies) -> F + Sync),
) -> Result<(), Error>
where
    B: AsRef<[u8]>,
    F: Future<Output = Result<Vec<B>, E>> + Send,
    E: std::error::Error + Send + Sync + 'static,
{
    let shrink_payload = current.payload > desired.payload;
    if current.conn > desired.conn || current.subs > desired.subs || shrink_payload {
        let stats: Vec<AccountStats> = read(
            subject,
            STATZ_SUBJECT,
            br#"{"include_unused":true}"#,
            request,
        )
        .await?;
        // A member that omits the account contributes zero usage.
        let mut connections = 0_i64;
        let mut subscriptions = 0_i64;
        for usage in stats
            .into_iter()
            .flat_map(|stats| stats.account_statz)
            .filter(|usage| usage.acc == subject)
        {
            connections = connections.saturating_add(usage.total_conns);
            subscriptions = subscriptions.max(usage.num_subscriptions);
        }
        // Account-wide subscriptions bound the number on any one connection.
        if connections > desired.conn
            || (current.subs > desired.subs && subscriptions > desired.subs)
            || (shrink_payload && connections > 0)
        {
            return Err(Error::limit_refused(
                "NATS client limits conflict with current use",
            ));
        }
    }
    if current.consumer > desired.consumer
        || current.streams > desired.streams
        || current.disk_storage > desired.disk_storage
        || shrink_payload
    {
        let reports: Vec<JetStreamUsage> = read(
            subject,
            JSZ_SUBJECT,
            br#"{"streams":true,"config":true}"#,
            request,
        )
        .await?;
        let mut streams = HashMap::<String, i64>::new();
        let mut storage = 0;
        // JSZ lists local stream copies but reports cluster-wide storage. Read every
        // member, count each stream once, and take the largest reported storage total.
        for usage in reports {
            if usage.id != subject {
                return Err(missing_usage());
            }
            storage = storage.max(usage.storage);
            for stream in usage.stream_detail {
                if stream.state.consumer_count > desired.consumer {
                    return Err(Error::limit_refused(
                        "NATS JetStream limits conflict with current use",
                    ));
                }
                let reserved = stream.config.max_bytes.max(0)
                    .saturating_mul(stream.config.num_replicas.max(1));
                let bytes = streams.entry(stream.name).or_default();
                *bytes = (*bytes).max(reserved);
            }
        }
        let stream_count = i64::try_from(streams.len()).unwrap_or(i64::MAX);
        let configured_bytes = streams.into_values().fold(0_i64, i64::saturating_add);
        if stream_count > desired.streams
            || desired.disk_storage < configured_bytes.max(storage)
            || (shrink_payload && storage > 0)
        {
            return Err(Error::limit_refused(
                "NATS JetStream limits conflict with current use",
            ));
        }
    }
    Ok(())
}

async fn read<T, B, E, F>(
    account: &str,
    subject: &str,
    payload: &'static [u8],
    request: &(impl Fn(String, &'static [u8], Replies) -> F + Sync),
) -> Result<Vec<T>, Error>
where
    T: serde::de::DeserializeOwned,
    B: AsRef<[u8]>,
    F: Future<Output = Result<Vec<B>, E>> + Send,
    E: std::error::Error + Send + Sync + 'static,
{
    let responses = request(subject.replacen('*', account, 1), payload, Replies::All)
        .await
        .map_err(|source| Error::new("read NATS environment usage", source))?;
    if responses.is_empty() {
        return Err(missing_usage());
    }
    let mut reports = Vec::with_capacity(responses.len());
    for response in responses {
        let reply: Reply<T> = serde_json::from_slice(response.as_ref())
            .map_err(|source| Error::new("decode NATS environment usage", source))?;
        if let Some(error) = reply.error {
            // Every stream replicates to every member. A member with a replica has the account loaded.
            if subject == JSZ_SUBJECT
                && (error.err_code == Some(ACCOUNT_NOT_FOUND) || error.jetstream_disabled(account))
            {
                continue;
            }
            return Err(Error::new(
                "read NATS environment usage",
                std::io::Error::other(format!("NATS error {}: {}", error.code, error.description)),
            ));
        }
        reports.push(reply.data.ok_or_else(missing_usage)?);
    }
    Ok(reports)
}

fn missing_usage() -> Error {
    Error::new(
        "read NATS environment usage",
        std::io::Error::other("the NATS server did not report usage for the account"),
    )
}

#[cfg(test)]
mod tests {
    use std::convert::Infallible;

    use super::{check_shrink, Replies};
    use crate::nats::claims::PLATFORM_LIMITS;

    #[tokio::test(start_paused = true)]
    async fn connection_limit_decrease_counts_clients_on_each_member() {
        let desired = super::Limits {
            conn: 3,
            ..PLATFORM_LIMITS
        };
        let current = super::Limits { conn: 8, ..desired };
        let reply = br#"{"data":{"account_statz":[{"acc":"account","total_conns":2,"num_subscriptions":0}]}}"#;
        let empty = br#"{"data":{"account_statz":[]}}"#;
        let error = check_shrink("account", current, desired, &|_, _, replies| async move {
            assert!(matches!(replies, Replies::All));
            Ok::<_, Infallible>(vec![reply.as_slice(), empty.as_slice(), reply.as_slice()])
        })
        .await
        .expect_err("four active connections exceed the requested limit of three");
        assert!(error.is_limit_refused(), "{error}");

        let current = super::Limits { subs: 8, ..current };
        let desired = super::Limits {
            conn: 0,
            subs: 0,
            ..desired
        };
        check_shrink("account", current, desired, &|_, _, replies| async move {
            assert!(matches!(replies, Replies::All));
            Ok::<_, Infallible>(vec![empty.as_slice(); 3])
        })
        .await
        .expect("an account omitted by every member has zero usage");
    }

    #[tokio::test(start_paused = true)]
    async fn disk_limit_counts_the_reservation_of_a_replicated_stream_once() {
        let reply = br#"{"data":{"id":"account","storage":3,"stream_detail":[{"name":"events","config":{"max_bytes":100,"num_replicas":3},"state":{"consumer_count":0}}]}}"#;
        let request = |subject, _, replies| async move {
            assert_eq!(subject, "$SYS.REQ.ACCOUNT.account.JSZ");
            assert!(matches!(replies, Replies::All));
            Ok::<_, Infallible>(vec![reply.as_slice(); 3])
        };
        let current = super::Limits {
            disk_storage: 1_000,
            streams: 1,
            ..PLATFORM_LIMITS
        };
        let mut desired = super::Limits {
            disk_storage: 299,
            ..current
        };
        let error = check_shrink("account", current, desired, &request)
            .await
            .expect_err("the replicated stream reserves 300 bytes");
        assert!(error.is_limit_refused(), "{error}");

        desired.disk_storage = 300;
        check_shrink("account", current, desired, &request)
            .await
            .expect("the same stream appears in all three replies");
    }

    #[tokio::test]
    async fn disk_limit_can_reach_zero_when_a_member_has_no_jetstream_account() {
        let desired = super::Limits {
            disk_storage: 0,
            streams: 0,
            ..PLATFORM_LIMITS
        };
        let current = super::Limits {
            disk_storage: 1_000,
            streams: 2,
            ..desired
        };
        let empty = br#"{"data":{"id":"account","storage":0}}"#;
        let coded = br#"{"error":{"code":503,"err_code":10039}}"#;
        let uncoded = br#"{"error":{"code":500,"description":"account \"account\" not jetstream enabled"}}"#;
        let not_found = br#"{"error":{"code":503,"err_code":10035}}"#;
        let uncoded_not_found = br#"{"error":{"code":500,"description":"account \"account\" not found"}}"#;
        let other = br#"{"error":{"code":500,"err_code":10008,"description":"account \"account\" not jetstream enabled"}}"#;
        for (reply, accepted) in [
            (coded.as_slice(), true),
            (uncoded, true),
            (not_found, true),
            (uncoded_not_found, false),
            (other, false),
        ] {
            let result = check_shrink("account", current, desired, &|_, _, replies| async move {
                assert!(matches!(replies, Replies::All));
                Ok::<_, Infallible>(vec![reply, empty.as_slice(), empty.as_slice()])
            })
            .await;
            assert_eq!(result.is_ok(), accepted, "{result:?}");
        }
    }
}
