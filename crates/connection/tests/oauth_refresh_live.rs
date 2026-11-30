//! OAuth refresh behavior across separate host connection pools.

use std::sync::Arc;
use std::time::Duration;

use anyhow::Context as _;
use wamn_connection::{
    connection_credentials::ConnectionCredentials, connection_facts::ConnectionFacts, oauth_token,
};
use wamn_identity_protocol::{AuthorityClass, PrincipalId, workload_role::WorkloadRoleFamily};
use wamn_postgres::{ClassCredentials, ProjectConfig, StaticCredentialProvider, WamnPostgres};
use wamn_test_infrastructure::database;

struct OAuthRefreshFixture {
    database: database::Project,
    connection: uuid::Uuid,
    principal: PrincipalId,
}

impl OAuthRefreshFixture {
    async fn install() -> anyhow::Result<Self> {
        let database = database::project().await?;
        let mut admin = database.admin().await?;
        let mut tx =
            wamn_postgres::provisioning_transaction::provisioning_transaction(&mut admin).await?;
        let principal: uuid::Uuid = sqlx::query_scalar(
            r#"INSERT INTO platform."user" (id, issuer, sub, type, email)
               VALUES (uuidv7(), 'wamn', 'oauth-refresh', 'service', 'oauth-refresh@fixture.invalid')
               RETURNING id"#,
        )
        .fetch_one(&mut *tx)
        .await?;
        let connection = sqlx::query_scalar(
            "INSERT INTO platform.connection(name,integration_type,auth_type,target_id,active_generation,service_principal_id)
             VALUES ('billing','http','oauth2_client_credentials',uuidv7(),1,$1)
             RETURNING id",
        )
        .bind(principal)
        .fetch_one(&mut *tx)
        .await?;
        sqlx::query(
            "INSERT INTO platform.connection_generation(connection_id,generation) VALUES ($1,1),($1,2)",
        )
        .bind(connection)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(Self {
            database,
            connection,
            principal: PrincipalId::from(principal),
        })
    }

    fn host(&self) -> anyhow::Result<(Arc<WamnPostgres>, ConnectionFacts)> {
        let project: wamn_registry::ProjectId = "billing".parse()?;
        let env = "dev".parse()?;
        let org = "acme".parse()?;
        let key = wamn_registry::name::project_env_key(&org, &project, &env);
        let url = self
            .database
            .login_url(WorkloadRoleFamily::Platform.login_name())?;
        let mut provider = StaticCredentialProvider::default();
        provider.insert(
            project.clone(),
            ProjectConfig {
                credentials: ClassCredentials::default()
                    .with_class(AuthorityClass::Platform, url.as_str()),
                guest_pool_max_size: 1,
                platform_pool_max_size: 1,
                wait_timeout_ms: 5_000,
                statement_timeout_ms: 5_000,
            },
        );
        let database = Arc::new(WamnPostgres::with_provider(Arc::new(provider)));
        let facts = ConnectionFacts::new(
            Arc::new(ConnectionCredentials::for_org(&org, None)),
            &database,
            &key,
            &project,
            &env,
        );
        Ok((database, facts))
    }

    fn request<'a>(&self, facts: &'a ConnectionFacts, generation: i64) -> oauth_token::Request<'a> {
        oauth_token::Request {
            reader: facts.reader(),
            principal: self.principal,
            project: facts.project(),
            env: facts.env(),
            connection: self.connection,
            generation,
            authorization_code: false,
            deadline: tokio::time::Instant::now() + Duration::from_secs(5),
            rejected: None,
        }
    }

    async fn elapse_lease(&self) -> anyhow::Result<()> {
        let mut admin = self.database.admin().await?;
        let result = sqlx::query(
            "UPDATE platform.oauth_token SET refresh_lease_until=clock_timestamp()-interval '1 second'
             WHERE connection_id=$1 AND refresh_lease_until>clock_timestamp()",
        )
        .bind(self.connection)
        .execute(&mut admin)
        .await?;
        anyhow::ensure!(
            result.rows_affected() == 1,
            "the provider's lease committed"
        );
        Ok(())
    }
}

#[derive(Default)]
struct OAuthProvider(std::sync::atomic::AtomicUsize);

impl OAuthProvider {
    fn fetch(&self) -> oauth_token::Fetched {
        let call = self.0.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        oauth_token::Fetched {
            token: oauth_token::Token {
                access_token: Some(format!("fixture-access-token-{call}")),
                refresh_token: None,
            },
            expires_in: Some(600),
        }
    }

