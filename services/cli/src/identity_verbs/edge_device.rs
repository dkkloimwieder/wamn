//! Issue device credentials locally without sending the private key to control.

use std::{
    fs::{self, OpenOptions},
    io::{ErrorKind, Write as _},
    os::unix::fs::{OpenOptionsExt as _, PermissionsExt as _},
    path::{Path, PathBuf},
};

use anyhow::{Context as _, ensure};
use clap::{Args, Subcommand};
use serde_json::json;
use wamn_routes::host_wire::EdgeDeviceCreateResult;

use super::{ControlHost, ServiceArgs, project_coordinate};

#[derive(Debug, Subcommand)]
pub enum Command {
    /// Save a new token and NATS credentials in an existing directory.
    Create(Create),
    /// Disable the service user and disconnect the device.
    Revoke(Device),
    /// Allow an application to call the device.
    AllowApp(App),
    /// Remove an application's permission to call the device.
    RemoveApp(App),
}

#[derive(Debug, Args)]
pub struct Create {
    #[command(flatten)]
    service: ServiceArgs,
    #[arg(long)]
    output_dir: PathBuf,
    #[arg(long)]
    allow_app: Vec<wamn_registry::AppName>,
}

#[derive(Debug, Args)]
pub struct Device {
    #[arg(long)]
    project: wamn_registry::ProjectId,
    #[arg(long)]
    env: PathBuf,
    #[arg(long)]
    name: String,
}

#[derive(Debug, Args)]
pub struct App {
    #[command(flatten)]
    device: Device,
    #[arg(long)]
    app: wamn_registry::AppName,
}

impl App {
    async fn change(self, operation: &str) -> anyhow::Result<()> {
        let target = project_coordinate(&self.device.env, self.device.project)?;
        let request = json!({
            "project": target.project, "env": target.env,
            "name": self.device.name, "app": self.app,
        });
        ControlHost::for_org_from_env(&target.org)?
            .call(operation, &request)
            .await?;
        Ok(())
    }
}

impl Command {
    pub async fn run(self) -> anyhow::Result<()> {
        match self {
            Self::Create(args) => {
                let files = Files::new(&args.output_dir, &args.service.name)?;
                let (host, mut request) = args.service.request()?;
                let key = nkeys::KeyPair::new_user();
                request["allowed_apps"] = json!(args.allow_app);
                request["public_key"] = key.public_key().into();
                let reply = host.call("edge_device.create", &request).await?;
                let result: EdgeDeviceCreateResult = serde_json::from_value(reply)
                    .map_err(|_| anyhow::anyhow!("invalid edge device response"))?;
                let creds = wamn_identity::nats::credentials(&result.jwt, &key)?;
                files
                    .write(&result.service.token, &creds)
                    .context("could not save device credentials, run the command again")?;
                println!(
                    "principal_id={} pat={} creds={}",
                    result.service.principal_id,
                    files.pat.display(),
                    files.creds.display()
                );
            }
            Self::AllowApp(args) => args.change("connection_app.grant").await?,
            Self::RemoveApp(args) => args.change("connection_app.revoke").await?,
            Self::Revoke(args) => {
                let target = project_coordinate(&args.env, args.project)?;
                ControlHost::for_org_from_env(&target.org)?
                    .call(
                        "edge_device.revoke",
                        &json!({"project":target.project, "env":target.env, "name":args.name}),
                    )
                    .await?;
            }
        }
        Ok(())
    }
}

struct Files {
    pat: PathBuf,
    creds: PathBuf,
}

impl Files {
    fn new(directory: &Path, name: &str) -> anyhow::Result<Self> {
        ensure!(
            wamn_registry::identifiers::api_service_name_is_valid(name),
            "invalid device name"
        );
        ensure!(directory.is_dir(), "device output directory does not exist");
        let files = Self {
            pat: directory.join(format!("{name}.pat")),
            creds: directory.join(format!("{name}.creds")),
        };
        for path in [&files.pat, &files.creds] {
            match path.symlink_metadata() {
                Ok(_) => anyhow::bail!("refusing to replace {}", path.display()),
                Err(error) if error.kind() == ErrorKind::NotFound => (),
                Err(error) => return Err(error.into()),
            }
        }
        Ok(files)
    }

    fn write(&self, token: &str, credentials: &str) -> anyhow::Result<()> {
        write_new(&self.pat, token)?;
        if let Err(error) = write_new(&self.creds, credentials) {
            fs::remove_file(&self.pat).context("remove incomplete device token output")?;
            return Err(error.into());
        }
        Ok(())
    }
}

fn write_new(path: &Path, content: &str) -> std::io::Result<()> {
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)?;
    if let Err(error) = file
        .set_permissions(fs::Permissions::from_mode(0o600))
        .and_then(|()| file.write_all(content.as_bytes()))
        .and_then(|()| file.sync_all())
    {
        fs::remove_file(path)?;
        return Err(error);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::Files;
    use std::{
        fs,
        os::unix::fs::{PermissionsExt as _, symlink},
    };

    #[test]
    fn private_files_are_never_replaced() -> anyhow::Result<()> {
        let directory = tempfile::tempdir()?;
        let dir = directory.path();
        assert!(Files::new(dir, "../escape").is_err());
        assert!(Files::new(&dir.join("absent"), "printer").is_err());
        let files = Files::new(dir, "printer")?;
        files.write("first", "second")?;
        for (extension, expected) in [("pat", "first"), ("creds", "second")] {
            let path = dir.join(format!("printer.{extension}"));
            assert_eq!(path.metadata()?.permissions().mode() & 0o777, 0o600);
            let content_matches = fs::read_to_string(path)? == expected;
            assert!(content_matches);
        }
        assert!(Files::new(dir, "printer").is_err());
        assert!(files.write("other", "other").is_err());
        let unchanged = fs::read_to_string(&files.pat)? == "first";
        assert!(unchanged);
        Ok(())
    }

    #[test]
    fn second_path_collision_removes_only_the_new_file() -> anyhow::Result<()> {
        let directory = tempfile::tempdir()?;
        let files = Files::new(directory.path(), "printer")?;
        symlink("missing", &files.creds)?;
        assert!(Files::new(directory.path(), "printer").is_err());
        assert!(files.write("first", "second").is_err());
        assert!(!files.pat.try_exists()?);
        assert!(files.creds.is_symlink());
        Ok(())
    }
}
