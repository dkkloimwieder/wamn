use super::*;
use crate::connections::{
    administration::{EncryptedCredential, LoggingSettings},
    project::{Administration, TokenChange},
};
use anyhow::Context as _;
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
    let member = principal.into();
    org::invite_member(&mut tx, &member, &org, &MemberGrants::default()).await?;
    org::grant_project_admin(&mut tx, &member, &org, &"billing".parse()?, &"dev".parse()?).await?;
    tx.commit().await?;
    Ok(CallbackAdmin {
        _postgres: postgres,
        authority,
        control,
        org,
    })
}

async fn token_endpoint(
    exchanges: Arc<AtomicUsize>,
) -> anyhow::Result<(HttpTransport, std::net::SocketAddr)> {
    token_endpoint_with_pause(exchanges, Arc::new(Barrier::new(1))).await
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
                    let token =
                    br#"{"access_token":"fixture-token","token_type":"Bearer","expires_in":3600}"#;
                    let body = crate::body::full(bytes::Bytes::from_static(token));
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

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn oauth_callback_requires_an_unexpired_single_use_row() -> anyhow::Result<()> {
    let fixture = wamn_test_infrastructure::database::project().await?;
    let login = fixture.login_url(wamn_role::PLATFORM_LOGIN)?;
    let login = wamn_postgres::connect_options(login.as_str()).await?;
    let mut admin = fixture.admin().await?;
    let exchanges = Arc::new(AtomicUsize::new(0));
    let (transport, address) = token_endpoint(Arc::clone(&exchanges)).await?;
    let mut oauth = Authorization::new(
        "https://control.example.invalid",
        None,
        Zeroizing::new([4; 32]),
    )?;
    oauth.transport = transport;
    let envelope = wamn_key::from_secret(&[7; 32])?;
    let id = Uuid::now_v7();
    let credential = EncryptedCredential {
        id,
        encrypted: envelope
            .encrypt(br#"{"client_secret":"fixture"}"#, &credential_context(id))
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
    let authorize = async |admin: &mut PgConnection| -> anyhow::Result<String> {
        let prepared = oauth
            .prepare_authorization(&envelope, &row, &"billing".parse()?, &"dev".parse()?)
            .await?;
        let mut tx = provisioning_transaction(admin).await?;
        let url = prepared.store(&mut tx, principal.into()).await?;
        tx.commit().await?;
        let url = Url::parse(&url)?;
        let state = url
            .query_pairs()
            .find(|(name, _)| name == "state")
            .context("missing OAuth state")?
            .1;
        Ok(format!("state={state}&code=fixture"))
    };
    let callback = async |query: &str| {
        let verified = oauth
            .state_key
            .verify(query)
            .expect("signed provider state");
        let platform = PgConnection::connect_with(&login).await.unwrap();
        oauth
            .callback(owner.system(), &login, platform, &envelope, verified)
            .await
    };

    let query = authorize(&mut admin).await?;
    let payload: String =
        sqlx::query_scalar("SELECT state FROM platform.oauth_authorization WHERE connection_id=$1")
            .bind(connection)
            .fetch_one(&mut admin)
            .await?;
    assert!(query.starts_with(&format!("state={payload}.")));
    callback(&query).await?;
    assert_eq!(exchanges.load(Ordering::SeqCst), 1);
    let (token, pending, actor): (bool, bool, Uuid) = sqlx::query_as(
        "SELECT EXISTS(SELECT FROM platform.oauth_token WHERE connection_id=$1 AND length(ciphertext)>0),
                EXISTS(SELECT FROM platform.oauth_authorization WHERE state=$2), principal_id
         FROM platform.connection_event WHERE connection_id=$1 AND event_type='oauth_callback' AND outcome='succeeded'",
    ).bind(connection).bind(&payload).fetch_one(&mut admin).await?;
    assert!(token);
    assert!(!pending);
    assert_eq!(actor, principal);
    assert!(callback(&query).await.is_err());
    assert_eq!(exchanges.load(Ordering::SeqCst), 1);

    let expired = authorize(&mut admin).await?;
    sqlx::query("UPDATE platform.oauth_authorization SET expires_at=clock_timestamp() WHERE connection_id=$1")
        .bind(connection).execute(&mut admin).await?;
    assert!(callback(&expired).await.is_err());
    assert_eq!(exchanges.load(Ordering::SeqCst), 1);
    Ok(())
}

#[tokio::test]
#[ignore = "requires: docker, bin:helm"]
async fn oauth_callback_rechecks_environment_admin_before_claim_and_publication()
-> anyhow::Result<()> {
    let fixture = wamn_test_infrastructure::database::project().await?;
    let login = fixture.login_url(wamn_role::PLATFORM_LOGIN)?;
    let login = wamn_postgres::connect_options(login.as_str()).await?;
    let mut admin = fixture.admin().await?;
    let exchanges = Arc::new(AtomicUsize::new(0));
    let pause = Arc::new(Barrier::new(2));
    let (transport, address) =
        token_endpoint_with_pause(Arc::clone(&exchanges), Arc::clone(&pause)).await?;
    let mut oauth = Authorization::new(
        "https://control.example.invalid",
        None,
        Zeroizing::new([4; 32]),
    )?;
    oauth.transport = transport;
    let envelope = wamn_key::from_secret(&[7; 32])?;
    let id = Uuid::now_v7();
    let credential = EncryptedCredential {
        id,
        encrypted: envelope
            .encrypt(br#"{"client_secret":"fixture"}"#, &credential_context(id))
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
    sqlx::query(
        "INSERT INTO platform.oauth_token
        (connection_id,ciphertext,nonce,wrapped_key,key_id,expires_at,updated_at)
        VALUES ($1,'previous','previous','previous','previous',now(),now())",
    )
    .bind(connection)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    let CallbackAdmin {
        _postgres,
        mut authority,
        control,
        org,
    } = callback_admin(principal).await?;
    let project = "billing".parse()?;
    let dev = "dev".parse()?;
    let prod = "prod".parse()?;
    let member = principal.into();
    let prepared = oauth
        .prepare_authorization(&envelope, &row, &project, &dev)
        .await?;
    let mut tx = provisioning_transaction(&mut admin).await?;
    let url = Url::parse(&prepared.store(&mut tx, member).await?)?;
    tx.commit().await?;
    let signed = url
        .query_pairs()
        .find(|(key, _)| key == "state")
        .context("missing OAuth state")?
        .1;
    let query = format!("state={signed}&code=fixture");
    let callback = async |pool: &sqlx::PgPool| {
        let verified = oauth
            .state_key
            .verify(&query)
            .expect("signed provider state");
        let database = PgConnection::connect_with(&login).await.unwrap();
        oauth
            .callback((pool, &org), &login, database, &envelope, verified)
            .await
    };
    let mut reader =
        wamn_test_infrastructure::database::observer(&fixture.postgres, &fixture.database).await?;
    let snapshot = async |reader: &mut PgConnection| {
        sqlx::query_scalar::<_, serde_json::Value>(
            "SELECT jsonb_build_array(to_jsonb(t), c.active_generation, g.credential_id)
             FROM platform.oauth_token t JOIN platform.connection c ON c.id=t.connection_id
             JOIN platform.connection_generation g ON g.connection_id=c.id AND g.generation=c.active_generation
             WHERE c.id=$1"
        ).bind(connection).fetch_one(reader).await
    };
    let before = snapshot(&mut reader).await?;
    let check_failure =
        async |reader: &mut PgConnection, after: i64, outcome: &str| -> anyhow::Result<i64> {
            assert!(snapshot(reader).await?.eq(&before));
            let event = sqlx::query_scalar(
            "SELECT id FROM platform.connection_event WHERE connection_id=$1 AND principal_id=$2
             AND id>$3 AND event_type='oauth_callback' AND outcome=$4
             AND EXISTS (SELECT FROM platform.oauth_authorization WHERE connection_id=$1)"
        ).bind(connection).bind(principal).bind(after).bind(outcome).fetch_one(reader).await?;
            Ok(event)
        };
    let mut tx = provisioning_transaction(&mut authority).await?;
    org::revoke_project_admin(&mut tx, &member, &org, &project, &dev).await?;
    tx.commit().await?;
    let error = callback(&control).await.unwrap_err();
    assert_eq!(error.reason, unavailable().reason);
    assert_eq!(exchanges.load(Ordering::SeqCst), 0);
    let first = check_failure(&mut reader, 0, "refused").await?;

    let mut tx = provisioning_transaction(&mut authority).await?;
    for env in [&dev, &prod] {
        org::grant_project_admin(&mut tx, &member, &org, &project, env).await?;
    }
    tx.commit().await?;
    let closed = sqlx::PgPool::connect_lazy_with(PgConnectOptions::new());
    closed.close().await;
    assert!(callback(&closed).await.unwrap_err().source.is_some());
    assert_eq!(exchanges.load(Ordering::SeqCst), 0);
    let second = check_failure(&mut reader, first, "failed").await?;

    let revoke = async {
        pause.wait().await;
        let mut tx = provisioning_transaction(&mut authority).await?;
        org::revoke_project_admin(&mut tx, &member, &org, &project, &dev).await?;
        tx.commit().await?;
        pause.wait().await;
        Ok::<_, anyhow::Error>(())
    };
    let (result, revoked) = timeout(MAX_HOST_CALL_DURATION, async {
        tokio::join!(callback(&control), revoke)
    })
    .await?;
    revoked?;
    assert_eq!(result.unwrap_err().reason, unavailable().reason);
    assert_eq!(exchanges.load(Ordering::SeqCst), 1);
    check_failure(&mut reader, second, "refused").await?;

    let mut tx = provisioning_transaction(&mut authority).await?;
    org::revoke_project_admin(&mut tx, &member, &org, &project, &prod).await?;
    org::grant_org_admin(&mut tx, &member, &org).await?;
    tx.commit().await?;
    callback(&control).await?;
    assert_eq!(exchanges.load(Ordering::SeqCst), 2);
    assert!(snapshot(&mut reader).await?.ne(&before));
    Ok(())
}
