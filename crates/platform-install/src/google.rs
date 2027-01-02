//! Create missing Google resources using the operator's login.

use std::{io::ErrorKind, path::PathBuf, process::Stdio, time::Duration};

use anyhow::{Context as _, ensure};
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use tokio::{process::Command, time::timeout};
use wamn_key::{KEY_RING, PLATFORM_KEY};
use wamn_kubernetes::deployment_components::{BackupStorage, PlatformBackup};
use wamn_registry::{EnvName, OrgId, name};

use crate::{install::resolve_bucket, org::field, org_install::PLATFORM};

pub(crate) struct Gcloud {
    program: PathBuf,
}

impl Default for Gcloud {
    fn default() -> Self {
        Self {
            program: "gcloud".into(),
        }
    }
}

struct Project<'a> {
    id: &'a str,
    number: &'a str,
    region: &'a str,
}

impl<'a> Project<'a> {
    fn new(gcp: &'a Value, region: &'a str) -> anyhow::Result<Self> {
        let number = field(gcp, "projectNumber")?;
        ensure!(
            !number.starts_with('0') && number.bytes().all(|b| b.is_ascii_digit()),
            "invalid gcp.projectNumber"
        );
        Ok(Self {
            id: field(gcp, "projectId")?,
            number,
            region,
        })
    }

    fn check_reference(&self, name: &str, found: &Value, expected: &str) -> anyhow::Result<()> {
        let numbered = expected.replacen(
            &format!("projects/{}/", self.id),
            &format!("projects/{}/", self.number),
            1,
        );
        if found == &json!([numbered]) {
            return Ok(());
        }
        check(name, found, &json!([expected]))
    }

    fn member(&self, namespace: &str, account: &str) -> String {
        format!(
            "principal://iam.googleapis.com/projects/{}/locations/global/workloadIdentityPools/{}.svc.id.goog/subject/ns/{namespace}/sa/{account}",
            self.number, self.id
        )
    }
}

fn google_inputs(inputs: &Value) -> anyhow::Result<Value> {
    serde_json::from_str(
        field(inputs, "gcp")
            .context("wamn-org-inputs lacks gcp, run wamn platform deploy first")?,
    )
    .context("decode gcp from wamn-org-inputs")
}

fn gcp_field<'a>(gcp: &'a Value, key: &str) -> anyhow::Result<&'a str> {
    field(gcp, key)
        .with_context(|| format!("wamn-org-inputs lacks gcp.{key}, run wamn platform deploy first"))
}

pub(crate) fn push_identity(inputs: &Value) -> anyhow::Result<Value> {
    let gcp = google_inputs(inputs)?;
    let project = gcp_field(&gcp, "projectId")?;
    let zone = gcp_field(&gcp, "zone")?;
    let cluster = gcp_field(&gcp, "clusterName")?;
    Ok(json!({
        "project": project,
        "cluster_issuer": format!("https://container.googleapis.com/v1/projects/{project}/locations/{zone}/clusters/{cluster}"),
    }))
}

fn check(name: &str, found: &Value, expected: &Value) -> anyhow::Result<()> {
    ensure!(
        found == expected,
        "{name} found {found}, expected {expected}"
    );
    Ok(())
}

async fn wait_for_certificate(
    name: &str,
    mut read: impl AsyncFnMut() -> anyhow::Result<Value>,
    invitation: impl Future<Output = anyhow::Result<()>>,
) -> anyhow::Result<()> {
    let wait = async {
        let mut announced = false;
        loop {
            let certificate = read().await?;
            let managed = &certificate["managed"];
            match field(managed, "state")? {
                "ACTIVE" => return Ok(()),
                "FAILED" => anyhow::bail!(
                    "certificate {name} failed, provisioningIssue {}, authorizationAttemptInfo {}. Correct the cause first, then delete map entry {name} in the certificate map, then delete certificate {name}, then run the same command again",
                    managed["provisioningIssue"],
                    managed["authorizationAttemptInfo"]
                ),
                _ if !announced => {
                    eprintln!("Waiting for certificate {name}. Google can take up to 60 minutes.");
                    announced = true;
                }
                _ => {}
            }
            tokio::time::sleep(Duration::from_secs(30)).await;
        }
    };
    timeout(Duration::from_hours(1), wait)
        .await
        .with_context(|| {
            format!(
                "certificate {name} was not active after 60 minutes, run the same command again"
            )
        })??;
    invitation.await
}

impl Gcloud {
    pub(crate) async fn invite_when_ready(
        &self,
        inputs: &Value,
        org: &OrgId,
        invitation: impl Future<Output = anyhow::Result<()>>,
    ) -> anyhow::Result<()> {
        if inputs["provider"] != "gcp" {
            return invitation.await;
        }
        let gcp = google_inputs(inputs)?;
        let project = field(&gcp, "projectId")?;
        let name = format!("org-{org}");
        wait_for_certificate(
            &name,
            async || {
                self.read(
                    project,
                    &["certificate-manager", "certificates", "describe", &name],
                )
                .await
            },
            invitation,
        )
        .await
    }

    async fn named(
        &self,
        project: &str,
        args: &[&str],
        name: &str,
    ) -> anyhow::Result<Option<Value>> {
        let resources: Vec<Value> = self.read(project, args).await?;
        Ok(resources
            .into_iter()
            .find(|resource| resource["name"] == name))
    }

