use std::cell::Cell;

use wamn_authentication::administration::AppTarget;
use wamn_identity::identity::{create_or_reuse_user, org};
use wamn_identity_protocol::PrincipalId;
use wamn_identity_protocol::records::MemberGrants;
use wamn_platform_install::provision_org::create_org_control_login;
use wamn_registry::Triple;
use wamn_registry::name::SYSTEM_DATABASE;
use wamn_test_infrastructure::containers::{Postgres, start_postgres};
use wamn_test_infrastructure::database::{PASSWORD, observer};
use wamn_test_infrastructure::identity as common;

const ISSUER: &str = "https://identity.example.invalid";
const EDITOR: &str = "editor";

async fn project_with_editor(
    postgres: &Postgres,
) -> anyhow::Result<(
    sqlx::PgConnection,
    sqlx::PgPool,
    PrincipalId,
    PrincipalId,
    Triple,
)> {
    let system = common::system(postgres).await;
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
    org::grant_project_admin(&mut tx, &member, &org, &project, &prod).await?;
    tx.commit().await?;

    let database = common::project(postgres, "fixture_prod").await;
    let mut target = wamn_postgres::connect(database.as_str()).await?;
    wamn_env::env_fill::fill(
        &mut authority,
        &mut target,
        ISSUER,
        AppTarget {
            org: &org,
            project: &project,
            env: &prod,
        },
    )
    .await?;
    grant_editor(&mut target, actor, member).await?;

    Ok((
        authority,
        control,
        actor,
        member,
        Triple::new(org, prod, project),
    ))
}

