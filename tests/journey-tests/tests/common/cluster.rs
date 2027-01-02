//! Cluster access and command helpers for journey tests.

use std::path::Path;
use std::time::Duration;

use anyhow::{Context as _, ensure};
use k8s_openapi::api::core::v1::Pod;
use kube::Api;
use kube::api::AttachParams;
use kube::config::{KubeConfigOptions, Kubeconfig};
use sqlx::ConnectOptions as _;
use sqlx::postgres::{PgConnectOptions, PgSslMode};
use tokio::io::AsyncReadExt as _;
use tokio::time::timeout;
use wamn_registry::OrgId;

pub(crate) use super::cluster_support::{OUTPUTS, SYSTEM_DATABASE};
use super::cluster_support::{
    Outputs, PLATFORM, PortForward, SYSTEM_CLUSTER, secret_key, system_primary_pod,
};

pub(crate) mod pooler;

pub(crate) const COMMAND_DEADLINE: Duration = Duration::from_mins(20);
pub(super) const EXEC_DEADLINE: Duration = Duration::from_mins(2);

/// The installed kind platform and a Kubernetes client on its recorded context.
pub(crate) struct Cluster {
    pub outputs: Outputs,
    pub client: kube::Client,
    pub observer_password: String,
}

impl Cluster {
    /// Read the outputs file. A missing file or entry fails.
    pub async fn load(root: &Path) -> anyhow::Result<Self> {
        let path = root.join(OUTPUTS).join("cluster.json");
        let outputs: Outputs =
            serde_json::from_slice(&std::fs::read(&path).with_context(|| {
                format!("read {}; run cargo xtask journey-cluster", path.display())
            })?)
            .with_context(|| format!("decode {}", path.display()))?;
        for file in [
            &outputs.kubeconfig,
            &outputs.bundle,
            &outputs.wamn,
            &outputs.xtask,
            &outputs.registry_auth_file,
            &outputs.observer_password_file,
            &outputs.platform_values_file,
        ] {
            ensure!(
                file.exists(),
                "journey-cluster output {} is absent",
                file.display()
            );
        }
        let kubeconfig = Kubeconfig::read_from(&outputs.kubeconfig)?;
        ensure!(
            kubeconfig.current_context.as_deref() == Some(outputs.context.as_str()),
            "the journey kubeconfig must select context {}",
            outputs.context
        );
        let config = kube::Config::from_custom_kubeconfig(
            kubeconfig,
            &KubeConfigOptions {
                context: Some(outputs.context.clone()),
                ..KubeConfigOptions::default()
            },
        )
        .await?;
        let client = kube::Client::try_from(config)?;
        let observer_password = std::fs::read_to_string(&outputs.observer_password_file)
            .with_context(|| format!("read {}", outputs.observer_password_file.display()))?;
        ensure!(
            !observer_password.is_empty(),
            "the journey observer password file is empty"
        );
        Ok(Self {
            outputs,
            client,
            observer_password,
        })
    }

    /// A `wamn` child with the cluster inputs and no control session.
    pub fn command(&self) -> std::process::Command {
        let outputs = &self.outputs;
        let mut command = std::process::Command::new(&outputs.wamn);
        command
            .env("KUBECONFIG", &outputs.kubeconfig)
            .env_remove("WAMN_REGISTRY_AUTH_FILE")
            .env_remove("WAMN_REGISTRY")
            .env_remove("WAMN_CONTROL_URL")
            .env_remove("WAMN_TOKEN")
            .env_remove("WAMN_RELEASE_CHART");
        command
    }

    pub fn operator_command(&self) -> std::process::Command {
        let mut command = self.command();
        command.env("WAMN_REGISTRY_AUTH_FILE", &self.outputs.registry_auth_file);
        command
    }

    /// Prepare operator inputs before the product creates the org or environment.
    pub async fn prepare_inputs(&self, target: &str) -> anyhow::Result<()> {
        let mut command = std::process::Command::new(&self.outputs.xtask);
        command
            .args(["journey-inputs", target])
            .env("KUBECONFIG", &self.outputs.kubeconfig);
        run(command).await.map(drop)
    }

    /// Prepare the org creation command and return the unique owner's email.
    pub fn org_create_command(&self, org: &OrgId) -> (std::process::Command, String) {
        let email = format!("owner-{org}@example.com");
        let mut command = self.operator_command();
        command.args(["org", "create", org.as_str(), "--owner", &email]);
        (command, email)
    }

