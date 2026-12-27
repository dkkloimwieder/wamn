//! Device and internal logins on the two listeners of one NATS server.

use anyhow::{Context as _, Result, ensure};
use async_nats::{Client, ConnectOptions, Event, jetstream};
use futures_util::StreamExt as _;
use nkeys::KeyPair;
use serde_json::Value;
use testcontainers::{
    ContainerAsync, GenericImage, ImageExt as _,
    bollard::models::PortBinding,
    core::{IntoContainerPort as _, WaitFor},
    runners::AsyncRunner as _,
};
use tokio::{sync::mpsc, time::timeout};
use wamn_broker::events::topic_stream_config;
use wamn_event::{TopicSource, topic_subject};
use wamn_identity::{nats, session_token};
use wamn_identity_protocol::nats::{RevokeDevice, SignDevice};
use wamn_registry::{Triple, name};
use wamn_test_infrastructure::containers;

use super::{
    Bootstrap, ORG, Platform, WAIT, connect_identity, create_source_stream,
    key_store::{self, DeviceChange},
    next_payload, platform_with_server, register_projects,
};

struct Listeners {
    _server: ContainerAsync<GenericImage>,
    standard: String,
    websocket: String,
}

// The shared NATS fixture publishes only the standard port.
async fn listeners(rendered: &[Value], bootstrap: &Bootstrap) -> Result<(Listeners, Client)> {
    let image = rendered
        .iter()
        .find(|item| item["kind"] == "StatefulSet" && item["metadata"]["name"] == "wamn-nats")
        .and_then(|item| item["spec"]["template"]["spec"]["containers"].as_array())
        .and_then(|containers| {
            containers
                .iter()
                .find(|container| container["name"] == "nats")
        })
        .and_then(|container| container["image"].as_str())
        .context("read platform NATS image")?;
    let config = format!(
        "{}\nresolver {{ type: full, dir: '/tmp/accounts' }}\njetstream {{ store_dir: '/tmp/store' }}\nwebsocket {{ port: 8080, no_tls: true }}\n",
        bootstrap.operator_include
    );
    let server = containers::pinned_image(image)?
        .with_exposed_port(4222.tcp())
        .with_exposed_port(8080.tcp())
        .with_wait_for(WaitFor::message_on_stderr("Server is ready"))
        .with_host_config_modifier(|config| {
            config.publish_all_ports = Some(false);
            config.port_bindings = Some(
                [4222, 8080]
                    .map(|port| {
                        (
                            port.tcp().to_string(),
                            Some(vec![PortBinding {
                                host_ip: Some("127.0.0.1".into()),
                                host_port: Some("0".into()),
                            }]),
                        )
                    })
                    .into(),
            );
        })
        .with_copy_to("/tmp/nats.conf", config.into_bytes())
        .with_cmd(["-c", "/tmp/nats.conf"])
        .start()
        .await?;
    let standard = format!(
        "nats://127.0.0.1:{}",
        server.get_host_port_ipv4(4222).await?
    );
    let websocket = format!("ws://127.0.0.1:{}", server.get_host_port_ipv4(8080).await?);
    let resolver = ConnectOptions::new()
        .credentials(&bootstrap.system_creds)?
        .custom_inbox_prefix(&bootstrap.system_inbox)
        .connect(&standard)
        .await?;
    Ok((
        Listeners {
            _server: server,
            standard,
            websocket,
        },
        resolver,
    ))
}

impl Platform<Listeners> {
    async fn change(&self, change: DeviceChange) -> Result<Option<String>> {
        Ok(key_store::change_device(
            &self.bootstrap.authority,
            connect_identity(&self.system, &self.database_login).await?,
            &self.envelope,
            (&self.issuer, &ORG.parse()?),
            change,
            |subject, body, _| self.lookup(subject, body),
            async |_, _, jwt| self.update(jwt).await,
        )
        .await?)
    }

    async fn sign(&self, key: &KeyPair) -> Result<String> {
        let jwt = self
            .change(DeviceChange::Sign(SignDevice {
                env: "dev".parse()?,
                project: "billing".parse()?,
                device: "printer".into(),
                public_key: key.public_key(),
                expires_at: session_token::unix_seconds()? + 300,
            }))
            .await?
            .context("missing account")?;
        Ok(nats::credentials(&jwt, key)?.to_string())
    }

    async fn revoke(&self) -> Result<()> {
        self.change(DeviceChange::Revoke(RevokeDevice {
            env: "dev".parse()?,
            project: "billing".parse()?,
            device: "printer".into(),
        }))
        .await?;
        Ok(())
    }
}

