use super::*;
use crate::connections::{
    administration::{EncryptedCredential, LoggingSettings},
    project::{Administration, TokenChange},
};
use http_body_util::BodyExt as _;
use hyper_util::rt::TokioIo;
use std::sync::atomic::{AtomicUsize, Ordering};
use tokio::sync::Barrier;
use uuid::Uuid;
use wamn_connection::{bound_http::Target, connection_credentials::credential_context};
use wamn_identity::identity::org;
use wamn_identity_protocol::records::MemberGrants;
use wamn_postgres::provisioning_transaction::provisioning_transaction;
use wamn_test_infrastructure::containers::{Postgres, start_postgres};

struct CallbackAdmin {
    _postgres: Postgres,
    authority: PgConnection,
    control: sqlx::PgPool,
    org: OrgId,
    other: PrincipalId,
}

impl CallbackAdmin {
    fn system(&self) -> (&sqlx::PgPool, &OrgId) {
        (&self.control, &self.org)
    }
}

async fn callback_admin(principal: Uuid) -> anyhow::Result<CallbackAdmin> {
    let postgres = start_postgres().await?;
    let url = wamn_test_infrastructure::identity::system(&postgres).await;
    let mut authority = wamn_postgres::connect(url.as_str()).await?;
    let org = "acme".parse()?;
    let login =
        wamn_platform_install::provision_org::create_org_control_login(&mut authority, &org)
            .await?;
    let url = postgres.database_url(
        wamn_registry::name::SYSTEM_DATABASE,
        login.login.as_str(),
        &login.password,
    )?;
    let control = wamn_postgres::pool(url.as_str(), 1).await?;
    let mut tx = provisioning_transaction(&mut authority).await?;
    sqlx::raw_sql(
        "INSERT INTO registry.project (org,id) VALUES ('acme','billing');
         SELECT registry.provision_env('acme','dev');
         SELECT registry.provision_env('acme','prod');
         INSERT INTO registry.project_env (org,project,env,instance_suffix)
         VALUES ('acme','billing','dev','aaaaaaa1'), ('acme','billing','prod','aaaaaaa2');",
    )
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "INSERT INTO identity.principal(id,type,subject,email,display_name)
        VALUES ($1,'user','oauth-owner','oauth-owner@fixture.invalid','Owner')",
    )
    .bind(principal)
    .execute(&mut *tx)
    .await?;
    let other =
        wamn_identity::identity::create_or_reuse_user(&mut tx, "second@fixture.invalid", "Second")
            .await?
            .principal_id;
    for member in [principal.into(), other] {
        org::invite_member(&mut tx, &member, &org, &MemberGrants::default()).await?;
        org::grant_project_admin(&mut tx, &member, &org, &"billing".parse()?, &"dev".parse()?)
            .await?;
    }
    tx.commit().await?;
    Ok(CallbackAdmin {
        _postgres: postgres,
        other,
        authority,
        control,
        org,
    })
}

