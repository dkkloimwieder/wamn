//! The Topic stream and its users with the production NATS configurations.

use super::*;
use jetstream::stream::Stream;
use wamn_broker::{
    events::{event_consumer_config, stream_config_matches, topic_stream_config},
    streams,
};
use wamn_identity::session_token;

fn target() -> Result<Triple> {
    Ok(Triple::new(
        ORG.parse()?,
        "dev".parse()?,
        "billing".parse()?,
    ))
}

fn request(purpose: UserPurpose, key: &KeyPair) -> Result<SignUser> {
    Ok(SignUser {
        org: ORG.parse()?,
        env: "dev".parse()?,
        purpose,
        public_key: key.public_key(),
    })
}

impl Platform {
    /// Connect with the permissions that identity signs for the purpose.
    async fn connect_as(
        &self,
        purpose: UserPurpose,
    ) -> Result<(Client, mpsc::UnboundedReceiver<String>)> {
        let key = KeyPair::new_user();
        let request = request(purpose, &key)?;
        let inbox = name::nats_user_inbox(&request.public_key);
        let (_, permissions) = env_permissions(&request, &inbox);
        self.connect_signed(request, &permissions, key).await
    }

    async fn connect_signed(
        &self,
        request: SignUser,
        permissions: &Permissions,
        key: KeyPair,
    ) -> Result<(Client, mpsc::UnboundedReceiver<String>)> {
        // Identity signs a Job user only with a deadline.
        let expires_at = matches!(request.purpose, UserPurpose::StreamAdmin)
            .then(|| session_token::unix_seconds().map(|now| now + 300))
            .transpose()?;
        let (_, credentials) = self
            .sign_with_key(
                "dev",
                name::ENV_WORKER_ACCOUNT,
                request,
                permissions,
                expires_at,
                key,
            )
            .await?;
        let (errors, received) = mpsc::unbounded_channel();
        let client = wamn_broker::nats::user_options(self.nats.connect_options(), &credentials)?
            .event_callback(move |event| {
                if let Event::ServerError(ServerError::Other(message)) = event {
                    let _ = errors.send(message);
                }
                async {}
            })
            .connect(self.nats.url())
            .await?;
        Ok((client, received))
    }

    async fn topic_stream(&self) -> Result<Stream> {
        self.env("dev").await?;
        let (admin, _) = self.connect_as(UserPurpose::StreamAdmin).await?;
        let config = topic_stream_config(
            &target()?,
            self.bootstrap.authority.nats_members(),
            Some(std::time::Duration::from_hours(168)),
        );
        create_source_stream(&jetstream::new(admin), &config, false).await
    }
}

