//! Identity provisioning fills the rows that application foreign keys reference.

use wamn_authentication::administration::{
    AdministrationRefusal, AppTarget, GrantAuthority, GrantChange, app_users, create_role,
    mutate_grant, read_project_authority, write_env_status,
};
use wamn_env::env_fill::fill;
use wamn_identity::identity::{app::write_project_authority, create_or_reuse_user, org};
use wamn_identity_protocol::records::MemberGrants;
use wamn_principal::{PlatformComponent, PrincipalId};

use wamn_test_infrastructure::identity as common;

/// Seed the organization `fill`, its project `fixture` and the environment `dev`.
async fn seed_org_project_env(connection: &mut sqlx::PgConnection) -> anyhow::Result<()> {
    use sqlx::Connection as _;

    let mut tx = connection.begin().await?;
    wamn_postgres::bind_platform_identity(
        &mut tx,
        PlatformComponent::Provisioning,
        "fixture",
        Some("wamn:provisioning"),
    )
    .await?;
    sqlx::raw_sql(
        "INSERT INTO registry.org(id) VALUES ('fill'); \
         INSERT INTO registry.project(org,id) VALUES ('fill','fixture'); \
         SELECT registry.provision_env('fill','dev'); \
         INSERT INTO registry.project_env (org,project,env,instance_suffix) VALUES ('fill','fixture','dev','aaaaaaa1');",
    )
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(())
}