fn options(creds: &str) -> Result<ConnectOptions> {
    wamn_broker::nats::user_options(ConnectOptions::new().ignore_discovered_servers(), creds)
}

async fn refused(creds: &str, url: &str) -> Result<()> {
    let error = options(creds)?
        .connect(url)
        .await
        .err()
        .context("NATS accepted the login")?;
    ensure!(error.kind() == async_nats::ConnectErrorKind::AuthorizationViolation);
    Ok(())
}

async fn device(url: &str, creds: &str) -> Result<(Client, mpsc::UnboundedReceiver<Event>)> {
    let (send, events) = mpsc::unbounded_channel();
    let client = options(creds)?
        .event_callback(move |event| {
            if matches!(event, Event::Disconnected | Event::ServerError(_)) {
                let _ = send.send(event);
            }
            async {}
        })
        .connect(url)
        .await?;
    Ok((client, events))
}

async fn disconnected(events: &mut mpsc::UnboundedReceiver<Event>) -> Result<()> {
    timeout(WAIT, async {
        while let Some(event) = events.recv().await {
            if matches!(event, Event::Disconnected) {
                return Ok(());
            }
        }
        anyhow::bail!("client ended before reporting disconnection")
    })
    .await?
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn device_can_only_receive_its_calls_and_reply_once() -> Result<()> {
    let platform = platform_with_server(false, listeners).await?;
    register_projects(&platform).await?;
    platform.publish("dev", Some(2)).await?;
    let ws = &platform.nats.websocket;
    let standard = &platform.nats.standard;
    let (_, internal) = platform.env_user("dev").await?;
    let caller = options(&internal)?.connect(standard).await?;
    let key = KeyPair::new_user();
    let first = platform.sign(&key).await?;
    let (client, mut events) = device(ws, &first).await?;
    refused(&internal, ws).await?;
    refused(&first, standard).await?;

    let org = ORG.parse()?;
    let env = "dev".parse()?;
    let project = "billing".parse()?;
    let own = name::edge_device_subject(&org, &project, &env, "printer");
    let mut calls = client.subscribe(own.clone()).await?;
    for other in [
        name::edge_device_subject(&org, &project, &env, "scanner"),
        name::edge_device_subject(&org, &"inventory".parse()?, &env, "printer"),
    ] {
        let _denied = client.subscribe(other).await?;
        ensure!(matches!(
            timeout(WAIT, events.recv()).await?,
            Some(Event::ServerError(_))
        ));
    }
    let inbox = caller.new_inbox();
    let mut replies = caller.subscribe(inbox.clone()).await?;
    caller
        .publish_with_reply(own.clone(), inbox, "call".into())
        .await?;
    let call = timeout(WAIT, calls.next())
        .await?
        .context("device subscription ended")?;
    let reply = call.reply.context("missing reply subject")?;
    client.publish(reply.clone(), "answer".into()).await?;
    ensure!(next_payload(&mut replies).await? == b"answer");
    for subject in [reply, own.into()] {
        client.publish(subject, "denied".into()).await?;
        ensure!(matches!(
            timeout(WAIT, events.recv()).await?,
            Some(Event::ServerError(_))
        ));
    }

    let next = KeyPair::new_user();
    let second = platform.sign(&next).await?;
    disconnected(&mut events).await?;
    refused(&first, ws).await?;
    ensure!(platform.sign(&key).await.is_err_and(|error| {
        error
            .downcast_ref::<nats::Error>()
            .is_some_and(nats::Error::is_scope_refused)
    }));
    let (_replacement, mut events) = device(ws, &second).await?;
    platform.revoke().await?;
    disconnected(&mut events).await?;
    refused(&second, ws).await?;
    platform.revoke().await?;
    Ok(())
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn device_publishes_topics_only_under_its_own_name() -> Result<()> {
    let platform = platform_with_server(false, listeners).await?;
    register_projects(&platform).await?;
    platform.publish("dev", Some(2)).await?;
    let target = Triple::new(ORG.parse()?, "dev".parse()?, "billing".parse()?);
    let (_, internal) = platform.env_user("dev").await?;
    let internal = options(&internal)?.connect(&platform.nats.standard).await?;
    let stream = create_source_stream(
        &jetstream::new(internal),
        &topic_stream_config(
            &target,
            platform.bootstrap.authority.nats_members(),
            Some(std::time::Duration::from_hours(168)),
        ),
        false,
    )
    .await?;

    let creds = platform.sign(&KeyPair::new_user()).await?;
    let (client, mut events) = device(&platform.nats.websocket, &creds).await?;
    let Triple { org, project, env } = &target;
    let printer = TopicSource::Device("printer".parse()?);
    let topic = "scale.weight.read".parse()?;
    let own = topic_subject(org, project, env, &printer, &topic);
    // The acknowledgement arrives on the inbox of the device key.
    jetstream::new(client.clone())
        .publish(own, "reading".into())
        .await?
        .await?;

    let scanner = TopicSource::Device("scanner".parse()?);
    let app = TopicSource::App("printer".parse()?);
    for subject in [
        topic_subject(org, project, env, &scanner, &topic),
        topic_subject(org, project, env, &app, &topic),
        topic_subject(org, &"inventory".parse()?, env, &printer, &topic),
        topic_subject(org, project, &"prod".parse()?, &printer, &topic),
        name::event_subject(org, project, env, "scale.weight.insert"),
        format!("$JS.API.STREAM.INFO.{}", stream.cached_info().config.name),
    ] {
        client.publish(subject, "denied".into()).await?;
        ensure!(matches!(
            timeout(WAIT, events.recv()).await?,
            Some(Event::ServerError(_))
        ));
    }
    let other = name::nats_user_inbox(&KeyPair::new_user().public_key());
    let _denied = client.subscribe(format!("{other}.>")).await?;
    ensure!(matches!(
        timeout(WAIT, events.recv()).await?,
        Some(Event::ServerError(_))
    ));
    ensure!(stream.get_info().await?.state.messages == 1);
    Ok(())
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn host_data_can_only_publish_to_its_environment_devices() -> Result<()> {
    use super::{SignUser, UserPurpose};
    let platform = platform_with_server(false, listeners).await?;
    register_projects(&platform).await?;
    platform.publish("dev", Some(2)).await?;
    let org = ORG.parse()?;
    let env = "dev".parse()?;
    let project = "billing".parse()?;
    let own = name::edge_device_subject(&org, &project, &env, "printer");
    let denied = [
        name::edge_device_subject(&org, &project, &"prod".parse()?, "printer"),
        name::edge_device_subject(&"other".parse()?, &project, &env, "printer"),
        name::event_subject(&org, &project, &env, "orders.order.insert"),
        super::SUBJECT.to_owned(),
    ];
    let key = KeyPair::new_user();
    let request = SignUser {
        org,
        env,
        purpose: UserPurpose::HostData,
        public_key: key.public_key(),
    };
    let inbox = name::nats_user_inbox(&request.public_key);
    let (_, permissions) = super::env_permissions(&request, &inbox);
    let (_, credentials) = platform
        .sign_with_key(
            "dev",
            name::ENV_WORKER_ACCOUNT,
            request,
            &permissions,
            None,
            key,
        )
        .await?;
    let (errors, mut received) = mpsc::unbounded_channel();
    let host = wamn_broker::nats::user_options(ConnectOptions::new(), &credentials)?
        .event_callback(move |event| {
            if matches!(event, Event::ServerError(_)) {
                let _ = errors.send(());
            }
            async {}
        })
        .connect(&platform.nats.standard)
        .await?;
    let signed = platform.sign(&KeyPair::new_user()).await?;
    let (printer, mut events) = device(&platform.nats.websocket, &signed).await?;
    let mut calls = printer.subscribe(own.clone()).await?;
    // The refusal confirms NATS processed the earlier subscription on this connection.
    let _denied = printer.subscribe(super::SUBJECT).await?;
    ensure!(matches!(
        timeout(WAIT, events.recv()).await?,
        Some(Event::ServerError(_))
    ));
    let respond = async {
        let call = timeout(WAIT, calls.next())
            .await?
            .context("missing device call")?;
        printer
            .publish(call.reply.context("missing reply")?, "ok".into())
            .await?;
        Ok::<_, anyhow::Error>(())
    };
    let request = async_nats::Request::new()
        .inbox(host.new_inbox())
        .payload("call".into());
    let (answer, ()) = tokio::try_join!(
        async { Ok::<_, anyhow::Error>(host.send_request(own, request).await?) },
        respond
    )?;
    assert!(answer.payload == "ok");
    for subject in denied {
        host.publish(subject, "denied".into()).await?;
        timeout(WAIT, received.recv())
            .await?
            .context("missing server refusal")?;
    }
    Ok(())
}
