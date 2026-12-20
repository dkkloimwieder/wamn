//! Roll out the installed platform bundle to active environments.

use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
};

use anyhow::{Context as _, ensure};
use serde::{Deserialize, Serialize};
use wamn_digest::Digest;
use wamn_kubernetes::{Target, job};
use wamn_postgres::database::ConnectionConfig;
use wamn_registry::{EnvName, OrgId};

use crate::{
    env_install,
    org::{self, control_image},
    org_install::{
        DEADLINE, ENV_SQL_COMPONENT, ENV_SQL_RESULT_PATH, OrgInstaller, PLATFORM,
        platform_sql_result_job, provisioning_inputs,
    },
    provision_system::connect_system_database,
};

// Names are ASCII and at most 40 bytes each. With two 71-byte digests and a false prod value,
// one row is at most 308 bytes. With brackets and commas, 13 rows use at most 4018 bytes.
const PAGE_SIZE: usize = 13;
const TERMINATION_MESSAGE_LIMIT: usize = 4096;

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Environment {
    org: OrgId,
    env: EnvName,
    prod: bool,
    applied_bundle_digest: Option<Digest>,
    applied_inputs_digest: Option<Digest>,
}

impl Environment {
    fn is_current(&self, digest: Digest, inputs: Digest) -> bool {
        self.applied_bundle_digest == Some(digest) && self.applied_inputs_digest == Some(inputs)
    }
}

fn next_cursor(page: &[Environment]) -> Option<(OrgId, EnvName)> {
    page.last()
        .filter(|_| page.len() == PAGE_SIZE)
        .map(|row| (row.org.clone(), row.env.clone()))
}

/// Update the org releases and their active environments from the pinned platform bundle.
///
/// # Errors
/// Returns the first SQL Job, org install, or environment creation error.
pub async fn run(
    registry_auth_file: Option<&Path>,
    registry_ca_paths: &[PathBuf],
) -> anyhow::Result<()> {
    let target = Target::developer(PLATFORM).await?;
    let inputs = provisioning_inputs(&target).await?;
    let bundle = env_install::select_bundle(&inputs, registry_auth_file, registry_ca_paths).await?;
    let digest = bundle
        .digest()
        .context("the platform bundle has no OCI digest")?;
    let installer = OrgInstaller::from_bundle(target.clone(), &bundle);
    let inputs_digest = env_install::inputs_digest(&inputs.values["data"]);
    let image = control_image(&inputs.values["data"])?;

    let mut cursor = None;
    let mut installed = None;
    loop {
        let page = read_page(
            &target,
            image,
            &inputs.database,
            None,
            None,
            cursor.as_ref(),
        )
        .await?;
        let next = next_cursor(&page);
        for row in page {
            if installed.as_ref() != Some(&row.org) {
                org::install(&row.org, &installer, &inputs)
                    .await
                    .with_context(|| format!("install org {}", row.org))?;
                installed = Some(row.org.clone());
            }
            if row.is_current(digest, inputs_digest) {
                println!("skipped {}/{}", row.org, row.env);
                continue;
            }
            env_install::create_in(&target, &inputs, &bundle, &row.org, &row.env, row.prod)
                .await
                .with_context(|| format!("refresh env {}/{}", row.org, row.env))?;
        }
        let Some(next) = next else {
            return Ok(());
        };
        cursor = Some(next);
    }
}

/// Keep earlier pages available for shutdown even if a later SQL Job fails.
pub(crate) async fn compute_envs(
    target: &Target,
    image: &str,
    database: &ConnectionConfig,
    org: &OrgId,
    shutdown_org_active: Option<bool>,
    envs: &mut BTreeSet<EnvName>,
) -> anyhow::Result<()> {
    let mut cursor = None;
    loop {
        let page = read_page(
            target,
            image,
            database,
            Some(org),
            shutdown_org_active,
            cursor.as_ref(),
        )
        .await?;
        cursor = next_cursor(&page);
        envs.extend(page.into_iter().map(|row| row.env));
        if cursor.is_none() {
            return Ok(());
        }
    }
}

