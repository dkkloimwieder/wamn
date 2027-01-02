//! Resource names derived from registry coordinates.

use crate::instance_suffix::InstanceSuffix;
use crate::platform_domain::PlatformDomain;
use wamn_digest::sha256;

/// Database that holds the control store and the identity issuer data.
pub const SYSTEM_DATABASE: &str = "wamn_system";

/// Check whether a resource name can be used as a single path segment.
pub fn valid_resource_segment(value: &str) -> bool {
    !value.is_empty()
        && value != "."
        && value != ".."
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"._-".contains(&byte))
}

/// Whether a name can identify an environment connection.
pub fn valid_env_connection_name(name: &str) -> bool {
    name.len() <= 63
        && name.as_bytes().first().is_some_and(u8::is_ascii_lowercase)
        && name.bytes().all(|byte| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_' || byte == b'-'
        })
}

/// The public apex of an organization.
pub fn org_host(org: &crate::OrgId, base: &PlatformDomain) -> String {
    format!("{org}.{base}")
}

/// The DNS label reserved for management in every org.
pub const MANAGEMENT_LABEL: &str = "mgmt";

/// The public host for administration and OAuth callbacks.
pub fn management_host(org: &crate::OrgId, base: &PlatformDomain) -> String {
    format!("{MANAGEMENT_LABEL}.{org}.{base}")
}

/// The public host of a non-production environment.
pub fn env_host(org: &crate::OrgId, env: &crate::EnvName, base: &PlatformDomain) -> String {
    format!("{env}.{org}.{base}")
}

/// The public mount of an application, including its trailing slash.
pub fn app_mount(project: &crate::ProjectId, app: &crate::AppName) -> String {
    format!("/{project}/{app}/")
}

/// The DNS name of a Service on the cluster's internal network.
pub fn service_host(service: &str, namespace: &str) -> String {
    format!("{service}.{namespace}.svc.cluster.local")
}

/// The project environment key uses `<org>--<env>--<project>`.
pub fn project_env_key(
    org: &crate::OrgId,
    project: &crate::ProjectId,
    env: &crate::EnvName,
) -> crate::ProjectEnvKey {
    format!("{org}--{env}--{project}")
        .parse()
        .expect("validated registry coordinates fit a deployment key")
}

/// The JetStream account shared by the projects of an environment.
pub fn env_nats_account(org: &crate::OrgId, env: &crate::EnvName) -> String {
    format!("ENV_{org}_{env}")
}

/// Inbox prefix for a user NKey issued by identity.
pub fn nats_user_inbox(public_key: &str) -> String {
    format!("_INBOX_wamn.{public_key}")
}

/// The Secret in the environment namespace for a NATS user purpose.
pub fn env_nats_secret(org: &crate::OrgId, env: &crate::EnvName, purpose: &str) -> String {
    format!("wamn-nats-{purpose}-{}", env_host_name(org, env))
}

/// The ServiceAccount of the org control service.
pub fn control_service_account(org: &crate::OrgId) -> String {
    format!("wamn-control-{org}")
}

/// The ServiceAccount that can write to the org's registry repository. No pod uses it.
pub fn publish_service_account(org: &crate::OrgId) -> String {
    format!("wamn-publish-{org}")
}

/// The account that CloudNativePG uses for project database pods.
pub const DATABASE_ACCOUNT: &str = "wamn-database";

/// The environment namespace identifies its bucket. The system database uses platform.
pub fn backup_bucket(prefix: &str, namespace: &str) -> String {
    format!("{prefix}-{namespace}")
}

/// Coordinates of one shared environment, without a project database.
pub fn env_key(org: &crate::OrgId, env: &crate::EnvName) -> String {
    format!("{org}--{env}")
}

/// Name budget or prefix.
const DB_PREFIX: &str = "wamn-db-";

/// Name budget or prefix.
pub const MAX_DB_NAME_LEN: usize = 63;

/// A project environment coordinate exceeds a resource name limit.
#[derive(Debug)]
pub struct EnvNameError {
    pub name: String,
    pub max: usize,
}

impl std::fmt::Display for EnvNameError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            formatter,
            "provisioned name {:?} is {} bytes, over the {}-byte limit: shorten the org or project id",
            self.name,
            self.name.len(),
            self.max,
        )
    }
}

impl std::error::Error for EnvNameError {}

