use super::*;
use crate::control_route::{ControlRoutes, EnvTarget, roles::execute};
use crate::execution::Execution;
use std::sync::atomic::Ordering;
use wamn_app::app_config::{APP_CONFIG, AppConfig};
use wamn_app::native_routes::DeliveryError;
use wamn_authentication::authorization::{Authorization, held_grants, principal_grants};
use wamn_postgres::provisioning_transaction::provisioning_transaction;
use wamn_routes::{HostAttachment, HostOperation, HostRouteSet};

const SHARED: &str = "orders:item/read";

fn route(operation: HostOperation) -> &'static HostAttachment {
    HostRouteSet::Control
        .attachments()
        .find(|(_, a)| a.route.operation == operation)
        .unwrap()
        .1
}

#[tokio::test]
async fn app_delivery_returns_route_not_found_for_control_paths() {
    use http_body_util::{BodyExt as _, Full};

    for (_, attachment) in HostRouteSet::Control.attachments() {
        let Some(path) = attachment.path() else {
            continue;
        };
        if HostRouteSet::App.by_path(path).is_some() {
            continue;
        }
        let request = Request::builder()
            .method(attachment.method())
            .uri(path)
            .body(Full::new(bytes::Bytes::new()).boxed_unsync())
            .unwrap();
        let response = wamn_http::native_routes::respond(
            HostRouteSet::App,
            request,
            async |_, _, _, _| unreachable!(),
            async |_, _, _, _| unreachable!(),
        )
        .await;
        assert_eq!(response.status(), 404, "{path}");
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        let body: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(body["error"]["code"], "route-not-found", "{path}");
    }
}

impl Environments {
    pub(super) fn routes(&self) -> ControlRoutes<'_> {
        let handlers = &self.delivery.handlers;
        ControlRoutes {
            control: &handlers.control,
            writer: &handlers.writer,
            identity: &handlers.identity,
            issuer: &handlers.issuer,
            logins: &handlers.logins,
            execution: Execution { handlers },
            org: &handlers.org,
            connection_health: &handlers.connection_health,
            oauth: handlers.oauth.as_deref(),
        }
    }

    async fn run_role(
        &self,
        project: &database::Project,
        operation: HostOperation,
        input: Value,
    ) -> anyhow::Result<Value> {
        Ok(self.try_role(project, operation, input).await?.unwrap())
    }

    async fn try_role(
        &self,
        project: &database::Project,
        operation: HostOperation,
        mut input: Value,
    ) -> anyhow::Result<Result<Value, Refusal>> {
        input["project"] = json!("alpha");
        input["env"] = json!("dev");
        let target: EnvTarget = wamn_app::native_routes::parse(&input).unwrap();
        let attachment = route(operation);
        let routes = self.routes();
        routes
            .authorize_command(attachment, &self.admin, &input)
            .await
            .unwrap();
        // ProjectLogins addresses cluster DNS. Use the container port after reading the Secret.
        let (_, apps) = routes
            .role_access(attachment, &self.admin, &target)
            .await
            .unwrap();
        let url = project.login_url(wamn_role::PLATFORM_LOGIN)?;
        let mut client = wamn_postgres::connect(url.as_str()).await?;
        Ok(execute(
            &mut client,
            attachment,
            &self.admin,
            routes.org,
            &target,
            &input,
            &apps,
        )
        .await)
    }

    async fn project_with_users(&self) -> anyhow::Result<database::Project> {
        let project = database::project().await?;
        let mut client = project.admin().await?;
        let mut tx = provisioning_transaction(&mut client).await?;
        sqlx::query(
            r#"INSERT INTO platform."user" (id,issuer,sub,type,email)
            VALUES ($1,'https://identity.invalid','admin','user','admin@example.invalid'),
                   ($2,'https://identity.invalid','member','user','member@example.invalid')"#,
        )
        .bind(uuid::Uuid::from(self.admin))
        .bind(uuid::Uuid::from(self.member))
        .execute(&mut *tx)
        .await?;
        sqlx::query("INSERT INTO platform.role (name) VALUES ('admin')")
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(project)
    }

    async fn grant_reader(&self, project: &database::Project) -> anyhow::Result<()> {
        self.run_role(project, HostOperation::RoleCreate, json!({"role":"reader"}))
            .await?;
        self.run_role(
            project,
            HostOperation::PermissionGrant,
            json!({"role":"reader","operation":SHARED}),
        )
        .await?;
        self.run_role(
            project,
            HostOperation::UserRoleGrant,
            json!({"role":"reader","user_id":self.member}),
        )
        .await?;
        Ok(())
    }
}

