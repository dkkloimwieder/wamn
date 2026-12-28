use super::*;
use std::collections::BTreeMap;
use wamn_identity::identity::{create_or_reuse_user, org};
use wamn_identity_protocol::records::MemberGrants;
use wamn_test_infrastructure::database;

#[path = "roles.rs"]
mod roles;

pub(crate) struct Environments {
    delivery: Arc<HostRouteDelivery>,
    system: System,
    server: TestServer,
    address: SocketAddr,
    dev: String,
    owner: String,
    member: PrincipalId,
    admin: PrincipalId,
}

async fn seed_environments(tx: &mut sqlx::Transaction<'_, sqlx::Postgres>) -> anyhow::Result<()> {
    sqlx::raw_sql(
        "INSERT INTO registry.project (org,id) VALUES ('acme','alpha');
            SELECT registry.provision_env('acme','dev');
            SELECT registry.provision_env('acme','prod');
            INSERT INTO registry.project_env (org,project,env,instance_suffix)
            VALUES ('acme','alpha','dev','aaaaaaa1'),('acme','alpha','prod','aaaaaaa2');",
    )
    .execute(&mut **tx)
    .await?;
    Ok(())
}

impl Environments {
    pub(crate) async fn start() -> anyhow::Result<Self> {
        let system = database::system().await?;
        let mut db = system.admin().await?;
        let org: OrgId = "acme".parse()?;
        let project = "alpha".parse()?;
        let mut tx =
            wamn_postgres::provisioning_transaction::provisioning_transaction(&mut db).await?;
        seed_environments(&mut tx).await?;
        let admin = create_or_reuse_user(&mut tx, "admin@example.invalid", "Admin")
            .await?
            .principal_id;
        let owner = create_or_reuse_user(&mut tx, "owner@example.invalid", "Owner")
            .await?
            .principal_id;
        let member = create_or_reuse_user(&mut tx, "member@example.invalid", "Member")
            .await?
            .principal_id;
        org::invite_member(
            &mut tx,
            &owner,
            &org,
            &MemberGrants {
                org_admin: true,
                ..Default::default()
            },
        )
        .await?;
        for id in [admin, member] {
            org::invite_member(&mut tx, &id, &org, &MemberGrants::default()).await?;
        }
        org::grant_project_admin(&mut tx, &admin, &org, &project, &"dev".parse()?).await?;
        org::grant_member(&mut tx, &member, &org, &project, &"prod".parse()?).await?;
        tx.commit().await?;
        let mut issuer = control_issuer(&system).await?;
        let (authenticator, mut tokens) = control_sessions(
            &mut db,
            &mut issuer,
            &system.identity_issuer,
            &org,
            &[admin, owner],
        )
        .await?;
        let login = &system.control_login;
        let url = system.login_url(login.login.as_str(), &login.password)?;
        let (delivery, server) =
            control_delivery(url.to_string(), org, &system.identity_issuer, authenticator)
                .await?;
        let delivery = Arc::new(delivery);
        let (address, server) = listen(Arc::clone(&delivery), server).await?;
        Ok(Self {
            delivery,
            system,
            server,
            address,
            owner: tokens.pop().unwrap(),
            dev: tokens.pop().unwrap(),
            member,
            admin,
        })
    }

    async fn post(&self, token: &str, route: &str, input: Value) -> anyhow::Result<(u16, Value)> {
        request(
            self.address,
            token,
            &format!("POST /wamn_control/{route}"),
            &json!([{"request_id":"write","value":input}]).to_string(),
        )
        .await
    }

    async fn read(&self, token: &str, route: &str, input: Value) -> anyhow::Result<(u16, Value)> {
        let query = wamn_routes::read_query::encode_read_query(input.as_object().unwrap());
        request(
            self.address,
            token,
            &format!("GET /wamn_control/{route}?{query}"),
            "",
        )
        .await
    }

    pub(crate) async fn dev_read(&self, route: &str, input: Value) -> anyhow::Result<(u16, Value)> {
        self.read(&self.dev, route, input).await
    }
}