async fn grant_editor(
    target: &mut sqlx::PgConnection,
    actor: PrincipalId,
    member: PrincipalId,
) -> anyhow::Result<()> {
    let mut tx = common::transaction(target, &actor, "admin:authored-role").await?;
    wamn_authentication::administration::create_role(&mut tx, EDITOR).await?;
    sqlx::query("INSERT INTO platform.user_role (user_id, role_name) VALUES ($1, $2)")
        .bind(uuid::Uuid::from(member))
        .bind(EDITOR)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(())
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn maintenance_copies_current_authority_past_an_unreachable_database() -> anyhow::Result<()> {
    let postgres = start_postgres().await?;
    let (mut authority, control, actor, member, target) = project_with_editor(&postgres).await?;
    let Triple {
        org,
        project,
        env: prod,
    } = target;
    let mut target = observer(&postgres, "fixture_prod").await?;
    let issuer = ISSUER;
    let mut tx = common::transaction(&mut authority, &actor, "admin:missed-revoke").await?;
    org::revoke_project_admin(&mut tx, &member, &org, &project, &prod).await?;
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
    assert!(roles.is_empty());
    Ok(())
}

async fn fill_project(
    postgres: &Postgres,
    authority: &mut sqlx::PgConnection,
    target: &Triple,
) -> anyhow::Result<()> {
    let login = postgres.database_url("fixture_prod", wamn_role::PLATFORM_LOGIN, PASSWORD)?;
    let mut project = wamn_postgres::connect(login.as_str()).await?;
    wamn_env::env_fill::fill(
        authority,
        &mut project,
        ISSUER,
        AppTarget {
            org: &target.org,
            project: &target.project,
            env: &target.env,
        },
    )
    .await
}

async fn copy_authority(
    postgres: &Postgres,
    control: &sqlx::PgPool,
    target: &Triple,
    database: &str,
) -> anyhow::Result<()> {
    copy_authority_from_servers(postgres, postgres, control, target, database).await
}

async fn copy_authority_from_servers(
    postgres: &Postgres,
    dev_postgres: &Postgres,
    control: &sqlx::PgPool,
    target: &Triple,
    database: &str,
) -> anyhow::Result<()> {
    let login = postgres.database_url(database, wamn_role::PLATFORM_LOGIN, PASSWORD)?;
    let dev = dev_postgres.database_url("fixture_dev", wamn_role::PLATFORM_LOGIN, PASSWORD)?;
    super::identities(
        control,
        &target.org,
        ISSUER,
        &mut super::HistoryPositions::default(),
        |triple, instance| {
            let url = if &triple == target { &login } else { &dev };
            let connection = url.as_str().parse().map_err(anyhow::Error::from);
            std::future::ready((triple, instance, connection))
        },
    )
    .await
}

async fn has_editor(postgres: &Postgres, member: PrincipalId, admin: bool) -> anyhow::Result<bool> {
    let mut observer = observer(postgres, "fixture_prod").await?;
    let (is_admin, editor): (bool, bool) = sqlx::query_as(
        "SELECT EXISTS (SELECT FROM platform.user_role WHERE user_id = u.id AND role_name = $2),
                EXISTS (SELECT FROM platform.user_role WHERE user_id = u.id AND role_name = $3)
         FROM platform.\"user\" u WHERE u.id = $1 AND u.active",
    )
    .bind(uuid::Uuid::from(member))
    .bind(wamn_identity_protocol::ADMIN_ROLE)
    .bind(EDITOR)
    .fetch_one(&mut observer)
    .await?;
    assert_eq!(is_admin, admin);
    Ok(editor)
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn copied_revoke_removes_editor() -> anyhow::Result<()> {
    let postgres = start_postgres().await?;
    let (mut authority, control, actor, member, target) = project_with_editor(&postgres).await?;
    let mut tx = common::transaction(&mut authority, &actor, "admin:revoke").await?;
    org::revoke_project_admin(&mut tx, &member, &target.org, &target.project, &target.env).await?;
    tx.commit().await?;
    fill_project(&postgres, &mut authority, &target).await?;
    let mut tx = common::transaction(&mut authority, &actor, "admin:grant").await?;
    org::grant_member(&mut tx, &member, &target.org, &target.project, &target.env).await?;
    tx.commit().await?;
    copy_authority(&postgres, &control, &target, "fixture_prod").await?;
    assert!(!has_editor(&postgres, member, false).await?);
    Ok(())
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn missed_revoke_removes_editor() -> anyhow::Result<()> {
    let postgres = start_postgres().await?;
    let (mut authority, control, actor, member, target) = project_with_editor(&postgres).await?;
    let mut tx = common::transaction(&mut authority, &actor, "admin:revoke").await?;
    org::revoke_project_admin(&mut tx, &member, &target.org, &target.project, &target.env).await?;
    tx.commit().await?;
    copy_authority(&postgres, &control, &target, "missing_prod").await?;
    let mut tx = common::transaction(&mut authority, &actor, "admin:grant").await?;
    org::grant_member(&mut tx, &member, &target.org, &target.project, &target.env).await?;
    tx.commit().await?;
    copy_authority(&postgres, &control, &target, "fixture_prod").await?;
    assert!(!has_editor(&postgres, member, false).await?);
    Ok(())
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn continuous_access_keeps_editor() -> anyhow::Result<()> {
    let postgres = start_postgres().await?;
    let (mut authority, control, actor, member, target) = project_with_editor(&postgres).await?;
    let mut tx = common::transaction(&mut authority, &actor, "admin:grant").await?;
    org::grant_member(&mut tx, &member, &target.org, &target.project, &target.env).await?;
    tx.commit().await?;
    let mut tx = common::transaction(&mut authority, &actor, "admin:revoke").await?;
    org::revoke_project_admin(&mut tx, &member, &target.org, &target.project, &target.env).await?;
    tx.commit().await?;
    copy_authority(&postgres, &control, &target, "missing_prod").await?;
    copy_authority(&postgres, &control, &target, "fixture_prod").await?;
    assert!(has_editor(&postgres, member, false).await?);
    Ok(())
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn other_project_revoke_keeps_editor() -> anyhow::Result<()> {
    let postgres = start_postgres().await?;
    let (mut authority, _, actor, member, target) = project_with_editor(&postgres).await?;
    let other = "other".parse()?;
    let mut tx = common::transaction(&mut authority, &actor, "admin:other-project").await?;
    sqlx::raw_sql(
        "INSERT INTO registry.project (org,id) VALUES ('fill','other');
         INSERT INTO registry.project_env (org,project,env,instance_suffix)
         VALUES ('fill','other','prod','aaaaaaa3');",
    )
    .execute(&mut *tx)
    .await?;
    org::grant_member(&mut tx, &member, &target.org, &other, &target.env).await?;
    tx.commit().await?;
    let mut tx = common::transaction(&mut authority, &actor, "admin:other-revoke").await?;
    org::revoke_member(&mut tx, &member, &target.org, &other, &target.env).await?;
    tx.commit().await?;
    fill_project(&postgres, &mut authority, &target).await?;
    assert!(has_editor(&postgres, member, true).await?);
    Ok(())
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn missed_deactivation_removes_editor() -> anyhow::Result<()> {
    let postgres = start_postgres().await?;
    let (mut authority, control, actor, member, target) = project_with_editor(&postgres).await?;
    let mut tx = common::transaction(&mut authority, &actor, "admin:deactivate").await?;
    org::deactivate_org_membership(&mut tx, &member, &target.org).await?;
    org::reconcile_login(&mut tx, &member, &target.org).await?;
    tx.commit().await?;
    let mut system = observer(&postgres, SYSTEM_DATABASE).await?;
    let active = || {
        sqlx::query_scalar::<_, bool>("SELECT active FROM identity.principal WHERE id = $1")
            .bind(uuid::Uuid::from(member))
    };
    assert!(!active().fetch_one(&mut system).await?);
    copy_authority(&postgres, &control, &target, "missing_prod").await?;
    let mut tx = common::transaction(&mut authority, &actor, "admin:reactivate").await?;
    org::reactivate_org_membership(&mut tx, &member, &target.org).await?;
    org::reconcile_login(&mut tx, &member, &target.org).await?;
    org::grant_member(&mut tx, &member, &target.org, &target.project, &target.env).await?;
    tx.commit().await?;
    assert!(active().fetch_one(&mut system).await?);
    copy_authority(&postgres, &control, &target, "fixture_prod").await?;
    assert!(!has_editor(&postgres, member, false).await?);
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

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn prod_revoke_preserves_dev_roles_after_reconciliation() -> anyhow::Result<()> {
    let postgres = start_postgres().await?;
    let (mut authority, control, actor, member, prod) = project_with_editor(&postgres).await?;
    let dev = "dev".parse()?;
    let mut tx = common::transaction(&mut authority, &actor, "admin:grant").await?;
    org::grant_project_admin(&mut tx, &member, &prod.org, &prod.project, &dev).await?;
    tx.commit().await?;
    let dev_postgres = start_postgres().await?;
    let database = common::project(&dev_postgres, "fixture_dev").await;
    let mut target = wamn_postgres::connect(database.as_str()).await?;
    wamn_env::env_fill::fill(
        &mut authority,
        &mut target,
        ISSUER,
        AppTarget {
            org: &prod.org,
            project: &prod.project,
            env: &dev,
        },
    )
    .await?;
    grant_editor(&mut target, actor, member).await?;
    let mut system = observer(&postgres, SYSTEM_DATABASE).await?;
    let mut dev_reader = observer(&dev_postgres, "fixture_dev").await?;
    let mut prod_reader = observer(&postgres, "fixture_prod").await?;
    let check = async |reader: &mut sqlx::PgConnection, active: bool| -> anyhow::Result<()> {
        let state: (bool,Vec<String>) = sqlx::query_as(
            r#"SELECT u.active, ARRAY(SELECT role_name FROM platform.user_role WHERE user_id=u.id ORDER BY role_name)
            FROM platform."user" u WHERE u.id=$1"#
        ).bind(uuid::Uuid::from(member)).fetch_one(reader).await?;
        let roles = if active {
            vec![
                wamn_identity_protocol::ADMIN_ROLE.to_owned(),
                EDITOR.to_owned(),
            ]
        } else {
            vec![]
        };
        assert_eq!(state, (active, roles));
        Ok(())
    };
    check(&mut dev_reader, true).await?;
    check(&mut prod_reader, true).await?;
    let version: i64 = sqlx::query_scalar(
        "SELECT version FROM identity.project_authority_version WHERE principal_id=$1 AND org='fill'"
    ).bind(uuid::Uuid::from(member)).fetch_one(&mut system).await?;
    let mut tx = common::transaction(&mut authority, &actor, "admin:revoke").await?;
    org::revoke_project_admin(&mut tx, &member, &prod.org, &prod.project, &prod.env).await?;
    tx.commit().await?;
    fill_project(&postgres, &mut authority, &prod).await?;
    for pass in 0..=2 {
        if pass > 0 {
            copy_authority_from_servers(&postgres, &dev_postgres, &control, &prod, "fixture_prod")
                .await?;
        }
        check(&mut dev_reader, true).await?;
        check(&mut prod_reader, false).await?;
        let losses: Vec<String> = sqlx::query_scalar(
            "SELECT env FROM identity.project_access_loss WHERE principal_id=$1 AND version > $2",
        )
        .bind(uuid::Uuid::from(member))
        .bind(version)
        .fetch_all(&mut system)
        .await?;
        assert_eq!(losses, ["prod"]);
    }
    Ok(())
}
