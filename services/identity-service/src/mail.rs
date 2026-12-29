//! Invitation delivery through Resend or a private local mail file.

use std::fmt;
use std::path::PathBuf;
use std::time::Duration;

use serde::Serialize;
use zeroize::Zeroizing;

use crate::IdentityServiceError;
use wamn_http_client::HttpClient;
use wamn_registry::{OrgId, name::org_host, platform_domain::PlatformDomain};

/// Validated sender and API credential for invitation delivery.
#[derive(Clone)]
pub struct ResendConfig {
    key: Zeroizing<String>,
    from: String,
}

impl fmt::Debug for ResendConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ResendConfig")
            .field("key", &"[REDACTED]")
            .field("from", &self.from)
            .finish()
    }
}

impl ResendConfig {
    /// Refuse empty credentials and malformed sender configuration before startup.
    pub fn new(key: String, from: String) -> Result<Self, IdentityServiceError> {
        let key = Zeroizing::new(key);
        if key.is_empty()
            || key.len() > 1024
            || key.chars().any(char::is_whitespace)
            || from.is_empty()
            || from.len() > 320
            || !from.contains('@')
            || from.chars().any(char::is_control)
        {
            return Err(IdentityServiceError::new("Resend configuration refused"));
        }
        Ok(Self { key, from })
    }
}

#[derive(Clone, Debug)]
pub(crate) enum MailConfig {
    Resend(ResendConfig, PlatformDomain),
    Local(PathBuf, PlatformDomain),
}

#[derive(Debug)]
pub(super) struct Mailer {
    domain: PlatformDomain,
    delivery: Delivery,
}

#[derive(Debug)]
enum Delivery {
    Resend(ResendMailer),
    Local(tokio::sync::Mutex<tokio::fs::File>),
}

impl Mailer {
    pub(super) fn new(config: MailConfig) -> Result<Self, IdentityServiceError> {
        let (domain, delivery) = match config {
            MailConfig::Resend(config, domain) => {
                (domain, Delivery::Resend(ResendMailer::new(config)?))
            }
            MailConfig::Local(path, domain) => {
                use std::os::unix::fs::OpenOptionsExt as _;
                let file = std::fs::OpenOptions::new()
                    .append(true)
                    .create(true)
                    .mode(0o600)
                    .open(path)
                    .map_err(|_| IdentityServiceError::new("open local mail file failed"))?;
                (
                    domain,
                    Delivery::Local(tokio::sync::Mutex::new(tokio::fs::File::from_std(file))),
                )
            }
        };
        Ok(Self { domain, delivery })
    }

    pub(super) async fn invite(
        &self,
        org: &OrgId,
        email: &str,
        principal: &wamn_identity_protocol::PrincipalId,
        secret: &str,
        expires_at: &str,
    ) -> Result<(), IdentityServiceError> {
        let host = org_host(org, &self.domain);
        let text = Zeroizing::new(format!(
            "Open this link to set your WAMN password.\nhttps://{host}/invite#{principal}:{secret}\nThe link expires at {expires_at} UTC.\n"
        ));
        self.send(email, "Your WAMN invitation", &text).await
    }

    pub(super) async fn reset(
        &self,
        org: &OrgId,
        email: &str,
        secret: &str,
        expires_at: &str,
    ) -> Result<(), IdentityServiceError> {
        let host = org_host(org, &self.domain);
        let text = Zeroizing::new(format!(
            "Open this link to reset your WAMN password.\nhttps://{host}/reset#{secret}\nThe link expires at {expires_at} UTC.\n"
        ));
        self.send(email, "Reset your WAMN password", &text).await
    }

    pub(super) async fn password_changed(&self, email: &str) -> Result<(), IdentityServiceError> {
        self.send(email, "Your WAMN password changed", "Your WAMN password changed. Sign in with your new password. If you did not make this change, contact your administrator immediately.").await
    }

    async fn send(
        &self,
        email: &str,
        subject: &'static str,
        text: &str,
    ) -> Result<(), IdentityServiceError> {
        match &self.delivery {
            Delivery::Resend(mail) => {
                mail.send("https://api.resend.com/emails", email, subject, text)
                    .await
            }
            Delivery::Local(file) => record(file, email, subject, text).await,
        }
    }
}

async fn record(
    file: &tokio::sync::Mutex<tokio::fs::File>,
    email: &str,
    subject: &str,
    text: &str,
) -> Result<(), IdentityServiceError> {
    use tokio::io::AsyncWriteExt as _;
    let mut bytes = Zeroizing::new(
        serde_json::to_vec(&serde_json::json!({"to": email, "subject": subject, "text": text}))
            .map_err(|_| IdentityServiceError::new("encode local mail failed"))?,
    );
    bytes.push(b'\n');
    let mut file = file.lock().await;
    file.write_all(&bytes)
        .await
        .map_err(|_| IdentityServiceError::new("write local mail failed"))?;
    file.flush()
        .await
        .map_err(|_| IdentityServiceError::new("flush local mail failed"))
}

#[derive(Debug)]
pub(super) struct ResendMailer {
    config: ResendConfig,
    client: HttpClient,
}

#[derive(Serialize)]
struct Email<'a> {
    from: &'a str,
    to: [&'a str; 1],
    subject: &'static str,
    text: &'a str,
}