async fn token_endpoint_with_pause(
    exchanges: Arc<AtomicUsize>,
    pause: Arc<Barrier>,
) -> anyhow::Result<(HttpTransport, std::net::SocketAddr)> {
    let socket = std::net::UdpSocket::bind("0.0.0.0:0")?;
    socket.connect("192.0.2.1:9")?;
    let listener = tokio::net::TcpListener::bind((socket.local_addr()?.ip(), 0)).await?;
    let address = listener.local_addr()?;
    let certificate = rcgen::generate_simple_self_signed(vec![address.ip().to_string()])?;
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let server = rustls::ServerConfig::builder_with_provider(Arc::clone(&provider))
        .with_safe_default_protocol_versions()?
        .with_no_client_auth()
        .with_single_cert(
            vec![certificate.cert.der().clone()],
            rustls::pki_types::PrivatePkcs8KeyDer::from(certificate.signing_key.serialize_der())
                .into(),
        )?;
    let mut roots = rustls::RootCertStore::empty();
    roots.add(certificate.cert.der().clone())?;
    let client = rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()?
        .with_root_certificates(roots)
        .with_no_client_auth();
    tokio::spawn(async move {
        let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(server));
        loop {
            let (tcp, _) = listener.accept().await.unwrap();
            let stream = acceptor.accept(tcp).await.unwrap();
            let service = hyper::service::service_fn(
                |request: hyper::Request<hyper::body::Incoming>| async {
                    request.into_body().collect().await?;
                    if exchanges.fetch_add(1, Ordering::SeqCst) == 0 {
                        pause.wait().await;
                        pause.wait().await;
                    }
                    let token = json!({"access_token": Uuid::new_v4().to_string(), "token_type":"Bearer", "expires_in":3600});
                    let body = crate::body::full(token.to_string().into());
                    Ok::<_, hyper::Error>(hyper::Response::new(body))
                },
            );
            hyper::server::conn::http1::Builder::new()
                .keep_alive(false)
                .serve_connection(TokioIo::new(stream), service)
                .await
                .unwrap();
        }
    });
    Ok((HttpTransport::from_tls(client, Target::Local), address))
}

fn attachment() -> &'static HostAttachment {
    wamn_routes::HostRouteSet::Control
        .attachments()
        .find(|(_, route)| {
            route.route.operation == wamn_routes::HostOperation::ConnectionFinishAuthorization
        })
        .unwrap()
        .1
}

struct Fixture {
    _project: wamn_test_infrastructure::database::Project,
    login: PgConnectOptions,
    oauth: Authorization,
    envelope: Arc<Envelope>,
    row: ConnectionRow,
    caller: PrincipalId,
    exchanges: Arc<AtomicUsize>,
}

impl Fixture {
    async fn start(
        pause: Arc<Barrier>,
    ) -> anyhow::Result<(Self, CallbackAdmin, PgConnection, PgConnection)> {
        let fixture = wamn_test_infrastructure::database::project().await?;
        let login = fixture.login_url(wamn_role::PLATFORM_LOGIN)?;
        let login = wamn_postgres::connect_options(login.as_str()).await?;
        let mut admin = fixture.admin().await?;
        let exchanges = Arc::new(AtomicUsize::new(0));
        let (transport, address) = token_endpoint_with_pause(Arc::clone(&exchanges), pause).await?;
        let mut oauth = Authorization::new("https://control.example.invalid", None)?;
        oauth.transport = transport;
        let envelope = Arc::new(wamn_key::from_secret(&wamn_digest::sha256(
            Uuid::new_v4().as_bytes(),
        ))?);
        let id = Uuid::now_v7();
        let credential = EncryptedCredential {
            id,
            encrypted: envelope
                .encrypt(
                    json!({"client_secret":Uuid::new_v4().to_string()})
                        .to_string()
                        .as_bytes(),
                    &credential_context(id),
                )
                .await?,
        };
        let mut tx = provisioning_transaction(&mut admin).await?;
        let principal: Uuid = sqlx::query_scalar(
            r#"INSERT INTO platform."user" (id, issuer, sub, type, email)
           VALUES (uuidv7(), 'https://fixture.invalid', 'oauth-owner', 'user', 'oauth-owner@fixture.invalid')
           RETURNING id"#,
        )
        .fetch_one(&mut *tx)
        .await?;
        let connection: Uuid = sqlx::query_scalar(
            "INSERT INTO platform.connection(name,integration_type,auth_type,target_id,active_generation,service_principal_id)
         VALUES ('orders','http','oauth2_authorization_code',uuidv7(),1,uuidv7()) RETURNING id",
        ).fetch_one(&mut *tx).await?;
        let mut database = Administration::new(&mut tx);
        database
            .write_generation(
                connection,
                None,
                Some(&credential),
                TokenChange::Keep,
                LoggingSettings::default(),
                &serde_json::json!({
                    "primary-authority": format!("https://{address}/"),
                    "tls-verification": "verify-authority",
                    "auth": {
                        "client_id": "client", "scopes": ["read"],
                        "authorize_url": "https://provider.example.invalid/authorize",
                        "token_url": format!("https://{address}/token"),
                        "token_authority": address.to_string(),
                    }
                }),
            )
            .await?;
        let row = database.connection_summary(connection).await?;
        tx.commit().await?;
        let owner = callback_admin(principal).await?;
        let reader =
            wamn_test_infrastructure::database::observer(&fixture.postgres, &fixture.database)
                .await?;
        Ok((
            Self {
                _project: fixture,
                login,
                oauth,
                envelope,
                row,
                caller: principal.into(),
                exchanges,
            },
            owner,
            admin,
            reader,
        ))
    }