/// Refuse coordinates whose database or namespace name exceeds its limit.
pub fn validate_project_env(
    org: &crate::OrgId,
    project: &crate::ProjectId,
    env: &crate::EnvName,
) -> Result<(), EnvNameError> {
    let probe = "00000000".parse::<InstanceSuffix>().expect("fixed suffix");
    let database = project_env_database_name(org, project, env, &probe);
    if database.len() > MAX_DB_NAME_LEN {
        return Err(EnvNameError {
            name: database,
            max: MAX_DB_NAME_LEN,
        });
    }
    let stem = project_env_namespace_stem(org, project, env);
    if stem.len() > MAX_NAMESPACE_STEM_LEN {
        return Err(EnvNameError {
            name: stem,
            max: MAX_NAMESPACE_STEM_LEN,
        });
    }
    Ok(())
}

/// Refuse coordinates whose CDC object name exceeds the database limit.
pub fn validate_project_env_cdc(
    org: &crate::OrgId,
    project: &crate::ProjectId,
    env: &crate::EnvName,
) -> Result<(), EnvNameError> {
    validate_project_env(org, project, env)?;
    let probe = "00000000".parse::<InstanceSuffix>().expect("fixed suffix");
    let cdc = cdc_object_name(org, project, env, &probe);
    if cdc.len() > MAX_DB_NAME_LEN {
        return Err(EnvNameError {
            name: cdc,
            max: MAX_DB_NAME_LEN,
        });
    }
    Ok(())
}

/// Name budget or prefix.
const NAMESPACE_PREFIX: &str = "wamn-";

/// Name budget or prefix.
pub const MAX_NAMESPACE_LEN: usize = 63;

/// Name budget or prefix.
pub const INSTANCE_SUFFIX_LEN: usize = 8;

/// Name budget or prefix.
pub const INSTANCE_SUFFIX_SEPARATOR: &str = "--";

/// Name budget or prefix.
pub const MAX_NAMESPACE_STEM_LEN: usize =
    MAX_NAMESPACE_LEN - INSTANCE_SUFFIX_SEPARATOR.len() - INSTANCE_SUFFIX_LEN;

/// Name budget or prefix.
const CDC_SECRET_PREFIX: &str = "wamn-cdc-";

/// Name budget or prefix.
const CDC_OBJECT_PREFIX: &str = "wamn_cdc_";

/// The database name is `wamn-db-<org>--<env>--<project>--<instance>`.
///
/// The org keeps names distinct when orgs share a cluster or namespace.
/// The provisioning coordinate validator checks the assembled length.
/// The provisioning SQL builder quotes the name because it contains hyphens.
pub fn project_env_database_name(
    org: &crate::OrgId,
    project: &crate::ProjectId,
    env: &crate::EnvName,
    instance: &InstanceSuffix,
) -> String {
    format!(
        "{}{INSTANCE_SUFFIX_SEPARATOR}{instance}",
        project_env_database_stem(org, project, env)
    )
}

/// The project's CloudNativePG Cluster. The database name encodes its
/// coordinate and generation. Keep space for the recovery suffix.
pub fn project_cluster(database: &str) -> String {
    format!(
        "wamn-pg-{}",
        &hex::encode(sha256(database.as_bytes()))[..32]
    )
}

/// The project primary service in its environment namespace.
pub fn project_database_host(database: &str, namespace: &str) -> String {
    format!(
        "{}-rw.{namespace}.svc.cluster.local",
        project_cluster(database)
    )
}

/// A login certificate Secret for this coordinate, generation, and role. Its 43 bytes
/// fit the runtime operator's volume name with the host-plugin-secret- prefix.
pub fn project_login_certificate(database: &str, login: &str) -> String {
    let identity = format!("{database}/{login}");
    format!(
        "wamn-pgtls-{}",
        &hex::encode(sha256(identity.as_bytes()))[..32]
    )
}

/// Read a project coordinate only from a valid, generation-qualified database name.
pub fn project_database_key(database: &str) -> Option<crate::ProjectEnvKey> {
    project_database_identity(database).map(|(key, _)| key)
}

/// Read the coordinate and instance from a valid project database name.
pub fn project_database_identity(database: &str) -> Option<(crate::ProjectEnvKey, InstanceSuffix)> {
    let (key, generation) = database
        .strip_prefix(DB_PREFIX)?
        .rsplit_once(INSTANCE_SUFFIX_SEPARATOR)?;
    Some((key.parse().ok()?, generation.parse().ok()?))
}