impl ResendMailer {
    pub(super) fn new(config: ResendConfig) -> Result<Self, IdentityServiceError> {
        let client = HttpClient::builder(Duration::from_secs(5))
            .https_only(true)
            .build()
            .map_err(|_| IdentityServiceError::new("Resend client initialization failed"))?;
        Ok(Self { config, client })
    }

    async fn send(
        &self,
        endpoint: &str,
        email: &str,
        subject: &'static str,
        text: &str,
    ) -> Result<(), IdentityServiceError> {
        // Never retry automatically: a timeout can follow provider acceptance.
        let response = self
            .client
            .post(endpoint)
            .bearer_auth(self.config.key.as_str())
            .json(&Email {
                from: &self.config.from,
                to: [email],
                subject,
                text,
            })
            .send()
            .await
            .map_err(|_| IdentityServiceError::new("invitation email request failed"))?;
        if !response.status().is_success() {
            return Err(IdentityServiceError::new("invitation email refused"));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

    #[tokio::test]
    async fn local_sender_appends_after_restart() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("mail.jsonl");
        let mail = Mailer::new(MailConfig::Local(
            path.clone(),
            "example.invalid".parse().unwrap(),
        ))
        .unwrap();
        mail.password_changed("first@example.invalid")
            .await
            .unwrap();
        drop(mail);
        let before = std::fs::read(&path).unwrap();

        let mail = Mailer::new(MailConfig::Local(
            path.clone(),
            "example.invalid".parse().unwrap(),
        ))
        .unwrap();
        mail.password_changed("second@example.invalid")
            .await
            .unwrap();
        let after = std::fs::read(path).unwrap();
        assert!(after.starts_with(&before));
        assert!(after.len() > before.len());
    }

    #[tokio::test]
    async fn local_sender_records_mail_without_a_network_client() {
        use std::os::unix::fs::PermissionsExt as _;
        let path = std::env::temp_dir().join(format!(
            "wamn-local-mail-{}-{}.jsonl",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let mail = Mailer::new(MailConfig::Local(
            path.clone(),
            "example.invalid".parse().unwrap(),
        ))
        .unwrap();
        assert!(matches!(mail.delivery, Delivery::Local(_)));
        let org = "demo".parse().unwrap();
        mail.invite(
            &org,
            "person@example.invalid",
            &"00000000-0000-4000-8000-000000000001".parse().unwrap(),
            "wamn_inv_secret",
            "2026-10-19 12:00",
        )
        .await
        .unwrap();
        mail.reset(
            &org,
            "person@example.invalid",
            "wamn_reset_secret",
            "2026-10-19 12:00",
        )
        .await
        .unwrap();
        mail.password_changed("person@example.invalid")
            .await
            .unwrap();
        let recorded = std::fs::read_to_string(&path).unwrap();
        let messages: Vec<serde_json::Value> = recorded
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert_eq!(messages.len(), 3);
        assert_eq!(
            std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        drop(mail);
        std::fs::remove_file(path).unwrap();
    }

    #[tokio::test]
    async fn resend_payload_is_bounded_and_provider_failure_is_redacted() {
        for status in [200, 403, 429, 500, 302] {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let endpoint = format!("http://{}/emails", listener.local_addr().unwrap());
            let fixture = tokio::spawn(async move {
                let (mut stream, _) = listener.accept().await.unwrap();
                let mut data = Vec::new();
                loop {
                    let mut chunk = [0; 4096];
                    let n = stream.read(&mut chunk).await.unwrap();
                    assert!(n > 0);
                    data.extend_from_slice(&chunk[..n]);
                    if let Some(end) = data.windows(4).position(|s| s == b"\r\n\r\n") {
                        let headers = std::str::from_utf8(&data[..end]).unwrap().to_lowercase();
                        let length: usize = headers
                            .lines()
                            .find_map(|l| l.strip_prefix("content-length: "))
                            .unwrap()
                            .parse()
                            .unwrap();
                        if data.len() >= end + 4 + length {
                            assert!(headers.contains("authorization: bearer test-secret"));
                            let body: serde_json::Value =
                                serde_json::from_slice(&data[end + 4..]).unwrap();
                            assert_eq!(body["from"], "WAMN <fixture@example.invalid>");
                            assert_eq!(body["to"][0], "person@example.invalid");
                            assert_eq!(body["text"], "fixture invitation");
                            break;
                        }
                    }
                }
                stream.write_all(format!("HTTP/1.1 {status} Fixture\r\nContent-Length: 11\r\nLocation: http://untrusted.invalid/\r\nConnection: close\r\n\r\ntest-secret").as_bytes()).await.unwrap();
            });
            let config = ResendConfig::new(
                "test-secret".into(),
                "WAMN <fixture@example.invalid>".into(),
            )
            .unwrap();
            assert!(!format!("{config:?}").contains("test-secret"));
            let mail = ResendMailer {
                config,
                client: HttpClient::builder(Duration::from_secs(2)).build().unwrap(),
            };
            let result = mail
                .send(
                    &endpoint,
                    "person@example.invalid",
                    "Your WAMN invitation",
                    "fixture invitation",
                )
                .await;
            if status == 200 {
                assert!(result.is_ok());
            } else {
                let error = result.unwrap_err();
                assert!(!format!("{error:?} {error}").contains("test-secret"));
            }
            fixture.await.unwrap();
        }
    }
}