    pub(crate) async fn org(&self, inputs: &Value, org: &OrgId) -> anyhow::Result<()> {
        if inputs["provider"] != "gcp" {
            return Ok(());
        }
        let gcp = google_inputs(inputs)?;
        let project = Project::new(&gcp, field(&gcp, "region")?)?;
        let zone = gcp_field(&gcp, "dnsZone")?;
        let map = gcp_field(&gcp, "certificateMap")?;
        let address = gcp_field(&gcp, "address")?;
        let domain = name::org_host(org, &field(inputs, "base")?.parse()?);
        let wildcard = format!("*.{domain}");
        let name = format!("org-{org}");
        let id = project.id;
        let global = format!("projects/{id}/locations/global");
        let authorization = format!("{global}/dnsAuthorizations/{name}");
        let list = ["certificate-manager", "dns-authorizations", "list"];
        let auth = if let Some(auth) = self.named(id, &list, &authorization).await? {
            auth
        } else {
            self.run(
                id,
                &[
                    "certificate-manager",
                    "dns-authorizations",
                    "create",
                    &name,
                    "--domain",
                    &domain,
                ],
            )
            .await?;
            self.named(id, &list, &authorization)
                .await?
                .with_context(|| format!("missing {authorization} after creation"))?
        };
        check(&authorization, &auth["domain"], &json!(domain))?;
        let record = &auth["dnsResourceRecord"];
        check(&authorization, &record["type"], &json!("CNAME"))?;
        self.record(
            id,
            zone,
            field(record, "name")?,
            "CNAME",
            field(record, "data")?,
        )
        .await?;

        let certificate = format!("{global}/certificates/{name}");
        if let Some(found) = self
            .named(
                id,
                &["certificate-manager", "certificates", "list"],
                &certificate,
            )
            .await?
        {
            if let Some(scope) = found.get("scope") {
                check(&certificate, scope, &json!("DEFAULT"))?;
            }
            let managed = &found["managed"];
            check(&certificate, &managed["domains"], &json!([wildcard]))?;
            project.check_reference(&certificate, &managed["dnsAuthorizations"], &authorization)?;
        } else {
            self.run(
                id,
                &[
                    "certificate-manager",
                    "certificates",
                    "create",
                    &name,
                    "--domains",
                    &wildcard,
                    "--dns-authorizations",
                    &name,
                ],
            )
            .await?;
        }

        let entry = format!("{global}/certificateMaps/{map}/certificateMapEntries/{name}");
        if let Some(found) = self
            .named(
                id,
                &[
                    "certificate-manager",
                    "maps",
                    "entries",
                    "list",
                    "--map",
                    map,
                ],
                &entry,
            )
            .await?
        {
            check(&entry, &found["hostname"], &json!(wildcard))?;
            project.check_reference(&entry, &found["certificates"], &certificate)?;
        } else {
            self.run(
                id,
                &[
                    "certificate-manager",
                    "maps",
                    "entries",
                    "create",
                    &name,
                    "--map",
                    map,
                    "--hostname",
                    &wildcard,
                    "--certificates",
                    &name,
                ],
            )
            .await?;
        }
        let reserved: Value = self
            .read(
                id,
                &["compute", "addresses", "describe", address, "--global"],
            )
            .await?;
        let ip = field(&reserved, "address")?;
        for host in [domain, wildcard] {
            self.record(id, zone, &format!("{host}."), "A", ip).await?;
        }
        self.registry(&project, field(inputs, "registry")?, org, org.as_str())
            .await
    }

    async fn record(
        &self,
        project: &str,
        zone: &str,
        name: &str,
        record_type: &str,
        data: &str,
    ) -> anyhow::Result<()> {
        let records: Vec<Value> = self
            .read(
                project,
                &["dns", "record-sets", "list", "--zone", zone, "--name", name],
            )
            .await?;
        let mut exists = false;
        for record in records.iter().filter(|r| r["name"] == name) {
            if record_type == "A" && record["type"] != "A" && record["type"] != "CNAME" {
                continue;
            }
            check(name, &record["type"], &json!(record_type))?;
            check(name, &record["ttl"], &json!(300))?;
            check(name, &record["rrdatas"], &json!([data]))?;
            exists = true;
        }
        if !exists {
            self.run(
                project,
                &[
                    "dns",
                    "record-sets",
                    "create",
                    name,
                    "--zone",
                    zone,
                    "--type",
                    record_type,
                    "--ttl",
                    "300",
                    "--rrdatas",
                    data,
                ],
            )
            .await?;
        }
        Ok(())
    }

    pub(crate) async fn platform(&self, inputs: &Value, overrides: &Value) -> anyhow::Result<()> {
        if inputs["provider"] != "gcp" {
            return Ok(());
        }
        let gcp = &inputs["gcp"];
        let (region, _) = field(gcp, "zone")?
            .rsplit_once('-')
            .context("invalid gcp.zone")?;
        let project = Project::new(gcp, region)?;
        let encryption = &inputs["identity"]["oauthEncryption"];
        if encryption["provider"] == "gcp" {
            self.key(
                encryption,
                PLATFORM_KEY,
                &[project.member(PLATFORM, "identity")],
            )
            .await?;
        }
        if inputs["postgres"]["backup"]["provider"] == "gcs" {
            let bucket = field(&overrides["systemDatabase"], "bucket")?;
            self.bucket(
                &project,
                bucket,
                project.member(PLATFORM, "wamn-system-database"),
            )
            .await?;
        }
        Ok(())
    }