pub fn project_env_database_stem(
    org: &crate::OrgId,
    project: &crate::ProjectId,
    env: &crate::EnvName,
) -> String {
    format!("{DB_PREFIX}{org}--{env}--{project}")
}

/// The per-project-env credential Secret name:
/// `wamn-db-<org>--<env>--<project>`. It stays triple-only because its namespace
/// carries the instance identity; its URL names the suffixed Postgres database.
pub fn project_env_secret_name(
    org: &crate::OrgId,
    project: &crate::ProjectId,
    env: &crate::EnvName,
) -> String {
    project_env_database_stem(org, project, env)
}

/// The namespace stem `wamn-<org>--<env>--<project>` used in coordinate validation.
/// The validator applies [`MAX_NAMESPACE_STEM_LEN`].
pub fn project_env_namespace_stem(
    org: &crate::OrgId,
    project: &crate::ProjectId,
    env: &crate::EnvName,
) -> String {
    format!("{NAMESPACE_PREFIX}{org}--{env}--{project}")
}

/// The CDC reader Deployment and ServiceAccount name.
pub fn cdc_reader_name(
    org: &crate::OrgId,
    project: &crate::ProjectId,
    env: &crate::EnvName,
) -> String {
    format!("{CDC_SECRET_PREFIX}{org}--{env}--{project}")
}

/// The shared name of the per-project-env CDC Postgres objects — publication,
/// and failover replication slot:
/// `wamn_cdc_<org>__<env>__<project>__<instance>`, slug hyphens mapped to `_`
/// and `__` as the separator (a slot name admits only `[a-z0-9_]`). Since slugs cannot
/// contain `_`, the mapping keeps distinct triples distinct except for the same
/// consecutive-hyphen ambiguity the `--` database-name separator already
/// carries; identity always travels in the registration row / Secret labels,
/// never parsed back out of a name. Validate the assembled length with
/// the provisioning CDC validator before use.
pub fn cdc_object_name(
    org: &crate::OrgId,
    project: &crate::ProjectId,
    env: &crate::EnvName,
    instance: &InstanceSuffix,
) -> String {
    format!("{}__{instance}", cdc_object_name_stem(org, project, env))
}

fn cdc_object_name_stem(
    org: &crate::OrgId,
    project: &crate::ProjectId,
    env: &crate::EnvName,
) -> String {
    let flat = |s: &str| s.replace('-', "_");
    format!(
        "{CDC_OBJECT_PREFIX}{}__{}__{}",
        flat(org.as_str()),
        flat(env.as_str()),
        flat(project.as_str())
    )
}

/// The subject ceiling shared by the projects of an environment.
pub fn env_event_subjects(org: &crate::OrgId, env: &crate::EnvName) -> String {
    format!("evt.{org}.{env}.>")
}

/// The topic subjects shared by the projects of an environment.
pub fn env_topic_subjects(org: &crate::OrgId, env: &crate::EnvName) -> String {
    format!("topic.{org}.{env}.>")
}

/// The prefix shared by a project deployment's event subjects.
pub fn event_prefix(
    org: &crate::OrgId,
    project: &crate::ProjectId,
    env: &crate::EnvName,
) -> String {
    format!("evt.{org}.{env}.{project}.")
}
/// A subject within a project deployment's event stream.
pub fn event_subject(
    org: &crate::OrgId,
    project: &crate::ProjectId,
    env: &crate::EnvName,
    tail: &str,
) -> String {
    format!("{}{tail}", event_prefix(org, project, env))
}

/// The prefix shared by a project deployment's topic subjects.
pub fn topic_prefix(
    org: &crate::OrgId,
    project: &crate::ProjectId,
    env: &crate::EnvName,
) -> String {
    format!("topic.{org}.{env}.{project}.")
}

/// The request subject for one edge device in a project deployment.
pub fn edge_device_subject(
    org: &crate::OrgId,
    project: &crate::ProjectId,
    env: &crate::EnvName,
    device: &str,
) -> String {
    format!("edge.{org}.{env}.{project}.{device}")
}

/// The ServiceAccount used for environment-wide Jobs.
pub const ENV_WORKER_ACCOUNT: &str = "wamn-env";

/// The ServiceAccount used for one project deployment's Jobs.
pub fn project_operation_account(
    org: &crate::OrgId,
    project: &crate::ProjectId,
    env: &crate::EnvName,
) -> String {
    format!("{}-operation", project_env_resource_name(org, project, env))
}

