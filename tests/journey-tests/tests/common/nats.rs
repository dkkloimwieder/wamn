//! Platform NATS members and project capture messages.

use std::time::Duration;

use super::{Env, PLATFORM, host::Forward, secret_key};
use anyhow::Context as _;
use async_nats::jetstream::consumer::{AckPolicy, DeliverPolicy, pull};
use async_nats::jetstream::stream::Stream;
use k8s_openapi::api::apps::v1::StatefulSet;
use k8s_openapi::api::core::v1::{ConfigMap, Pod};
use kube::Api;
use kube::api::ListParams;
use wamn_broker::nats::{CREDENTIALS_KEY, InitialConnect, connect, tls_options, user_options};
use wamn_registry::name;
use zeroize::Zeroizing;

pub const NATS_DEADLINE: Duration = Duration::from_secs(300);

pub async fn members(pods: &Api<Pod>, set: &StatefulSet) -> anyhow::Result<Vec<Pod>> {
    let uid = set
        .metadata
        .uid
        .as_deref()
        .context("NATS StatefulSet UID")?;
    Ok(pods
        .list(&ListParams::default())
        .await?
        .items
        .into_iter()
        .filter(|pod| {
            pod.metadata
                .owner_references
                .iter()
                .flatten()
                .any(|owner| owner.uid == uid)
        })
        .collect())
}

pub async fn capture_stream(
    env: &Env,
    filter_subject: String,
) -> anyhow::Result<(Forward, Stream<()>, pull::Stream)> {
    let triple = &env.triple;
    let client = &env.org.cluster.client;
    let namespace = env.namespace();
    let ca = Api::<ConfigMap>::namespaced(client.clone(), &namespace)
        .get("nats-ca")
        .await?
        .data
        .and_then(|mut data| data.remove("ca.crt"))
        .context("the NATS CA has no ca.crt")?;
    let scratch = tempfile::tempdir()?;
    let ca_file = scratch.path().join("nats-ca.crt");
    std::fs::write(&ca_file, ca)?;
    let forward = Forward::start(client, PLATFORM, "wamn-nats-0", 4222).await?;
    let secret = name::env_nats_secret(&triple.org, &triple.env, "workflow-native");
    let creds = Zeroizing::new(secret_key(client, &namespace, &secret, CREDENTIALS_KEY).await?);
    let options = user_options(
        async_nats::ConnectOptions::new().ignore_discovered_servers(),
        std::str::from_utf8(&creds).context("decode the workflow NATS credential")?,
    )?;
    drop(creds);
    let broker = connect(
        tls_options(options, Some(&ca_file)),
        &forward.address().to_string(),
        InitialConnect::Once,
    )
    .await?;
    let stream = name::stream_name(&triple.org, &triple.project, &triple.env);
    let stream = async_nats::jetstream::new(broker)
        .get_stream_no_info(stream)
        .await?;
    let consumer = stream
        .create_consumer(pull::Config {
            ack_policy: AckPolicy::None,
            deliver_policy: DeliverPolicy::New,
            filter_subject,
            inactive_threshold: NATS_DEADLINE,
            ..Default::default()
        })
        .await?;
    Ok((forward, stream, consumer.messages().await?))
}

pub async fn capture_messages(env: &Env) -> anyhow::Result<(Forward, pull::Stream)> {
    let triple = &env.triple;
    // CDC subjects have a package, model and operation after the project prefix.
    let filter = name::event_subject(&triple.org, &triple.project, &triple.env, "*.*.*");
    let (forward, _, messages) = Box::pin(capture_stream(env, filter)).await?;
    Ok((forward, messages))
}