async fn read_page(
    target: &Target,
    image: &str,
    database: &ConnectionConfig,
    filter: Option<&OrgId>,
    shutdown_org_active: Option<bool>,
    after: Option<&(OrgId, EnvName)>,
) -> anyhow::Result<Vec<Environment>> {
    let mut args = vec!["list-rollout-envs"];
    if let Some(org) = filter {
        args.extend(["--org", org.as_str()]);
    }
    if let Some(active) = shutdown_org_active {
        args.extend([
            "--shutdown-org-active",
            if active { "true" } else { "false" },
        ]);
    }
    if let Some((org, env)) = after {
        args.extend(["--after-org", org.as_str(), "--after-env", env.as_str()]);
    }
    let manifest = platform_sql_result_job(ENV_SQL_COMPONENT, image, database, &args, None);
    let result = job::run_with_termination_message(target, &manifest, DEADLINE)
        .await
        .context("list environments in the platform SQL Job")?;
    serde_json::from_str(&result).context("decode the rollout page")
}

/// Write one rollout or org activity page to the SQL Job termination message.
/// During shutdown, select all applied environments on the requested side of the org status change.
///
/// # Errors
/// Returns an error if the database read, page encoding, or result write fails.
pub async fn list_in_cluster(
    database: &str,
    filter: Option<&OrgId>,
    shutdown_org_active: Option<bool>,
    after: Option<(&OrgId, &EnvName)>,
) -> anyhow::Result<()> {
    let mut connection = connect_system_database(database).await?;
    let page = select_page(&mut connection, filter, shutdown_org_active, after).await?;
    let result = encode_page(&page)?;
    tokio::fs::write(ENV_SQL_RESULT_PATH, result)
        .await
        .context("publish the rollout page")
}

async fn select_page(
    connection: &mut sqlx::PgConnection,
    filter: Option<&OrgId>,
    shutdown_org_active: Option<bool>,
    after: Option<(&OrgId, &EnvName)>,
) -> anyhow::Result<Vec<Environment>> {
    let (org, env) = after.unzip();
    let rows = sqlx::query_as::<_, (String, String, bool, Option<String>, Option<String>)>(
        "SELECT e.org, e.env, e.prod, CASE WHEN applied THEN e.applied_bundle_digest END,
                CASE WHEN applied THEN e.applied_inputs_digest END
           FROM registry.env e JOIN registry.org o ON o.id = e.org
           CROSS JOIN LATERAL (
               SELECT EXISTS (
                   SELECT FROM registry.project_env p
                    WHERE p.org=e.org AND p.env=e.env AND p.active AND p.applied IS NOT NULL
               ) AS applied
           ) projects
          WHERE o.active = COALESCE($5::boolean, true) AND ($5 IS NOT NULL OR e.active)
            AND ($1::text IS NULL OR (e.org, e.env) > ($1, $2::text))
            AND ($4::text IS NULL OR (e.org=$4 AND applied))
          ORDER BY e.org, e.env LIMIT $3",
    )
    .bind(org.map(OrgId::as_str))
    .bind(env.map(EnvName::as_str))
    .bind(i64::try_from(PAGE_SIZE)?)
    .bind(filter.map(OrgId::as_str))
    .bind(shutdown_org_active)
    .fetch_all(connection)
    .await?;
    rows.into_iter()
        .map(|(org, env, prod, digest, inputs)| {
            Ok(Environment {
                org: org.parse()?,
                env: env.parse()?,
                prod,
                applied_inputs_digest: inputs.map(|digest| digest.parse()).transpose()?,
                applied_bundle_digest: digest.map(|digest| digest.parse()).transpose()?,
            })
        })
        .collect()
}

