//! Native update requests with project authorization and real Data change delivery.

use super::*;
use async_nats::jetstream;
use serde_json::json;
use wamn_app::app_config::{AppComponent, AppOperation};
use wamn_authentication::{
    authorization::Authorization, route_authentication::PlatformRouteAuthenticator,
};
use wamn_identity_protocol::secret::PatToken;
use wamn_postgres::provisioning_transaction::provisioning_transaction;
use wamn_test_infrastructure::{containers, database};

const QUERY: &str = "tracker:issue/list";

struct Site {
    _db: database::Project,
    admin: sqlx::PgConnection,
    server: containers::Nats,
    broker: jetstream::Context,
    app: Arc<AppConfig>,
    routing: Arc<IngressRouting>,
    updates: Arc<Updates>,
    bound: watch::Sender<()>,
    pat: PatToken,
}

async fn nats() -> anyhow::Result<(containers::Nats, jetstream::Context)> {
    let rendered = containers::render_platform_with(
        json!({"nats":{"config":{
            "cluster":{"enabled":false},"resolver":{"enabled":false},"nats":{"tls":{"enabled":false}}
        }}}),
        &[],
    )?;
    let server = containers::start_nats(&rendered, "").await?;
    let broker = jetstream::new(
        server
            .connect_options()
            .require_tls(false)
            .connect(server.url())
            .await?,
    );
    Ok((server, broker))
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn pull_batch_detects_a_deleted_event() -> anyhow::Result<()> {
    let (_server, broker) = nats().await?;
    let target = wamn_registry::Triple::new("acme".parse()?, "dev".parse()?, "billing".parse()?);
    let prefix = wamn_registry::name::event_prefix(&target.org, &target.project, &target.env);
    let subject = format!("{prefix}tracker.issue.update");
    let (changes, _receiver) = tokio::sync::broadcast::channel(8);
    let stream = broker
        .create_stream(wamn_broker::events::source_stream_config(
            &target,
            std::num::NonZeroU32::MIN,
            None,
        ))
        .await?;
    let publish = async || {
        anyhow::Ok(
            broker
                .publish(subject.clone(), Bytes::new())
                .await?
                .await?
                .sequence,
        )
    };
    let before = publish().await?;
    let consumer = stream.create_consumer(project::consumer_config()).await?;
    let mut sequence = consumer.cached_info().delivered.stream_sequence;
    assert_eq!(sequence, before);
    for delete in [false, true] {
        publish().await?;
        let middle = publish().await?;
        let last = publish().await?;
        if delete {
            assert!(stream.delete_message(middle).await?);
        }
        let result = project::pull_batch(&consumer, &prefix, &changes, &mut sequence).await;
        if delete {
            assert!(result.is_err());
        } else {
            assert!(result.is_ok());
            assert_eq!(sequence, last);
        }
    }
    Ok(())
}

impl Site {
    async fn start(age: Option<Duration>) -> anyhow::Result<Self> {
        let db = database::project().await?;
        let mut admin = db.admin().await?;
        let mut tx = provisioning_transaction(&mut admin).await?;
        let user: uuid::Uuid = sqlx::query_scalar(
            r#"INSERT INTO platform."user" (id, issuer, sub, type, email, display_name)
               VALUES (uuidv7(), 'wamn', 'reader', 'service', 'reader@example.com', 'Reader') RETURNING id"#,
        ).fetch_one(&mut *tx).await?;
        let pat = PatToken::generate()?;
        sqlx::query(
            "INSERT INTO platform.pat (user_id, prefix, hash, label, expires_at)
            VALUES ($1, $2, $3, 'read', now() + interval '1 hour')",
        )
        .bind(user)
        .bind(pat.lookup().to_string())
        .bind(pat.digest().to_string())
        .execute(&mut *tx)
        .await?;
        sqlx::query("INSERT INTO platform.role (name) VALUES ('reader')")
            .execute(&mut *tx)
            .await?;
        sqlx::query("INSERT INTO platform.user_role (user_id, role_name) VALUES ($1, 'reader')")
            .bind(user)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;

        let (server, broker) = nats().await?;
        let target =
            wamn_registry::Triple::new("acme".parse()?, "dev".parse()?, "billing".parse()?);
        broker
            .create_stream(wamn_broker::events::source_stream_config(
                &target,
                std::num::NonZeroU32::MIN,
                age,
            ))
            .await?;
        let mut models = Changes::new();
        for model in ["issue", "comment"] {
            models.insert(ReadModel {
                package: "tracker".parse()?,
                model: model.parse()?,
            });
        }
        let operation = AppOperation {
            read_models: Some(models),
            handler: None,
            component: "tracker".into(),
            public: true,
            host_transaction: true,
            type_: Some(AppOperationType::Read),
            idempotency_key: None,
            envelope_maximum: None,
            signed_result: None,
        };
        let app = Arc::new(AppConfig {
            org: target.org,
            project: target.project,
            env: target.env,
            app: "tracker".parse()?,
            grant_cache_seconds: 0,
            connections: vec![],
            components: vec![AppComponent {
                name: "tracker".into(),
                package: "tracker".parse()?,
                base_packages: BTreeSet::new(),
                digest: wamn_digest::bytes_sha256(b"tracker"),
                connections: vec![],
                schema: None,
                edge_connections: false,
                written_join_order: false,
                operations: BTreeMap::from([(format!("{QUERY}@1.0.0").parse()?, operation)]),
            }],
        });
        let authorization = Arc::new(Authorization::new(Arc::new(database::local_store(&db)?)));
        authorization.configure_app(&app)?;
        let routing = Arc::new(
            IngressRouting::new(Arc::default(), wamn_plugin::inbound::write).with_authenticator(
                Arc::new(PlatformRouteAuthenticator::new(authorization, None)),
            ),
        );
        let native = Arc::new(NativeConnection {
            server: server.url().into(),
            context: tokio::sync::OnceCell::from(Arc::new(broker.clone())),
        });
        Ok(Self {
            _db: db,
            admin,
            server,
            broker,
            app,
            routing,
            updates: Arc::new(Updates::new(native, Arc::default())),
            bound: watch::channel(()).0,
            pat,
        })
    }

    async fn request(&self) -> anyhow::Result<Response> {
        let request = hyper::Request::builder()
            .uri(format!("/api/{}/updates?query={QUERY}", self.app.app))
            .header("authorization", format!("Bearer {}", self.pat.expose()))
            .body(WasiBody::default())?;
        Ok(Arc::clone(&self.updates)
            .http(
                Arc::clone(&self.routing),
                Arc::clone(&self.app),
                self.bound.subscribe(),
                request,
            )
            .await)
    }

    async fn open(&mut self) -> anyhow::Result<WasiBody> {
        let mut tx = provisioning_transaction(&mut self.admin).await?;
        sqlx::query(
            "INSERT INTO platform.permission (role_name, permission) VALUES ('reader', $1)",
        )
        .bind(QUERY)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        let response = self.request().await?;
        assert_eq!(response.status(), 200);
        let mut body = response.into_body();
        expect_event(&mut body, "ready").await?;
        Ok(body)
    }
}

async fn expect_event(body: &mut WasiBody, name: &str) -> anyhow::Result<()> {
    let frame = tokio::time::timeout(Duration::from_secs(5), body.frame())
        .await?
        .ok_or_else(|| anyhow::anyhow!("stream ended"))??;
    let expected = format!("event: {name}\ndata: [\"{QUERY}\"]\n\n");
    assert!(
        frame
            .data_ref()
            .is_some_and(|data| data.as_ref() == expected.as_bytes())
    );
    Ok(())
}

async fn ended(body: &mut WasiBody, seconds: u64) -> anyhow::Result<()> {
    tokio::time::timeout(Duration::from_secs(seconds), async {
        while let Some(frame) = body.frame().await {
            assert!(frame?.data_ref().is_some_and(|data| data.starts_with(b":")));
        }
        Ok::<_, anyhow::Error>(())
    })
    .await?
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn joined_change_and_host_stop() -> anyhow::Result<()> {
    for age in [None, Some(Duration::from_hours(7 * 24))] {
        joined_change(age).await?;
    }
    Ok(())
}

async fn joined_change(age: Option<Duration>) -> anyhow::Result<()> {
    let mut site = Site::start(age).await?;
    assert_eq!(site.request().await?.status(), 403);
    let mut body = site.open().await?;
    let bound = std::mem::replace(&mut site.bound, watch::channel(()).0);
    Arc::make_mut(&mut site.app).app = "board".parse()?;
    let mut board = site.request().await?.into_body();
    expect_event(&mut board, "ready").await?;
    let app = &site.app;
    let stream = site
        .broker
        .get_stream(wamn_registry::name::stream_name(
            &app.org,
            &app.project,
            &app.env,
        ))
        .await?;
    assert_eq!(stream.cached_info().state.consumer_count, 1);
    for model in ["label", "comment"] {
        let subject = wamn_event::subject(
            &app.org,
            &app.project,
            &app.env,
            &app.components[0].package,
            model,
            wamn_event::Op::Update,
        );
        site.broker.publish(subject, Bytes::new()).await?.await?;
        if model == "label" {
            assert!(
                tokio::time::timeout(Duration::from_millis(250), body.frame())
                    .await
                    .is_err()
            );
        }
    }
    expect_event(&mut body, "changed").await?;
    expect_event(&mut board, "changed").await?;
    drop(bound);
    ended(&mut body, 1).await?;
    assert_eq!(stream.get_info().await?.state.consumer_count, 1);
    site.updates.drain.begin_drain();
    ended(&mut board, 1).await?;
    assert_eq!(site.request().await?.status(), 503);
    tokio::time::timeout(Duration::from_secs(3), async {
        while stream.get_info().await?.state.consumer_count != 0 {
            tokio::task::yield_now().await;
        }
        Ok::<_, anyhow::Error>(())
    })
    .await??;
    Ok(())
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn removed_permission() -> anyhow::Result<()> {
    let mut site = Site::start(None).await?;
    let mut body = site.open().await?;
    let mut tx = provisioning_transaction(&mut site.admin).await?;
    sqlx::query("DELETE FROM platform.permission WHERE role_name = 'reader'")
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    ended(&mut body, 40).await
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn expired_credential() -> anyhow::Result<()> {
    let mut site = Site::start(None).await?;
    let mut body = site.open().await?;
    let mut tx = provisioning_transaction(&mut site.admin).await?;
    sqlx::query("UPDATE platform.pat SET expires_at = now() WHERE prefix = $1")
        .bind(site.pat.lookup().to_string())
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    ended(&mut body, 40).await
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn lost_connection() -> anyhow::Result<()> {
    let mut site = Site::start(None).await?;
    let mut body = site.open().await?;
    drop(site.server);
    ended(&mut body, 8).await
}