/// The installed OCI pull credential Secret in kind org and environment namespaces.
pub const REGISTRY_PULL: &str = "wamn-registry-pull";

/// The longest slug in a release name: the env name cut to this length.
pub(super) const SLUG_LEN: usize = 24;
/// The hex characters of the coordinate hash in a release name (80 bits).
pub(super) const HASH_LEN: usize = 20;

/// The name of one project deployment's resources: `e-<slug>-<hash>`.
///
/// The slug is the env name cut to 24 characters. The hash is the first 20 hex
/// characters of SHA-256 over `org/env/project`. The name is at most 47
/// characters, inside Helm's bound of 53.
///
pub fn project_env_resource_name(
    org: &crate::OrgId,
    project: &crate::ProjectId,
    env: &crate::EnvName,
) -> String {
    let hash = hex::encode(sha256(format!("{org}/{env}/{project}").as_bytes()));
    let slug: String = env.as_str().chars().take(SLUG_LEN).collect();
    format!("e-{slug}-{}", &hash[..HASH_LEN])
}

/// The Service publishing a project deployment's web clients.
pub fn web_clients_service(
    org: &crate::OrgId,
    project: &crate::ProjectId,
    env: &crate::EnvName,
) -> String {
    resource_suffix(&project_env_resource_name(org, project, env), "web-clients")
}

/// The Helm release and host group shared by an org and environment.
pub fn env_host_name(org: &crate::OrgId, env: &crate::EnvName) -> String {
    let hash = hex::encode(sha256(format!("{org}/{env}").as_bytes()));
    let slug: String = env.as_str().chars().take(SLUG_LEN).collect();
    format!("h-{slug}-{}", &hash[..HASH_LEN])
}

/// The Deployment that the wasmCloud runtime chart creates for a host group.
pub fn host_deployment_name(host_group: &str) -> String {
    format!("hostgroup-{host_group}")
}

/// The ServiceAccount shared by an environment's project resources.
pub fn env_service_account(org: &crate::OrgId, env: &crate::EnvName) -> String {
    format!("wamn-host-{}", env_key(org, env))
}

/// A project deployment's complete event subscription.
pub fn stream_subjects(
    org: &crate::OrgId,
    project: &crate::ProjectId,
    env: &crate::EnvName,
) -> String {
    event_subject(org, project, env, ">")
}

/// A project deployment's complete topic subscription.
pub fn topic_stream_subjects(
    org: &crate::OrgId,
    project: &crate::ProjectId,
    env: &crate::EnvName,
) -> String {
    format!("{}>", topic_prefix(org, project, env))
}

/// The event stream of one project deployment.
pub fn stream_name(org: &crate::OrgId, project: &crate::ProjectId, env: &crate::EnvName) -> String {
    framed_stream_name("EVT", org, project, env)
}

/// The Topic stream of one project deployment.
pub fn topic_stream_name(
    org: &crate::OrgId,
    project: &crate::ProjectId,
    env: &crate::EnvName,
) -> String {
    framed_stream_name("TOPIC", org, project, env)
}

/// Length framing separates every coordinate of a stream name.
fn framed_stream_name(
    prefix: &str,
    org: &crate::OrgId,
    project: &crate::ProjectId,
    env: &crate::EnvName,
) -> String {
    format!(
        "{prefix}_{}_{org}_{}_{env}_{}_{project}",
        org.as_str().len(),
        env.as_str().len(),
        project.as_str().len()
    )
}

/// The comma-separated streams that a project deployment's workflow binding can read.
pub fn workflow_streams(
    org: &crate::OrgId,
    project: &crate::ProjectId,
    env: &crate::EnvName,
) -> String {
    format!(
        "{},{}",
        stream_name(org, project, env),
        topic_stream_name(org, project, env)
    )
}

/// The comma-separated subjects that a project deployment's workflow binding can read.
pub fn workflow_subjects(
    org: &crate::OrgId,
    project: &crate::ProjectId,
    env: &crate::EnvName,
) -> String {
    format!(
        "{},{}",
        stream_subjects(org, project, env),
        topic_stream_subjects(org, project, env)
    )
}

/// The coordinate label in a host status response.
pub fn host_status(org: &crate::OrgId, project: &crate::ProjectId, env: &crate::EnvName) -> String {
    format!("{org}/{env}/{project}")
}

/// A resource derived from an existing resource and a role or purpose.
pub fn resource_suffix(resource: &str, purpose: &str) -> String {
    format!("{resource}-{purpose}")
}
/// The prefix of every org audience.
pub const ORG_AUDIENCE_PREFIX: &str = "urn:wamn:org:";

