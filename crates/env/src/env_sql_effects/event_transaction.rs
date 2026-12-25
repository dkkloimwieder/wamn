use super::{PublicationTable, wait_publication};
use crate::capture_sql::install_event_triggers;
use anyhow::{Context as _, Result};
use hyper::body::Bytes;
use sqlx::{Connection as _, PgConnection};
use std::{sync::atomic::AtomicBool, time::Duration};
use tokio::sync::mpsc;
use wamn_cdc_reader::replication::ReplicationSource;
use wamn_event::{
    Envelope, SourceEvent,
    reader::{EventPublisher, Published, ReaderConfig, TraceHeader, drain},
};
use wamn_test_infrastructure::{database, identity};

struct Events(mpsc::UnboundedSender<Envelope>);

impl EventPublisher for Events {
    fn payload_limit(&self, _: &str, _: &[TraceHeader]) -> usize {
        1024 * 1024
    }

    fn is_payload_error(&self, _: &anyhow::Error) -> bool {
        false
    }

    fn publish(
        &self,
        _: &str,
        _: &str,
        _: &[TraceHeader],
        payload: &Bytes,
    ) -> impl Future<Output = Result<Published>> + Send {
        std::future::ready(self.record(payload))
    }
}
impl Events {
    fn record(&self, payload: &Bytes) -> Result<Published> {
        let SourceEvent::Cdc(event) = SourceEvent::decode(payload)?;
        self.0
            .send(event)
            .map_err(|_| anyhow::anyhow!("event receiver closed"))?;
        Ok(Published { duplicate: false })
    }
}

struct Capture {
    project: database::Project,
    admin: PgConnection,
    owner: PgConnection,
    observer: PgConnection,
    publication: String,
    tables: [PublicationTable; 1],
}