    /// Prepare the env provisioning command.
    pub fn env_create_command(&self, file: &Path) -> std::process::Command {
        let mut command = self.operator_command();
        command.args(["env", "create", "--env"]).arg(file);
        command
    }

    /// Connect to the system database with the read-only observer login.
    pub async fn observe_system(&self) -> anyhow::Result<Observed> {
        let pods = Api::<Pod>::namespaced(self.client.clone(), PLATFORM);
        let primary = system_primary_pod(&pods).await?;
        let ca = secret_key(
            &self.client,
            PLATFORM,
            &format!("{SYSTEM_CLUSTER}-server-tls"),
            "ca.crt",
        )
        .await?;
        let outputs = &self.outputs;
        self.observe(
            PLATFORM,
            &primary,
            SYSTEM_DATABASE,
            &ca,
            &outputs.observer_role,
            &self.observer_password,
        )
        .await
    }

    /// Connect to `database` on PostgreSQL port 5432 of `pod`, through a port-forward, as `role`.
    pub async fn observe(
        &self,
        namespace: &str,
        pod: &str,
        database: &str,
        server_ca: &[u8],
        role: &str,
        password: &str,
    ) -> anyhow::Result<Observed> {
        let forward =
            PortForward::start(Api::namespaced(self.client.clone(), namespace), pod, 5432).await?;
        let connection = PgConnectOptions::new()
            .host("127.0.0.1")
            .port(forward.address.port())
            .ssl_mode(PgSslMode::VerifyCa)
            .ssl_root_cert_from_pem(server_ca.to_vec())
            .username(role)
            .password(password)
            .database(database)
            .connect()
            .await
            .with_context(|| format!("connect to {database} on {namespace}/{pod} as {role}"))?;
        Ok(Observed {
            connection,
            _forward: forward,
        })
    }
}

/// A read-only database session. The port-forward closes with it.
pub(crate) struct Observed {
    pub connection: sqlx::PgConnection,
    _forward: PortForward,
}

pub(crate) async fn exec<const N: usize>(
    pods: &Api<Pod>,
    pod: &str,
    params: &AttachParams,
    command: [&str; N],
) -> anyhow::Result<String> {
    timeout(EXEC_DEADLINE, async {
        let mut process = pods.exec(pod, command, params).await?;
        let mut stdout = process.stdout().context("command output")?;
        let mut stderr = process.stderr().context("command diagnostics")?;
        let status = process.take_status().context("command status")?;
        let (mut output, mut diagnostics) = (String::new(), String::new());
        tokio::try_join!(
            stdout.read_to_string(&mut output),
            stderr.read_to_string(&mut diagnostics),
        )?;
        process.join().await?;
        let status = status.await.context("the command has no exit status")?;
        ensure!(
            status.status.as_deref() == Some("Success"),
            "{command:?} in {pod} failed: {} {diagnostics}",
            status.message.unwrap_or_default()
        );
        Ok(output)
    })
    .await
    .with_context(|| {
        let program = command.first().copied().unwrap_or_default();
        format!("{program} in {pod} exceeded {EXEC_DEADLINE:?}")
    })?
}

pub(crate) async fn run(command: std::process::Command) -> anyhow::Result<String> {
    run_with_deadline(command, COMMAND_DEADLINE).await
}

pub(crate) async fn run_with_deadline(
    command: std::process::Command,
    deadline: Duration,
) -> anyhow::Result<String> {
    let mut command = tokio::process::Command::from(command);
    let output = timeout(deadline, command.kill_on_drop(true).output())
        .await
        .with_context(|| {
            let command = command.as_std();
            let program = command.get_program().to_string_lossy();
            let mut args = command.get_args();
            let action = args.next().unwrap_or_default().to_string_lossy();
            let action = if matches!(action.as_ref(), "env" | "org" | "workflow")
                && let Some(subcommand) = args.next()
            {
                format!("{action} {}", subcommand.to_string_lossy()).into()
            } else {
                action
            };
            format!("{program} {action} exceeded {deadline:?}")
        })??;
    ensure!(
        output.status.success(),
        "{:?} failed: {}{}",
        command.as_std().get_args().collect::<Vec<_>>(),
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(String::from_utf8(output.stdout)?)
}