    pub(crate) async fn environment(
        &self,
        inputs: &Value,
        encryption: &Value,
        org: &OrgId,
        env: &EnvName,
    ) -> anyhow::Result<()> {
        if inputs["provider"] != "gcp" {
            return Ok(());
        }
        let gcp = google_inputs(inputs)?;
        let project = Project::new(&gcp, field(&gcp, "region")?)?;
        let namespace = name::env_key(org, env);
        if encryption["provider"] == "gcp" {
            self.key(
                encryption,
                &namespace,
                &[
                    project.member(org.as_str(), &name::control_service_account(org)),
                    project.member(&namespace, &name::env_service_account(org, env)),
                ],
            )
            .await?;
        }
        if let Some(value) = inputs.get("postgresBackup") {
            let backup: PlatformBackup =
                serde_json::from_str(value.as_str().context("expected postgresBackup JSON")?)
                    .context("decode postgresBackup from wamn-org-inputs")?;
            if matches!(backup.storage, BackupStorage::Gcs {}) {
                let bucket = resolve_bucket(&backup, &Value::Null, &namespace)?;
                self.bucket(
                    &project,
                    &bucket,
                    project.member(&namespace, name::DATABASE_ACCOUNT),
                )
                .await?;
            }
        }
        self.registry(&project, field(inputs, "registry")?, org, &namespace)
            .await
    }

    async fn registry(
        &self,
        project: &Project<'_>,
        registry: &str,
        org: &OrgId,
        namespace: &str,
    ) -> anyhow::Result<()> {
        let Some(repo) = wamn_registry::artifact_registry(registry) else {
            eprintln!(
                "Skipping registry read access for {registry}, which is outside Artifact Registry."
            );
            return Ok(());
        };
        let member = format!(
            "principalSet://iam.googleapis.com/projects/{}/locations/global/workloadIdentityPools/{}.svc.id.goog/namespace/{namespace}",
            project.number, project.id
        );
        let resources = ["artifacts", "repositories"];
        let reader = (member.as_str(), "roles/artifactregistry.reader");
        self.access(
            repo.project,
            resources,
            &[repo.repository, "--location", repo.location],
            [reader],
        )
        .await?;

        let repository = wamn_registry::org_repository(org);
        ensure!(
            repository != repo.repository,
            "the platform repository {repository} has the name of the org repository"
        );
        let target = [repository.as_str(), "--location", repo.location];
        if namespace != org.as_str() {
            return self
                .access(repo.project, resources, &target, [reader])
                .await;
        }
        self.org_repository(&repo, &repository).await?;
        let publisher = project.member(namespace, &name::publish_service_account(org));
        self.access(
            repo.project,
            resources,
            &target,
            [reader, (&publisher, "roles/artifactregistry.writer")],
        )
        .await
    }

    async fn org_repository(
        &self,
        repo: &wamn_registry::ArtifactRegistry<'_>,
        repository: &str,
    ) -> anyhow::Result<()> {
        let name = format!(
            "projects/{}/locations/{}/repositories/{repository}",
            repo.project, repo.location
        );
        let list = [
            "artifacts",
            "repositories",
            "list",
            "--location",
            repo.location,
        ];
        if let Some(found) = self.named(repo.project, &list, &name).await? {
            check(
                &format!("{name} format"),
                &found["format"],
                &json!("DOCKER"),
            )?;
            check(
                &format!("{name} mode"),
                &found["mode"],
                &json!("STANDARD_REPOSITORY"),
            )?;
            if let Some(immutable) = found["dockerConfig"].get("immutableTags") {
                check(
                    &format!("{name} dockerConfig.immutableTags"),
                    immutable,
                    &json!(false),
                )?;
            }
        } else {
            self.run(
                repo.project,
                &[
                    "artifacts",
                    "repositories",
                    "create",
                    repository,
                    "--location",
                    repo.location,
                    "--repository-format",
                    "docker",
                ],
            )
            .await?;
        }
        Ok(())
    }

    async fn run(&self, project: &str, args: &[&str]) -> anyhow::Result<Vec<u8>> {
        let mut command = Command::new(&self.program);
        command
            .args(args)
            .args(["--project", project, "--quiet", "--format=json"])
            .stdin(Stdio::null())
            .kill_on_drop(true);
        let output = timeout(Duration::from_secs(120), command.output())
            .await
            .with_context(|| format!("gcloud {} timed out after two minutes", args.join(" ")))?
            .map_err(|error| {
                let message = match error.kind() {
                    ErrorKind::NotFound => "gcloud is not installed or missing from PATH",
                    _ => "run gcloud",
                };
                anyhow::Error::new(error).context(message)
            })?;
        ensure!(
            output.status.success(),
            "gcloud {} failed ({}): {}",
            args.join(" "),
            output.status,
            String::from_utf8_lossy(&output.stderr).trim()
        );
        Ok(output.stdout)
    }

    async fn read<T: DeserializeOwned>(&self, project: &str, args: &[&str]) -> anyhow::Result<T> {
        serde_json::from_slice(&self.run(project, args).await?)
            .with_context(|| format!("decode JSON from gcloud {}", args.join(" ")))
    }

