//! Live test of authored role permissions as rows
//! (docs/architecture/execution.md#host-run-routes).
//!
//! A grant stores one row, served by a release or not, and a revoke removes
//! it.

use sqlx::PgConnection as Client;
use sqlx::{Connection as _, Row as _};
use std::collections::BTreeSet;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;
use tracing_subscriber::prelude::*;

use wamn_authentication::administration::{
    AdministrationError, AdministrationRefusal, GrantAuthority, GrantChange, activate_role,
    create_role, deactivate_role, mutate_grant, user_lookup,
};
use wamn_authentication::authorization::Authorization;
use wamn_identity_protocol::AuthorityClass;
use wamn_postgres::{ClassCredentials, ProjectConfig, StaticCredentialProvider, WamnPostgres};

use wamn_test_infrastructure::database::PASSWORD;
use wamn_test_infrastructure::identity as common;

async fn rows(client: &mut Client) -> BTreeSet<String> {
    sqlx::query(
        "SELECT permission FROM platform.permission \
             WHERE role_name = 'clerk'",
    )
    .fetch_all(&mut *client)
    .await
    .unwrap()
    .iter()
    .map(|row| row.get(0))
    .collect()
}

fn set(items: &[&str]) -> BTreeSet<String> {
    items.iter().map(|item| (*item).to_owned()).collect()
}

struct GrantReads(Arc<AtomicUsize>);

impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for GrantReads {
    fn on_new_span(
        &self,
        attrs: &tracing::span::Attributes<'_>,
        _id: &tracing::Id,
        _context: tracing_subscriber::layer::Context<'_, S>,
    ) {
        if attrs.metadata().name() == "wamn.auth.perm.query" {
            self.0.fetch_add(1, Ordering::Relaxed);
        }
    }
}