    async fn authorize(&self, admin: &mut PgConnection) -> anyhow::Result<String> {
        let prepared = self
            .oauth
            .prepare_authorization(
                &self.envelope,
                &self.row,
                &"billing".parse()?,
                &"dev".parse()?,
            )
            .await?;
        let mut tx = provisioning_transaction(admin).await?;
        let url = prepared.store(&mut tx, self.caller).await?;
        tx.commit().await?;
        let url = Url::parse(&url)?;
        let state = url
            .query_pairs()
            .find(|(name, _)| name == "state")
            .context("missing OAuth state")?
            .1;
        Ok(state.into_owned())
    }

    async fn finish(
        &self,
        system: (&sqlx::PgPool, &OrgId),
        caller: PrincipalId,
        input: Value,
    ) -> Result<ConnectionFinishAuthorizationResult, Refusal> {
        let finish = Finish::admit(system, attachment(), caller, input).await?;
        finish
            .run(&self.login, Some(&self.oauth), async |_| {
                Ok(Arc::clone(&self.envelope))
            })
            .await
    }

    async fn snapshot(&self, reader: &mut PgConnection) -> sqlx::Result<Value> {
        sqlx::query_scalar(
            "SELECT jsonb_build_array(to_jsonb(t), c.active_generation, g.credential_id,
                    (SELECT jsonb_agg(a ORDER BY a.state) FROM platform.oauth_authorization a WHERE a.connection_id=c.id))
             FROM platform.connection c
             JOIN platform.connection_generation g ON g.connection_id=c.id AND g.generation=c.active_generation
             LEFT JOIN platform.oauth_token t ON t.connection_id=c.id
             WHERE c.id=$1"
        ).bind(self.row.id).fetch_one(reader).await
    }

    async fn event(&self, reader: &mut PgConnection) -> sqlx::Result<Option<(String, Uuid)>> {
        sqlx::query_as("SELECT outcome,principal_id FROM platform.connection_event WHERE connection_id=$1 AND event_type='oauth_callback' ORDER BY id DESC LIMIT 1")
            .bind(self.row.id).fetch_optional(reader).await
    }
}

fn code(state: &str) -> Value {
    json!({"state":state, "code":Uuid::new_v4().to_string()})
}