    async fn key(&self, encryption: &Value, key: &str, members: &[String]) -> anyhow::Result<()> {
        let project = field(encryption, "project")?;
        let region = field(encryption, "region")?;
        let ring = format!("projects/{project}/locations/{region}/keyRings/{KEY_RING}");
        let rings: Vec<Value> = self
            .read(project, &["kms", "keyrings", "list", "--location", region])
            .await?;
        if !rings.iter().any(|r| r["name"] == ring) {
            self.run(
                project,
                &["kms", "keyrings", "create", KEY_RING, "--location", region],
            )
            .await?;
        }

        let keys: Vec<Value> = self
            .read(
                project,
                &[
                    "kms",
                    "keys",
                    "list",
                    "--keyring",
                    KEY_RING,
                    "--location",
                    region,
                ],
            )
            .await?;
        let name = format!("{ring}/cryptoKeys/{key}");
        if let Some(found) = keys.iter().find(|k| k["name"] == name) {
            ensure!(
                found["purpose"] == "ENCRYPT_DECRYPT" && found["primary"]["state"] == "ENABLED",
                "{name} requires purpose ENCRYPT_DECRYPT and primary.state ENABLED, found {} and {}",
                found["purpose"],
                found["primary"]["state"]
            );
        } else {
            self.run(
                project,
                &[
                    "kms",
                    "keys",
                    "create",
                    key,
                    "--keyring",
                    KEY_RING,
                    "--location",
                    region,
                    "--purpose",
                    "encryption",
                ],
            )
            .await?;
        }
        self.access(
            project,
            ["kms", "keys"],
            &[key, "--keyring", KEY_RING, "--location", region],
            members.iter().map(|member| {
                (
                    member.as_str(),
                    "roles/cloudkms.cryptoKeyEncrypterDecrypter",
                )
            }),
        )
        .await
    }

    async fn bucket(
        &self,
        project: &Project<'_>,
        bucket: &str,
        member: String,
    ) -> anyhow::Result<()> {
        let url = format!("gs://{bucket}");
        let buckets: Vec<Value> = self
            .read(project.id, &["storage", "buckets", "list", "--raw"])
            .await?;
        let found = if let Some(found) = buckets.into_iter().find(|b| b["name"] == bucket) {
            found
        } else {
            let create = self
                .run(
                    project.id,
                    &[
                        "storage",
                        "buckets",
                        "create",
                        &url,
                        "--location",
                        project.region,
                        "--uniform-bucket-level-access",
                        "--public-access-prevention",
                        "--soft-delete-duration=30d",
                    ],
                )
                .await;
            match self
                .read(
                    project.id,
                    &["storage", "buckets", "describe", &url, "--raw"],
                )
                .await
            {
                Ok(found) => found,
                Err(error) => {
                    create.with_context(|| {
                        format!("{url} may belong to another project, describe failed: {error:#}")
                    })?;
                    return Err(error);
                }
            }
        };
        check_bucket(project, bucket, &found)?;
        // Barman reads the bucket itself before it archives, which needs storage.buckets.get.
        self.access(
            project.id,
            ["storage", "buckets"],
            &[&url],
            [
                (member.as_str(), "roles/storage.objectUser"),
                (member.as_str(), "roles/storage.legacyBucketReader"),
            ],
        )
        .await
    }

    async fn access<'a>(
        &self,
        project: &str,
        [service, resource]: [&str; 2],
        target: &[&str],
        grants: impl IntoIterator<Item = (&'a str, &'a str)>,
    ) -> anyhow::Result<()> {
        let mut args = vec![service, resource, "get-iam-policy"];
        args.extend_from_slice(target);
        let policy: Value = self.read(project, &args).await?;
        args[2] = "add-iam-policy-binding";
        for (member, role) in grants {
            if policy["bindings"].as_array().is_some_and(|bindings| {
                bindings.iter().any(|b| {
                    b["role"] == role
                        && b.get("condition").is_none()
                        && b["members"]
                            .as_array()
                            .is_some_and(|m| m.iter().any(|v| v == member))
                })
            }) {
                continue;
            }
            args.truncate(3 + target.len());
            args.extend(["--member", member, "--role", role, "--condition=None"]);
            self.run(project, &args).await?;
        }
        Ok(())
    }
}