async fn refuse_publish(
    client: &Client,
    errors: &mut mpsc::UnboundedReceiver<String>,
    subject: String,
) -> Result<()> {
    client.publish(subject.clone(), "refused".into()).await?;
    assert_eq!(
        next_error(errors).await?,
        format!("Permissions Violation for Publish to \"{subject}\"")
    );
    Ok(())
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn one_project_holds_both_event_streams_until_its_data_is_deleted() -> Result<()> {
    let platform = platform_with_nats(true).await?;
    platform.env("dev").await?;
    let (admin, _) = platform.connect_as(UserPurpose::StreamAdmin).await?;
    let js = jetstream::new(admin);
    let target = target()?;
    let members = platform.bootstrap.authority.nats_members();
    let mut created = Vec::new();
    for config in [
        source_stream_config(&target, members, None),
        topic_stream_config(&target, members, None),
    ] {
        let stream = create_source_stream(&js, &config, true).await?;
        assert!(stream_config_matches(&config, &stream.cached_info().config));
        created.push(config.name);
    }

    assert_eq!(streams::delete_project(&js, &target).await?, created);
    assert!(streams::delete_project(&js, &target).await?.is_empty());
    Ok(())
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn only_a_renewed_native_credential_publishes_to_the_env_topics() -> Result<()> {
    let platform = platform().await?;
    let stream = platform.topic_stream().await?;
    let Triple { org, project, env } = target()?;
    let subject = format!(
        "{}portal.sales.order.created",
        name::topic_prefix(&org, &project, &env)
    );

    let (workflow, mut errors) = platform.connect_as(UserPurpose::Workflow).await?;
    refuse_publish(&workflow, &mut errors, subject.clone()).await?;

    let key = KeyPair::new_user();
    let native = request(UserPurpose::WorkflowNative, &key)?;
    let inbox = name::nats_user_inbox(&native.public_key);
    let topics = name::env_topic_subjects(&org, &env);
    let (_, mut old) = env_permissions(&native, &inbox);
    old.pub_.allow.retain(|subject| *subject != topics);
    let (client, mut errors) = platform.connect_signed(native, &old, key.clone()).await?;
    refuse_publish(&client, &mut errors, subject.clone()).await?;
    assert_eq!(stream.get_info().await?.state.messages, 0);

    let native = request(UserPurpose::WorkflowNative, &key)?;
    let (_, renewed) = env_permissions(&native, &inbox);
    let (client, mut errors) = platform.connect_signed(native, &renewed, key).await?;
    jetstream::new(client.clone())
        .publish(subject, "accepted".into())
        .await?
        .await?;
    assert_eq!(stream.get_info().await?.state.messages, 1);
    for subject in [
        format!(
            "{}portal.sales.order.created",
            name::topic_prefix(&org, &project, &"prod".parse()?)
        ),
        name::event_subject(&org, &project, &env, "sales.order.insert"),
    ] {
        refuse_publish(&client, &mut errors, subject).await?;
    }
    Ok(())
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn a_topic_consumer_receives_its_topic_from_each_app() -> Result<()> {
    let platform = platform().await?;
    register_projects(&platform).await?;
    let stream = platform.topic_stream().await?;
    let Triple { org, project, env } = target()?;
    let prefix = name::topic_prefix(&org, &project, &env);
    let (native, _) = platform.connect_as(UserPurpose::WorkflowNative).await?;
    let js = jetstream::new(native);
    let config = event_consumer_config("sales-orders", &format!("{prefix}*.sales.x.>"), WAIT, 1);
    let consumer = js
        .create_consumer_strict_on_stream(config, &stream.cached_info().config.name)
        .await?;
    let matching = ["portal", "kiosk"].map(|app| format!("{prefix}{app}.sales.x.created"));
    for subject in [
        matching[0].clone(),
        format!("{prefix}portal.sales.y.created"),
        matching[1].clone(),
    ] {
        js.publish(subject, "event".into()).await?.await?;
    }
    let received: Vec<_> = consumer
        .fetch()
        .max_messages(3)
        .messages()
        .await?
        .map(|message| message.map(|message| message.subject.to_string()))
        .collect::<Vec<_>>()
        .await
        .into_iter()
        .collect::<std::result::Result<_, _>>()
        .map_err(anyhow::Error::from_boxed)?;
    assert_eq!(received, matching);

    // The same native login follows Data changes without naming its consumer.
    let (admin, _) = platform.connect_as(UserPurpose::StreamAdmin).await?;
    let source = source_stream_config(
        &target()?,
        platform.bootstrap.authority.nats_members(),
        None,
    );
    create_source_stream(&jetstream::new(admin), &source, false).await?;
    let updates = js
        .create_consumer_on_stream(
            jetstream::consumer::pull::Config {
                deliver_policy: jetstream::consumer::DeliverPolicy::New,
                ack_policy: jetstream::consumer::AckPolicy::None,
                headers_only: true,
                inactive_threshold: Duration::from_secs(30),
                ..Default::default()
            },
            &source.name,
        )
        .await?;
    let info = updates.get_info().await?;
    let subject = name::event_subject(&org, &project, &env, "sales.order.insert");
    let (cdc, _) = platform.connect_as(UserPurpose::Cdc { project }).await?;
    jetstream::new(cdc)
        .publish(subject.clone(), "event".into())
        .await?
        .await?;
    let mut batch = updates
        .batch()
        .max_messages(1)
        .expires(WAIT)
        .messages()
        .await?;
    let change = timeout(WAIT, batch.next())
        .await?
        .context("missing Data change")?
        .map_err(anyhow::Error::from_boxed)?;
    assert!(change.subject.as_str() == subject && change.payload.is_empty());
    assert!(
        js.delete_consumer_from_stream(info.name, &source.name)
            .await?
            .success
    );
    Ok(())
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn workflow_reads_screen_topics() -> Result<()> {
    let platform = platform().await?;
    register_projects(&platform).await?;
    let stream = platform.topic_stream().await?;
    let (native, _) = platform.connect_as(UserPurpose::WorkflowNative).await?;
    let js = jetstream::new(native);
    let name = &stream.cached_info().config.name;
    let updates = js
        .create_consumer_on_stream(
            jetstream::consumer::pull::Config {
                deliver_policy: jetstream::consumer::DeliverPolicy::New,
                ack_policy: jetstream::consumer::AckPolicy::None,
                inactive_threshold: Duration::from_secs(30),
                ..Default::default()
            },
            name,
        )
        .await?;
    let info = updates.get_info().await?;
    let Triple { org, project, env } = target()?;
    let subject = format!(
        "{}portal.sales.x.created",
        name::topic_prefix(&org, &project, &env)
    );
    js.publish(subject.clone(), "event".into()).await?.await?;
    let mut batch = updates
        .batch()
        .max_messages(1)
        .max_bytes(2 << 20)
        .expires(WAIT)
        .messages()
        .await?;
    let message = timeout(WAIT, batch.next())
        .await?
        .context("missing topic")?
        .map_err(anyhow::Error::from_boxed)?;
    assert!(message.subject.as_str() == subject && message.payload == "event");
    assert!(
        js.delete_consumer_from_stream(info.name, name)
            .await?
            .success
    );
    Ok(())
}
