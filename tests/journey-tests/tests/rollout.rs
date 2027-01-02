//! Refresh the installed platform's environments and skip them on a second rollout.

mod common;

use std::collections::BTreeSet;
use std::time::Duration;

use anyhow::{Context as _, ensure};
use common::{
    AdditionalProject, Org,
    cluster::run_with_deadline,
    host::{FIXTURE, control, environment_host_pods, reapply},
    project_input,
    request::{OtherEnv, until},
};
use k8s_openapi::api::core::v1::{ConfigMap, Secret};
use k8s_openapi::api::networking::v1::NetworkPolicy;
use kube::{Api, api::ListParams};
use serde_json::{Value, json};
use wamn_env::env::document::EnvFile;
use wamn_identity_protocol::workload_role::WorkloadRoleFamily;
use wamn_kubernetes::helm::org_release_namespace;
use wamn_kubernetes::job::WORKER_JOB_DEADLINE;
use wamn_platform_install::env_install::inputs_digest;
use wamn_platform_install::release_chart::oci_chart_digest;
use wamn_registry::{Triple, name};

// Allow time for the org install and the environment create steps before refresh.
const ROLLOUT_SETUP_TIME: Duration = Duration::from_mins(20);

common::journey! {
    /// Upgrade both environments of one org and skip them on a second rollout.
    async fn rollout_refreshes_active_environments() -> anyhow::Result<()> {
        let prod = Org::create().await?.apply(FIXTURE).await?;
        let org = &prod.org;
        let sibling = AdditionalProject::track(
            org,
            Triple::new(org.name.clone(), prod.triple.env.clone(), "beta".parse()?),
        );
        control(org, "project.create", json!({"project": sibling.triple.project})).await?;
        reapply(&prod, |file| {
            file["projects"].as_array_mut().unwrap()
                .push(project_input(sibling.triple.project.as_str(), json!({})));
        }).await?;
        let project_release = |triple: &Triple| (
            org_release_namespace(&prod.namespace()),
            name::project_env_resource_name(&org.name, &triple.project, &triple.env),
        );
        let selected = project_release(&prod.triple);
        let projects = BTreeSet::from([selected.clone(), project_release(&sibling.triple)]);
        let before = release_revisions(org, &projects).await?;
        reapply(&prod, |file| {
            file["projects"].as_array_mut().unwrap().pop();
        }).await?;
        let ordinary = release_revisions(org, &projects).await?;
        for ((release, previous), revision) in projects.iter().zip(before).zip(&ordinary) {
            assert_eq!(*revision, previous + u32::from(release == &selected));
        }
        let original = EnvFile::compile(&prod.file)?;
        let capacity = original.guest_pool_size + 1;
        let databases = [&prod.triple, &sibling.triple];
        require_limits(org, &databases, original.guest_pool_size).await?;
        reapply(&prod, |file| file["guest_pool_size"] = json!(capacity)).await?;
        let resized = release_revisions(org, &projects).await?;
        for (previous, revision) in ordinary.into_iter().zip(resized) {
            assert_eq!(revision, previous + 1);
        }

        require_limits(org, &databases, capacity).await?;

        // Project setup writes this table after Helm submits the reduced limits.
        common::inject_project_fault(&prod,
            "CREATE FUNCTION platform.fail_setup() RETURNS trigger LANGUAGE plpgsql AS
             $$ BEGIN RAISE EXCEPTION 'injected project setup failure'; END $$;
             CREATE TRIGGER fail_setup BEFORE INSERT ON platform.login_principal
             FOR EACH STATEMENT EXECUTE FUNCTION platform.fail_setup()"
        ).await?;
        let failed = reapply(&prod, |file| {
            file["guest_pool_size"] = json!(original.guest_pool_size);
        }).await;
        common::inject_project_fault(&prod,
            "DROP TRIGGER fail_setup ON platform.login_principal;
             DROP FUNCTION platform.fail_setup()"
        ).await?;
        ensure!(failed.is_err(), "project setup unexpectedly succeeded");
        require_limits(org, &[&prod.triple], original.guest_pool_size).await?;
        require_saved_settings(&prod, capacity, original.readiness_budget_seconds).await?;

        // Restore the last successful capacity with only the other project selected.
        let partial = release_revisions(org, &projects).await?;
        let budget = original.readiness_budget_seconds + 1;
        reapply(&prod, |file| {
            file["projects"] = json!([project_input(sibling.triple.project.as_str(), json!({}))]);
            file["guest_pool_size"] = json!(capacity);
            file["readiness_budget_seconds"] = json!(budget);
        }).await?;
        for (previous, revision) in partial.into_iter().zip(release_revisions(org, &projects).await?) {
            assert_eq!(revision, previous + 1);
        }
        require_limits(org, &databases, capacity).await?;
        require_saved_settings(&prod, capacity, budget).await?;

        let preview = OtherEnv::apply(org, "preview", FIXTURE).await?;
        let environments = [&prod.triple.env, &preview.triple.env];
        let rollout_deadline = WORKER_JOB_DEADLINE * u32::try_from(environments.len())?
            + ROLLOUT_SETUP_TIME;
        let outputs = &org.cluster.outputs;
        let reference = std::fs::read_to_string(outputs.bundle.join("chart.ref"))?;
        let digest = oci_chart_digest(reference.trim())?.to_string();

        let mut observer = org.cluster.observe_system().await?;
        let active: Vec<(String, String)> = sqlx::query_as(
            "SELECT e.org, e.env FROM registry.env e JOIN registry.org o ON o.id=e.org
              WHERE e.active AND o.active",
        )
        .fetch_all(&mut observer.connection)
        .await?;
        let expected: BTreeSet<_> = [&prod.triple, &preview.triple]
            .map(|triple| (triple.org.to_string(), triple.env.to_string()))
            .into();
        assert_eq!(
            active.into_iter().collect::<BTreeSet<_>>(), expected,
            "the cluster must contain only the active environments created by this test"
        );
        let prior: Vec<(String, Option<String>, String)> = sqlx::query_as(
            "SELECT e.env, e.applied_bundle_digest, p.project
               FROM registry.env e JOIN registry.project_env p USING (org, env)
              WHERE e.org=$1 AND e.active AND p.active AND p.applied IS NOT NULL",
        )
        .bind(org.name.as_str())
        .fetch_all(&mut observer.connection)
        .await?;
        let expected: BTreeSet<_> = environments.map(|env| env.as_str()).into();
        let pending = prior.iter()
            .filter(|(_, recorded, _)| recorded.is_none())
            .map(|(env, _, _)| env.as_str())
            .collect::<BTreeSet<_>>();
        assert_eq!(pending, expected, "both environments need applied projects and a NULL digest");
        drop(observer);

        let mut releases = BTreeSet::new();
        for (env, _, project) in prior {
            let env = env.parse()?;
            let project = project.parse()?;
            let storage = org_release_namespace(&name::env_key(&org.name, &env));
            releases.insert((storage.clone(), name::env_host_name(&org.name, &env)));
            releases.insert((storage, name::project_env_resource_name(&org.name, &project, &env)));
        }

        let rollout = || {
            let mut command = org.cluster.operator_command();
            command.args(["platform", "rollout"]);
            command
        };
        let read_inputs = async || {
            let map = Api::<ConfigMap>::namespaced(org.cluster.client.clone(), common::PLATFORM)
                .get("wamn-org-inputs").await?;
            Ok::<_, anyhow::Error>(serde_json::to_value(map.data.context("missing org inputs")?)?)
        };
        let inputs = read_inputs().await?;
        let before = release_revisions(org, &releases).await?;
        run_with_deadline(rollout(), rollout_deadline).await?;
        let upgraded = release_revisions(org, &releases).await?;
        for ((namespace, release), (before, after)) in releases.iter().zip(before.iter().zip(&upgraded)) {
            assert!(after > before, "{namespace}/{release} kept Helm revision {before} (now {after})");
        }

        let rollout_state = async || {
            let mut observer = org.cluster.observe_system().await?;
            sqlx::query_as::<_, (String, String, String, i64)>(
                "SELECT e.env, e.applied_bundle_digest, e.applied_inputs_digest, count(event.id)
                   FROM registry.env e
                   LEFT JOIN provisioning.platform_event event
                     ON event.org=e.org AND event.env=e.env AND event.event_type='env_refresh'
                  WHERE e.org=$1 AND e.active
                  GROUP BY e.env, e.applied_bundle_digest, e.applied_inputs_digest ORDER BY e.env",
            )
            .bind(org.name.as_str())
            .fetch_all(&mut observer.connection).await.map_err(anyhow::Error::from)
        };
        let check_applied = async |data: &Value| {
            let rows = rollout_state().await?;
            let actual: BTreeSet<_> = rows.iter()
                .map(|(env, bundle, inputs, _)| (env.as_str(), bundle.as_str(), inputs.as_str()))
                .collect();
            let inputs = inputs_digest(data).to_string();
            let expected = environments.map(|env| (env.as_str(), digest.as_str(), inputs.as_str())).into();
            assert_eq!(actual, expected);
            Ok::<_, anyhow::Error>(rows)
        };
        let rows = check_applied(&inputs).await?;

        let mut observer = org.cluster.observe_system().await?;
        let events: Vec<(String, String, String)> = sqlx::query_as(
            "SELECT e.env, e.outcome, e.job_namespace
               FROM provisioning.platform_event e
               JOIN identity.principal p ON p.id=e.principal_id
              WHERE e.org=$1 AND e.event_type='env_refresh' AND p.subject='wamn:provisioning'
              ORDER BY e.id",
        )
        .bind(org.name.as_str())
        .fetch_all(&mut observer.connection)
        .await?;
        for env in environments {
            let namespace = name::env_key(&org.name, env);
            let outcomes: Vec<_> = events
                .iter()
                .filter(|event| event.0 == env.as_str() && event.2 == namespace)
                .map(|event| event.1.as_str())
                .collect();
            assert_eq!(outcomes, ["started", "succeeded"], "{namespace}");
        }

        drop(observer);
        let check_skip = async |rows: Vec<_>, upgraded: Vec<u32>| {
            let output = run_with_deadline(rollout(), rollout_deadline).await?;
            let skipped: Vec<_> = output.lines().filter(|line| line.starts_with("skipped ")).collect();
            let expected = environments.map(|env| format!("skipped {}/{env}", org.name));
            assert_eq!(skipped.len(), expected.len());
            assert!(expected.iter().all(|line| skipped.contains(&line.as_str())), "{output}");
            let after_skip = rollout_state().await?;
            assert_eq!(after_skip, rows, "refresh journal counts and applied digests");
            assert_eq!(release_revisions(org, &releases).await?, upgraded, "Helm revisions for {releases:?}");
            Ok::<_, anyhow::Error>(())
        };
        check_skip(rows, upgraded).await?;

        let host_uids = async || {
            let mut uids = BTreeSet::new();
            for triple in [&prod.triple, &preview.triple] {
                let pods = environment_host_pods(org, triple).await?;
                ensure!(!pods.is_empty(), "no host pods in {}", triple.env);
                for pod in pods {
                    uids.insert((triple.env.as_str(), pod.metadata.uid.context("host pod UID")?));
                }
            }
            Ok::<_, anyhow::Error>(uids)
        };
        let hosts = host_uids().await?;
        let mut values: Value = serde_json::from_reader(std::fs::File::open(&outputs.platform_values_file)?)?;
        let mut registry: Vec<Value> = serde_json::from_str(
            wamn_platform_install::org::field(&inputs, "registryEgress")?,
        )?;
        let added = "192.0.2.1/32";
        registry.push(json!({"cidr":added, "port":443}));
        values["registryEgress"] = Value::Array(registry);
        let file = tempfile::NamedTempFile::new()?;
        serde_json::to_writer(file.as_file(), &values)?;
        let mut deploy = org.cluster.operator_command();
        deploy.args(["platform", "deploy"]).arg(file.path())
            .arg("--chart").arg(&outputs.bundle).args(["--only", "platform"]);
        run_with_deadline(deploy, rollout_deadline).await?;
        let changed = read_inputs().await?;
        assert_ne!(inputs_digest(&changed), inputs_digest(&inputs));
        let output = run_with_deadline(rollout(), rollout_deadline).await?;
        assert!(!output.lines().any(|line| line.starts_with("skipped ")), "{output}");
        let rows = check_applied(&changed).await?;
        for env in environments {
            let namespace = name::env_key(&org.name, env);
            let policy = Api::<NetworkPolicy>::namespaced(org.cluster.client.clone(), &namespace)
                .get("allow-host-to-registry").await?;
            let holds_added = policy.spec.iter()
                .flat_map(|spec| spec.egress.iter().flatten())
                .flat_map(|rule| rule.to.iter().flatten())
                .filter_map(|peer| peer.ip_block.as_ref())
                .any(|block| block.cidr == added);
            assert!(holds_added, "{namespace} does not allow {added}");
        }
        assert_eq!(host_uids().await?, hosts);
        check_skip(rows, release_revisions(org, &releases).await?).await?;
        Ok(())
    }
}

