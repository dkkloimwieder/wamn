//! Password sign-in through web and the private session file used by control commands.

pub(crate) mod app;
mod control;
mod prompt;

pub(crate) use control::ControlHost;

use std::{
    env,
    fs::{self, DirBuilder, File, Permissions},
    io,
    os::unix::fs::{DirBuilderExt as _, PermissionsExt as _},
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

use anyhow::{Context as _, ensure};
use clap::Args;
use cookie::Cookie;
use hyper::{
    Method, StatusCode,
    header::{COOKIE, HeaderValue, ORIGIN, SET_COOKIE},
};
use secrecy::ExposeSecret as _;
use serde::{Deserialize, Serialize};
use url::Url;
use wamn_http_client::{HttpClient, HttpRequest, HttpResponse};
use wamn_identity_protocol::{
    records::AccessTokenClaims,
    wire::{self, BrowserRenewal, BrowserSessionResponse, RENEWAL_COOKIE, SESSION_COOKIE},
};
use wamn_registry::{OrgId, name::org_audience};

// Renew before a request can arrive near the issuer's expiry time.
const RENEW_BEFORE_SECONDS: u64 = 30;
const WEB_RESPONSE_LIMIT: usize = 8192;

#[derive(Debug, Args)]
pub struct LoginArgs {
    /// Management URL https://mgmt.<org>.<domain>.
    #[arg(long)]
    url: String,
    /// Account email. Omit this to enter it on the terminal.
    #[arg(long)]
    email: Option<String>,
    /// Read the password from standard input.
    #[arg(long, requires = "email")]
    password_stdin: bool,
}

#[derive(Debug, Args)]
pub struct LogoutArgs {
    /// Management URL https://mgmt.<org>.<domain>. Defaults to WAMN_CONTROL_URL.
    #[arg(long)]
    url: Option<String>,
}

#[derive(Serialize, Deserialize)]
pub(crate) struct Session {
    pub(crate) access_token: String,
    renewal_token: String,
    expires_at: u64,
    login_expires_at: u64,
}

pub(crate) struct SessionFile {
    origin: Url,
    path: PathBuf,
}

pub(crate) fn control_url() -> anyhow::Result<String> {
    let url = env::var("WAMN_CONTROL_URL")
        .context("set WAMN_CONTROL_URL to https://mgmt.<org>.<domain>")?;
    ensure!(
        !url.trim().is_empty(),
        "WAMN_CONTROL_URL is empty. Use https://mgmt.<org>.<domain>"
    );
    Ok(url)
}

pub(crate) fn session_url(value: &str) -> anyhow::Result<Url> {
    let url = Url::parse(value).context("read session URL")?;
    ensure!(
        url.scheme() == "https"
            && url.host().is_some()
            && url.username().is_empty()
            && url.password().is_none()
            && url.query().is_none()
            && url.fragment().is_none(),
        "use an HTTPS URL without credentials, a query, or a fragment for a saved session"
    );
    Ok(url)
}

fn configuration_directory() -> anyhow::Result<PathBuf> {
    env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .or_else(|| {
            env::var_os("HOME")
                .filter(|home| !home.is_empty())
                .map(|home| PathBuf::from(home).join(".config"))
        })
        .context("find the user configuration directory")
}

pub(crate) fn session_audience(token: &str) -> anyhow::Result<String> {
    // Read the audience for local routing. The server verifies the token.
    session_claims(token)
        .map(|claims| claims.aud)
        .context("read the org audience in the selected session token")
}

fn session_claims(token: &str) -> anyhow::Result<AccessTokenClaims> {
    jsonwebtoken::dangerous::insecure_decode_claims::<AccessTokenClaims>(token)
        .map_err(|_| anyhow::anyhow!("read the selected session token claims"))
}

fn require_same_session_user(
    rejected: Option<&AccessTokenClaims>,
    session: &Session,
) -> anyhow::Result<()> {
    if let Some(rejected) = rejected {
        let claims = session_claims(&session.access_token)?;
        ensure!(
            claims.sub == rejected.sub && claims.aud == rejected.aud,
            "the session user or org changed after the request was rejected. Run wamn login"
        );
    }
    Ok(())
}

impl Session {
    fn renew_soon(&self) -> anyhow::Result<bool> {
        let now = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs();
        Ok(self.expires_at.saturating_sub(now) <= RENEW_BEFORE_SECONDS)
    }

    fn cookie_header(&self) -> anyhow::Result<HeaderValue> {
        let mut value = HeaderValue::from_str(&format!(
            "{}; {}",
            Cookie::new(SESSION_COOKIE, self.access_token.as_str()),
            Cookie::new(RENEWAL_COOKIE, self.renewal_token.as_str())
        ))
        .context("encode session cookies")?;
        value.set_sensitive(true);
        Ok(value)
    }
}

impl SessionFile {
    pub(crate) fn for_url(url: Url) -> anyhow::Result<Self> {
        Ok(Self::in_directory(url, &configuration_directory()?))
    }

    fn in_directory(mut url: Url, configuration: &Path) -> Self {
        url.set_path("/");
        let hash = wamn_digest::Digest::from(wamn_digest::sha256(url.as_str().as_bytes()));
        let path = configuration
            .join("wamn/sessions")
            .join(format!("{}.json", hash.hex()));
        Self { origin: url, path }
    }

    fn directory(&self) -> &Path {
        self.path.parent().expect("session file has a parent")
    }

    async fn create_and_lock(&self) -> anyhow::Result<File> {
        DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(self.directory())
            .context("create private session directory")?;
        let lock = session_lock(self.directory()).await?;
        lock.set_permissions(Permissions::from_mode(0o700))
            .context("set session directory permissions")?;
        Ok(lock)
    }

    fn read(&self) -> anyhow::Result<Option<Session>> {
        let file = match File::open(&self.path) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error).context("open saved session"),
        };
        serde_json::from_reader(io::BufReader::new(file))
            .map(Some)
            .map_err(|_| anyhow::anyhow!("read saved session"))
    }

    fn save(&self, session: &Session) -> anyhow::Result<()> {
        let temporary = tempfile::Builder::new()
            .permissions(Permissions::from_mode(0o600))
            .tempfile_in(self.directory())
            .context("create private session file")?;
        temporary
            .as_file()
            .set_permissions(Permissions::from_mode(0o600))
            .context("set session file permissions")?;
        serde_json::to_writer(temporary.as_file(), session).context("write session file")?;
        temporary
            .as_file()
            .sync_all()
            .context("sync session file")?;
        temporary
            .persist(&self.path)
            .map_err(|error| error.error)
            .context("replace session file")?;
        Ok(())
    }

    pub(crate) async fn current(&self, request_url: &str) -> anyhow::Result<Session> {
        let Some(session) = self.read()? else {
            let target = Url::parse(request_url)?.origin().ascii_serialization();
            let origin = self.origin.origin().ascii_serialization();
            if target != origin {
                anyhow::bail!(
                    "no saved management session. Run `wamn login --url {origin}`, or unset WAMN_CONTROL_URL and run `wamn login --url {target}`. For automation, set WAMN_TOKEN"
                );
            }
            anyhow::bail!(
                "no saved session. Run `wamn login --url {target}` or set WAMN_TOKEN for automation"
            );
        };
        if session.renew_soon()? {
            self.renew(Some(&session.access_token)).await
        } else {
            Ok(session)
        }
    }

    fn required(&self) -> anyhow::Result<Session> {
        self.read()?
            .context("no saved session for this URL. Run wamn login")
    }

    pub(crate) async fn renew(&self, rejected: Option<&str>) -> anyhow::Result<Session> {
        let _lock = session_lock(self.directory()).await?;
        let current = self.required()?;
        let rejected_claims = rejected.map(session_claims).transpose()?;
        require_same_session_user(rejected_claims.as_ref(), &current)?;
        // Another command can rotate the renewal value while this command waits.
        if !current.renew_soon()? && rejected != Some(current.access_token.as_str()) {
            return Ok(current);
        }
        let response = self
            .send_credentials(wire::PASSWORD_RENEW_PATH, &current)
            .await?;
        let renewed = read_session(response)
            .await
            .context("renew the saved sign-in")?;
        require_same_session_user(rejected_claims.as_ref(), &renewed)?;
        self.save(&renewed)?;
        Ok(renewed)
    }

    async fn revoke(&self) -> anyhow::Result<bool> {
        if self.read()?.is_none() {
            return Ok(false);
        }
        let _lock = session_lock(self.directory()).await?;
        let Some(session) = self.read()? else {
            return Ok(false);
        };
        let response = self
            .send_credentials(wire::PASSWORD_LOGOUT_PATH, &session)
            .await?;
        ensure!(
            response.status() == StatusCode::NO_CONTENT,
            "sign-out answered HTTP {}",
            response.status()
        );
        fs::remove_file(&self.path).context("remove saved session")?;
        Ok(true)
    }

    fn request(&self, method: Method, path: &str) -> anyhow::Result<HttpRequest> {
        let mut endpoint = self.origin.clone();
        endpoint.set_path(path);
        Ok(HttpClient::shared()?
            .request(method, endpoint.as_str())
            .header(ORIGIN, self.origin.origin().ascii_serialization()))
    }

    async fn send_credentials(
        &self,
        path: &str,
        session: &Session,
    ) -> anyhow::Result<HttpResponse> {
        let aud = session_audience(&session.access_token)?;
        Ok(self
            .request(Method::POST, path)?
            .header(COOKIE, session.cookie_header()?)
            .json(&BrowserRenewal { aud: &aud })
            .send()
            .await?)
    }
}