fn encode_page(page: &[Environment]) -> anyhow::Result<Vec<u8>> {
    let bytes = serde_json::to_vec(page)?;
    ensure!(
        bytes.len() <= TERMINATION_MESSAGE_LIMIT,
        "the rollout page exceeds the Kubernetes termination message limit"
    );
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::{Environment, PAGE_SIZE, TERMINATION_MESSAGE_LIMIT, encode_page, next_cursor};

    #[tokio::test]
    #[ignore = "requires: docker, bin:helm"]
    async fn org_shutdown_includes_inactive_envs_and_activation_skips_them() -> anyhow::Result<()> {
        let system = wamn_test_infrastructure::database::system().await?;
        let mut admin = system.admin().await?;
        let mut tx =
            wamn_postgres::provisioning_transaction::provisioning_transaction(&mut admin).await?;
        sqlx::raw_sql(
            "INSERT INTO registry.org (id) VALUES ('other');
             INSERT INTO registry.project (org, id) VALUES ('acme','shop'), ('other','shop');
             SELECT registry.provision_env('acme', env)
               FROM unnest(ARRAY['live','paused','empty','retained']) AS names(env);
             SELECT registry.provision_env('other','live');
             UPDATE registry.env SET active=false WHERE env='paused';
             INSERT INTO registry.project_env (org, env, project, instance_suffix, active, applied)
               SELECT org, env, 'shop', '12345678', env <> 'retained',
                      CASE WHEN env <> 'empty' THEN '{}'::jsonb END
                 FROM registry.env WHERE org IN ('acme','other')",
        )
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        let mut observer =
            wamn_test_infrastructure::database::observer(&system.postgres, &system.database)
                .await?;
        let org = "acme".parse()?;
        let page = super::select_page(&mut observer, Some(&org), None, None).await?;
        let selected: Vec<_> = page
            .iter()
            .map(|row| (row.org.as_str(), row.env.as_str()))
            .collect();
        assert_eq!(selected, [("acme", "live")]);
        let rollout = super::select_page(&mut observer, None, None, None).await?;
        assert!(
            rollout
                .iter()
                .any(|row| row.org == org && row.env.as_str() == "empty")
        );
        let stop = super::select_page(&mut observer, Some(&org), Some(true), None).await?;
        let targets: Vec<_> = stop.iter().map(|row| row.env.as_str()).collect();
        assert_eq!(targets, ["live", "paused"]);
        let mut tx =
            wamn_postgres::provisioning_transaction::provisioning_transaction(&mut admin).await?;
        sqlx::query("UPDATE registry.org SET active=false WHERE id=$1")
            .bind(org.as_str())
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        assert!(
            super::select_page(&mut observer, Some(&org), Some(true), None)
                .await?
                .is_empty()
        );
        let inspect = super::select_page(&mut observer, Some(&org), Some(false), None).await?;
        assert!(inspect.iter().map(|row| row.env.as_str()).eq(targets));
        Ok(())
    }

    #[test]
    fn full_rollout_page_continues_after_its_last_coordinate() {
        let rows: Vec<_> = (0..PAGE_SIZE)
            .map(|index| Environment {
                org: "shop".parse().unwrap(),
                env: format!("preview-{index:02}").parse().unwrap(),
                prod: false,
                applied_bundle_digest: None,
                applied_inputs_digest: None,
            })
            .collect();
        assert_eq!(next_cursor(&[]), None);
        assert_eq!(next_cursor(&rows[..PAGE_SIZE - 1]), None);
        let last = rows.last().unwrap();
        assert_eq!(
            next_cursor(&rows),
            Some((last.org.clone(), last.env.clone()))
        );
    }

    #[test]
    fn largest_rollout_page_fits_in_the_termination_message() {
        let rows: Vec<_> = (0..PAGE_SIZE)
            .map(|index| Environment {
                org: "o".repeat(40).parse().unwrap(),
                env: format!("{}{index:02}", "e".repeat(38)).parse().unwrap(),
                prod: false,
                applied_bundle_digest: Some([0xff; 32].into()),
                applied_inputs_digest: Some([0xff; 32].into()),
            })
            .collect();
        let encoded = encode_page(&rows).unwrap();
        assert!(encoded.len() <= TERMINATION_MESSAGE_LIMIT);
        let decoded: Vec<Environment> = serde_json::from_slice(&encoded).unwrap();
        assert_eq!(next_cursor(&decoded), next_cursor(&rows));
    }

    #[test]
    fn rollout_skips_only_the_current_digest() {
        let mut row = Environment {
            org: "shop".parse().unwrap(),
            env: "prod".parse().unwrap(),
            prod: true,
            applied_bundle_digest: None,
            applied_inputs_digest: None,
        };
        let inputs = [0x43; 32].into();
        row.applied_inputs_digest = Some(inputs);
        let current = [0x42; 32].into();
        assert!(!row.is_current(current, inputs));
        row.applied_bundle_digest = Some([0x41; 32].into());
        assert!(!row.is_current(current, inputs));
        row.applied_bundle_digest = Some(current);
        assert!(row.is_current(current, inputs));
        assert!(!row.is_current(current, [0x44; 32].into()));
        row.applied_inputs_digest = None;
        assert!(!row.is_current(current, inputs));
    }
}