/// The access token audience shared by an org's environments and control routes.
pub fn org_audience(org: &crate::OrgId) -> String {
    format!("{ORG_AUDIENCE_PREFIX}{org}")
}

/// The label key for a project configured on a wasmCloud host.
pub fn project_host_label(project: &crate::ProjectId) -> String {
    format!("project.wamn.dev/{project}")
}

/// The value hosts advertise for each configured project.
pub const PROJECT_HOST_LABEL_VALUE: &str = "true";

/// Select the host pods belonging to one group.
pub fn host_selector(group: &str) -> String {
    format!("wasmcloud.com/hostgroup={group}")
}

/// The control host release and group of one org.
pub fn control_resource(org: &crate::OrgId) -> String {
    format!("c-{org}")
}

/// Name the settings ConfigMap that an operation worker mounts.
pub fn control_settings(org: &crate::OrgId) -> String {
    resource_suffix(&control_resource(org), "settings")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn longest_project_id_fits_kubernetes_label_key() {
        let project = crate::ProjectId::try_from("x".repeat(crate::identifiers::MAX_PROJECT_ID_LEN))
            .unwrap();
        let key = project_host_label(&project);
        let (prefix, name) = key.split_once('/').unwrap();
        assert!((1..=253).contains(&prefix.len()));
        assert!((1..=63).contains(&name.len()));
        assert_eq!(name, project.as_str());
    }

    #[test]
    fn public_hosts_and_mounts_keep_their_coordinate_boundaries() {
        let org = "acme".parse().unwrap();
        let env = "test".parse().unwrap();
        let base = "example.test".parse().unwrap();
        let project = "orders".parse().unwrap();
        let app = "receiving".parse().unwrap();
        assert_eq!(org_host(&org, &base), "acme.example.test");
        assert_eq!(env_host(&org, &env, &base), "test.acme.example.test");
        assert_eq!(app_mount(&project, &app), "/orders/receiving/");
    }

    #[test]
    fn resource_coordinates_keep_project_databases_separate() {
        let first = crate::Triple::new(
            "acme".parse().unwrap(),
            "dev".parse().unwrap(),
            "billing".parse().unwrap(),
        );
        let key = project_env_key(&first.org, &first.project, &first.env);
        assert_ne!(
            key,
            project_env_key(
                &"acme".parse().unwrap(),
                &"shipping".parse().unwrap(),
                &"dev".parse().unwrap()
            )
        );
        assert_ne!(
            project_env_database_name(
                &"acme".parse().unwrap(),
                &"billing".parse().unwrap(),
                &"dev".parse().unwrap(),
                &"abcdefgh"
                    .parse::<crate::instance_suffix::InstanceSuffix>()
                    .unwrap()
            ),
            project_env_database_name(
                &"acme".parse().unwrap(),
                &"shipping".parse().unwrap(),
                &"dev".parse().unwrap(),
                &"abcdefgh"
                    .parse::<crate::instance_suffix::InstanceSuffix>()
                    .unwrap()
            )
        );
        let resource = project_env_resource_name(
            &"acme".parse().unwrap(),
            &"billing".parse().unwrap(),
            &"dev".parse().unwrap(),
        );
        assert!(resource.len() <= 47);
        assert_ne!(
            resource,
            project_env_resource_name(
                &"acme".parse().unwrap(),
                &"shipping".parse().unwrap(),
                &"dev".parse().unwrap()
            )
        );
    }

    #[test]
    fn stream_names_keep_all_declared_coordinates_distinct() {
        assert_ne!(
            stream_name(
                &"acme".parse().unwrap(),
                &"receiving".parse().unwrap(),
                &"dev".parse().unwrap()
            ),
            stream_name(
                &"acme".parse().unwrap(),
                &"wms".parse().unwrap(),
                &"dev".parse().unwrap()
            )
        );
        assert_ne!(
            stream_name(
                &"acme".parse().unwrap(),
                &"receiving".parse().unwrap(),
                &"dev".parse().unwrap()
            ),
            stream_name(
                &"acme".parse().unwrap(),
                &"receiving".parse().unwrap(),
                &"prod".parse().unwrap()
            )
        );
    }

    const INSTANCE: &str = "k3m9x2p7";

    #[test]
    fn project_coordinates_require_a_bounded_resource_name() {
        assert!(
            validate_project_env(
                &"acme".parse().unwrap(),
                &"billing".parse().unwrap(),
                &"prod".parse().unwrap()
            )
            .is_ok()
        );
        assert!(
            validate_project_env(
                &"o".repeat(40).parse().unwrap(),
                &"p".repeat(40).parse().unwrap(),
                &"canary".parse().unwrap()
            )
            .is_err()
        );
    }

    #[test]
    fn both_global_name_bounds_account_for_the_instance_suffix() {
        // The database sits exactly on 63 bytes with 41 component bytes.
        let org = "o".repeat(37);
        let database = project_env_database_name(
            &org.parse().unwrap(),
            &"pp".parse().unwrap(),
            &"de".parse().unwrap(),
            &INSTANCE.parse().unwrap(),
        );
        assert_eq!(database.len(), MAX_DB_NAME_LEN);
        assert!(
            validate_project_env(
                &org.parse().unwrap(),
                &"pp".parse().unwrap(),
                &"de".parse().unwrap()
            )
            .is_ok()
        );

        // One more component byte is refused only because the separator and
        // eight-byte instance suffix consume ten bytes of the identifier budget.
        let over_database = "o".repeat(38);
        assert!(
            project_env_database_stem(
                &over_database.parse().unwrap(),
                &"pp".parse().unwrap(),
                &"de".parse().unwrap()
            )
            .len()
                <= MAX_DB_NAME_LEN
        );
        assert_eq!(
            project_env_database_name(
                &over_database.parse().unwrap(),
                &"pp".parse().unwrap(),
                &"de".parse().unwrap(),
                &INSTANCE.parse().unwrap()
            )
            .len(),
            MAX_DB_NAME_LEN + 1
        );
        match validate_project_env(
            &over_database.parse().unwrap(),
            &"pp".parse().unwrap(),
            &"de".parse().unwrap(),
        ) {
            Err(EnvNameError { max, .. }) => {
                assert_eq!(max, MAX_DB_NAME_LEN);
            }
            other => panic!("suffixed database candidate was not refused: {other:?}"),
        }

        // The namespace stem limit reserves the same ten bytes.
        let org = "o".repeat(40);
        let stem = project_env_namespace_stem(
            &org.parse().unwrap(),
            &"pp".parse().unwrap(),
            &"de".parse().unwrap(),
        );
        assert_eq!(stem.len(), MAX_NAMESPACE_STEM_LEN);
    }

    #[test]
    fn derived_names_are_injective_over_valid_triples() {
        // Each valid triple must map to a unique database name and CDC object name.
        // The test includes pairs that collide if names permit `--`.
        let slugs = ["a", "b", "a-b", "c", "a--b", "b--c"];
        let envs = ["dev", "prod", "c-d"];
        let mut by_db: std::collections::HashMap<String, (&str, &str, &str)> =
            std::collections::HashMap::new();
        let mut by_cdc: std::collections::HashMap<String, (&str, &str, &str)> =
            std::collections::HashMap::new();
        let mut valid = 0usize;
        for &org in &slugs {
            for &project in &slugs {
                for &env in &envs {
                    let (Ok(parsed_org), Ok(parsed_project)) = (
                        org.parse::<crate::OrgId>(),
                        project.parse::<crate::ProjectId>(),
                    ) else {
                        continue;
                    };
                    if validate_project_env_cdc(&parsed_org, &parsed_project, &env.parse().unwrap())
                        .is_err()
                    {
                        continue;
                    }
                    valid += 1;
                    let triple = (org, project, env);
                    let db = project_env_database_name(
                        &parsed_org,
                        &parsed_project,
                        &env.parse().unwrap(),
                        &INSTANCE.parse().unwrap(),
                    );
                    if let Some(prev) = by_db.insert(db.clone(), triple) {
                        assert_eq!(prev, triple, "database name {db:?} collides two triples");
                    }
                    let cdc = cdc_object_name(
                        &parsed_org,
                        &parsed_project,
                        &env.parse().unwrap(),
                        &INSTANCE.parse().unwrap(),
                    );
                    if let Some(prev) = by_cdc.insert(cdc.clone(), triple) {
                        assert_eq!(prev, triple, "cdc object name {cdc:?} collides two triples");
                    }
                }
            }
        }
        assert!(valid > 0, "the fixture must include valid coordinates");
        assert_eq!(by_db.len(), valid, "database names are injective");
        assert_eq!(by_cdc.len(), valid, "cdc object names are injective");
    }
}
