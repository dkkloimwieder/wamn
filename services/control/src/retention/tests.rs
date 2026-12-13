use std::cell::Cell;

use wamn_authentication::administration::AppTarget;
use wamn_identity::identity::{create_or_reuse_user, org};
use wamn_identity_protocol::records::MemberGrants;
use wamn_platform_install::provision_org::create_org_control_login;
use wamn_registry::name::SYSTEM_DATABASE;
use wamn_test_infrastructure::database::PASSWORD;
use wamn_test_infrastructure::identity as common;

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn maintenance_copies_current_authority_past_an_unreachable_database() -> anyhow::Result<()> {
    let postgres = wamn_test_infrastructure::containers::start_postgres().await?;
    let system = common::system(&postgres).await;
    let mut authority = wamn_postgres::connect(system.as_str()).await?;
    let org = "fill".parse()?;
    let project = "fixture".parse()?;
    let prod = "prod".parse()?;
    let control = create_org_control_login(&mut authority, &org).await?;
    let control =
        postgres.database_url(SYSTEM_DATABASE, control.login.as_str(), &control.password)?;
    let control = wamn_postgres::pool(control.as_str(), 1).await?;
    let actor = wamn_test_infrastructure::identity::platform_principal_id(
        &mut authority,
        &wamn_identity_protocol::PlatformComponent::Provisioning.principal_name(),
    )
    .await?;
    let mut tx = common::transaction(&mut authority, &actor, "admin:project-authority").await?;
    sqlx::raw_sql(
        "INSERT INTO registry.project (org,id) VALUES ('fill','fixture');
         SELECT registry.provision_env('fill','dev');
         SELECT registry.provision_env('fill','prod');
         INSERT INTO registry.project_env (org,project,env,instance_suffix)
         VALUES ('fill','fixture','dev','aaaaaaa1'),
                ('fill','fixture','prod','aaaaaaa2');",
    )
    .execute(&mut *tx)
    .await?;
    let member = create_or_reuse_user(&mut tx, "member@example.invalid", "Member")
        .await?
        .principal_id;
    org::invite_member(&mut tx, &member, &org, &MemberGrants::default()).await?;
    org::grant_project_admin(&mut tx, &member, &org, &project).await?;
    tx.commit().await?;

    let database = common::project(&postgres, "fixture_prod").await;
    let mut target = wamn_postgres::connect(database.as_str()).await?;
    let issuer = "https://identity.example.invalid";
    wamn_env::env_fill::fill(
        &mut authority,
        &mut target,
        issuer,
        AppTarget {
            org: &org,
            project: &project,
            env: &prod,
        },
    )
    .await?;
    let mut tx = common::transaction(&mut target, &actor, "admin:authored-role").await?;
    let authored_role = "editor";
    wamn_authentication::administration::create_role(&mut tx, authored_role).await?;
    sqlx::query("INSERT INTO platform.user_role (user_id, role_name) VALUES ($1, $2)")
        .bind(uuid::Uuid::from(member))
        .bind(authored_role)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;

    let mut tx = common::transaction(&mut authority, &actor, "admin:missed-revoke").await?;
    org::revoke_project_admin(&mut tx, &member, &org, &project).await?;
    tx.commit().await?;
    let mut tx = common::transaction(&mut authority, &actor, "admin:latest-grant").await?;
    org::grant_member(&mut tx, &member, &org, &project, &prod).await?;
    tx.commit().await?;

    // The pass sees dev first. This database does not exist on the live server.
    let dev_login = postgres.database_url("fixture_dev", wamn_role::PLATFORM_LOGIN, PASSWORD)?;
    let prod_login = postgres.database_url("fixture_prod", wamn_role::PLATFORM_LOGIN, PASSWORD)?;
    let attempted_dev = Cell::new(false);
    super::identities(
        &control,
        &org,
        issuer,
        &mut super::HistoryPositions::default(),
        |triple, instance| {
            let url = match triple.env.as_str() {
                "dev" => {
                    attempted_dev.set(true);
                    &dev_login
                }
                "prod" => &prod_login,
                _ => panic!("unexpected fixture environment"),
            };
            let login = url.as_str().parse().map_err(anyhow::Error::from);
            std::future::ready((triple, instance, login))
        },
    )
    .await?;
    assert!(attempted_dev.get());

    let roles = sqlx::query_scalar::<_, String>(
        "SELECT r.role_name FROM platform.user_role r JOIN platform.\"user\" u ON u.id = r.user_id
         WHERE u.id = $1 AND u.active ORDER BY r.role_name",
    )
    .bind(uuid::Uuid::from(member))
    .fetch_all(&mut target)
    .await?;
    assert_eq!(roles, [authored_role]);
    Ok(())
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn retention_deletes_only_values_with_a_successor_at_least_five_minutes_old()
-> anyhow::Result<()> {
    use uuid::Uuid;
    use wamn_connection::connection_credentials::read_encrypted_credential;
    use wamn_postgres::provisioning_transaction::provisioning_transaction;
    use wamn_test_infrastructure::database;

    let database = database::project().await?;
    let mut admin = database.admin().await?;
    let mut tx = provisioning_transaction(&mut admin).await?;
    let connection: Uuid = sqlx::query_scalar(
        "INSERT INTO platform.connection
             (name,integration_type,auth_type,target_id,active_generation,service_principal_id)
         VALUES ('retention','http','api_key',uuidv7(),4,uuidv7()) RETURNING id",
    )
    .fetch_one(&mut *tx)
    .await?;
    sqlx::raw_sql(
        "ALTER TABLE platform.connection_generation DISABLE TRIGGER wamn_record_history_stamp",
    )
    .execute(&mut *tx)
    .await?;
    let [expired, recent, active] = [Uuid::now_v7(), Uuid::now_v7(), Uuid::now_v7()];
    sqlx::query(
        "WITH credentials AS (
             INSERT INTO platform.credential(id,connection_id)
             SELECT unnest(ARRAY[$2,$3,$4]::uuid[]),$1 RETURNING id
         )
         INSERT INTO platform.credential_value(credential_id,ciphertext,nonce,wrapped_key,key_id)
         SELECT id,'','','','fixture' FROM credentials",
    )
    .bind(connection)
    .bind(expired)
    .bind(recent)
    .bind(active)
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "INSERT INTO platform.connection_generation
             (connection_id,generation,credential_id,created_at,created_by)
         SELECT $1,generation,credential,now() - age,wamn_authority.current_principal_id()
         FROM (VALUES (1,$2::uuid,interval '20 minutes'),(2,$2,interval '15 minutes'),
                      (3,$3,interval '6 minutes'),(4,$4,interval '4 minutes')) generations(generation,credential,age)",
    )
    .bind(connection)
    .bind(expired)
    .bind(recent)
    .bind(active)
    .execute(&mut *tx)
    .await?;
    sqlx::raw_sql(
        "ALTER TABLE platform.connection_generation ENABLE TRIGGER wamn_record_history_stamp",
    )
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;

    let login = database.login_url(wamn_role::PLATFORM_LOGIN)?;
    let mut platform = wamn_postgres::connect(login.as_str()).await?;
    super::prune_credentials(&mut platform).await?;

    assert!(
        read_encrypted_credential(&mut platform, expired)
            .await?
            .is_none()
    );
    assert!(
        read_encrypted_credential(&mut platform, recent)
            .await?
            .is_some()
    );
    assert!(
        read_encrypted_credential(&mut platform, active)
            .await?
            .is_some()
    );
    let retained: bool =
        sqlx::query_scalar("SELECT EXISTS(SELECT FROM platform.credential WHERE id=$1)")
            .bind(expired)
            .fetch_one(&mut platform)
            .await?;
    assert!(retained);
    Ok(())
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn maintenance_repairs_status_and_rejects_late_copies() -> anyhow::Result<()> {
    use crate::control_sql::{set_project_status, status_mirrors};
    use wamn_postgres::provisioning_transaction::provisioning_transaction;

    let postgres = wamn_test_infrastructure::containers::start_postgres().await?;
    let system = common::system(&postgres).await;
    let mut admin = wamn_postgres::connect(system.as_str()).await?;
    let org = "fill".parse()?;
    let project = "fixture".parse()?;
    let env = "dev".parse()?;
    let login = create_org_control_login(&mut admin, &org).await?;
    let url = postgres.database_url(SYSTEM_DATABASE, login.login.as_str(), &login.password)?;
    let control = wamn_postgres::pool(url.as_str(), 1).await?;
    let mut tx = provisioning_transaction(&mut admin).await?;
    sqlx::raw_sql(
        "INSERT INTO registry.project (org,id) VALUES ('fill','fixture');
         SELECT registry.provision_env('fill','dev');
         INSERT INTO registry.project_env (org,project,env,instance_suffix)
         VALUES ('fill','fixture','dev','aaaaaaa1');",
    )
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    let database = common::project(&postgres, "fixture_dev").await;
    let mut target = wamn_test_infrastructure::database::observer(&postgres, "fixture_dev").await?;
    let login = postgres.database_url("fixture_dev", wamn_role::PLATFORM_LOGIN, PASSWORD)?;
    let repair = async || {
        super::identities(
            &control,
            &org,
            "https://identity.example.invalid",
            &mut super::HistoryPositions::default(),
            |triple, instance| {
                std::future::ready((
                    triple,
                    instance,
                    login.as_str().parse().map_err(anyhow::Error::from),
                ))
            },
        )
        .await
    };

    let initial = status_mirrors(&control, &org, Some(&project), None)
        .await?
        .remove(0);
    let mut writer = wamn_postgres::connect(url.as_str()).await?;
    let mut deactivate = provisioning_transaction(&mut writer).await?;
    wamn_env::env_org::set_env_status(
        &mut deactivate,
        &org,
        &project,
        std::slice::from_ref(&env),
        false,
    )
    .await?;
    let mut project_writer = wamn_postgres::connect(url.as_str()).await?;
    let mut activate = provisioning_transaction(&mut project_writer).await?;

    // Project activation waits for the environment change on the org row.
    // Queue behind the first read on the single-connection pool. A separate
    // version query would run after deactivation commits and see a newer version.
    let (updated, delayed, committed) = tokio::join!(
        biased;
        set_project_status(&mut activate, &org, &project, true),
        status_mirrors(&control, &org, Some(&project), None),
        async {
            let _reader = control.acquire().await?;
            deactivate.commit().await
        },
    );
    committed?;
    assert!(updated?);
    let delayed = delayed?.remove(0);
    assert!(delayed.active && delayed.version == initial.version);
    let off = status_mirrors(&control, &org, None, Some(&env))
        .await?
        .remove(0);
    assert!(!off.active);
    activate.commit().await?;

    repair().await?;
    let state = "SELECT active, version FROM platform.env";
    let (active, version): (bool, i64) = sqlx::query_as(state).fetch_one(&mut target).await?;
    assert!(!active && version > off.version && off.version > delayed.version);
    let mut writer = wamn_postgres::connect(database.as_str()).await?;
    let mut tx = provisioning_transaction(&mut writer).await?;
    wamn_authentication::administration::write_env_status(&mut tx, delayed.active, delayed.version)
        .await?;
    tx.commit().await?;
    assert!(
        !sqlx::query_scalar::<_, bool>(state)
            .fetch_one(&mut target)
            .await?
    );

    let mut tx = provisioning_transaction(&mut admin).await?;
    wamn_env::env_org::set_env_status(&mut tx, &org, &project, &[env], true).await?;
    tx.commit().await?;
    repair().await?;
    assert!(
        sqlx::query_scalar::<_, bool>(state)
            .fetch_one(&mut target)
            .await?
    );
    Ok(())
}