#[tokio::test]
async fn invalid_oauth_callbacks_do_no_external_work() -> anyhow::Result<()> {
    let database = std::net::TcpListener::bind("127.0.0.1:0")?;
    database.set_nonblocking(true)?;
    let pool = sqlx::postgres::PgPoolOptions::new()
        .connect_lazy(&format!("postgres://{}/control", database.local_addr()?))?;
    let org = "acme".parse()?;
    let caller = Uuid::now_v7().into();
    let random = oauth2::CsrfToken::new_random_len(32);
    for state in [
        String::new(),
        "billing/dev/short".into(),
        format!("/dev/{}", random.secret()),
        format!("billing//{}", random.secret()),
        format!("billing/dev/{}/extra", random.secret()),
        format!("billing/dev/{}.", random.secret()),
        format!(
            "billing/dev/{}",
            oauth2::CsrfToken::new_random_len(33).secret()
        ),
    ] {
        assert!(matches!(
            Finish::admit((&pool, &org), attachment(), caller, code(&state)).await,
            Err(Refusal::Declared(body)) if matches!(*body, DeclaredRefusal::AuthorizationUnknown {})
        ));
    }
    assert_eq!(
        database.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
    let database = tokio::net::TcpListener::from_std(database)?;
    let state = oauth_state::issue(&"billing".parse()?, &"dev".parse()?);
    tokio::select! {
        result = database.accept() => { result?; }
        _ = Finish::admit((&pool, &org), attachment(), caller, code(&state)) => panic!("valid state did not reach admission"),
    }
    Ok(())
}

#[tokio::test]
async fn finish_requires_exactly_one_of_code_and_error() -> anyhow::Result<()> {
    let pool = sqlx::PgPool::connect_lazy_with(PgConnectOptions::new());
    pool.close().await;
    let org = "acme".parse()?;
    let state = oauth_state::issue(&"billing".parse()?, &"dev".parse()?);
    let mut both = code(&state);
    both["error"] = json!("access_denied");
    for input in [both, json!({"state":state})] {
        assert!(matches!(
            Finish::admit((&pool, &org), attachment(), Uuid::now_v7().into(), input).await,
            Err(Refusal::Declared(body)) if matches!(*body, DeclaredRefusal::InvalidInput { .. })
        ));
    }
    Ok(())
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn finish_requires_the_starting_admin_and_an_unexpired_single_use_row() -> anyhow::Result<()>
{
    let (f, owner, mut admin, mut reader) = Fixture::start(Arc::new(Barrier::new(1))).await?;
    let state = f.authorize(&mut admin).await?;
    let before = f.snapshot(&mut reader).await?;
    assert!(before[3][0]["state"] == state);
    let invented = oauth_state::issue(&"billing".parse()?, &"dev".parse()?);
    for (caller, input) in [
        (owner.other, code(&state)),
        (f.caller, json!({"state":invented, "error":"access_denied"})),
    ] {
        assert!(matches!(
            f.finish(owner.system(), caller, input).await,
            Err(Refusal::Declared(body)) if matches!(*body, DeclaredRefusal::AuthorizationUnknown {})
        ));
        assert!(f.snapshot(&mut reader).await? == before);
        assert!(f.event(&mut reader).await?.is_none());
    }

    let finish = async |state: &str| f.finish(owner.system(), f.caller, code(state)).await;
    let result = finish(&state).await.unwrap();
    assert_eq!(
        (
            result.project.as_str(),
            result.env.as_str(),
            result.name.as_str()
        ),
        ("billing", "dev", "orders")
    );
    assert_eq!(f.exchanges.load(Ordering::SeqCst), 1);
    let after = f.snapshot(&mut reader).await?;
    assert!(
        after[0]["ciphertext"]
            .as_str()
            .is_some_and(|text| text.len() > 2)
    );
    assert!(after[3].is_null());
    assert_eq!(
        f.event(&mut reader).await?,
        Some(("succeeded".into(), f.caller.into()))
    );
    assert!(
        matches!(finish(&state).await, Err(Refusal::Declared(body)) if matches!(*body, DeclaredRefusal::AuthorizationUnknown {}))
    );
    assert!(f.snapshot(&mut reader).await? == after);

    let expired = f.authorize(&mut admin).await?;
    sqlx::query(
        "UPDATE platform.oauth_authorization SET expires_at=clock_timestamp() WHERE state=$1",
    )
    .bind(&expired)
    .execute(&mut admin)
    .await?;
    let before = f.snapshot(&mut reader).await?;
    assert!(
        matches!(finish(&expired).await, Err(Refusal::Declared(body)) if matches!(*body, DeclaredRefusal::AuthorizationUnknown {}))
    );
    assert!(f.snapshot(&mut reader).await? == before);

    let changed = f.authorize(&mut admin).await?;
    sqlx::query("UPDATE platform.oauth_authorization SET generation=generation+1 WHERE state=$1")
        .bind(&changed)
        .execute(&mut admin)
        .await?;
    let before = f.snapshot(&mut reader).await?;
    assert!(
        matches!(finish(&changed).await, Err(Refusal::Declared(body)) if matches!(*body, DeclaredRefusal::ConnectionChanged {}))
    );
    assert!(f.snapshot(&mut reader).await? == before);
    assert_eq!(f.exchanges.load(Ordering::SeqCst), 1);
    Ok(())
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn finish_records_a_provider_refusal_without_consuming_state() -> anyhow::Result<()> {
    let (f, owner, mut admin, mut reader) = Fixture::start(Arc::new(Barrier::new(1))).await?;
    let state = f.authorize(&mut admin).await?;
    let before = f.snapshot(&mut reader).await?;
    let mut previous = None;
    for (error, expected) in [("access_denied", "access_denied"), ("extension", "other")] {
        let input = json!({"state":state, "error":error});
        assert!(matches!(
            f.finish(owner.system(), f.caller, input).await,
            Err(Refusal::Declared(body)) if matches!(&*body, DeclaredRefusal::ProviderRefused { error } if error == expected)
        ));
        let id: i64 = sqlx::query_scalar(
            "SELECT id FROM platform.connection_event WHERE connection_id=$1
             AND event_type='oauth_callback' AND outcome='refused' AND principal_id=$2
             ORDER BY id DESC LIMIT 1",
        )
        .bind(f.row.id)
        .bind(Uuid::from(f.caller))
        .fetch_one(&mut reader)
        .await?;
        assert_ne!(previous.replace(id), Some(id));
        assert!(f.snapshot(&mut reader).await? == before);
    }
    assert_eq!(f.exchanges.load(Ordering::SeqCst), 0);
    Ok(())
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn finish_returns_busy_when_the_token_lease_is_lost() -> anyhow::Result<()> {
    let pause = Arc::new(Barrier::new(2));
    let (f, owner, mut admin, mut reader) = Fixture::start(Arc::clone(&pause)).await?;
    let state = f.authorize(&mut admin).await?;
    let expire = async {
        pause.wait().await;
        let mut tx = provisioning_transaction(&mut admin).await?;
        sqlx::query("UPDATE platform.oauth_token SET refresh_lease_until='-infinity' WHERE connection_id=$1")
            .bind(f.row.id)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        pause.wait().await;
        Ok::<_, anyhow::Error>(())
    };
    let (result, expired) = timeout(MAX_HOST_CALL_DURATION, async {
        tokio::join!(f.finish(owner.system(), f.caller, code(&state)), expire)
    })
    .await?;
    expired?;
    assert!(matches!(
        result,
        Err(Refusal::Declared(body)) if matches!(&*body, DeclaredRefusal::ExchangeFailed { reason } if reason == "busy")
    ));
    assert_eq!(
        f.event(&mut reader).await?,
        Some(("failed".into(), f.caller.into()))
    );
    Ok(())
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn two_authorizations_for_one_connection_finish_concurrently() -> anyhow::Result<()> {
    let (f, owner, mut admin, mut reader) = Fixture::start(Arc::new(Barrier::new(1))).await?;
    let first = f.authorize(&mut admin).await?;
    let second = f.authorize(&mut admin).await?;
    let (a, b) = tokio::join!(
        f.finish(owner.system(), f.caller, code(&first)),
        f.finish(owner.system(), f.caller, code(&second))
    );
    a.unwrap();
    b.unwrap();
    assert!(f.snapshot(&mut reader).await?[3].is_null());
    assert_eq!(f.exchanges.load(Ordering::SeqCst), 2);
    Ok(())
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn concurrent_finishes_of_one_state_exchange_the_code_once() -> anyhow::Result<()> {
    let (f, owner, mut admin, _reader) = Fixture::start(Arc::new(Barrier::new(1))).await?;
    let state = f.authorize(&mut admin).await?;
    let (a, b) = tokio::join!(
        f.finish(owner.system(), f.caller, code(&state)),
        f.finish(owner.system(), f.caller, code(&state))
    );
    let refusal = match (a, b) {
        (Ok(_), Err(error)) | (Err(error), Ok(_)) => error,
        _ => panic!("exactly one finish must succeed"),
    };
    assert!(
        matches!(refusal, Refusal::Declared(body) if matches!(*body, DeclaredRefusal::AuthorizationUnknown {}))
    );
    assert_eq!(f.exchanges.load(Ordering::SeqCst), 1);
    Ok(())
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn finish_checks_environment_admin_at_admission_and_before_save() -> anyhow::Result<()> {
    let pause = Arc::new(Barrier::new(2));
    let (f, owner, mut admin, mut reader) = Fixture::start(Arc::clone(&pause)).await?;
    let CallbackAdmin {
        _postgres,
        mut authority,
        control,
        org,
        ..
    } = owner;
    let project = "billing".parse()?;
    let dev = "dev".parse()?;
    let prod = "prod".parse()?;
    let member = f.caller;
    let mut tx = provisioning_transaction(&mut admin).await?;
    sqlx::query(
        "INSERT INTO platform.oauth_token
        (connection_id,ciphertext,nonce,wrapped_key,key_id,expires_at,updated_at)
        VALUES ($1,uuid_send(uuidv7()),uuid_send(uuidv7()),uuid_send(uuidv7()),uuidv7()::text,now(),now())",
    ).bind(f.row.id).execute(&mut *tx).await?;
    tx.commit().await?;
    let state = f.authorize(&mut admin).await?;
    let finish = async |pool: &sqlx::PgPool| f.finish((pool, &org), member, code(&state)).await;
    let before = f.snapshot(&mut reader).await?;
    let mut tx = provisioning_transaction(&mut authority).await?;
    org::revoke_project_admin(&mut tx, &member, &org, &project, &dev).await?;
    tx.commit().await?;
    assert!(
        matches!(finish(&control).await, Err(Refusal::Declared(body)) if matches!(*body, DeclaredRefusal::PermissionDenied {..}))
    );
    assert!(f.snapshot(&mut reader).await? == before);
    let mut tx = provisioning_transaction(&mut authority).await?;
    for env in [&dev, &prod] {
        org::grant_project_admin(&mut tx, &member, &org, &project, env).await?;
    }
    tx.commit().await?;
    let closed = sqlx::PgPool::connect_lazy_with(PgConnectOptions::new());
    closed.close().await;
    assert!(matches!(finish(&closed).await, Err(Refusal::Failed(_))));
    assert_eq!(f.exchanges.load(Ordering::SeqCst), 0);
    assert!(f.snapshot(&mut reader).await? == before);
    assert!(f.event(&mut reader).await?.is_none());

    let revoke = async {
        pause.wait().await;
        let mut tx = provisioning_transaction(&mut authority).await?;
        org::revoke_project_admin(&mut tx, &member, &org, &project, &dev).await?;
        tx.commit().await?;
        pause.wait().await;
        Ok::<_, anyhow::Error>(())
    };
    let (result, revoked) = timeout(MAX_HOST_CALL_DURATION, async {
        tokio::join!(finish(&control), revoke)
    })
    .await?;
    revoked?;
    assert!(
        matches!(result, Err(Refusal::Declared(body)) if matches!(*body, DeclaredRefusal::PermissionDenied {..}))
    );
    assert_eq!(f.exchanges.load(Ordering::SeqCst), 1);
    assert!(f.snapshot(&mut reader).await? == before);
    assert_eq!(
        f.event(&mut reader).await?,
        Some(("refused".into(), member.into()))
    );

    let mut tx = provisioning_transaction(&mut authority).await?;
    org::revoke_project_admin(&mut tx, &member, &org, &project, &prod).await?;
    org::grant_org_admin(&mut tx, &member, &org).await?;
    tx.commit().await?;
    finish(&control).await.unwrap();
    assert_eq!(f.exchanges.load(Ordering::SeqCst), 2);
    assert!(f.snapshot(&mut reader).await?[0] != before[0]);
    Ok(())
}