async fn session_lock(directory: &Path) -> anyhow::Result<File> {
    let directory = File::open(directory).context("open session directory")?;
    // Lock the directory so atomic replacement does not change the locked inode.
    tokio::task::spawn_blocking(move || {
        rustix::fs::flock(&directory, rustix::fs::FlockOperation::LockExclusive)
            .context("lock session directory")?;
        Ok(directory)
    })
    .await?
}

async fn read_session(response: HttpResponse) -> anyhow::Result<Session> {
    ensure!(
        response.status() == StatusCode::OK,
        crate::component_verbs::StatusError::new("session", response.status(), None)
    );
    let mut access_token = None;
    let mut renewal_token = None;
    for header in response.headers().get_all(SET_COOKIE) {
        let cookie = header
            .to_str()
            .ok()
            .and_then(|header| Cookie::parse(header).ok())
            .context("read session cookie")?;
        let token = match cookie.name() {
            SESSION_COOKIE => &mut access_token,
            RENEWAL_COOKIE => &mut renewal_token,
            _ => continue,
        };
        ensure!(
            token.is_none() && !cookie.value().is_empty(),
            "invalid session cookies"
        );
        *token = Some(cookie.value().to_owned());
    }
    let BrowserSessionResponse {
        expires_at,
        login_expires_at,
        ..
    } = serde_json::from_slice(&response.bytes(WEB_RESPONSE_LIMIT).await?)
        .map_err(|_| anyhow::anyhow!("read session deadlines"))?;
    Ok(Session {
        access_token: access_token.context("session cookie is missing")?,
        renewal_token: renewal_token.context("renewal cookie is missing")?,
        expires_at,
        login_expires_at,
    })
}