    fn calls(&self) -> usize {
        self.0.load(std::sync::atomic::Ordering::Relaxed)
    }
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn oauth_refresh_records_attempts_and_serializes_hosts() -> anyhow::Result<()> {
    let fixture = OAuthRefreshFixture::install().await?;
    let (first_db, first) = fixture.host()?;
    let (second_db, second) = fixture.host()?;
    let first_key = wamn_key::from_secret(&[7; 32])?;
    let second_key = wamn_key::from_secret(&[7; 32])?;

    let failed = oauth_token::get(fixture.request(&first, 1), &first_key, |_| async {
        anyhow::bail!("provider refused the fixture request");
    })
    .await;
    assert!(failed.is_err());
    let cooling = oauth_token::get(fixture.request(&second, 1), &second_key, |_| async {
        panic!("the second host called the provider during back-off");
    })
    .await;
    assert!(cooling.is_err());

    let mut admin = fixture.database.admin().await?;
    let mut tx =
        wamn_postgres::provisioning_transaction::provisioning_transaction(&mut admin).await?;
    sqlx::query("UPDATE platform.connection SET active_generation=2 WHERE id=$1")
        .bind(fixture.connection)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;

    let (second_connection, _) = second_db
        .checkout_platform(second.project(), AuthorityClass::Platform)
        .await?;

    let provider = OAuthProvider::default();
    let (entered, waiting) = tokio::sync::oneshot::channel();
    let (resume, blocked) = tokio::sync::oneshot::channel();
    let first_refresh = oauth_token::get(fixture.request(&first, 2), &first_key, |_| async {
        // A waiter can use this token. A later caller must refresh it.
        let token = oauth_token::Fetched {
            expires_in: Some(30),
            ..provider.fetch()
        };
        // The provider can use the only pool connection during a refresh.
        let (mut pool_connection, _) = tokio::time::timeout(
            Duration::from_secs(1),
            first_db.checkout_platform(first.project(), AuthorityClass::Platform),
        )
        .await??;
        sqlx::query("SELECT id FROM platform.connection WHERE id=$1 FOR NO KEY UPDATE NOWAIT")
            .bind(fixture.connection)
            .fetch_one(&mut *pool_connection)
            .await?;
        drop(pool_connection);
        entered.send(()).expect("second host is waiting to start");
        blocked.await?;
        Ok(token)
    });
    let second_refresh = async {
        waiting.await.context("first host reached provider work")?;
        let mut refresh = std::pin::pin!(oauth_token::get(
            fixture.request(&second, 2),
            &second_key,
            |_| async { Ok(provider.fetch()) },
        ));
        let connection_returned = async {
            drop(second_connection);
            second_db
                .checkout_platform(second.project(), AuthorityClass::Platform)
                .await
        };
        // Queue the refresh first while the test holds the only connection.
        // The pool grants checkouts in order, so the test waits for the lease read.
        tokio::select! {
            biased;
            result = &mut refresh => anyhow::bail!("second host completed before the first: {result:?}"),
            returned = connection_returned => drop(returned?.0),
        }
        resume.send(()).expect("first provider is still in flight");
        Ok::<_, anyhow::Error>(refresh.await?)
    };
    let (first_token, second_token) = tokio::join!(first_refresh, second_refresh);
    let same_token = first_token?.token == second_token?.token;
    assert!(same_token, "both hosts must return the same token");
    assert_eq!(provider.calls(), 1);
    let mut observer =
        database::observer(&fixture.database.postgres, &fixture.database.database).await?;
    let events: Vec<(i64, String)> = sqlx::query_as(
        "SELECT generation,outcome FROM platform.connection_event
         WHERE connection_id=$1 AND event_type='token_refresh' ORDER BY id",
    )
    .bind(fixture.connection)
    .fetch_all(&mut observer)
    .await?;
    assert_eq!(events, [(1, "failed".into()), (2, "succeeded".into())]);
    Ok(())
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn oauth_refresh_recovers_after_a_claimant_crashes() -> anyhow::Result<()> {
    let fixture = OAuthRefreshFixture::install().await?;
    let (_first_db, first) = fixture.host()?;
    let (_second_db, second) = fixture.host()?;
    let envelope = wamn_key::from_secret(&[7; 32])?;
    let provider = OAuthProvider::default();
    let (entered, waiting) = tokio::sync::oneshot::channel();
    {
        let mut crashing = std::pin::pin!(oauth_token::get(
            fixture.request(&first, 1),
            &envelope,
            |_| async {
                provider.fetch();
                entered.send(()).expect("test is waiting for the claim");
                std::future::pending().await
            },
        ));
        tokio::select! {
            result = &mut crashing => anyhow::bail!("first provider must remain in flight: {result:?}"),
            ready = waiting => ready?,
        }
    }
    // Advance the stored expiry to avoid waiting through the full production lease.
    fixture.elapse_lease().await?;
    let result = oauth_token::get(fixture.request(&second, 1), &envelope, |_| async {
        Ok(provider.fetch())
    })
    .await?;
    let refreshed = result.token == "fixture-access-token-1";
    assert!(refreshed, "the second host must return the refreshed token");
    Ok(())
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn oauth_refresh_stale_lease_cannot_overwrite_a_newer_token() -> anyhow::Result<()> {
    let fixture = OAuthRefreshFixture::install().await?;
    let (_first_db, first) = fixture.host()?;
    let (_second_db, second) = fixture.host()?;
    let envelope = wamn_key::from_secret(&[7; 32])?;
    let provider = OAuthProvider::default();
    let (entered, waiting) = tokio::sync::oneshot::channel();
    let (resume, blocked) = tokio::sync::oneshot::channel();
    let stale = oauth_token::get(fixture.request(&first, 1), &envelope, |_| async {
        let token = provider.fetch();
        entered.send(()).expect("successor is waiting to start");
        blocked.await?;
        Ok(token)
    });
    let successor = async {
        waiting.await?;
        fixture.elapse_lease().await?;
        let token = oauth_token::get(fixture.request(&second, 1), &envelope, |_| async {
            Ok(provider.fetch())
        })
        .await?;
        resume.send(()).expect("first provider is still in flight");
        Ok::<_, anyhow::Error>(token)
    };
    let (stale, newer) = tokio::join!(stale, successor);
    let newer = newer?;
    assert!(stale.is_err());
    let kept = oauth_token::get(fixture.request(&second, 1), &envelope, |_| async {
        panic!("the stored successor token must remain usable");
    })
    .await?;
    let from_successor = kept.token == newer.token;
    assert!(
        from_successor,
        "the stored token must come from the successor"
    );
    Ok(())
}
