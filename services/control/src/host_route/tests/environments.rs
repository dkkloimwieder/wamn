use super::*;
use std::collections::BTreeMap;
use wamn_app::native_routes::Refusal;
use wamn_env::env::worker::{EnvOperation, Task};
use wamn_identity::identity::{create_or_reuse_user, org};
use wamn_identity_protocol::records::MemberGrants;
use wamn_routes::host_wire::EnvJob;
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
        Self::start_with(|_| {}).await
    }

    async fn start_with(configure: impl FnOnce(&mut HostRouteHandlers)) -> anyhow::Result<Self> {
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
        let (mut delivery, server) =
            control_delivery(url.to_string(), org, &system.identity_issuer, authenticator).await?;
        configure(&mut delivery.handlers);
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

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn registry_token_issue_records_admin_and_member_outcomes() -> anyhow::Result<()> {
    use crate::registry_token::{
        Registry,
        tests::{api, identity, server},
    };
    use wamn_routes::{HostOperation, HostRouteSet};

    let subject = uuid::Uuid::new_v4().to_string();
    let access = uuid::Uuid::new_v4().to_string();
    let expiration = chrono::Utc::now() + chrono::TimeDelta::minutes(15);
    let (url, kube) = server(
        201,
        json!({"status":{"token":subject,"expirationTimestamp":expiration}}),
        |_| {},
    )
    .await?;
    let (endpoint, sts) = server(
        200,
        json!({"access_token":access,"expires_in":3600}),
        |_| {},
    )
    .await?;
    let kubernetes = api(&url)?;
    let f = Environments::start_with(|handlers| {
        handlers.kubernetes = kubernetes;
        handlers.registry = Registry::new(
            "registry.example/org-acme".into(),
            None,
            Some(identity(endpoint)),
        );
    })
    .await?;
    let (_, attachment) = HostRouteSet::Control
        .attachments()
        .find(|(_, a)| a.route.operation == HostOperation::RegistryTokenIssue)
        .context("registry route")?;
    assert!(matches!(
        Box::pin(f.routes().handle(attachment, &f.member, json!({}))).await,
        Err(Refusal::Delivery(
            wamn_app::native_routes::DeliveryError::PermissionDenied(_)
        ))
    ));
    let (status, body) = f.post(&f.dev, "registry_token/issue", json!({})).await?;
    assert_eq!(status, 200);
    let answer = &body[0]["value"];
    assert!(
        answer["password"]
            .as_str()
            .is_some_and(|value| value == access)
    );
    assert_eq!(answer["registry"], "registry.example/org-acme");
    kube.await??;
    sts.await??;
    // Both servers have stopped. A fresh request must fail.
    assert!(matches!(
        Box::pin(f.routes().handle(attachment, &f.admin, json!({}))).await,
        Err(Refusal::Failed(_))
    ));
    let mut reader = database::observer(&f.system.postgres, &f.system.database).await?;
    let events: Vec<(uuid::Uuid, uuid::Uuid, String, String)> = sqlx::query_as(
        "SELECT command_id, principal_id, outcome, e::text FROM provisioning.platform_event e
         WHERE event_type = 'registry_token_issue' ORDER BY id",
    )
    .fetch_all(&mut reader)
    .await?;
    for (_, _, _, row) in &events {
        assert!(!row.contains(&subject) && !row.contains(&access));
    }
    let mut rows = events.into_iter();
    for (caller, outcome) in [
        (f.member, "refused"),
        (f.admin, "succeeded"),
        (f.admin, "failed"),
    ] {
        let (id, actor, start, _) = rows.next().context("start event")?;
        assert_eq!(actor, uuid::Uuid::from(caller));
        assert_eq!(start, "started");
        let (result_id, result_actor, result, _) = rows.next().context("result event")?;
        assert_eq!(result_id, id);
        assert_eq!(result_actor, actor);
        assert_eq!(result, outcome);
    }
    assert!(rows.next().is_none());
    Ok(())
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn registry_token_issue_admits_the_org_admin() -> anyhow::Result<()> {
    let f = Environments::start().await?;
    let (status, _) = f.post(&f.owner, "registry_token/issue", json!({})).await?;
    assert_eq!(status, 200);
    assert_eq!(
        f.server.requests.load(std::sync::atomic::Ordering::Relaxed),
        0
    );
    Ok(())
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
async fn dev_admin_cannot_list_prod_edge_devices() -> anyhow::Result<()> {
    use wamn_routes::{HostOperation, HostRouteSet};

    let f = Environments::start().await?;
    let (_, attachment) = HostRouteSet::Control
        .attachments()
        .find(|(_, a)| a.route.operation == HostOperation::EdgeDeviceList)
        .context("device list route")?;
    let input = json!({"project":"alpha","env":"prod"});
    assert!(matches!(
        f.routes().handle(attachment, &f.admin, input).await,
        Err(Refusal::Delivery(
            wamn_app::native_routes::DeliveryError::PermissionDenied(_)
        ))
    ));
    Ok(())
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

impl Environments {
    async fn change_status(&self, route: &str, input: Value) -> anyhow::Result<()> {
        let (status, body) = self.post(&self.owner, route, input).await?;
        assert_eq!(status, 200);
        // The fixture has no project database addresses.
        assert_eq!(body[0]["error"]["code"], "app_write_incomplete");
        Ok(())
    }

    async fn project_jobs(&self) -> Result<Vec<EnvJob>, Refusal> {
        let routes = self.routes();
        let project = "alpha".parse().unwrap();
        let mirrors =
            crate::control_sql::status_mirrors(routes.control, routes.org, Some(&project), None)
                .await
                .unwrap();
        routes.start_jobs(&project, None, mirrors).await
    }

    fn submitted_request<T: serde::de::DeserializeOwned>(&mut self) -> anyhow::Result<(Value, T)> {
        let mut job = self.server.created.try_recv()?;
        let config = self.server.created.try_recv()?;
        let name = job["metadata"]["name"].take();
        assert_eq!(config["metadata"]["ownerReferences"][0]["name"], name);
        let request = serde_json::from_str(
            config["data"]["request.json"]
                .as_str()
                .context("worker input")?,
        )?;
        Ok((name, request))
    }

    fn submitted_job(&mut self, env: &str) -> anyhow::Result<Value> {
        let (name, task) = self.submitted_request()?;
        let Task::EnvCompute { env: submitted, .. } = task else {
            anyhow::bail!("expected an environment compute task");
        };
        assert_eq!(submitted.as_str(), env);
        Ok(json!({"env":env,"job":name}))
    }
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn project_jobs_require_active_deployments_and_envs() -> anyhow::Result<()> {
    let mut f = Environments::start().await?;
    let mut db = f.system.admin().await?;
    let mut tx = wamn_postgres::provisioning_transaction::provisioning_transaction(&mut db).await?;
    sqlx::raw_sql(
        "SELECT registry.provision_env('acme','paused');
         SELECT registry.provision_env('acme','removed');
         UPDATE registry.env SET active=false WHERE org='acme' AND env='paused';
         INSERT INTO registry.project_env (org,project,env,instance_suffix,active)
         VALUES ('acme','alpha','paused','aaaaaaa3',true),('acme','alpha','removed','aaaaaaa4',false);",
    ).execute(&mut *tx).await?;
    tx.commit().await?;
    let mut reader = database::observer(&f.system.postgres, &f.system.database).await?;
    for (route, active) in [("project/deactivate", false), ("project/activate", true)] {
        f.change_status(route, json!({"project":"alpha"})).await?;
        f.submitted_job("dev")?;
        f.submitted_job("prod")?;
        assert!(f.server.created.is_empty());
        let stored: bool = sqlx::query_scalar(
            "SELECT active FROM registry.project WHERE org='acme' AND id='alpha'",
        )
        .fetch_one(&mut reader)
        .await?;
        assert_eq!(stored, active);
    }
    Ok(())
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn project_job_refusal_keeps_the_flag_and_retry_starts_all_jobs() -> anyhow::Result<()> {
    let mut f = Environments::start().await?;
    let mut reader = database::observer(&f.system.postgres, &f.system.database).await?;
    let namespace = f
        .delivery
        .handlers
        .logins
        .namespace(&"dev".parse()?)
        .await?;
    f.server.responses.lock().await.refuse_jobs_in = Some(namespace);
    f.change_status("project/deactivate", json!({"project":"alpha"}))
        .await?;
    let first = f.submitted_job("prod")?;
    assert!(f.server.created.is_empty());
    let Err(Refusal::Declared(error)) = f.project_jobs().await else {
        anyhow::bail!("expected a declared refusal");
    };
    let completed = f.submitted_job("prod")?;
    assert_eq!(
        serde_json::to_value(error)?,
        json!({
            "code":"job_not_started","detail":{"env":["dev"],"completed":[completed]}
        })
    );
    let active: bool =
        sqlx::query_scalar("SELECT active FROM registry.project WHERE org='acme' AND id='alpha'")
            .fetch_one(&mut reader)
            .await?;
    assert!(!active);
    f.server.responses.lock().await.refuse_jobs_in = None;
    f.change_status("project/deactivate", json!({"project":"alpha"}))
        .await?;
    f.submitted_job("dev")?;
    assert_ne!(f.submitted_job("prod")?["job"], first["job"]);
    assert!(f.server.created.is_empty());
    let result = f.project_jobs().await.unwrap();
    let jobs = [f.submitted_job("dev")?, f.submitted_job("prod")?];
    assert_ne!(jobs[1]["job"], completed["job"]);
    assert_eq!(json!(result), json!(jobs));
    assert!(f.server.created.is_empty());
    Ok(())
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn only_org_admin_lists_environments_while_project_is_inactive() -> anyhow::Result<()> {
    let f = Environments::start().await?;
    let input = || json!({"project":"alpha"});
    let route = "env/list";
    f.change_status("env/deactivate", json!({"project":"alpha","env":"prod"}))
        .await?;
    f.change_status("project/deactivate", input()).await?;
    let (status, body) = f.read(&f.owner, route, input()).await?;
    assert_eq!(status, 200);
    assert_eq!(
        body[0]["value"]["envs"],
        json!([
            {"name":"dev","state":"active"},
            {"name":"prod","state":"inactive"}
        ])
    );
    let (status, body) = f.dev_read(route, input()).await?;
    assert_eq!(status, 403);
    assert_eq!(body["error"]["code"], "permission-denied");

    f.change_status("project/activate", input()).await?;
    let (status, _) = f.read(&f.owner, route, input()).await?;
    assert_eq!(status, 200);
    let (status, body) = f.dev_read(route, input()).await?;
    assert_eq!(status, 200);
    let names = body[0]["value"]["envs"]
        .as_array()
        .unwrap()
        .iter()
        .map(|env| env["name"].as_str().unwrap())
        .collect::<Vec<_>>();
    assert_eq!(names, ["dev"]);
    Ok(())
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn only_org_admin_reads_compute_job_while_project_is_inactive() -> anyhow::Result<()> {
    let mut f = Environments::start().await?;
    let prod = f
        .delivery
        .handlers
        .logins
        .namespace(&"prod".parse()?)
        .await?;
    f.server.responses.lock().await.refuse_jobs_in = Some(prod);
    f.change_status("project/deactivate", json!({"project":"alpha"}))
        .await?;
    let job = f.submitted_job("dev")?;
    assert!(f.server.created.is_empty());
    f.server.responses.lock().await.refuse_jobs_in = None;
    let input = || json!({"project":"alpha","env":"dev","job":job["job"]});
    let route = "env/operation_status";
    let (status, body) = f.read(&f.owner, route, input()).await?;
    assert_eq!(status, 200);
    assert_eq!(body[0]["value"]["job"], job["job"]);
    let (status, body) = f.dev_read(route, input()).await?;
    assert_eq!(status, 403);
    assert_eq!(body["error"]["code"], "permission-denied");
    f.change_status("project/activate", json!({"project":"alpha"}))
        .await?;
    let (status, body) = f.dev_read(route, input()).await?;
    assert_eq!(status, 200);
    assert_eq!(body[0]["value"]["job"], job["job"]);
    Ok(())
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn only_org_admin_deactivates_deployment_while_project_is_inactive() -> anyhow::Result<()> {
    #[derive(serde::Deserialize)]
    struct WorkerRequest {
        task: Task,
    }

    let mut f = Environments::start().await?;
    let route = "project_env/deactivate";
    let input = |env: &str| json!({"project":"alpha","env":env,"data":false});
    for (change, active) in [("project/deactivate", false), ("project/activate", true)] {
        f.change_status(change, json!({"project":"alpha"})).await?;
        f.submitted_job("dev")?;
        f.submitted_job("prod")?;
        assert!(f.server.created.is_empty());

        let denied = if active { "prod" } else { "dev" };
        let (status, body) = f.post(&f.dev, route, input(denied)).await?;
        assert_eq!(status, 403);
        assert_eq!(body["error"]["code"], "permission-denied");
        assert!(f.server.created.is_empty());

        for owner in [true, false] {
            if !owner && !active {
                continue;
            }
            let token = if owner { &f.owner } else { &f.dev };
            let (status, body) = f.post(token, route, input("dev")).await?;
            assert_eq!(status, 200);
            let (name, request) = f.submitted_request::<WorkerRequest>()?;
            assert_eq!(body[0]["value"]["job"], name);
            let Task::Env {
                operation: EnvOperation::Deactivate,
                project,
                env,
                ..
            } = request.task
            else {
                anyhow::bail!("expected a deployment deactivation task");
            };
            assert_eq!(project.as_str(), "alpha");
            assert_eq!(env.as_str(), "dev");
            assert!(f.server.created.is_empty());
        }
    }
    Ok(())
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn env_status_returns_the_submitted_job() -> anyhow::Result<()> {
    let mut f = Environments::start().await?;
    let mut reader = database::observer(&f.system.postgres, &f.system.database).await?;
    for (route, active) in [("env/deactivate", false), ("env/activate", true)] {
        f.change_status(route, json!({"project":"alpha","env":"dev"}))
            .await?;
        f.submitted_job("dev")?;
        assert!(f.server.created.is_empty());
        let stored: bool =
            sqlx::query_scalar("SELECT active FROM registry.env WHERE org='acme' AND env='dev'")
                .fetch_one(&mut reader)
                .await?;
        assert_eq!(stored, active);
        let result = f
            .routes()
            .start_jobs(&"alpha".parse()?, Some("dev".parse()?), Vec::new())
            .await
            .unwrap();
        assert_eq!(json!(result), json!([f.submitted_job("dev")?]));
        assert!(f.server.created.is_empty());
    }
    Ok(())
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn env_job_start_failure_returns_an_operation_error() -> anyhow::Result<()> {
    let f = Environments::start().await?;
    let env = "dev".parse()?;
    let namespace = f.delivery.handlers.logins.namespace(&env).await?;
    f.server.responses.lock().await.refuse_jobs_in = Some(namespace);
    let result = f
        .routes()
        .start_jobs(&"alpha".parse()?, Some(env), Vec::new())
        .await;
    assert!(matches!(result, Err(Refusal::Failed(_))));
    Ok(())
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn restore_requires_current_admin_of_the_target_org() -> anyhow::Result<()> {
    use wamn_postgres::provisioning_transaction::provisioning_transaction;
    use wamn_routes::{HostOperation, HostRouteSet};

    let f = Environments::start().await?;
    let input = || json!({"project":"alpha","env":"dev"});
    let denied = async || -> anyhow::Result<()> {
        let (status, _) = f.post(&f.dev, "project_env/restore", input()).await?;
        assert_eq!(status, 403);
        Ok(())
    };
    denied().await?;
    let mut db = f.system.admin().await?;
    let mut tx = provisioning_transaction(&mut db).await?;
    sqlx::query("INSERT INTO registry.org (id) VALUES ('other')")
        .execute(&mut *tx)
        .await?;
    org::invite_member(
        &mut tx,
        &f.admin,
        &"other".parse()?,
        &MemberGrants {
            org_admin: true,
            ..Default::default()
        },
    )
    .await?;
    tx.commit().await?;
    denied().await?;

    let input = input();
    let routes = f.routes();
    let mut tx = provisioning_transaction(&mut db).await?;
    org::grant_org_admin(&mut tx, &f.admin, routes.org).await?;
    tx.commit().await?;
    let (_, attachment) = HostRouteSet::Control
        .attachments()
        .find(|(_, a)| a.route.operation == HostOperation::ProjectEnvRestore)
        .context("restore route")?;
    routes
        .authorize_command(attachment, &f.admin, &input)
        .await
        .unwrap();
    let command =
        crate::platform_event::command(attachment.route.operation.name(), f.admin, &input)
            .context("restore command")?;
    let mut tx = provisioning_transaction(&mut db).await?;
    org::revoke_org_admin(&mut tx, &f.admin, routes.org).await?;
    tx.commit().await?;
    assert!(matches!(
        routes.start_restore(attachment, &command).await,
        Err(Refusal::Delivery(
            wamn_app::native_routes::DeliveryError::PermissionDenied(_)
        ))
    ));
    let mut reader = database::observer(&f.system.postgres, &f.system.database).await?;
    assert!(!sqlx::query_scalar::<_, bool>(
        "SELECT EXISTS (SELECT FROM provisioning.platform_event WHERE event_type='project_env_restore')"
    ).fetch_one(&mut reader).await?);
    assert!(f.server.created.is_empty());
    Ok(())
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn restore_checks_confirmation_and_time_before_submission() -> anyhow::Result<()> {
    let f = Environments::start().await?;
    for mut input in [
        json!({"confirm":"alpha "}),
        json!({"to":"2026-01-01T00:00:00"}),
    ] {
        input["project"] = json!("alpha");
        input["env"] = json!("dev");
        let (status, body) = f.post(&f.owner, "project_env/restore", input).await?;
        assert_eq!(status, 200);
        assert_eq!(body[0]["error"]["code"], "invalid_input");
        assert!(f.server.created.is_empty());
    }
    Ok(())
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn restore_of_stopped_project_records_job_outcome_with_start_id() -> anyhow::Result<()> {
    #[derive(serde::Deserialize)]
    struct WorkerRequest {
        task: Task,
        command: crate::platform_event::Command,
        job_namespace: String,
        job_name: String,
    }

    let mut f = Environments::start().await?;
    f.change_status("project/deactivate", json!({"project":"alpha"}))
        .await?;
    f.submitted_job("dev")?;
    f.submitted_job("prod")?;
    let mut reader = database::observer(&f.system.postgres, &f.system.database).await?;
    for confirmed in [false, true] {
        let mut input = json!({"project":"alpha","env":"dev"});
        if confirmed {
            input["confirm"] = json!("alpha");
            input["to"] = json!("2026-01-01T03:00:00+03:00");
        }
        let (status, body) = f.post(&f.owner, "project_env/restore", input).await?;
        assert_eq!(status, 200);
        let (name, request) = f.submitted_request::<WorkerRequest>()?;
        assert_eq!(body[0]["value"]["job"], name);
        assert_eq!(request.job_name, name);
        assert!(f.server.created.is_empty());
        let Task::Env {
            operation: EnvOperation::Restore,
            restore: Some(restore),
            project,
            env,
            ..
        } = request.task
        else {
            anyhow::bail!("expected a restore task");
        };
        assert_eq!(project.as_str(), "alpha");
        assert_eq!(env.as_str(), "dev");
        assert_eq!(restore.confirmed, confirmed);
        assert_eq!(
            restore.to,
            confirmed.then_some("2026-01-01T00:00:00Z".parse::<chrono::DateTime<chrono::Utc>>()?)
        );
        let (result, outcome) = if confirmed {
            (Ok(Value::Null), "succeeded")
        } else {
            (Err(anyhow::anyhow!("restore failed")), "failed")
        };
        let mut connection = f.delivery.handlers.control.acquire().await?;
        crate::platform::write_worker_result(
            &mut connection,
            &f.delivery.handlers.org,
            &request.command,
            &result,
            (&request.job_namespace, &request.job_name),
        )
        .await?;
        let events = sqlx::query_scalar::<_, String>(
            "SELECT outcome FROM provisioning.platform_event
             WHERE command_id=$1 AND event_type='project_env_restore'
               AND org='acme' AND env='dev' AND project='alpha' ORDER BY id",
        )
        .bind(request.command.id)
        .fetch_all(&mut reader)
        .await?;
        assert_eq!(events, ["started", outcome]);
    }
    Ok(())
}