pub async fn login(args: LoginArgs) -> anyhow::Result<()> {
    #[derive(Deserialize)]
    struct OrgConfiguration {
        org: OrgId,
    }

    #[derive(Serialize)]
    struct PasswordRequest<'a> {
        email: &'a str,
        password: &'a str,
        aud: &'a str,
    }

    let file = SessionFile::for_url(session_url(&args.url)?)?;
    let response = file.request(Method::GET, "/config.json")?.send().await?;
    ensure!(
        response.status() == StatusCode::OK,
        "org configuration answered HTTP {}",
        response.status()
    );
    let OrgConfiguration { org } =
        serde_json::from_slice(&response.bytes(WEB_RESPONSE_LIMIT).await?)
            .map_err(|_| anyhow::anyhow!("read org configuration"))?;
    let (email, password) = prompt::credentials(args.email, args.password_stdin)?;
    let request = file
        .request(Method::POST, wire::PASSWORD_SESSION_PATH)?
        .json(&PasswordRequest {
            email: &email,
            password: password.expose_secret(),
            aud: &org_audience(&org),
        });
    drop(password);

    let _lock = file.create_and_lock().await?;
    let session = read_session(request.send().await?)
        .await
        .context("sign in")?;
    file.save(&session)?;
    println!("Signed in.");
    Ok(())
}

pub async fn logout(args: LogoutArgs) -> anyhow::Result<()> {
    let url = args.url.map_or_else(control_url, Ok)?;
    let file = SessionFile::for_url(session_url(&url)?)?;
    if file.revoke().await? {
        println!("Signed out.");
    } else {
        println!("No saved session for this URL.");
    }
    Ok(())
}