/// Run one change in its own transaction and return its result.
macro_rules! change {
    ($client:expr, |$tx:ident| $body:expr) => {{
        let mut $tx = $client.begin().await.unwrap();
        sqlx::raw_sql(sqlx::AssertSqlSafe(
            (&wamn_postgres::bind_platform_principal_sql(
                wamn_principal::PlatformComponent::Provisioning,
            ))
                .to_string(),
        ))
        .execute(&mut *$tx)
        .await
        .map(drop)
        .unwrap();
        let result = $body.await;
        if result.is_ok() {
            $tx.commit().await.unwrap();
        }
        result
    }};
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn user_lookup_reads_all_types_in_email_order() {
    let database = wamn_test_infrastructure::database::project().await.unwrap();
    let mut admin = database.admin().await.unwrap();
    let mut tx = wamn_postgres::provisioning_transaction::provisioning_transaction(&mut admin)
        .await
        .unwrap();
    let id: uuid::Uuid = sqlx::query_scalar(
        "INSERT INTO platform.\"user\" (id, issuer, sub, type, email, active)
         VALUES (uuidv7(), 'https://fixture.example', 'inactive', 'user', 'a@example.test', false)
         RETURNING id",
    )
    .fetch_one(&mut *tx)
    .await
    .unwrap();
    tx.commit().await.unwrap();

    let mut observer =
        wamn_test_infrastructure::database::observer(&database.postgres, &database.database)
            .await
            .unwrap();
    let rows = user_lookup(&mut observer).await.unwrap();
    let expected_users: Vec<(uuid::Uuid, String)> =
        sqlx::query_as("SELECT id, type FROM platform.\"user\" ORDER BY email, id")
            .fetch_all(&mut observer)
            .await
            .unwrap();
    let user = rows
        .iter()
        .find(|user| user.id == id)
        .expect("inactive user");
    assert!(!user.active);
    let actual_users: Vec<_> = rows.into_iter().map(|user| (user.id, user.type_)).collect();
    assert_eq!(actual_users, expected_users);
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn permission_grants_and_revokes_store_rows() {
    let postgres = wamn_test_infrastructure::containers::start_postgres()
        .await
        .unwrap();
    let database = common::project(&postgres, "release_permissions").await;
    let mut client = wamn_postgres::connect(database.as_str()).await.unwrap();
    let project_env_key = "t1--dev--project".parse().unwrap();

    change!(client, |tx| create_role(&mut tx, "admin")).unwrap_err();
    change!(client, |tx| create_role(&mut tx, "Clerk")).unwrap_err();
    assert!(change!(client, |tx| create_role(&mut tx, "clerk")).unwrap());
    assert!(!change!(client, |tx| create_role(&mut tx, "clerk")).unwrap());

    change!(client, |tx| {
        wamn_authentication::administration::mutate_grant(
            &mut tx,
            &project_env_key,
            wamn_authentication::administration::GrantAuthority::Provisioning,
            wamn_authentication::administration::GrantChange::Permission {
                role: "admin",
                reference: "shop:line/list",
                grant: true,
            },
        )
    })
    .unwrap_err();

    let (_, logs) = wamn_routes::HostRouteSet::Control
        .attachments()
        .find(|(_, route)| route.route.operation == wamn_routes::HostOperation::LogRead)
        .expect("log.read control route");
    for grant in [true, false] {
        change!(client, |tx| mutate_grant(
            &mut tx,
            &project_env_key,
            GrantAuthority::Provisioning,
            GrantChange::Permission {
                role: "clerk",
                reference: &logs.reference,
                grant,
            },
        ))
        .unwrap();
        assert_eq!(rows(&mut client).await.contains(&logs.reference), grant);
    }

    // A reference the release does not serve is stored.
    let dormant = change!(client, |tx| {
        wamn_authentication::administration::mutate_grant(
            &mut tx,
            &project_env_key,
            wamn_authentication::administration::GrantAuthority::Provisioning,
            wamn_authentication::administration::GrantChange::Permission {
                role: "clerk",
                reference: "shop:order/delete",
                grant: true,
            },
        )
    })
    .unwrap();
    assert_eq!(dormant.rows_added, 1);

    let granted = change!(client, |tx| {
        wamn_authentication::administration::mutate_grant(
            &mut tx,
            &project_env_key,
            wamn_authentication::administration::GrantAuthority::Provisioning,
            wamn_authentication::administration::GrantChange::Permission {
                role: "clerk",
                reference: "shop:report/run",
                grant: true,
            },
        )
    })
    .unwrap();
    assert_eq!(granted.rows_added, 1, "the grant alone is stored");
    let again = change!(client, |tx| {
        wamn_authentication::administration::mutate_grant(
            &mut tx,
            &project_env_key,
            wamn_authentication::administration::GrantAuthority::Provisioning,
            wamn_authentication::administration::GrantChange::Permission {
                role: "clerk",
                reference: "shop:report/run",
                grant: true,
            },
        )
    })
    .unwrap();
    assert_eq!(again.rows_added, 0, "a second grant writes nothing");
    change!(client, |tx| {
        wamn_authentication::administration::mutate_grant(
            &mut tx,
            &project_env_key,
            wamn_authentication::administration::GrantAuthority::Provisioning,
            wamn_authentication::administration::GrantChange::Permission {
                role: "clerk",
                reference: "shop:line/list",
                grant: true,
            },
        )
    })
    .unwrap();
    assert_eq!(
        rows(&mut client).await,
        set(&["shop:order/delete", "shop:report/run", "shop:line/list"]),
        "each grant is one row"
    );

    change!(client, |tx| {
        wamn_authentication::administration::mutate_grant(
            &mut tx,
            &project_env_key,
            wamn_authentication::administration::GrantAuthority::Provisioning,
            wamn_authentication::administration::GrantChange::Permission {
                role: "clerk",
                reference: "shop:line/list",
                grant: false,
            },
        )
    })
    .unwrap();
    let remaining = rows(&mut client).await;
    assert_eq!(remaining, set(&["shop:order/delete", "shop:report/run"]));
    change!(client, |tx| {
        wamn_authentication::administration::mutate_grant(
            &mut tx,
            &project_env_key,
            wamn_authentication::administration::GrantAuthority::Provisioning,
            wamn_authentication::administration::GrantChange::Permission {
                role: "clerk",
                reference: "shop:line/list",
                grant: false,
            },
        )
    })
    .unwrap_err();

    assert!(matches!(
        change!(client, |tx| deactivate_role(&mut tx, "admin")),
        Err(AdministrationError::Refused(
            AdministrationRefusal::AdminStatusFixed
        ))
    ));
    assert!(change!(client, |tx| deactivate_role(&mut tx, "clerk")).unwrap());
    assert_eq!(
        rows(&mut client).await,
        remaining,
        "deactivation keeps the stored permissions"
    );
    assert!(!change!(client, |tx| deactivate_role(&mut tx, "clerk")).unwrap());
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn project_grant_changes_apply_when_cached_grants_expire() {
    let postgres = wamn_test_infrastructure::containers::start_postgres()
        .await
        .unwrap();
    let database = common::project(&postgres, "role_activity").await;
    let mut client = wamn_postgres::connect(database.as_str()).await.unwrap();
    let platform_url = postgres
        .database_url("role_activity", wamn_role::PLATFORM_LOGIN, PASSWORD)
        .unwrap();
    let credentials =
        ClassCredentials::default().with_class(AuthorityClass::Platform, platform_url);
    let mut app = wamn_app::app_config::AppConfig {
        org: "t1".parse().unwrap(),
        project: wamn_registry::DEFAULT_PROJECT.to_owned(),
        env: "dev".parse().unwrap(),
        app: "shop".parse().unwrap(),
        grant_cache_seconds: 0,
        screen_topics: std::collections::BTreeMap::new(),
        connections: Vec::new(),
        components: Vec::new(),
    };
    let mut provider = StaticCredentialProvider::default();
    provider.insert(
        app.project.clone(),
        ProjectConfig {
            credentials,
            guest_pool_max_size: 1,
            platform_pool_max_size: 2,
            wait_timeout_ms: 2_000,
            statement_timeout_ms: 5_000,
        },
    );
    let authorization =
        Authorization::new(Arc::new(WamnPostgres::with_provider(Arc::new(provider))));
    let key = wamn_registry::project_env_key(&app.org, &app.project, &app.env);
    let user = change!(client, |tx| sqlx::query_scalar::<_, uuid::Uuid>(
        r#"INSERT INTO platform."user" (id, issuer, sub, type, email)
           VALUES (uuidv7(), 'https://role-test.invalid', 'clerk', 'user', 'clerk@example.invalid')
           RETURNING id"#,
    )
    .fetch_one(&mut *tx))
    .unwrap()
    .into();
    let role = "clerk";
    let reference = "shop:line/list";
    change!(client, |tx| create_role(&mut tx, role)).unwrap();
    change!(client, |tx| mutate_grant(
        &mut tx,
        &key,
        GrantAuthority::Provisioning,
        GrantChange::UserRole {
            user_id: &user,
            role,
            grant: true
        },
    ))
    .unwrap();

    let reads = Arc::new(AtomicUsize::new(0));
    let subscriber = tracing_subscriber::registry().with(GrantReads(Arc::clone(&reads)));
    let _subscriber = tracing::subscriber::set_default(subscriber);
    let read_count = || reads.load(Ordering::Relaxed);
    let set_permission = async |client: &mut Client, grant| {
        change!(client, |tx| mutate_grant(
            &mut tx,
            &key,
            GrantAuthority::Provisioning,
            GrantChange::Permission {
                role,
                reference,
                grant
            },
        ))
        .unwrap();
    };
    for lifetime in [0, 1] {
        app.grant_cache_seconds = lifetime;
        authorization.configure_app(&app).unwrap();
        let read_grants = || authorization.user_operation_permissions(&app.project, &key, &user);
        let wait_for_expiry = async || {
            if lifetime != 0 {
                // Moka uses real monotonic time, independent of Tokio's paused clock.
                tokio::time::sleep(Duration::from_secs(lifetime.into())).await;
            }
        };

        set_permission(&mut client, true).await;
        let reads_before_call = read_count();
        let before = read_grants().await.unwrap();
        assert_eq!(read_count(), reads_before_call + 1);
        assert!(before.references.contains(reference));
        assert!(
            before.active_role().as_deref() == Some(role),
            "the expected role is active"
        );
        assert!(
            read_grants().await.unwrap() == before,
            "repeated reads return the same grants"
        );
        assert_eq!(
            read_count(),
            reads_before_call + 1 + usize::from(lifetime == 0)
        );

        set_permission(&mut client, false).await;
        wait_for_expiry().await;
        let reads_before_call = read_count();
        assert!(!read_grants().await.unwrap().references.contains(reference));
        assert_eq!(read_count(), reads_before_call + 1);

        set_permission(&mut client, true).await;
        change!(client, |tx| deactivate_role(&mut tx, role)).unwrap();
        wait_for_expiry().await;
        let inactive = read_grants().await.unwrap();
        assert!(inactive.user, "the principal remains an active user");
        assert!(inactive.roles.is_empty());
        assert!(inactive.references.is_empty());

        assert!(change!(client, |tx| activate_role(&mut tx, role)).unwrap());
        wait_for_expiry().await;
        assert!(
            read_grants().await.unwrap() == before,
            "reactivation restores the grants"
        );

        for active in [false, true] {
            change!(client, |tx| sqlx::query(
                r#"UPDATE platform."user" SET active = $1 WHERE id = $2"#
            )
            .bind(active)
            .bind(uuid::Uuid::from(user))
            .execute(&mut *tx))
            .unwrap();
            if !active {
                wait_for_expiry().await;
                let disabled = read_grants().await.unwrap();
                assert!(!disabled.user);
                assert!(disabled.references.is_empty());
            }
        }
    }
}
