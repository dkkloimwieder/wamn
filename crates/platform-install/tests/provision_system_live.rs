//! Provision the system database on a disposable PostgreSQL server.

use std::time::Duration;

use anyhow::Context as _;
use postgres_protocol::escape::{escape_identifier, escape_literal};
use wamn_platform_install::provision_system::{STREAMING_REPLICA, install_system};
use wamn_test_infrastructure::{containers::start_postgres, database};

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn system_setup_runs_twice_and_keeps_seed_history() -> anyhow::Result<()> {
    let postgres = start_postgres().await?;
    let url = database::bootstrap_system(&postgres).await?;
    let mut admin = wamn_postgres::connect(url.as_str()).await?;
    let domain = "example.invalid".parse()?;
    database::execute(
        &mut admin,
        &format!(
            "CREATE ROLE ungranted LOGIN PASSWORD {}",
            escape_literal(database::PASSWORD)
        ),
    )
    .await?;
    let replica = postgres.database_url("postgres", STREAMING_REPLICA, database::PASSWORD)?;
    let ungranted = postgres.database_url("postgres", "ungranted", database::PASSWORD)?;
    for _ in 0..2 {
        install_system(&mut admin, postgres.admin_url(), &domain).await?;
        wamn_postgres::connect(replica.as_str()).await?;
        let refused = wamn_postgres::connect(ungranted.as_str())
            .await
            .err()
            .context("ungranted login connected to postgres")?
            .downcast::<sqlx::Error>()?;
        let code = refused.as_database_error().and_then(|error| error.code());
        assert_eq!(code.as_deref(), Some("42501"));
    }
    let mut client = database::observer(&postgres, wamn_registry::name::SYSTEM_DATABASE).await?;
    let wrong_history: Vec<String> = sqlx::query_scalar(
        "SELECT format('%I.%I', schemaname, tablename) FROM pg_tables
         WHERE schemaname IN ('registry', 'identity')
           AND tablename::text !~ '_history$'
           AND ((schemaname = 'registry'
                OR schemaname = 'identity' AND NOT starts_with(tablename::text, 'authentication_event')
                   AND tablename NOT IN (
                    'session_key', 'nats_key', 'nats_user', 'password_login', 'password_token',
                    'password_attempt', 'renewal_credential', 'session_signing_state',
                    'project_authority_version', 'project_access_loss'
                )) <> EXISTS (
               SELECT FROM pg_trigger
               WHERE tgrelid = to_regclass(format('%I.%I', schemaname, tablename))
                 AND tgfoid = 'wamn_history.log_row_change()'::regprocedure
           )
           OR (schemaname = 'identity' AND starts_with(tablename::text, 'authentication_event')
               AND (to_regclass(format('%I.%I', schemaname, tablename || '_history')) IS NOT NULL
                    OR EXISTS (SELECT FROM pg_trigger
                        WHERE tgrelid = to_regclass(format('%I.%I', schemaname, tablename))
                          AND tgfoid = 'wamn_history.stamp_row()'::regprocedure))))",
    )
    .fetch_all(&mut client)
    .await?;
    assert!(wrong_history.is_empty(), "{wrong_history:?}");
    let principal = wamn_test_infrastructure::identity::platform_principal_id(
        &mut admin,
        &wamn_principal::PlatformComponent::Provisioning.principal_name(),
    )
    .await?;
    let recorded_seed: bool = sqlx::query_scalar(
        "SELECT EXISTS (
            SELECT FROM registry.target t
            JOIN registry.target_history h ON h.row_key = jsonb_build_object('id', t.id)
            WHERE t.name = 'cloud' AND h.type = 'insert'
              AND h.changed_by = $1 AND h.operation = 'wamn:provisioning'
         )",
    )
    .bind(sqlx::types::Uuid::from(principal))
    .fetch_one(&mut client)
    .await?;
    assert!(recorded_seed);
    Ok(())
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn system_setup_waits_for_the_replication_login() -> anyhow::Result<()> {
    let postgres = start_postgres().await?;
    let url = database::bootstrap_system(&postgres).await?;
    let mut admin = wamn_postgres::connect(url.as_str()).await?;
    let mut operator = wamn_postgres::connect(postgres.admin_url()).await?;
    database::execute(
        &mut operator,
        &format!("DROP ROLE {}", escape_identifier(STREAMING_REPLICA)),
    )
    .await?;
    let domain = "example.invalid".parse()?;
    let create_login = async {
        while !sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS (
                     SELECT FROM pg_stat_activity
                     WHERE datname = 'postgres' AND pid <> pg_backend_pid()
                       AND state = 'idle' AND xact_start IS NULL
                       AND query LIKE '%pg_roles%' AND query LIKE '%rolcanlogin%'
                 ) AND NOT EXISTS (SELECT FROM pg_roles WHERE rolname = 'wamn_pooler_auth')",
        )
        .fetch_one(&mut operator)
        .await?
        {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        database::ensure_streaming_replica(&mut operator).await
    };
    tokio::time::timeout(Duration::from_secs(120), async {
        tokio::try_join!(
            install_system(&mut admin, postgres.admin_url(), &domain),
            create_login
        )
    })
    .await
    .context("system setup timed out with a delayed replication login")??;
    let replica = postgres.database_url("postgres", STREAMING_REPLICA, database::PASSWORD)?;
    wamn_postgres::connect(replica.as_str()).await?;
    Ok(())
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn worker_login_repair_keeps_the_environment_mapping_and_replaces_the_password()
-> anyhow::Result<()> {
    use wamn_platform_install::provision_org::create_env_worker_login;
    use wamn_postgres::provisioning_transaction::provisioning_transaction;
    use wamn_test_infrastructure::database;

    let system = database::system().await?;
    let mut admin = system.admin().await?;
    let org = "acme".parse()?;
    let env = "dev".parse()?;
    let first = create_env_worker_login(&mut admin, &org, &env, false, None).await?;
    let mut transaction = provisioning_transaction(&mut admin).await?;
    let desired_pods = 198;
    let defaults: (i64, i64, i64, i64, i64, i64) = sqlx::query_as(
        "UPDATE registry.env_quota SET pods = $3 WHERE org=$1 AND env=$2
         RETURNING cpu_millicores, memory_request_bytes, memory_limit_bytes,
                   default_cpu_millicores, default_memory_request_bytes, default_memory_limit_bytes",
    )
    .bind(org.as_str())
    .bind(env.as_str())
    .bind(desired_pods)
    .fetch_one(&mut *transaction)
    .await?;
    assert_eq!(
        defaults,
        (8_000, 16 << 30, 32 << 30, 100, 256 << 20, 2 << 30)
    );
    sqlx::query("UPDATE registry.env SET disposable = true WHERE org = 'acme' AND env = 'dev'")
        .execute(&mut *transaction)
        .await?;
    transaction.commit().await?;
    let custom_cpu = 25;
    let retried = create_env_worker_login(&mut admin, &org, &env, false, Some(custom_cpu)).await?;
    let quota: (i32, i64) = sqlx::query_as(
        "SELECT pods, default_cpu_millicores FROM registry.env_quota WHERE org=$1 AND env=$2",
    )
    .bind(org.as_str())
    .bind(env.as_str())
    .fetch_one(&mut admin)
    .await?;
    assert_eq!(
        quota,
        (desired_pods, defaults.3),
        "reprovisioning keeps the existing quota"
    );
    let custom_env: wamn_registry::EnvName = "custom".parse()?;
    create_env_worker_login(&mut admin, &org, &custom_env, false, Some(custom_cpu)).await?;
    let stored_cpu: i64 = sqlx::query_scalar(
        "SELECT default_cpu_millicores FROM registry.env_quota WHERE org=$1 AND env=$2",
    )
    .bind(org.as_str())
    .bind(custom_env.as_str())
    .fetch_one(&mut admin)
    .await?;
    assert_eq!(stored_cpu, custom_cpu);
    assert_eq!(first.login, retried.login);
    assert!(
        first.password != retried.password,
        "repair replaces the worker password"
    );
    let url = system.login_url(retried.login.as_str(), &retried.password)?;
    let mut worker = wamn_postgres::connect(url.as_str()).await?;
    let mapping: (String, String, String, bool) = sqlx::query_as(
        "SELECT registry.login_org(), registry.login_env(), namespace, disposable FROM registry.env",
    ).fetch_one(&mut worker).await?;
    assert_eq!(
        mapping,
        (
            org.to_string(),
            env.to_string(),
            "acme--dev".to_owned(),
            true
        )
    );
    let limit: i32 =
        sqlx::query_scalar("SELECT rolconnlimit FROM pg_roles WHERE rolname = session_user")
            .fetch_one(&mut worker)
            .await?;
    assert_eq!(limit, -1, "the Pooler owns the connection budget");
    Ok(())
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn env_provisioning_accepts_one_prod_per_org_and_keeps_the_first_choice() -> anyhow::Result<()>
{
    use wamn_platform_install::provision_org::create_env_worker_login;

    let system = wamn_test_infrastructure::database::system().await?;
    let mut first = system.admin().await?;
    let mut second = system.admin().await?;
    let org = "acme".parse()?;
    let blue = "blue".parse()?;
    let green = "green".parse()?;
    let (blue_result, green_result) = tokio::join!(
        create_env_worker_login(&mut first, &org, &blue, true, None),
        create_env_worker_login(&mut second, &org, &green, true, None),
    );
    let (prod_env, other, conflict) = match (blue_result, green_result) {
        (Ok(_), Err(error)) => (&blue, &green, error),
        (Err(error), Ok(_)) => (&green, &blue, error),
        results => panic!("expected one committed prod choice: {results:?}"),
    };
    let sqlstate = |error: &anyhow::Error| {
        error
            .downcast_ref::<sqlx::Error>()
            .and_then(sqlx::Error::as_database_error)
            .and_then(sqlx::error::DatabaseError::code)
            .map(std::borrow::Cow::into_owned)
    };
    assert_eq!(sqlstate(&conflict).as_deref(), Some("23505"));

    for (env, prod) in [(prod_env, true), (other, false)] {
        create_env_worker_login(&mut first, &org, env, prod, None).await?;
        let refused = create_env_worker_login(&mut first, &org, env, !prod, None)
            .await
            .unwrap_err();
        assert_eq!(sqlstate(&refused).as_deref(), Some("55000"));
        let stored: bool =
            sqlx::query_scalar("SELECT prod FROM registry.env WHERE org=$1 AND env=$2")
                .bind(org.as_str())
                .bind(env.as_str())
                .fetch_one(&mut first)
                .await?;
        assert_eq!(stored, prod);
    }
    Ok(())
}