async fn require_limits(org: &Org, projects: &[&Triple], pool: i32) -> anyhow::Result<()> {
    // This environment has one host pod, so its app role gets one guest pool.
    for triple in projects {
        let mut observer = common::admit_observer(&org.cluster, triple).await?;
        until(Duration::from_secs(120), "project app connection limit", async || {
            let matches: bool = sqlx::query_scalar(
                "SELECT rolconnlimit = $2 FROM pg_catalog.pg_roles WHERE rolname = $1",
            )
            .bind(WorkloadRoleFamily::App.login_name())
            .bind(pool)
            .fetch_one(&mut observer.connection)
            .await?;
            Ok(matches.then_some(()))
        })
        .await?;
    }
    Ok(())
}

async fn require_saved_settings(env: &common::Env, pool: i32, budget: i32) -> anyhow::Result<()> {
    let mut observer = env.org.cluster.observe_system().await?;
    let matches: bool = sqlx::query_scalar(
        "SELECT guest_pool_size = $3 AND readiness_budget_seconds = $4
         FROM registry.env WHERE org = $1 AND env = $2",
    )
    .bind(env.triple.org.as_str())
    .bind(env.triple.env.as_str())
    .bind(pool)
    .bind(budget)
    .fetch_one(&mut observer.connection)
    .await?;
    ensure!(matches, "unexpected last successful environment settings");
    Ok(())
}

async fn release_revisions(
    org: &Org,
    releases: &BTreeSet<(String, String)>,
) -> anyhow::Result<Vec<u32>> {
    let mut revisions = Vec::with_capacity(releases.len());
    for (namespace, release) in releases {
        let secrets = Api::<Secret>::namespaced(org.cluster.client.clone(), namespace);
        let selector = ListParams::default().labels(&format!("owner=helm,name={release}"));
        let history = secrets.list_metadata(&selector).await?;
        let mut latest = None;
        for labels in history.items.into_iter().filter_map(|item| item.metadata.labels) {
            let revision: u32 = labels
                .get("version")
                .with_context(|| format!("Helm revision for {namespace}/{release}"))?
                .parse()?;
            if latest.as_ref().is_none_or(|(current, _)| revision > *current) {
                latest = Some((revision, labels));
            }
        }
        let (revision, labels) =
            latest.with_context(|| format!("Helm release {namespace}/{release} is absent"))?;
        ensure!(
            labels.get("status").is_some_and(|status| status == "deployed"),
            "{namespace}/{release} revision {revision} is not deployed"
        );
        revisions.push(revision);
    }
    Ok(revisions)
}