async fn observe(project: &database::Project) -> anyhow::Result<sqlx::PgConnection> {
    database::observer(&project.postgres, &project.database).await
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn dev_admin_changes_only_dev_and_can_revoke_without_workloads() -> anyhow::Result<()> {
    use HostOperation::*;
    let f = Environments::start().await?;
    let dev = f.project_with_users().await?;
    let mut system = database::observer(&f.system.postgres, &f.system.database).await?;
    let before = snapshot(&mut system).await?;
    for (_, a) in HostRouteSet::Control.attachments() {
        let mut input = json!({"project":"alpha","env":"prod"});
        match a.route.operation {
            RoleList | UserRoleList => (),
            RoleCreate | RoleDeactivate | RoleActivate | PermissionList => {
                input["role"] = json!("reader");
            }
            PermissionGrant | PermissionRevoke => {
                input["role"] = json!("reader");
                input["operation"] = json!(SHARED);
            }
            UserRoleGrant | UserRoleRevoke => {
                input["role"] = json!("reader");
                input["user_id"] = json!(f.member);
            }
            _ => continue,
        }
        let path = a
            .path()
            .unwrap()
            .strip_prefix(wamn_routes::host_route_path_prefix())
            .unwrap();
        let (status, body) = if a.method() == "GET" {
            f.dev_read(path, input).await?
        } else {
            f.post(&f.dev, path, input).await?
        };
        assert_eq!(status, 403, "{path}");
        assert_eq!(body["error"]["code"], "permission-denied", "{path}");
    }
    // Without a successful Kubernetes Secret read, control cannot open a project connection.
    assert_eq!(f.server.requests.load(Ordering::Relaxed), 0);
    anyhow::ensure!(
        snapshot(&mut system).await? == before,
        "system rows changed"
    );
    f.grant_reader(&dev).await?;
    let refusal = f
        .try_role(
            &dev,
            PermissionGrant,
            json!({"role":"reader","operation":"platform_fixture:counter/create"}),
        )
        .await?
        .unwrap_err();
    let Refusal::Delivery(error) = refusal else {
        anyhow::bail!("expected an invalid permission request");
    };
    let (status, body) = wamn_app::native_routes::http_result(route(PermissionGrant), Err(error));
    assert_eq!(status, 400);
    assert_eq!(body["error"]["code"], "schema-invalid");
    assert_eq!(body["error"]["data"]["pointer"], "/operation");
    let mut reader = observe(&dev).await?;
    assert!(
        held_grants(&principal_grants(&mut reader, &f.member).await?)
            .references
            .contains(SHARED)
    );
    f.server.responses.lock().await.workloads = Some((
        500,
        json!({"kind":"Status","apiVersion":"v1","status":"Failure","code":500,"reason":"InternalError","message":"unavailable"}),
    ));
    unavailable(&f, None).await?;
    f.run_role(
        &dev,
        PermissionRevoke,
        json!({"role":"reader","operation":SHARED}),
    )
    .await?;
    let grants = principal_grants(&mut reader, &f.member).await?;
    assert!(grants.roles["reader"].is_empty());
    f.run_role(
        &dev,
        UserRoleRevoke,
        json!({"role":"reader","user_id":f.member}),
    )
    .await?;
    assert!(
        !principal_grants(&mut reader, &f.member)
            .await?
            .roles
            .contains_key("reader")
    );
    f.run_role(&dev, RoleDeactivate, json!({"role":"reader"}))
        .await?;
    let history: Vec<(String, String)> = sqlx::query_as(
        "SELECT type,operation FROM platform.role_history WHERE changed_by=$1 AND row_key->>'name'='reader'
         UNION ALL SELECT type,operation FROM platform.permission_history WHERE changed_by=$1 AND row_key->>'role_name'='reader'
         UNION ALL SELECT type,operation FROM platform.user_role_history WHERE changed_by=$1 AND row_key->>'role_name'='reader'")
        .bind(uuid::Uuid::from(f.admin)).fetch_all(&mut reader).await?;
    for (change, operation) in [
        ("insert", RoleCreate),
        ("insert", PermissionGrant),
        ("insert", UserRoleGrant),
        ("delete", PermissionRevoke),
        ("delete", UserRoleRevoke),
        ("update", RoleDeactivate),
    ] {
        assert!(
            history
                .iter()
                .any(|(t, op)| t == change && op == route(operation).operation.as_str()),
            "{operation:?}"
        );
    }
    Ok(())
}

async fn unavailable(f: &Environments, workload: Option<&str>) -> anyhow::Result<()> {
    let (status, body) = f
        .dev_read(
            "permission/list",
            json!({"project":"alpha","env":"dev","role":"reader"}),
        )
        .await?;
    assert_eq!(status, 200);
    let error = &body[0]["error"];
    assert_eq!(error["code"], "app_operations_unavailable");
    assert_eq!(error["detail"]["field"], "env");
    let message = error["detail"]["message"].as_str().unwrap();
    assert!(!message.is_empty());
    if let Some(name) = workload {
        assert!(message.contains(name));
    }
    assert!(body[0].get("value").is_none());
    Ok(())
}

fn workload(app: &str, config: &str) -> Value {
    json!({"metadata":{"name":app,"annotations":{"wamn.env":"acme/dev/alpha"}},
        "spec":{"template":{"spec":{"components":[{"localResources":{"config":{(APP_CONFIG):config}}}]}}}})
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn one_permission_serves_both_apps_and_unreadable_configuration_refuses_the_list()
-> anyhow::Result<()> {
    let f = Environments::start().await?;
    let dev = f.project_with_users().await?;
    let mut db = dev.admin().await?;
    let mut tx = provisioning_transaction(&mut db).await?;
    sqlx::query("INSERT INTO catalog.workflow
        (env,app,workflow_id,version,graph_json,graph_hash,trigger,path,execution_type,enabled,enable_lsn,created_by)
        VALUES ('dev','shipping','dispatch',1,'{}',$1,'request','/dispatch','invoker',true,pg_current_wal_lsn(),$2)")
        .bind(wamn_digest::canonical_json_sha256(&json!({})).to_string())
        .bind(uuid::Uuid::from(f.admin)).execute(&mut *tx).await?;
    tx.commit().await?;
    let component = |package: &str, reference: &str| {
        json!({
            "name":package,"package":package,"digest":wamn_digest::bytes_sha256(package.as_bytes()),
            "connections":[],"operations":{(format!("{reference}@1.0.0")):{"component":package,"public":true,"host-transaction":true}}
        })
    };
    let mut workloads = Vec::new();
    let mut apps = Vec::new();
    for app in ["shipping", "receiving"] {
        let mut components = vec![component("orders", SHARED)];
        if app == "shipping" {
            components.push(component("labels", "labels:item/print"));
        }
        let config: AppConfig = serde_json::from_value(
            json!({"org":"acme","project":"alpha","env":"dev","app":app,"grant-cache-seconds":0,"components":components}),
        )?;
        workloads.push(workload(app, &serde_json::to_string(&config)?));
        apps.push(config);
    }
    f.server.responses.lock().await.workloads = Some((200, json!({"items":workloads})));
    f.grant_reader(&dev).await?;
    f.run_role(
        &dev,
        HostOperation::PermissionGrant,
        json!({"role":"reader","operation":"old:item/show"}),
    )
    .await?;
    let list = f
        .run_role(
            &dev,
            HostOperation::PermissionList,
            json!({"role":"reader"}),
        )
        .await?;
    let operations = list["operations"].as_array().unwrap();
    let entry = |reference: &str| {
        let mut matches = operations.iter().filter(|op| op["operation"] == reference);
        let op = matches
            .next()
            .unwrap_or_else(|| panic!("missing {reference}"));
        assert!(matches.next().is_none(), "{reference}");
        op
    };
    assert_eq!(entry(SHARED)["apps"], json!(["receiving", "shipping"]));
    assert_eq!(entry(SHARED)["selected"], true);
    assert_eq!(entry("labels:item/print")["apps"], json!(["shipping"]));
    assert_eq!(entry("old:item/show")["served"], false);
    assert_eq!(
        entry(&route(HostOperation::LogRead).reference)["served"],
        true
    );
    let workflow = wamn_routes::workflow_permission(&"shipping".parse()?, "dispatch");
    assert_eq!(entry(&workflow)["apps"], json!(["shipping"]));
    let postgres = Arc::new(database::local_store(&dev)?);
    for app in apps {
        let authorization = Authorization::new(Arc::clone(&postgres));
        authorization.configure_app(&app)?;
        let key = name::project_env_key(&app.org, &app.project, &app.env);
        let grants = authorization
            .user_operation_permissions(&app.project, &key, &f.member)
            .await?;
        let shared = app
            .public_references()
            .find(|reference| *reference == SHARED)
            .unwrap();
        assert!(grants.references.contains(shared), "{}", app.app);
    }
    workloads.push(workload("broken", "{"));
    f.server.responses.lock().await.workloads = Some((200, json!({"items":workloads})));
    unavailable(&f, Some("broken")).await
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn inactive_roles_keep_users_and_services_and_activation_restores_access()
-> anyhow::Result<()> {
    use HostOperation::*;
    let f = Environments::start().await?;
    let dev = f.project_with_users().await?;
    f.grant_reader(&dev).await?;
    let mut reader = observe(&dev).await?;
    let service: uuid::Uuid =
        sqlx::query_scalar(r#"SELECT id FROM platform."user" WHERE type='service'"#)
            .fetch_one(&mut reader)
            .await?;
    f.run_role(
        &dev,
        UserRoleGrant,
        json!({"role":"reader","user_id":service.to_string()}),
    )
    .await?;
    f.run_role(&dev, RoleDeactivate, json!({"role":"reader"}))
        .await?;
    let roles = f.run_role(&dev, RoleList, json!({})).await?;
    assert!(
        roles["roles"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["name"] == "reader" && r["active"] == false)
    );
    let users = f.run_role(&dev, UserRoleList, json!({})).await?;
    for (id, principal_type) in [
        (service.to_string(), "service"),
        (f.member.to_string(), "user"),
    ] {
        let holder = users["users"]
            .as_array()
            .unwrap()
            .iter()
            .find(|u| u["id"] == id)
            .unwrap();
        assert_eq!(holder["type"], principal_type);
        assert_eq!(holder["roles"], json!(["reader"]));
    }
    assert!(
        !held_grants(&principal_grants(&mut reader, &f.member).await?)
            .references
            .contains(SHARED)
    );
    f.run_role(&dev, RoleActivate, json!({"role":"reader"}))
        .await?;
    assert!(
        held_grants(&principal_grants(&mut reader, &f.member).await?)
            .references
            .contains(SHARED)
    );

    let mut client = dev.admin().await?;
    let mut tx = provisioning_transaction(&mut client).await?;
    wamn_identity::identity::app::service::disable(&mut tx, &service.into()).await?;
    tx.commit().await?;
    let users = f.run_role(&dev, UserRoleList, json!({})).await?;
    let id = service.to_string();
    assert!(
        users["users"]
            .as_array()
            .unwrap()
            .iter()
            .all(|u| u["id"] != id)
    );
    for operation in [UserRoleGrant, UserRoleRevoke] {
        let refusal = f
            .try_role(&dev, operation, json!({"role":"reader","user_id":id}))
            .await?
            .unwrap_err();
        assert!(matches!(refusal, Refusal::Declared(error)
            if matches!(*error, DeclaredRefusal::UserNotFound { ref field } if field == "user_id")));
    }
    Ok(())
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn missing_login_secret_prevents_role_creation() -> anyhow::Result<()> {
    let f = Environments::start().await?;
    f.server.responses.lock().await.missing_secret = true;
    let (status, body) = f
        .post(
            &f.dev,
            "role/create",
            json!({"project":"alpha","env":"dev","role":"reader"}),
        )
        .await?;
    assert_eq!(status, 200);
    assert_eq!(body[0]["error"]["code"], "app_write_incomplete");
    assert!(f.server.requests.load(Ordering::Relaxed) > 0);
    Ok(())
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn losing_system_admin_refuses_pending_and_new_commands_despite_project_admin()
-> anyhow::Result<()> {
    let f = Environments::start().await?;
    let dev = f.project_with_users().await?;
    let mut project = dev.admin().await?;
    let mut tx = provisioning_transaction(&mut project).await?;
    sqlx::query("INSERT INTO platform.user_role (user_id,role_name) VALUES ($1,'admin')")
        .bind(uuid::Uuid::from(f.admin))
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    let mut reader = observe(&dev).await?;
    let routes = f.routes();
    let create = route(HostOperation::RoleCreate);
    let input = json!({"project":"alpha","env":"dev","role":"reader"});
    let target: EnvTarget = wamn_app::native_routes::parse(&input).unwrap();
    routes
        .authorize_command(create, &f.admin, &input)
        .await
        .unwrap();
    let mut db = f.system.admin().await?;
    let mut tx = provisioning_transaction(&mut db).await?;
    assert!(
        org::revoke_project_admin(&mut tx, &f.admin, routes.org, &target.project, &target.env)
            .await?
    );
    tx.commit().await?;
    assert!(matches!(
        routes.role_access(create, &f.admin, &target).await,
        Err(Refusal::Delivery(DeliveryError::PermissionDenied(_)))
    ));
    assert!(held_grants(&principal_grants(&mut reader, &f.admin).await?).admin);
    let (status, body) = f.post(&f.dev, "role/create", input).await?;
    assert_eq!(status, 403);
    assert_eq!(body["error"]["code"], "permission-denied");
    assert_eq!(f.server.requests.load(Ordering::Relaxed), 0);
    Ok(())
}