fn check_bucket(project: &Project<'_>, bucket: &str, found: &Value) -> anyhow::Result<()> {
    let iam = &found["iamConfiguration"];
    let mut differences = Vec::new();
    let mut compare = |setting: &str, value: &Value, expected: &str, matches: bool| {
        if !matches {
            differences.push(format!("{setting} found {value}, expected {expected}"));
        }
    };
    let number = &found["projectNumber"];
    compare(
        "projectNumber (bucket belongs to another project or gcp.projectNumber is wrong)",
        number,
        project.number,
        number == project.number
            || number
                .as_u64()
                .is_some_and(|n| n.to_string() == project.number),
    );
    let location = &found["location"];
    compare(
        "location",
        location,
        project.region,
        location
            .as_str()
            .is_some_and(|s| s.eq_ignore_ascii_case(project.region)),
    );
    let uniform = &iam["uniformBucketLevelAccess"]["enabled"];
    compare(
        "uniformBucketLevelAccess.enabled",
        uniform,
        "true",
        uniform == true,
    );
    let public = &iam["publicAccessPrevention"];
    compare(
        "publicAccessPrevention",
        public,
        "enforced",
        public == "enforced",
    );
    let retention = &found["softDeletePolicy"]["retentionDurationSeconds"];
    compare(
        "softDeletePolicy.retentionDurationSeconds",
        retention,
        "2592000",
        retention == "2592000" || retention == 2_592_000,
    );
    ensure!(
        differences.is_empty(),
        "bucket {bucket}: {}",
        differences.join(", ")
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, os::unix::fs::symlink};

    const STAND_IN: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/gcloud.sh");

    struct Operator {
        directory: tempfile::TempDir,
        cli: Gcloud,
    }

    impl Operator {
        fn new() -> anyhow::Result<Self> {
            let directory = tempfile::tempdir()?;
            let program = directory.path().join("operator");
            symlink(STAND_IN, &program)?;
            Ok(Self {
                directory,
                cli: Gcloud { program },
            })
        }

        fn file(&self, name: &str) -> PathBuf {
            self.directory.path().join(name)
        }

        fn calls(&self) -> anyhow::Result<String> {
            let path = self.file("calls");
            let calls = fs::read_to_string(&path)?;
            fs::write(path, "")?;
            Ok(calls)
        }

        async fn interrupted_after(permitted: usize) -> anyhow::Result<Self> {
            let op = Self::new()?;
            fs::write(op.file("remaining"), permitted.to_string())?;
            assert!(op.org().await.is_err());
            fs::remove_file(op.file("remaining"))?;
            Ok(op)
        }

        async fn org(&self) -> anyhow::Result<()> {
            self.cli.org(&registry_inputs(), &"acme".parse()?).await
        }

        async fn environment(&self) -> anyhow::Result<()> {
            let mut inputs = org_inputs();
            inputs["postgresBackup"] = json!({"provider":"gcs","bucketPrefix":"example"})
                .to_string()
                .into();
            self.cli
                .environment(&inputs, &encryption(), &"acme".parse()?, &"dev".parse()?)
                .await
        }

        async fn platform(&self, backup: &Value) -> anyhow::Result<()> {
            let inputs = json!({
                "provider":"gcp",
                "gcp":{"projectId":"sample","projectNumber":"123","zone":"west1-a"},
                "identity":{"oauthEncryption":encryption()},
                "postgres":{"backup":backup},
                "objectStore":{"egress":[{"cidr":"192.0.2.1/32","port":443}]}
            });
            let overrides = crate::install::infrastructure_overrides(&[], &inputs)?;
            self.cli.platform(&inputs, &overrides).await
        }
    }

    fn encryption() -> Value {
        json!({"provider":"gcp","project":"vault","region":"east1"})
    }

    fn writes(calls: &str) -> Vec<&str> {
        calls
            .lines()
            .filter(|line| {
                line.starts_with("certificate-manager maps entries create ")
                    || matches!(
                        line.split_whitespace().nth(2),
                        Some("create" | "add-iam-policy-binding")
                    )
            })
            .collect()
    }

    fn org_inputs() -> Value {
        json!({"provider":"gcp","base":"example.org","registry":"registry.example.org/test",
            "gcp":json!({"projectId":"sample","projectNumber":"123","region":"west1",
                "address":"edge","certificateMap":"web","dnsZone":"zone"}).to_string()})
    }

    fn registry_inputs() -> Value {
        let mut inputs = org_inputs();
        inputs["registry"] = "us-central1-docker.pkg.dev/images/apps/more".into();
        inputs
    }

    fn reader(repository: &str, namespace: &str) -> String {
        format!(
            "artifacts repositories add-iam-policy-binding {repository} --location us-central1 --member principalSet://iam.googleapis.com/projects/123/locations/global/workloadIdentityPools/sample.svc.id.goog/namespace/{namespace} --role roles/artifactregistry.reader --condition=None --project images --quiet --format=json"
        )
    }

    #[cfg(feature = "google-cloud")]
    #[tokio::test]
    #[ignore = "requires: bin:gcloud, env:WAMN_GOOGLE_ORG, env:WAMN_GOOGLE_ENV"]
    async fn google_cloud_org_and_registry() -> anyhow::Result<()> {
        use std::{env, os::unix::fs::PermissionsExt, path::Path};
        use wamn_test_infrastructure::containers::PLATFORM_CHART;

        let org = env::var("WAMN_GOOGLE_ORG")?.parse()?;
        let env = env::var("WAMN_GOOGLE_ENV")?.parse()?;
        let mut inputs: Value = serde_saphyr::from_slice(&fs::read(
            Path::new(PLATFORM_CHART).join("values-gcp.yaml"),
        )?)?;
        let mut gcp = inputs["gcp"].take();
        let gateway = inputs["edge"]["gateway"].take();
        if let Value::Object(settings) = gateway {
            gcp.as_object_mut().context("missing gcp")?.extend(settings);
        }
        let (region, _) = field(&gcp, "zone")?
            .rsplit_once('-')
            .context("invalid gcp.zone")?;
        gcp["region"] = region.into();
        inputs["base"] = inputs["platformDomain"].take();
        inputs["gcp"] = gcp.to_string().into();
        let directory = tempfile::tempdir()?;
        let program = directory.path().join("operator");
        let log = directory.path().join("writes");
        fs::write(&log, "")?;
        fs::write(
            &program,
            r#"#!/bin/sh
case "$3 $4" in
    create\ *|entries\ create|add-iam-policy-binding\ *) echo "gcloud $*" >> "${0%/*}/writes";;
esac
exec gcloud "$@"
"#,
        )?;
        fs::set_permissions(&program, fs::Permissions::from_mode(0o700))?;
        let cli = Gcloud { program };
        let apply = async || {
            cli.org(&inputs, &org).await?;
            cli.environment(&inputs, &Value::Null, &org, &env).await
        };
        let result = apply().await;
        print!("{}", fs::read_to_string(&log)?);
        result?;
        fs::write(&log, "")?;
        apply().await?;
        let repeated = fs::read_to_string(log)?;
        assert!(repeated.is_empty(), "{repeated}");
        Ok(())
    }

    #[tokio::test]
    async fn registry_read_access_for_each_namespace() -> anyhow::Result<()> {
        let op = Operator::new()?;
        let inputs = org_inputs();
        let org = "acme".parse()?;
        let env = "dev".parse()?;
        op.cli.org(&inputs, &org).await?;
        op.cli
            .environment(&inputs, &Value::Null, &org, &env)
            .await?;
        assert!(!op.calls()?.contains("artifacts"));

        let inputs = registry_inputs();
        op.cli.org(&inputs, &org).await?;
        op.calls()?;
        let apply = async || -> anyhow::Result<String> {
            op.cli.org(&inputs, &org).await?;
            op.cli
                .environment(&inputs, &Value::Null, &org, &env)
                .await?;
            op.calls()
        };
        assert_eq!(
            writes(&apply().await?),
            [reader("apps", "acme--dev"), reader("org-acme", "acme--dev")]
        );
        assert!(writes(&apply().await?).is_empty());
        for repository in ["apps", "org-acme"] {
            let path = op.file(&format!("{repository}.access"));
            let state = fs::read_to_string(&path)?;
            let (first, rest) = state.split_once('\n').unwrap();
            let mut conditional: Value = serde_json::from_str(first)?;
            conditional["condition"] = json!({"expression":"false"});
            fs::write(path, format!("{conditional}\n{rest}"))?;
            assert_eq!(writes(&apply().await?), [reader(repository, "acme")]);
        }
        Ok(())
    }

    #[tokio::test(start_paused = true)]
    async fn invites_only_after_activation() -> anyhow::Result<()> {
        let start = tokio::time::Instant::now();
        let mut states = ["PROVISIONING", "ACTIVE"].into_iter();
        let mut invited = false;
        wait_for_certificate(
            "org-acme",
            async || Ok(json!({"managed":{"state":states.next().unwrap()}})),
            async {
                assert_eq!(start.elapsed(), Duration::from_secs(30));
                invited = true;
                Ok(())
            },
        )
        .await?;
        assert!(invited);
        Ok(())
    }

    #[tokio::test(start_paused = true)]
    async fn failed_certificate_reports_google_details_without_inviting() {
        let start = tokio::time::Instant::now();
        let error = wait_for_certificate("org-acme", async || {
            Ok(json!({"managed":{"state":"FAILED","provisioningIssue":{"reason":"AUTHORIZATION_ISSUE"},
                "authorizationAttemptInfo":[{"failureReason":"CAA"}]}}))
        }, async { panic!("unexpected invitation") }).await.unwrap_err().to_string();
        for detail in [
            "AUTHORIZATION_ISSUE",
            "CAA",
            "delete map entry org-acme",
            "delete certificate org-acme",
        ] {
            assert!(error.contains(detail), "{error}");
        }
        assert!(start.elapsed().is_zero());
    }

    #[tokio::test(start_paused = true)]
    async fn certificate_timeout_allows_retry_without_inviting() {
        let start = tokio::time::Instant::now();
        let error = wait_for_certificate(
            "org-acme",
            async || Ok(json!({"managed":{"state":"PROVISIONING"}})),
            async { panic!("unexpected invitation") },
        )
        .await
        .unwrap_err()
        .to_string();
        assert!(error.contains("run the same command again"));
        assert_eq!(start.elapsed(), Duration::from_hours(1));
    }

    #[tokio::test]
    async fn org_resumes_after_each_write() -> anyhow::Result<()> {
        let op = Operator::new()?;
        op.org().await?;
        let calls = op.calls()?;
        assert!(!calls.contains("certificates describe"));
        let expected = writes(&calls);
        let flags = "--project sample --quiet --format=json";
        assert_eq!(
            expected,
            [
                format!(
                    "certificate-manager dns-authorizations create org-acme --domain acme.example.org {flags}"
                ),
                format!(
                    "dns record-sets create _acme-challenge.acme.example.org. --zone zone --type CNAME --ttl 300 --rrdatas token.example. {flags}"
                ),
                format!(
                    "certificate-manager certificates create org-acme --domains *.acme.example.org --dns-authorizations org-acme {flags}"
                ),
                format!(
                    "certificate-manager maps entries create org-acme --map web --hostname *.acme.example.org --certificates org-acme {flags}"
                ),
                format!(
                    "dns record-sets create acme.example.org. --zone zone --type A --ttl 300 --rrdatas 192.0.2.1 {flags}"
                ),
                format!(
                    "dns record-sets create *.acme.example.org. --zone zone --type A --ttl 300 --rrdatas 192.0.2.1 {flags}"
                ),
                reader("apps", "acme"),
                "artifacts repositories create org-acme --location us-central1 --repository-format docker --project images --quiet --format=json".into(),
                reader("org-acme", "acme"),
                "artifacts repositories add-iam-policy-binding org-acme --location us-central1 --member principal://iam.googleapis.com/projects/123/locations/global/workloadIdentityPools/sample.svc.id.goog/subject/ns/acme/sa/wamn-publish-acme --role roles/artifactregistry.writer --condition=None --project images --quiet --format=json".into(),
            ]
        );
        let records = op.file("record-sets");
        let state = fs::read_to_string(&records)?;
        fs::write(
            records,
            format!("{state}{{\"name\":\"acme.example.org.\",\"type\":\"TXT\"}}\n"),
        )?;
        op.org().await?;
        let calls = op.calls()?;
        assert!(!calls.contains("certificates describe"));
        assert!(writes(&calls).is_empty());
        for permitted in 1..=expected.len() {
            let op = Operator::interrupted_after(permitted).await?;
            op.org().await?;
            assert_eq!(writes(&op.calls()?), expected);
        }
        Ok(())
    }

    #[tokio::test]
    async fn org_stops_at_conflicting_resources() -> anyhow::Result<()> {
        for (file, permitted, path, wrong, expected) in [
            (
                "dns-authorizations",
                1,
                "/domain",
                json!("other.org"),
                "acme.example.org",
            ),
            ("record-sets", 2, "/type", json!("TXT"), "CNAME"),
            (
                "record-sets",
                2,
                "/rrdatas",
                json!(["other."]),
                "token.example.",
            ),
            ("certificates", 3, "/scope", json!("EDGE_CACHE"), "DEFAULT"),
            (
                "certificates",
                3,
                "/managed/domains",
                json!(["*.other.org"]),
                "*.acme.example.org",
            ),
            (
                "certificates",
                3,
                "/managed/dnsAuthorizations",
                json!(["projects/456/locations/global/dnsAuthorizations/org-acme"]),
                "projects/sample/locations/global/dnsAuthorizations/org-acme",
            ),
            (
                "entries",
                4,
                "/hostname",
                json!("*.other.org"),
                "*.acme.example.org",
            ),
            (
                "entries",
                4,
                "/certificates",
                json!(["projects/456/locations/global/certificates/org-acme"]),
                "projects/sample/locations/global/certificates/org-acme",
            ),
            ("record-sets", 5, "/type", json!("CNAME"), "A"),
            ("record-sets", 5, "/ttl", json!(60), "300"),
            (
                "record-sets",
                6,
                "/rrdatas",
                json!(["192.0.2.2"]),
                "192.0.2.1",
            ),
            ("repositories", 8, "/format", json!("MAVEN"), "DOCKER"),
            (
                "repositories",
                8,
                "/mode",
                json!("REMOTE_REPOSITORY"),
                "STANDARD_REPOSITORY",
            ),
            (
                "repositories",
                8,
                "/dockerConfig/immutableTags",
                json!(true),
                "false",
            ),
        ] {
            let op = Operator::interrupted_after(permitted).await?;
            op.calls()?;

            let file = op.file(file);
            let state = fs::read_to_string(&file)?;
            let mut rows: Vec<_> = state.lines().collect();
            let last = rows.last_mut().unwrap();
            let mut row: Value = serde_json::from_str(last)?;
            let found = wrong.to_string();
            let (parent, key) = path.rsplit_once('/').unwrap();
            row.pointer_mut(parent).unwrap()[key] = wrong;
            let changed = row.to_string();
            *last = &changed;
            fs::write(file, rows.join("\n"))?;
            let error = op.org().await.unwrap_err().to_string();
            assert!(
                error.contains(field(&row, "name")?)
                    && error.contains(&found)
                    && error.contains(expected),
                "{error}"
            );
            assert!(writes(&op.calls()?).is_empty());
        }
        Ok(())
    }

    #[tokio::test]
    async fn creates_only_missing_resources_and_unconditional_access() -> anyhow::Result<()> {
        let pool = "principal://iam.googleapis.com/projects/123/locations/global/workloadIdentityPools/sample.svc.id.goog/subject/ns";
        let kms = "--project vault --quiet --format=json";
        let storage = "--project sample --quiet --format=json";
        let op = Operator::new()?;
        op.environment().await?;
        let calls = op.calls()?;
        let key = "kms keys add-iam-policy-binding acme--dev --keyring wamn --location east1";
        let bucket = "storage buckets add-iam-policy-binding gs://example-acme--dev";
        let host = format!(
            "{key} --member {pool}/acme--dev/sa/wamn-host-acme--dev --role roles/cloudkms.cryptoKeyEncrypterDecrypter --condition=None {kms}"
        );
        let reader = format!(
            "{bucket} --member {pool}/acme--dev/sa/wamn-database --role roles/storage.legacyBucketReader --condition=None {storage}"
        );
        assert_eq!(
            writes(&calls),
            [
                &format!("kms keyrings create wamn --location east1 {kms}"),
                &format!(
                    "kms keys create acme--dev --keyring wamn --location east1 --purpose encryption {kms}"
                ),
                &format!(
                    "{key} --member {pool}/acme/sa/wamn-control-acme --role roles/cloudkms.cryptoKeyEncrypterDecrypter --condition=None {kms}"
                ),
                host.as_str(),
                &format!(
                    "storage buckets create gs://example-acme--dev --location west1 --uniform-bucket-level-access --public-access-prevention --soft-delete-duration=30d {storage}"
                ),
                &format!(
                    "{bucket} --member {pool}/acme--dev/sa/wamn-database --role roles/storage.objectUser --condition=None {storage}"
                ),
                reader.as_str(),
            ]
        );
        assert!(calls.contains(&format!(
            "storage buckets describe gs://example-acme--dev --raw {storage}"
        )));
        op.environment().await?;
        let calls = op.calls()?;
        let commands: Vec<_> = calls
            .lines()
            .map(|line| line.splitn(4, ' ').take(3).collect::<Vec<_>>().join(" "))
            .collect();
        assert_eq!(
            commands,
            [
                "kms keyrings list",
                "kms keys list",
                "kms keys get-iam-policy",
                "storage buckets list",
                "storage buckets get-iam-policy",
            ]
        );
        for resource in ["keys.access", "buckets.access"] {
            let path = op.file(resource);
            let state = fs::read_to_string(&path)?;
            let mut lines = state.lines();
            let first = lines.next().unwrap();
            let mut conditional: Value = serde_json::from_str(lines.next().unwrap())?;
            conditional["condition"] = json!({"expression":"false"});
            fs::write(path, format!("{first}\n{conditional}\n"))?;
        }
        op.environment().await?;
        assert_eq!(writes(&op.calls()?), [host, reader]);
        Ok(())
    }

    #[tokio::test]
    async fn platform_access_is_specific_to_identity_and_the_system_database() -> anyhow::Result<()>
    {
        let op = Operator::new()?;
        op.platform(&json!({"provider":"gcs","bucketPrefix":"example"}))
            .await?;
        let calls = op.calls()?;
        let mut grants = calls
            .lines()
            .filter(|line| line.contains("add-iam-policy-binding"));
        let key = grants.next().unwrap();
        assert!(key.starts_with("kms keys add-iam-policy-binding platform "));
        assert!(key.contains(
            "/ns/platform/sa/identity --role roles/cloudkms.cryptoKeyEncrypterDecrypter "
        ));
        for role in ["objectUser", "legacyBucketReader"] {
            let grant = grants.next().unwrap();
            assert!(
                grant.starts_with("storage buckets add-iam-policy-binding gs://example-platform ")
            );
            assert!(grant.contains(&format!(
                "/ns/platform/sa/wamn-system-database --role roles/storage.{role} "
            )));
        }
        assert!(grants.next().is_none());
        Ok(())
    }

    #[tokio::test]
    async fn rejects_an_unusable_key_before_granting_access() -> anyhow::Result<()> {
        let op = Operator::new()?;
        for (purpose, state) in [
            ("ASYMMETRIC_SIGN", "ENABLED"),
            ("ENCRYPT_DECRYPT", "DISABLED"),
        ] {
            fs::write(
                op.file("keys"),
                json!({
                    "name":"projects/vault/locations/east1/keyRings/wamn/cryptoKeys/acme--dev",
                    "purpose":purpose,"primary":{"state":state}
                })
                .to_string(),
            )?;
            assert!(op.environment().await.is_err());
            assert!(
                op.calls()?
                    .lines()
                    .last()
                    .unwrap()
                    .starts_with("kms keys list ")
            );
        }
        Ok(())
    }

    #[tokio::test]
    async fn reports_all_bucket_differences_before_access() -> anyhow::Result<()> {
        let op = Operator::new()?;
        fs::write(op.file("buckets"), json!({
            "name":"example-acme--dev","projectNumber":123,"location":"NORTH1",
            "iamConfiguration":{"uniformBucketLevelAccess":{"enabled":false},"publicAccessPrevention":"inherited"},
            "softDeletePolicy":{"retentionDurationSeconds":"600"}
        }).to_string())?;
        let error = op.environment().await.unwrap_err().to_string();
        for detail in [
            "example-acme--dev",
            "location",
            "NORTH1",
            "west1",
            "uniformBucketLevelAccess",
            "false",
            "true",
            "publicAccessPrevention",
            "inherited",
            "enforced",
            "retentionDurationSeconds",
            "600",
            "2592000",
        ] {
            assert!(error.contains(detail), "{error}");
        }
        assert!(!error.contains("projectNumber"));
        assert!(
            op.calls()?
                .lines()
                .last()
                .unwrap()
                .starts_with("storage buckets list ")
        );
        Ok(())
    }

    #[tokio::test]
    async fn failed_create_checks_the_bucket_owner() -> anyhow::Result<()> {
        let op = Operator::new()?;
        fs::write(
            op.file("taken"),
            r#"{"name":"example-acme--dev","projectNumber":456}"#,
        )?;
        let error = op.environment().await.unwrap_err().to_string();
        assert!(
            error.contains("456") && error.contains("123") && error.contains("another project")
        );
        assert!(
            op.calls()?
                .lines()
                .last()
                .unwrap()
                .starts_with("storage buckets describe ")
        );
        fs::write(op.file("refuse"), "describe")?;
        let error = format!("{:#}", op.environment().await.unwrap_err());
        assert!(error.contains("unavailable") && error.contains("another project"));
        Ok(())
    }

    #[tokio::test]
    async fn refused_read_stops_immediately() -> anyhow::Result<()> {
        let op = Operator::new()?;
        fs::write(op.file("refuse"), "list")?;
        assert!(op.environment().await.is_err());
        assert_eq!(
            op.calls()?.trim(),
            "kms keyrings list --location east1 --project vault --quiet --format=json"
        );
        Ok(())
    }

    #[tokio::test]
    async fn skips_unselected_services() -> anyhow::Result<()> {
        let op = Operator::new()?;
        let mut inputs = json!({"provider":"kind","identity":{"oauthEncryption":encryption()}});
        op.cli.platform(&inputs, &Value::Null).await?;
        let org = "acme".parse()?;
        let env = "dev".parse()?;
        op.cli.org(&inputs, &org).await?;
        op.cli
            .invite_when_ready(&inputs, &org, async { Ok(()) })
            .await?;
        op.cli
            .environment(&inputs, &encryption(), &org, &env)
            .await?;
        inputs["provider"] = "gcp".into();
        let error = op
            .cli
            .environment(&inputs, &encryption(), &org, &env)
            .await
            .unwrap_err();
        assert!(error.to_string().contains("wamn platform deploy"));
        assert!(!op.file("calls").exists());
        for backup in [
            Value::Null,
            json!({"provider":"s3","bucketPrefix":"example","endpoint":"https://example.org","secret":"example"}),
        ] {
            op.platform(&backup).await?;
            let calls = op.calls()?;
            assert!(calls.contains("kms keys get-iam-policy platform "));
            assert!(!calls.contains("storage"));
        }
        Ok(())
    }
}