async fn snapshot(reader: &mut sqlx::PgConnection) -> anyhow::Result<BTreeMap<String, Value>> {
    // Control records started and refused events for denied deploy and schema reset commands.
    let tables: Vec<String> = sqlx::query_scalar(
        "SELECT format('%I.%I',schemaname,tablename) FROM pg_tables
         WHERE schemaname IN ('registry','identity','provisioning','catalog')
           AND (schemaname, tablename) <> ('provisioning', 'platform_event')",
    )
    .fetch_all(&mut *reader)
    .await?;
    assert!(!tables.is_empty());
    let mut rows = BTreeMap::new();
    for table in tables {
        let sql = format!(
            "SELECT COALESCE(jsonb_agg(to_jsonb(t) ORDER BY to_jsonb(t)), '[]') FROM {table} t"
        );
        rows.insert(
            table,
            sqlx::query_scalar(sqlx::AssertSqlSafe(sql))
                .fetch_one(&mut *reader)
                .await?,
        );
    }
    Ok(rows)
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn dev_admin_cannot_change_prod_or_copy_between_environments() -> anyhow::Result<()> {
    let f = Environments::start().await?;
    let mut reader = database::observer(&f.system.postgres, &f.system.database).await?;
    let before = snapshot(&mut reader).await?;
    let writes = |env: &str| {
        let grant = json!({"project":"alpha","env":env,"principal_id":f.member});
        [
            (
                "app/deploy",
                json!({"project":"alpha","env":env,"app":"orders","release":format!("sha256:{}","a".repeat(64))}),
            ),
            ("schema/reset", json!({"project":"alpha","env":env})),
            (
                "connection/write",
                json!({"project":"alpha","env":env,"name":"server","integration_type":"http","auth_type":"api_key","parameters":{"primary-authority":"https://api.example.invalid","tls-verification":"verify-authority","auth":{"in":"header","name":"X-Api-Key"}}}),
            ),
            (
                "pat/issue",
                json!({"project":"alpha","env":env,"principal_id":f.member,"label":"reports","lifetime_seconds":3600}),
            ),
            (
                "api_service/create",
                json!({"project":"alpha","env":env,"name":"reports","display_name":"Reports","roles":["admin"],"lifetime_seconds":3600}),
            ),
            ("member/grant", grant.clone()),
            ("project_admin/grant", grant),
        ]
    };
    let copies = || {
        [("dev", "prod"), ("prod", "dev")].map(|(env, source)| {
            (
                "connection/copy",
                json!({"project":"alpha","env":env,"name":"server","source_env":source}),
            )
        })
    };
    for (route, input) in writes("prod").into_iter().chain(copies()) {
        let (status, body) = f.post(&f.dev, route, input).await?;
        assert_eq!(status, 403, "{route}");
        assert_eq!(body["error"]["code"], "permission-denied", "{route}");
    }
    assert_eq!(
        f.server.requests.load(std::sync::atomic::Ordering::Relaxed),
        0
    );
    let mut after = snapshot(&mut reader).await?;
    let mut changed = Vec::new();
    for (table, rows) in before {
        if after.remove(&table) != Some(rows) {
            changed.push(table);
        }
    }
    changed.extend(after.into_keys());
    assert!(changed.is_empty(), "changed system tables: {changed:?}");
    let admitted = async |token: &str, route: &str, input: Value| -> anyhow::Result<()> {
        let (status, body) = f.post(token, route, input).await?;
        assert_ne!(status, 403, "{route}");
        assert_ne!(body["error"]["code"], "permission-denied", "{route}");
        Ok(())
    };
    admitted(
        &f.dev,
        "member/grant",
        json!({"project":"alpha","env":"dev","principal_id":f.member}),
    )
    .await?;
    for (route, input) in writes("dev")
        .into_iter()
        .chain(writes("prod"))
        .chain(copies())
    {
        admitted(&f.owner, route, input).await?;
    }
    let mut db = f.system.admin().await?;
    let mut tx = wamn_postgres::provisioning_transaction::provisioning_transaction(&mut db).await?;
    org::grant_project_admin(
        &mut tx,
        &f.admin,
        &"acme".parse()?,
        &"alpha".parse()?,
        &"prod".parse()?,
    )
    .await?;
    tx.commit().await?;
    for (route, input) in copies() {
        admitted(&f.dev, route, input).await?;
    }
    Ok(())
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn admin_lists_and_member_pages_show_only_managed_environments() -> anyhow::Result<()> {
    let f = Environments::start().await?;
    for (token, all) in [(&f.dev, false), (&f.owner, true)] {
        let visible = if all {
            json!(["dev", "prod"])
        } else {
            json!(["dev"])
        };
        let get = async |route: &str, input: Value| -> anyhow::Result<Value> {
            let (status, mut body) = f.read(token, route, input).await?;
            assert_eq!(status, 200, "{route}");
            let value = body[0]["value"].take();
            assert!(value.is_object(), "{route}");
            Ok(value)
        };
        let mine = get("control/mine", json!({})).await?;
        assert_eq!(
            mine["projects"],
            json!([{"project":"alpha","admin_envs":visible}])
        );
        let envs = get("env/list", json!({"project":"alpha"})).await?;
        let names = |envs: &Value| {
            envs.as_array()
                .unwrap()
                .iter()
                .map(|env| env["name"].clone())
                .collect::<Vec<_>>()
        };
        assert_eq!(json!(names(&envs["envs"])), visible);
        let access = get("user/access", json!({"principal_id":f.admin})).await?;
        let projects = access["projects"].as_array().unwrap();
        let [project] = projects.as_slice() else {
            anyhow::bail!("expected alpha")
        };
        assert_eq!(project["project"], "alpha");
        assert_eq!(json!(names(&project["envs"])), visible);
        for env in project["envs"].as_array().unwrap() {
            assert_eq!(env["admin"], env["name"] == "dev");
            assert_eq!(env["member"], env["name"] == "dev");
        }

        let mut input = json!({"project":"alpha","limit":1});
        let mut expected = vec![("admin@example.invalid", json!(["dev"]), json!(["dev"]))];
        if all {
            expected.push(("member@example.invalid", json!(["prod"]), json!([])));
        }
        expected.push(("owner@example.invalid", visible.clone(), visible));
        let mut members = expected.into_iter().peekable();
        while let Some((email, envs, admins)) = members.next() {
            let page = get("member/list", input.clone()).await?;
            let [member] = page["members"].as_array().unwrap().as_slice() else {
                anyhow::bail!("expected a single member")
            };
            assert_eq!(member["email"], email);
            assert_eq!(member["envs"], envs);
            assert_eq!(member["admin_envs"], admins);
            if members.peek().is_some() {
                input["cursor"] = page["next_cursor"]
                    .as_str()
                    .context("missing cursor")?
                    .into();
            } else {
                assert!(page["next_cursor"].is_null());
            }
        }
    }
    Ok(())
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn invite_projects_admin_only_into_requested_environment() -> anyhow::Result<()> {
    let system = database::system().await?;
    let mut db = system.admin().await?;
    let mut tx = wamn_postgres::provisioning_transaction::provisioning_transaction(&mut db).await?;
    seed_environments(&mut tx).await?;
    let invited = create_or_reuse_user(&mut tx, "invite@example.invalid", "Invited")
        .await?
        .principal_id;
    org::invite_member(
        &mut tx,
        &invited,
        &"acme".parse()?,
        &MemberGrants {
            project_admins: vec![("alpha".parse()?, "dev".parse()?)],
            ..Default::default()
        },
    )
    .await?;
    tx.commit().await?;
    let mut reader = database::observer(&system.postgres, &system.database).await?;
    let id = uuid::Uuid::from(invited);
    let grants: Vec<(String, String, String)> =
        sqlx::query_as("SELECT project,env,role FROM identity.project_role WHERE principal_id=$1")
            .bind(id)
            .fetch_all(&mut reader)
            .await?;
    assert_eq!(
        grants,
        [("alpha".into(), "dev".into(), "project-admin".into())]
    );
    Ok(())
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn revoke_refuses_missing_env_and_removes_retained_admin_without_projection()
-> anyhow::Result<()> {
    let f = Environments::start().await?;
    let revoke = async |env: &str| {
        f.post(
            &f.owner,
            "project_admin/revoke",
            json!({"project":"alpha","env":env,"principal_id":f.admin}),
        )
        .await
    };
    let (status, body) = revoke("missing").await?;
    assert_eq!(status, 200);
    assert_eq!(body[0]["error"]["code"], "env_not_found");

    let mut db = f.system.admin().await?;
    let mut tx = wamn_postgres::provisioning_transaction::provisioning_transaction(&mut db).await?;
    sqlx::query("UPDATE registry.project_env SET active=false WHERE org='acme' AND project='alpha' AND env='dev'")
        .execute(&mut *tx).await?;
    tx.commit().await?;
    let (status, body) = revoke("dev").await?;
    assert_eq!(status, 200);
    assert_eq!(body[0]["value"]["project_admin"], false);
    let mut reader = database::observer(&f.system.postgres, &f.system.database).await?;
    let retained: bool = sqlx::query_scalar("SELECT EXISTS(SELECT FROM identity.project_role
        WHERE principal_id=$1 AND org='acme' AND project='alpha' AND env='dev' AND role='project-admin')")
        .bind(uuid::Uuid::from(f.admin)).fetch_one(&mut reader).await?;
    assert!(!retained);
    Ok(())
}
