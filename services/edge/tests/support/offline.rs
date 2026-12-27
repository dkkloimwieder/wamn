//! A platform login for an edge that stays offline.
use super::login;
use std::os::unix::fs::OpenOptionsExt as _;
use std::path::Path;

/// The `[platform]` section that a component with topic messages needs. Nothing listens at the address.
pub fn platform(directory: &Path) -> String {
    let creds = directory.join("platform.creds");
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(&creds)
        .expect("create the login file");
    login::operator(&mut file).expect("write the login file");
    format!(
        r#"
[platform]
url = "wss://127.0.0.1:1"
creds_file = "{}"
"#,
        creds.display()
    )
}