async fn setup() -> Result<Capture> {
    let project = database::project().await?;
    let mut admin = project.admin().await?;
    let mut observer = database::observer(&project.postgres, &project.database).await?;
    let mut owner =
        wamn_postgres::connect(project.login_url(wamn_role::MIGRATION_ROLE)?.as_str()).await?;
    let publication: String = sqlx::query_scalar(
        "SELECT pubname::text FROM pg_publication WHERE pubowner=$1::text::regrole",
    )
    .bind(wamn_role::CDC_LOGIN)
    .fetch_one(&mut observer)
    .await?;
    sqlx::raw_sql("CREATE TABLE acme_model.item(id integer PRIMARY KEY);
        INSERT INTO acme_model.wamn_entity VALUES ('acme_model.item'::regclass, 'orders', 'item', 'item')")
        .execute(&mut owner).await?;
    sqlx::raw_sql(sqlx::AssertSqlSafe(format!(
        "ALTER PUBLICATION {} ADD TABLE acme_model.item",
        postgres_protocol::escape::escape_identifier(&publication)
    )))
    .execute(&mut admin)
    .await?;
    let tables = [PublicationTable {
        schema: "acme_model".parse()?,
        name: "item".parse()?,
    }];
    Ok(Capture {
        project,
        admin,
        owner,
        observer,
        publication,
        tables,
    })
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn repair_published_table_and_remove_trigger_after_unpublishing() -> Result<()> {
    let mut c = setup().await?;
    let trigger = || {
        sqlx::query_scalar::<_, sqlx::postgres::types::Oid>(
            "SELECT oid FROM pg_trigger WHERE tgrelid='acme_model.item'::regclass AND tgname='wamn_event_transaction'",
        )
    };
    install_event_triggers(&mut c.owner, &c.tables).await?;
    let original = trigger().fetch_one(&mut c.observer).await?;
    install_event_triggers(&mut c.owner, &c.tables).await?;
    assert_eq!(trigger().fetch_one(&mut c.observer).await?, original);
    let mut capture =
        wamn_postgres::connect(c.project.login_url(wamn_role::CDC_LOGIN)?.as_str()).await?;
    crate::capture_sql::apply_empty_publication(
        &mut c.owner,
        &mut capture,
        &c.project.database,
        &c.publication,
    )
    .await?;
    wait_publication(
        c.project.login_url(wamn_role::MIGRATION_ROLE)?.as_str(),
        &c.publication,
        &[],
    )
    .await?;
    assert!(trigger().fetch_optional(&mut c.observer).await?.is_none());
    Ok(())
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn unmapped_login_cannot_write() -> Result<()> {
    check(Write::Unmapped).await
}

async fn refuse_unmapped(c: &mut Capture) -> Result<()> {
    let error = sqlx::query("INSERT INTO acme_model.item VALUES (0)")
        .execute(&mut c.admin)
        .await
        .unwrap_err();
    let db = error.as_database_error().context("database error")?;
    assert_eq!(db.code().as_deref(), Some("55000"));
    assert_eq!(db.message(), "actor-required");
    assert!(
        sqlx::query("SELECT FROM acme_model.item")
            .fetch_optional(&mut c.observer)
            .await?
            .is_none()
    );
    Ok(())
}

#[derive(Clone, Copy)]
enum Write {
    Unmapped,
    Host,
    Migration,
    Bound,
    Twice,
    Savepoint,
}

async fn check(write: Write) -> Result<()> {
    let mut c = setup().await?;
    install_event_triggers(&mut c.owner, &c.tables).await?;
    let migration = matches!(write, Write::Migration);
    let host = matches!(write, Write::Host);
    let user = identity::platform_principal_id(
        &mut c.admin,
        if migration {
            "wamn:apply-package"
        } else {
            "wamn:executor"
        },
    )
    .await?;
    if matches!(write, Write::Unmapped) {
        refuse_unmapped(&mut c).await?;
        // The next committed write must be the first event the reader sees.
    }
    // A database error removes temporary replication slots on this connection.
    sqlx::query("SELECT pg_create_logical_replication_slot('metadata', 'test_decoding', true)")
        .execute(&mut c.admin)
        .await?;
    let mut tx = c.owner.begin().await?;
    if !migration {
        wamn_postgres::bind_transaction_identity(
            &mut tx,
            &user,
            "",
            if host { "orders" } else { "" },
            Some("write"),
            None,
        )
        .await?;
    }
    if host {
        let identity = wamn_postgres::SessionIdentity {
            user_id: Some(user),
            app: Some("orders".parse()?),
            ..wamn_postgres::SessionIdentity::default()
        };
        sqlx::raw_sql(wamn_plugin::operation_sql::transaction_message_sql(
            &identity, 3,
        ))
        .execute(&mut *tx)
        .await?;
    }
    if matches!(write, Write::Savepoint) {
        sqlx::raw_sql("SAVEPOINT before_write; INSERT INTO acme_model.item VALUES (0); ROLLBACK TO before_write").execute(&mut *tx).await?;
    }
    sqlx::query("INSERT INTO acme_model.item VALUES (1)")
        .execute(&mut *tx)
        .await?;
    if matches!(write, Write::Twice) {
        sqlx::query("INSERT INTO acme_model.item VALUES (2)")
            .execute(&mut *tx)
            .await?;
    }
    tx.commit().await?;
    let messages: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM pg_logical_slot_get_changes('metadata', NULL, NULL)
        WHERE starts_with(data, 'message: transactional: 1 prefix: ' || $1 || ',')",
    )
    .bind(wamn_event::TRANSACTION_MESSAGE)
    .fetch_one(&mut c.admin)
    .await?;
    assert_eq!(messages, 1);
    let source = ReplicationSource::prepare(
        c.project.login_url(wamn_role::CDC_LOGIN)?.as_str(),
        c.publication,
    )
    .await?;
    #[expect(
        clippy::default_trait_access,
        reason = "the reader does not re-export its cancellation token"
    )]
    let mut session = source
        .open(Default::default())
        .await
        .map_err(|e| e.source)?;
    let config = ReaderConfig {
        target: wamn_registry::Triple::new("acme".parse()?, "dev".parse()?, "billing".parse()?),
        stall_threshold: Duration::from_secs(30),
    };
    let ready = AtomicBool::new(true);
    let (sender, mut events) = mpsc::unbounded_channel();
    let publisher = Events(sender);
    let read = async {
        for id in 1..=if matches!(write, Write::Twice) { 2 } else { 1 } {
            let event = events.recv().await.context("missing event")?;
            assert_eq!(event.key["id"], id.to_string());
            assert_eq!(event.actor, Some(user));
            assert_eq!(event.depth, if host { 3 } else { 0 });
            assert_eq!(
                event.app.as_ref().map(wamn_registry::AppName::as_str),
                host.then_some("orders")
            );
        }
        Ok::<_, anyhow::Error>(())
    };
    let result = tokio::select! {
        result = tokio::time::timeout(Duration::from_secs(30),read) => result?,
        outcome = drain(&mut session,&config,&publisher,&ready,&||false,std::future::pending()) => {
            outcome.result.map_err(|e|e.source)?;
            anyhow::bail!("reader stopped early")
        }
    };
    session.shutdown().await;
    result
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn host() -> Result<()> {
    check(Write::Host).await
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn migration_login() -> Result<()> {
    check(Write::Migration).await
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn bound_user() -> Result<()> {
    check(Write::Bound).await
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn two_statements() -> Result<()> {
    check(Write::Twice).await
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn rollback_to_savepoint() -> Result<()> {
    check(Write::Savepoint).await
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn deploy_refuses_an_unrelated_trigger() -> Result<()> {
    let mut c = setup().await?;
    sqlx::raw_sql(
        "CREATE FUNCTION acme_model.other() RETURNS trigger LANGUAGE plpgsql AS $$
         BEGIN RETURN NULL; END $$;
         CREATE TRIGGER wamn_event_transaction BEFORE INSERT ON acme_model.item
         FOR EACH STATEMENT EXECUTE FUNCTION acme_model.other()",
    )
    .execute(&mut c.owner)
    .await?;
    assert!(
        install_event_triggers(&mut c.owner, &c.tables)
            .await
            .is_err()
    );
    assert!(
        sqlx::query_scalar::<_, bool>(
            "SELECT tgfoid='acme_model.other()'::regprocedure FROM pg_trigger
         WHERE tgrelid='acme_model.item'::regclass AND tgname='wamn_event_transaction'",
        )
        .fetch_one(&mut c.observer)
        .await?
    );
    Ok(())
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn busy_table_can_be_retried_after_lock_timeout() -> Result<()> {
    let mut c = setup().await?;
    let mut writer = c.admin.begin().await?;
    sqlx::query("LOCK TABLE acme_model.item IN ROW EXCLUSIVE MODE")
        .execute(&mut *writer)
        .await?;
    let error = tokio::time::timeout(
        Duration::from_secs(15),
        install_event_triggers(&mut c.owner, &c.tables),
    )
    .await?
    .unwrap_err();
    assert!(error.to_string().contains("item"));
    writer.rollback().await?;
    install_event_triggers(&mut c.owner, &c.tables).await
}