async fn provisioner(connection: &mut sqlx::PgConnection) -> sqlx::Result<PrincipalId> {
    wamn_test_infrastructure::identity::platform_principal_id(
        connection,
        &PlatformComponent::Provisioning.principal_name(),
    )
    .await
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn status_change_refuses_a_deployment_removed_after_lookup() -> anyhow::Result<()> {
    use wamn_authentication::identity_error::IdentityRefusal;
    use wamn_env::env_org::{set_env_status, status_envs};
    use wamn_postgres::provisioning_transaction::provisioning_transaction;

    let postgres = wamn_test_infrastructure::containers::start_postgres().await?;
    let system = common::system(&postgres).await;
    let mut control = wamn_postgres::connect(system.as_str()).await?;
    let mut teardown = wamn_postgres::connect(system.as_str()).await?;
    seed_org_project_env(&mut control).await?;
    let target = wamn_registry::Triple::new("fill".parse()?, "dev".parse()?, "fixture".parse()?);
    let mut tx = provisioning_transaction(&mut control).await?;
    let envs = status_envs(&mut tx, &target.org, &target.project, &target.env).await?;
    set_env_status(&mut tx, &target.org, &target.project, &envs, false).await?;
    tx.commit().await?;
    let mut tx = provisioning_transaction(&mut control).await?;
    let envs = status_envs(&mut tx, &target.org, &target.project, &target.env).await?;
    let mut removal = provisioning_transaction(&mut teardown).await?;
    wamn_env::registry::deployment::deactivate(&mut removal, &target).await?;
    removal.commit().await?;

    let error = set_env_status(&mut tx, &target.org, &target.project, &envs, false)
        .await
        .unwrap_err();
    assert_eq!(error.refusal(), Some(IdentityRefusal::EnvNotFound));
    set_env_status(&mut tx, &target.org, &target.project, &envs, true).await?;
    assert_eq!(
        wamn_env::registry::deployment::env_active(&mut tx, &target.org, &target.env).await?,
        Some(true)
    );
    Ok(())
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn fill_copies_org_admins_into_inactive_projects() -> anyhow::Result<()> {
    let postgres = wamn_test_infrastructure::containers::start_postgres().await?;
    let system = common::system(&postgres).await;
    let mut authority_connection = wamn_postgres::connect(system.as_str()).await?;
    seed_org_project_env(&mut authority_connection).await?;
    let target = AppTarget {
        org: &"fill".parse()?,
        project: &"fixture".parse()?,
        env: &"dev".parse()?,
    };
    let provisioner = provisioner(&mut authority_connection).await?;
    let mut authority =
        common::transaction(&mut authority_connection, &provisioner, "admin:env-fill").await?;
    let admin = create_or_reuse_user(&mut authority, "admin@example.invalid", "Admin")
        .await?
        .principal_id;
    org::invite_member(
        &mut authority,
        &admin,
        target.org,
        &MemberGrants {
            org_admin: true,
            ..MemberGrants::default()
        },
    )
    .await?;
    sqlx::query("UPDATE registry.project SET active = false WHERE org = $1 AND id = $2")
        .bind(target.org.as_str())
        .bind(target.project.as_str())
        .execute(&mut *authority)
        .await?;
    authority.commit().await?;

    let project = common::project(&postgres, "fixture_inactive").await;
    let mut client = wamn_postgres::connect(project.as_str()).await?;
    let mut mirror = common::transaction(&mut client, &provisioner, "admin:env-fill").await?;
    write_env_status(&mut mirror, false, 1).await?;
    mirror.commit().await?;
    fill(
        &mut authority_connection,
        &mut client,
        "https://identity.example.invalid",
        target,
    )
    .await?;

    let mut write = common::transaction(&mut client, &admin, "admin:env-fill-write").await?;
    create_role(&mut write, "editor").await?;
    write.commit().await?;

    let admin_id = sqlx::types::Uuid::from(admin);
    let state: (bool, sqlx::types::Uuid) = sqlx::query_as(
        r#"SELECT u.active, r.created_by FROM platform."user" u CROSS JOIN platform.role r
           WHERE u.id = $1 AND r.name = 'editor'"#,
    )
    .bind(admin_id)
    .fetch_one(&mut client)
    .await?;
    assert_eq!(state, (true, admin_id));
    Ok(())
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn stale_fill_cannot_restore_revoked_authority() -> anyhow::Result<()> {
    let postgres = wamn_test_infrastructure::containers::start_postgres().await?;
    let system = common::system(&postgres).await;
    let mut system = wamn_postgres::connect(system.as_str()).await?;
    seed_org_project_env(&mut system).await?;
    let triple = wamn_registry::Triple {
        org: "fill".parse()?,
        project: "fixture".parse()?,
        env: "dev".parse()?,
    };
    let target = AppTarget {
        org: &triple.org,
        project: &triple.project,
        env: &triple.env,
    };
    let issuer = "https://identity.example.invalid";
    let actor = provisioner(&mut system).await?;
    let mut tx = common::transaction(&mut system, &actor, "admin:invite").await?;
    let admin = create_or_reuse_user(&mut tx, "admin@example.invalid", "Admin")
        .await?
        .principal_id;
    let grants = MemberGrants {
        org_admin: true,
        ..MemberGrants::default()
    };
    org::invite_member(&mut tx, &admin, target.org, &grants).await?;
    tx.commit().await?;

    let project = common::project(&postgres, "stale_fill").await;
    let mut project = wamn_postgres::connect(project.as_str()).await?;
    let mut observer =
        wamn_test_infrastructure::database::observer(&postgres, "stale_fill").await?;
    fill(&mut system, &mut project, issuer, target).await?;
    let mut tx = common::transaction(&mut system, &actor, "admin:invite").await?;
    let pending = create_or_reuse_user(&mut tx, "pending@example.invalid", "Pending")
        .await?
        .principal_id;
    org::invite_member(&mut tx, &pending, target.org, &grants).await?;
    tx.commit().await?;

    // Finish the fill's system read before it starts the project write.
    let mut tx = common::transaction(&mut system, &actor, "admin:env-fill").await?;
    let mut stale = Vec::new();
    for principal in [admin, pending] {
        org::lock_membership(&mut tx, &principal, target.org).await?;
        stale.push((
            principal,
            read_project_authority(&mut tx, target, &principal).await?,
        ));
    }
    tx.commit().await?;

    let mut tx = common::transaction(&mut system, &actor, "admin:revoke").await?;
    org::revoke_org_admin(&mut tx, &admin, target.org).await?;
    org::revoke_org_admin(&mut tx, &pending, target.org).await?;
    tx.commit().await?;

    // The route projects the pending user's revoke before their first insert.
    let mut tx = common::transaction(&mut system, &actor, "admin:project-revoke").await?;
    org::lock_membership(&mut tx, &pending, target.org).await?;
    let revoked = read_project_authority(&mut tx, target, &pending).await?;
    tx.commit().await?;
    let mut tx = common::transaction(&mut project, &actor, "admin:project-revoke").await?;
    write_project_authority(&mut tx, &pending, issuer, &revoked).await?;
    tx.commit().await?;
    fill(&mut system, &mut project, issuer, target).await?;

    let mut tx = common::transaction(&mut project, &actor, "admin:env-fill").await?;
    for (principal, authority) in stale {
        write_project_authority(&mut tx, &principal, issuer, &authority).await?;
    }
    tx.commit().await?;
    let rows: Vec<(sqlx::types::Uuid, bool, bool)> = sqlx::query_as(
        r#"SELECT id, active, EXISTS(SELECT FROM platform.user_role WHERE user_id = u.id)
           FROM platform."user" u WHERE id IN ($1, $2)"#,
    )
    .bind(sqlx::types::Uuid::from(admin))
    .bind(sqlx::types::Uuid::from(pending))
    .fetch_all(&mut observer)
    .await?;
    assert_eq!(rows, [(sqlx::types::Uuid::from(admin), false, false)]);

    let mut tx = common::transaction(&mut system, &actor, "admin:restore").await?;
    org::grant_org_admin(&mut tx, &admin, target.org).await?;
    tx.commit().await?;
    fill(&mut system, &mut project, issuer, target).await?;
    assert!(
        app_users(&mut observer)
            .await?
            .iter()
            .any(|user| user.id == admin && user.roles.iter().any(|role| role == "admin"))
    );

    let mut tx = common::transaction(&mut system, &actor, "admin:restore").await?;
    org::grant_org_admin(&mut tx, &pending, target.org).await?;
    let stale = read_project_authority(&mut tx, target, &pending).await?;
    tx.commit().await?;

    let mut tx = common::transaction(&mut system, &actor, "admin:deactivate").await?;
    wamn_env::registry::deployment::deactivate(&mut tx, &triple).await?;
    tx.commit().await?;
    fill(&mut system, &mut project, issuer, target).await?;

    let mut tx = common::transaction(&mut project, &actor, "admin:env-fill").await?;
    write_project_authority(&mut tx, &pending, issuer, &stale).await?;
    tx.commit().await?;
    assert!(
        app_users(&mut observer)
            .await?
            .iter()
            .all(|user| user.id != pending)
    );
    Ok(())
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn provisioning_disables_and_reactivates_env_member_rows() -> anyhow::Result<()> {
    let postgres = wamn_test_infrastructure::containers::start_postgres().await?;
    let system = common::system(&postgres).await;
    let mut setup_connection = wamn_postgres::connect(system.as_str()).await?;
    seed_org_project_env(&mut setup_connection).await?;
    let mut authority_connection = wamn_postgres::connect(system.as_str()).await?;
    let provisioner = provisioner(&mut authority_connection).await?;
    let mut authority =
        common::transaction(&mut authority_connection, &provisioner, "admin:env-fill").await?;
    let member = create_or_reuse_user(&mut authority, "member@example.invalid", "Member")
        .await?
        .principal_id;
    org::invite_member(
        &mut authority,
        &member,
        &"fill".parse().unwrap(),
        &MemberGrants::default(),
    )
    .await?;
    wamn_identity::identity::org::grant_member(
        &mut authority,
        &member,
        &"fill".parse().unwrap(),
        &"fixture".parse().unwrap(),
        &"dev".parse().unwrap(),
    )
    .await?;
    authority.commit().await?;

    let project = common::project(&postgres, "fixture_extra").await;
    let target = AppTarget {
        org: &"fill".parse().unwrap(),
        project: &"fixture".parse().unwrap(),
        env: &"dev".parse().unwrap(),
    };
    let mut client = wamn_postgres::connect(project.as_str()).await?;
    fill(
        &mut authority_connection,
        &mut client,
        "https://identity.example.invalid",
        target,
    )
    .await?;
    let member_id = sqlx::types::Uuid::from(member);
    let mut app = common::transaction(&mut client, &provisioner, "admin:app-grants").await?;
    wamn_authentication::administration::create_role(&mut app, "editor").await?;
    sqlx::query("INSERT INTO platform.user_role (user_id, role_name) VALUES ($1, 'editor')")
        .bind(member_id)
        .execute(&mut *app)
        .await?;
    app.commit().await?;
    let mut authority = common::transaction(
        &mut authority_connection,
        &provisioner,
        "admin:revoke-env-member",
    )
    .await?;
    wamn_identity::identity::org::revoke_member(
        &mut authority,
        &member,
        &"fill".parse().unwrap(),
        &"fixture".parse().unwrap(),
        &"dev".parse().unwrap(),
    )
    .await?;
    authority.commit().await?;
    fill(
        &mut authority_connection,
        &mut client,
        "https://identity.example.invalid",
        target,
    )
    .await?;
    let active: bool = sqlx::query_scalar("SELECT active FROM platform.\"user\" WHERE id = $1")
        .bind(member_id)
        .fetch_one(&mut client)
        .await?;
    assert!(!active);
    assert!(
        app_users(&mut client)
            .await?
            .iter()
            .all(|user| user.id != member)
    );
    let has_roles: bool =
        sqlx::query_scalar("SELECT EXISTS(SELECT FROM platform.user_role WHERE user_id = $1)")
            .bind(member_id)
            .fetch_one(&mut client)
            .await?;
    assert!(!has_roles);

    let mut tx =
        common::transaction(&mut client, &provisioner, "admin:grant-disabled-member").await?;
    let error = mutate_grant(
        &mut tx,
        &"fill--dev--fixture".parse()?,
        GrantAuthority::User(&provisioner),
        GrantChange::UserRole {
            user_id: &member,
            role: "editor",
            grant: true,
        },
    )
    .await
    .expect_err("a disabled user cannot receive an authored grant");
    assert!(matches!(
        error.refusal(),
        Some(AdministrationRefusal::UserNotFound { user_id }) if *user_id == member
    ));
    tx.rollback().await?;

    let mut authority = common::transaction(
        &mut authority_connection,
        &provisioner,
        "admin:re-add-member",
    )
    .await?;
    wamn_identity::identity::org::grant_member(
        &mut authority,
        &member,
        target.org,
        target.project,
        target.env,
    )
    .await?;
    authority.commit().await?;
    fill(
        &mut authority_connection,
        &mut client,
        "https://identity.example.invalid",
        target,
    )
    .await?;
    let (active, has_roles): (bool, bool) = sqlx::query_as(
        "SELECT active,
                EXISTS(SELECT FROM platform.user_role WHERE user_id = u.id)
           FROM platform.\"user\" u WHERE id = $1",
    )
    .bind(member_id)
    .fetch_one(&mut client)
    .await?;
    assert_eq!((active, has_roles), (true, false));
    Ok(())
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn recovery_restores_authority_and_allows_a_later_grant() -> anyhow::Result<()> {
    use wamn_identity::identity::app::service;
    use wamn_platform_install::provision_system::recover_system;
    use wamn_postgres::provisioning_transaction::provisioning_transaction;

    let postgres = wamn_test_infrastructure::containers::start_postgres().await?;
    let mut system = wamn_postgres::connect(common::system(&postgres).await.as_str()).await?;
    seed_org_project_env(&mut system).await?;
    let project_url = common::project(&postgres, "restore_access").await;
    let mut project = wamn_postgres::connect(project_url.as_str()).await?;
    let mut observer =
        wamn_test_infrastructure::database::observer(&postgres, "restore_access").await?;
    let issuer = "https://identity.example.invalid";
    let target = AppTarget {
        org: &"fill".parse()?,
        project: &"fixture".parse()?,
        env: &"dev".parse()?,
    };
    let grants = MemberGrants {
        org_admin: true,
        ..MemberGrants::default()
    };
    let mut tx = provisioning_transaction(&mut system).await?;
    let original = create_or_reuse_user(&mut tx, "ann@example.invalid", "Ann")
        .await?
        .principal_id;
    let later = create_or_reuse_user(&mut tx, "bob@example.invalid", "Bob")
        .await?
        .principal_id;
    org::invite_member(&mut tx, &original, target.org, &grants).await?;
    let backup = read_project_authority(&mut tx, target, &original).await?;
    assert_eq!(
        read_project_authority(&mut tx, target, &later)
            .await?
            .version,
        0
    );
    tx.commit().await?;
    fill(&mut system, &mut project, issuer, target).await?;

    // Keep the project snapshots of later changes. Roll back the system to backup time.
    let mut tx = provisioning_transaction(&mut system).await?;
    org::revoke_org_admin(&mut tx, &original, target.org).await?;
    org::invite_member(&mut tx, &later, target.org, &grants).await?;
    let revoked = read_project_authority(&mut tx, target, &original).await?;
    let granted = read_project_authority(&mut tx, target, &later).await?;
    tx.rollback().await?;
    let mut tx = provisioning_transaction(&mut project).await?;
    write_project_authority(&mut tx, &original, issuer, &revoked).await?;
    write_project_authority(&mut tx, &later, issuer, &granted).await?;
    let reports =
        service::write_service(&mut tx, &"example.invalid".parse()?, "reports", "Reports").await?;
    service::issue(
        &mut tx,
        &reports,
        "reports",
        std::time::Duration::from_hours(1),
    )
    .await?;
    tx.commit().await?;

    let state = async |reader: &mut sqlx::PgConnection, id: PrincipalId| {
        sqlx::query_as::<_, (bool, bool, i64)>(
            r#"SELECT u.active, EXISTS(SELECT FROM platform.user_role WHERE user_id=u.id), v.version
               FROM platform."user" u JOIN platform.user_authority_version v ON v.principal_id=u.id
               WHERE u.id=$1"#,
        )
        .bind(sqlx::types::Uuid::from(id))
        .fetch_one(reader)
        .await
    };
    assert_eq!(
        state(&mut observer, original).await?,
        (false, false, revoked.version)
    );
    assert_eq!(
        state(&mut observer, later).await?,
        (true, true, granted.version)
    );
    recover_system(&mut system, "system-r20261229t195000000000").await?;
    fill(&mut system, &mut project, issuer, target).await?;
    // The later user had no grant at backup time, so its version is the recovery base.
    let (active, admin, base) = state(&mut observer, later).await?;
    assert!(!active && !admin);
    assert!(base > granted.version);
    assert_eq!(
        state(&mut observer, original).await?,
        (true, true, base + backup.version)
    );
    let usable: bool = sqlx::query_scalar(
        "SELECT revoked_at IS NULL AND expires_at > now() FROM platform.pat WHERE user_id=$1",
    )
    .bind(sqlx::types::Uuid::from(reports))
    .fetch_one(&mut observer)
    .await?;
    assert!(usable);

    let mut tx = provisioning_transaction(&mut system).await?;
    org::invite_member(&mut tx, &later, target.org, &grants).await?;
    tx.commit().await?;
    fill(&mut system, &mut project, issuer, target).await?;
    assert_eq!(
        state(&mut observer, later).await?,
        (true, true, base + granted.version)
    );
    Ok(())
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn recovery_keeps_history_when_an_email_is_invited_again() -> anyhow::Result<()> {
    use uuid::Uuid;
    use wamn_authentication::identity_error::IdentityErrorType;
    use wamn_platform_install::provision_system::recover_system;
    use wamn_postgres::provisioning_transaction::provisioning_transaction;

    let postgres = wamn_test_infrastructure::containers::start_postgres().await?;
    let mut system = wamn_postgres::connect(common::system(&postgres).await.as_str()).await?;
    seed_org_project_env(&mut system).await?;
    let project_url = common::project(&postgres, "restore_email").await;
    let mut project = wamn_postgres::connect(project_url.as_str()).await?;
    let mut observer =
        wamn_test_infrastructure::database::observer(&postgres, "restore_email").await?;
    let issuer = "https://identity.example.invalid";
    let target = AppTarget {
        org: &"fill".parse()?,
        project: &"fixture".parse()?,
        env: &"dev".parse()?,
    };
    let grants = MemberGrants {
        org_admin: true,
        ..MemberGrants::default()
    };
    let state = async |reader: &mut sqlx::PgConnection, id: Uuid| {
        sqlx::query_as::<
            _,
            (
                String,
                chrono::DateTime<chrono::Utc>,
                Uuid,
                String,
                bool,
                bool,
            ),
        >(
            r#"SELECT u.email, u.created_at, u.created_by, r.name, u.active,
                      EXISTS(SELECT FROM platform.user_role WHERE user_id = u.id)
               FROM platform."user" u JOIN platform.role r ON r.created_by = u.id
               WHERE u.id = $1"#,
        )
        .bind(id)
        .fetch_one(reader)
        .await
    };

    // Give the retained project copies IDs on either side of the new UUIDv7s.
    let mut retained = Vec::new();
    for (old, email, role) in [
        (Uuid::from_u128(1), "ann@example.invalid", "editor"),
        (Uuid::max(), "bob@example.invalid", "reader"),
    ] {
        let mut tx = provisioning_transaction(&mut system).await?;
        let user = create_or_reuse_user(&mut tx, email, "Original")
            .await?
            .principal_id;
        org::invite_member(&mut tx, &user, target.org, &grants).await?;
        let snapshot = read_project_authority(&mut tx, target, &user).await?;
        tx.rollback().await?;

        let principal = PrincipalId::from(old);
        let mut tx = provisioning_transaction(&mut project).await?;
        write_project_authority(&mut tx, &principal, issuer, &snapshot).await?;
        tx.commit().await?;
        let mut tx = common::transaction(&mut project, &principal, "admin:create-role").await?;
        create_role(&mut tx, role).await?;
        tx.commit().await?;
        let (address, created_at, created_by, name, active, has_roles) =
            state(&mut observer, old).await?;
        assert_eq!(address, email);
        assert_eq!(name, role);
        assert!(active && has_roles);
        retained.push((old, address, created_at, created_by, name));
    }

    recover_system(&mut system, "system-r20261229t195000000000").await?;
    let mut invited = Vec::new();
    for (_, email, ..) in &retained {
        let mut tx = provisioning_transaction(&mut system).await?;
        let new = create_or_reuse_user(&mut tx, email, "New")
            .await?
            .principal_id;
        org::invite_member(&mut tx, &new, target.org, &grants).await?;
        let snapshot = read_project_authority(&mut tx, target, &new).await?;
        tx.commit().await?;

        // Control can project just the invitation before the first fill.
        let mut tx = provisioning_transaction(&mut project).await?;
        let error = write_project_authority(&mut tx, &new, issuer, &snapshot)
            .await
            .unwrap_err();
        assert_eq!(error.error_type(), IdentityErrorType::Conflict);
        tx.rollback().await?;
        invited.push(new);
    }

    fill(&mut system, &mut project, issuer, target).await?;
    let users = app_users(&mut observer).await?;
    for ((old, email, created_at, created_by, role), new) in retained.into_iter().zip(invited) {
        assert!(users.iter().any(|user| user.id == new
            && user.email == email
            && user.roles.iter().any(|role| role == "admin")));
        assert_eq!(
            state(&mut observer, old).await?,
            (email, created_at, created_by, role, false, false)
        );
    }
    Ok(())
}
