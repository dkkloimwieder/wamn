# Deployment

A chart is a Helm package of Kubernetes resources.
Deployment consumes pinned artifacts, whose digests identify exact bytes.
It does not compile source, build JavaScript, publish packages, or select application releases.
A fresh platform contains zero application environments and zero application releases.

[Building](building.md#platform-artifacts) explains how to prepare the chart bundle.
Use a developer machine with Helm 4 and an administrator kubeconfig.
For a first install with an empty database, run `wamn platform deploy <values> --system-database new`.
The command uses the current Kubernetes context. Helm validates the operator's values against the platform chart schema.
Set `WAMN_RELEASE_CHART` to the prepared bundle directory or its published OCI digest reference. You can also pass it with `--chart`.

For infrastructure or platform deployments, `wamn platform deploy` checks the system Cluster before the first Helm change.
If the Cluster is absent and the deploy includes infrastructure, the command requires `--system-database`.
Without this option, the command refuses the deploy and names both choices.

- `new` creates an empty system database. The command refuses this choice if you set `systemDatabase.recovery`.
- `restore` starts from the [system archive](backup-and-recovery.md#restore-the-system-database). The command refuses this choice if you omit `systemDatabase.recovery`.

If the Cluster exists, the option has no effect.
If the Cluster is absent, the command refuses `--only platform`.

The command installs or upgrades infrastructure first, then the platform. Helm waits for the system SQL Job before it applies the platform workloads. Identity reports readiness through its `/readyz` probe.
Use `--only infrastructure` for cert-manager, trust-manager, CloudNativePG, Barman Cloud, the system database, and Traefik when enabled.
Use `--only platform` for the shared platform workloads on an existing infrastructure install.
The system SQL Job requires `credential_root` in `database.json` in the `wamn-system-sql` ConfigMap.
If the field is missing, upgrade infrastructure with `--only infrastructure` from the same bundle before the platform upgrade.
Run the infrastructure install when you change the kind value `envDefaultCpuMillicores`. The infrastructure release writes this value for new environments.

`systemDatabase.instances` defaults to 1. Use 1 or at least 3. Both charts reject 2, even on the first install pass.
With 3 instances on separate nodes, the database can lose one node or pod without losing a confirmed write.
You can upgrade nodes one at a time. The scheduler prefers separate nodes.
The primary waits for any one standby to confirm each write. CloudNativePG uses a quorum for failover and a disruption budget for planned maintenance.
If two of the three instances fail at once, writes wait.
Replication cannot cover cluster or region loss or undo a mistaken delete.
Use [backups](backup-and-recovery.md) for cluster loss or a mistaken delete. Recovery stays within one region.

If a full deploy creates a system database with 3 or more instances, the platform install starts when the primary and one standby are ready.
Before the command reports success, it waits until all instances are ready. Both waits share a limit of 16 minutes, and the error names the Cluster.
If the Cluster already exists, or if you use `--only infrastructure`, the command waits for all instances before it continues.
If a deploy stops during these waits, run the same command again.
If it stops while Helm runs, the release can stay pending, and Helm then refuses the next deploy. The command does not recover this state (`wamn-der5n.43`).

We measured the install on kind with 3 instances on 2027-01-01. Other work ran on the computer during both runs.
In the run "After", the platform install ran at the same time as the copy for the third instance.

| Step | Before | After |
| --- | --- | --- |
| First instance ready after the Cluster starts | 81 s | 70 s |
| Second instance ready after the first | 66 s | 45 s |
| Third instance ready after the second | 38 s | 48 s |
| Platform install starts after the first infrastructure pass starts | 309 s | 209 s |
| Platform and logs are ready after the first infrastructure pass starts | 430 s | 308 s |

Each new standby copies the database with `pg_basebackup`, which first waits for a checkpoint. PostgreSQL normally spreads the writes of a checkpoint over time.
In the system database, `checkpoint_completion_target` is 0, so PostgreSQL writes a checkpoint at full speed.
In the install, this wait fell from 27 s to 0.5 s for the second instance, and from 11 s to 0.3 s for the third.

Plan a change from 1 to 3 for a quiet time. Writes wait until the first standby follows the primary.
In two runs on kind, the longest wait of a write was 16.7 seconds and 18.5 seconds. We have not measured this wait on GKE, because the GKE check started with 3 instances.

The primary holds a lease, which is a time-limited claim to be the primary. After the loss of the primary, another instance can take over only when this lease ends and the quorum allows a failover.
The system database uses a lease of 6 s, a renewal limit of 4 s and a retry every second. Project databases keep the defaults of 15 s, 10 s and 2 s.
If a primary cannot renew its lease for a short time, it continues. It stops if another instance holds the lease.
If the primary reaches neither the Kubernetes API nor the other instances, Kubernetes restarts it.
An existing install uses the new values after its primary pod restarts.

The `system_failover` journey deletes the pod of the primary without a grace period. We measured these times on kind, on one computer.
The column "Before" shows four runs with the default lease. The other columns show three runs on 2027-01-01 with the lease of 6 s.

| Measurement | Before | Run 1 | Run 2 | Run 3 |
| --- | --- | --- | --- | --- |
| Another instance is the primary | 24 s to 37 s | 14 s | 14 s | 20 s |
| Control writes fail | 22 s to 51 s | 7 s | 8 s | 18 s |
| Sign-in fails | 16 s to 60 s | 8 s | 8 s | 24 s |
| Three instances are ready again | 51 s to 78 s | 23 s | 23 s | 41 s |

The times start at the deletion, except the two failure times. These start at the first failed request.
No confirmed write was lost.
The first of the four earlier runs did not reach three ready instances (`wamn-rnp3y`, fixed).

After a failover, the other standby needed 4 s to 10 s in these three runs to follow the new primary. Until then, writes wait.
The standby waits up to 5 s for a connection to the lost primary. It then asks the backup archive for the new timeline.
It does not wait for `wal_retrieve_retry_interval`, so we keep the default of that setting.

On GKE, the loss of a node takes longer, because a lost VM sends no reply and no reset to its clients.
We measured these times on 2027-01-01 with GKE `1.36.6-gke.1146000` and five `e2-standard-2` nodes.
This was before the lease of 6 s and before the changes in [pod counts and the loss of a node](#pod-counts-and-the-loss-of-a-node). We did not measure the times again.
Each test cut the power of one VM at once. The times start at the power cut. The last four rows show how long each function was down.

| Measurement | a: system primary | b, run 1: system primary, control and the database operator | b, run 2: the same | c: project primary |
| --- | --- | --- | --- | --- |
| Kubernetes marks the node as not ready | 57 s | 51 s | 51 s | 51 s |
| Google starts the VM again | 180 s | 126 s | 225 s | 180 s |
| Another instance is the primary | 81 s | 150 s | 243 s | 195 s |
| All pods are ready again | 225 s | 231 s | 351 s | 265 s |
| Sign-in | 156 s | 224 s | 340 s | single failures until 40 s |
| Control | 86 s, then 35 s | 218 s | 333 s | single failures until 20 s |
| Application calls | 3 s and 4 s | 0 s | 0 s | 194 s |
| Change events | 156 s | 172 s | 0 s | 231 s |

No confirmed control write or application write was lost in these tests. Every stored row gave one change event.
A user whose access an administrator removed just before the power cut never got access again.
A lost NATS member started again on another node.

These points explain the differences:

- In test a, the lost node also ran the change reader. In run 1 of test b, it also ran the standby of the project database.
- CloudNativePG, the `barman-cloud` plugin and control each ran one pod. If the lost node had that pod, Kubernetes started a new pod on another node.
  In these tests, the new pod came between 98 s and 200 s, when Google replaced the VM and the old node object disappeared.
- Without the operator, no failover started (`wamn-der5n.35`).
  Without the plugin, the operator started no failover for any Cluster with backups (`wamn-der5n.36`).
- Identity used a dead database connection again. Identity stayed not ready for 78 s to 141 s after the new primary was there (`wamn-der5n.33`).
- PostgreSQL sends a change event only after the standby has the write (`synchronized_standby_slots`).
  With two instances, the loss of the standby stops the change events until a standby is back. Application writes continue, and no event is lost.

With 3 or more instances, each system Pooler runs two pods. Each `postgres.pooler.*.maxDbConnections` cap covers the whole endpoint.

### Pod counts and the loss of a node

Set these pod counts in the platform values. The default of each is 1, and `values-gcp.yaml` sets 2.

| Value | Pods | If the only pod is on the lost node |
| --- | --- | --- |
| `cloudnative-pg.replicaCount` | CloudNativePG operator | No database failover starts until a new pod runs. |
| `plugin-barman-cloud.replicaCount` | Backup plugin | The operator starts no failover for a Cluster with backups until a new pod runs. |
| `control.replicas` | Control of each org | Control does not answer until a new pod runs. |

Kubernetes prefers different nodes for the pods of each Deployment, but two pods can run on one node.
Without a second pod, the default toleration keeps the old pod for 300 seconds after Kubernetes marks the node as lost.
With two pods, one operator pod leads, and the other takes over when the lease of the first ends. Each plugin pod answers calls.
After the loss of a plugin pod, the operator can still wait up to 30 seconds on each open connection to that pod. We did not test this on GKE.

Control uses a rolling update that keeps the old pod until a new pod is ready.
`wamn org create` and `wamn platform rollout` keep the password of the control login if the Secret still fits it.
To force a new password, remove the annotation `wamn.dev/control-verifier-sha256` from the control login Secret. Then run `wamn org create` again.
To apply a changed `control.replicas`, run `wamn platform deploy` and then `wamn platform rollout`.
The rollout skips an org that has no active environment (`wamn-der5n.40`). For such an org, run `wamn org create` again.
An existing install keeps its own copy of the values. Add the three values to that file.

The [change reader](../architecture/platform-services.md#events) always runs one pod, because PostgreSQL allows one active reader for each replication slot.
Kubernetes removes it 30 seconds after it marks the node as lost, and then starts a new reader on another node.
The change events of that project wait in PostgreSQL until the new reader runs.
No event is lost while the waiting changes stay below `max_slot_wal_keep_size`. Above this limit, PostgreSQL ends the replication slot, and the reader reports a [capture gap](backup-and-recovery.md#recover-a-lost-cdc-slot).

Identity runs two pods. It never uses a database connection again after a failure or a timeout.
Control and the hosts refresh the public keys of identity at half of their lifetime.
If identity does not answer, they accept valid access tokens that a known key signed.
This ends when the keys expire, at most 300 seconds after the last refresh began.
After that, they answer HTTP 503 until identity answers again.

### NATS members

NATS runs three members, including on kind. Each member runs JetStream.
On kind, each NATS member pod requests 70 millicores of CPU, for a total of 210 millicores across all three pods.
Each project has a [Data change stream and a Topic stream](../architecture/platform-services.md#events). Both use three replicas. Consumers inherit the three replicas from their stream.
The JetStream file store size and volume size apply to each member.
Kubernetes prefers to place NATS members on different nodes and can place them together on one node.

The environment worker looks up both project streams through the NATS Service.
To refresh an existing stream, the worker uses that connection to check the stream.
If NATS reports that a stream is missing or that JetStream is not enabled for the account, the worker connects to each member.
It uses its stream administrator credentials for these connections.

If a member refuses the login, the worker waits about one second and tries that member once more, inside the same deadline.
If the member refuses the login again, stream provisioning stops and names that member in the error.
If a member is down, stream provisioning stops at once and names that member in the error.
Run the operation again after the member accepts connections.
Provisioning refuses an existing stream with a different replica count and reports the stream name and both counts.

Existing orgs can have installed packages in the platform repository.
The upgrade does not move or copy these packages.
During rollout, the worker reads installed package digests from the [org repository](building.md#pushing-a-package).
If an installed digest is missing there, the project refresh fails and the rollout stops. (`wamn-der5n.15.9`)

After a platform upgrade or a change to platform values, run `wamn platform deploy`.
Then run `wamn platform rollout` with the same administrator kubeconfig.
The command installs each active org with an active environment without sending another owner invitation.
It brings each of those environments to the chart bundle and the platform values that `wamn platform deploy` installed.
The command prints `skipped <org>/<env>` for environments that meet both skip conditions.
Both stored digests must be equal to the current digests, and the environment must have active projects with applied settings.
The first digest is the `appChart` digest. The second digest is the SHA-256 of the data of the `wamn-org-inputs` ConfigMap.
A platform upgrade changes the first digest. A changed platform value that reaches `wamn-org-inputs` changes the second digest.
The rollout then refreshes every environment with applied project settings. Host pods restart only if the new value changes the host pod template.
For an environment without applied projects, every rollout runs `wamn env create` again.
Environment creation, environment apply, and project deployment removal clear both stored digests. Only `env.refresh` on an active environment sets them.
If a step fails, the command reports the first error and stops.
Fix the error and run `wamn platform rollout` again to continue.
The command reads active environments in active orgs in org and environment order.
Each SQL Job returns up to 13 rows, at most 4,018 bytes of the 4,096-byte termination message.
Each page starts after the last org and environment pair from the previous page.

Set `registryEgress` to the registry's CIDR blocks and TCP ports. If the list is empty, the command uses the IP address and port from `registryEndpoint`.
The platform install requires one of these inputs and records the resolved list in `wamn-org-inputs`.

## NATS cluster timings and known failure

The platform runs nats-server 2.15.4, set by the `natsImage` anchor in `deploy/charts/platform/values.yaml`.
The pinned wasmCloud release uses nats-server 2.12.15, so the platform differs from that pin on purpose (owner decision 2026-12-15).
The platform deploys its own NATS server and keeps the wasmCloud bundled broker disabled, so the wasmCloud pin does not select the server version.
Version 2.15.4 contains the fix for the 409 `Batch Completed` failure that is described at the end of this section.
Only fresh installs ran on 2.15.4. Nobody tested an in-place upgrade of a running 2.12.15 cluster to 2.15.4.
The NATS upgrade guide says: "we highly recommend upgrading from at least v2.14.7 to v2.15.x for the smoothest upgrade experience". [Upgrade to NATS 2.15](https://docs.nats.io/release-notes/upgrade-to-2.15)

- The usage check uses `crates/identity/src/nats/monitor.rs::USAGE_CHECK_TIMEOUT` for a 3 s deadline that starts with the first read. After a conflict, `crates/identity/src/nats/monitor.rs::check_shrink` waits 500 ms before the next read. If the conflict remains at the deadline, identity refuses the decrease.
- The environment worker's HTTP request to identity has a 5 s limit set by `crates/identity-client/src/lib.rs::REQUEST_TIMEOUT`.
- Claim confirmation uses `services/identity-service/src/nats.rs::REQUEST_TIMEOUT` to wait up to 2 s for all members to acknowledge the account claim. The same limit applies to each claim lookup and usage request.
- The workflow pull consumer in `services/host/src/host/workflow/broker.rs::Consumer::create` sets a 30 s acknowledgment wait. The host passes this value to `crates/broker/src/events.rs::event_consumer_config`. NATS can deliver a message again if the host does not acknowledge it in time. No measurement backs this wait yet. The 409 experiment measured frame order.

GCP requires each NATS member on its own node. Kind has one node, so its members only prefer separate nodes.

The measurements below are from 2026-12-06 UTC on nats-server 2.12.15 with three NATS members in a one-node kind cluster.
Nobody repeated these measurements on 2.15.4.
The machine had an 11th Gen Intel Core i7-1185G7 (4 cores, 8 threads, 3.00 GHz).
It had 60 GiB of memory and a Samsung SSD 980 PRO 1 TB NVMe disk.

- Stream creation started immediately after all members acknowledged a new account, through a member other than the JetStream metadata leader. NATS returned error 10039 on 5 of 50 first creates. Repeats succeeded 288 to 343 ms after the error in four cases and after 9027 ms in one case.
- After deleting a three-replica stream, all members reported zero usage within 1597 ms in the slowest run that waited for zero.
- With all members up, all members received the revocation claim within a 6 ms span. With one member down, identity answered 503 after two of three acknowledgments, 2138 ms after the request (01:54:09.678 to 01:54:11.816 UTC). With identity stopped after publication, the restarted member took about 2 minutes to sync the claim.

With slow NATS or a member down, a 2 s lookup, 3 s usage check, and 2 s confirmation can exceed the 5 s client limit.
If the environment worker reports an identity request timeout, run the operation again.
If a NATS member is down, `wamn env create` fails when it publishes an account, and account limit decreases fail.
Run these operations again after the member returns.

These timings depend on the target hardware.
Measure these timings and the pull acknowledgment wait on every new target, including different hardware and GKE, before production use.
Record the results in this section.

On nats-server 2.12.15, the host's workflow fetch of a data-change event failed with status 409 `Batch Completed`.
For a fetch with a byte limit, the replicated consumer sent the status before the message. The status ended the fetch early. [nats-server issue #8916](https://github.com/nats-io/nats-server/issues/8916)
Pull request #8925 fixes the order, and nats-server 2.14.11 and 2.15.4 contain it. [nats-server v2.15.4](https://github.com/nats-io/nats-server/releases/tag/v2.15.4)
On 2.15.4 the workflows journey passed on kind on 2026-12-16, and no pod log had a `Batch Completed` line (`wamn-6n6uf`).

## Upgrade the runtime operator to 2.14.0

This release changes five custom resource definitions (CRDs).
Host adds optional `reservedPorts`.
Workload and the three workload templates add optional `pluginSecretFrom` and `service.ports` fields.
On existing clusters, apply all five definitions before you run `wamn platform deploy`.
Helm installs these definitions on a fresh cluster and skips existing definitions in the chart's `crds/` directory. [Helm CRD handling](https://helm.sh/docs/chart_best_practices/custom_resource_definitions/)

Run this command from the repository root with the target Kubernetes context selected.

```bash
tar -xOzf deploy/charts/platform/charts/runtime-operator-2.14.0.tgz \
  runtime-operator/crds/runtime.wasmcloud.dev_hosts.yaml \
  runtime-operator/crds/runtime.wasmcloud.dev_workloaddaemonsets.yaml \
  runtime-operator/crds/runtime.wasmcloud.dev_workloaddeployments.yaml \
  runtime-operator/crds/runtime.wasmcloud.dev_workloadreplicasets.yaml \
  runtime-operator/crds/runtime.wasmcloud.dev_workloads.yaml |
  kubectl apply --server-side --force-conflicts -f -
```

## Move applications to WorkloadDaemonSet

An application release now runs as a WorkloadDaemonSet, with one instance on each matching host pod. Before this release, an application ran as a WorkloadDeployment with one instance.
`wamn platform rollout` does not deploy applications again. Until its next deploy, each existing application keeps its WorkloadDeployment. Control status leaves it out, `wamn rollback` refuses it, and only one host pod serves it.
After the platform upgrade, deploy each application once. Find the package digest of each application in its WorkloadDeployment:

```bash
kubectl get workloaddeployments -n <org>--<env> \
  -o custom-columns='APP:.metadata.annotations.wamn\.app,DIGEST:.metadata.annotations.wamn\.package-digest'
wamn deploy --env env.yaml --app <app> --release <digest>
```

The first deploy replaces the WorkloadDeployment with a WorkloadDaemonSet. The application can have no instance for a short time during that deploy.
If that deploy fails, Helm rolls back to the WorkloadDeployment. So the worker and the project operation account keep their rights on WorkloadDeployments.
The project admission policy checks WorkloadDeployments, and the environment quota counts them. These rights and checks exist only for the move. Bead wamn-il8am removes them.
If the readiness check fails after Helm reports success, the worker rolls back and Helm restores the WorkloadDeployment. The worker then reports the rollback as failed, because the restored release has no WorkloadDaemonSet to check.

## Upgrade the ingress guest for signed request events

The ingress guest is the component that receives the HTTP requests of an application. It now calls `finish` in `wamn:ingress/routing@0.1.0`.
The host uses that call to write the [event for a signed request](../architecture/execution.md#signed-inbound-route-diagnostics).
The interface version stays 0.1.0, so the version does not show whether a host supplies `finish`.
The upgrade and rollback orders in this section come from the code. Nobody tried them on a cluster yet.

`wamn platform rollout` replaces the hosts. It does not replace the ingress guest, because each application release pins its own ingress image.
The rollout also gives hosts a label for each project they serve.
An older application release selects only the host group. It can keep running after project deactivation until you deploy it again.
The new release also selects the project label. Without a matching host, the application has no instance.
Upgrade in this order:

1. Run `wamn platform deploy`.
2. Run `wamn platform rollout`, and wait until it finishes.
3. Deploy each application again with its current package digest. `wamn status` reports that digest.

```bash
wamn deploy --env env.yaml --app <app> --release <digest>
```

Do not deploy an application while the rollout runs. For each org, the rollout first gives control the new chart bundle, and then it replaces the hosts of each environment.
A deploy between these two steps selects the new ingress guest for a host that does not supply `finish`. That host cannot start the workload.
The deploy then fails, and the application returns to its previous release. A first install is removed.

Between steps 2 and 3, the old ingress guest runs on the new host. Requests and responses work as before.
In the upgrade that adds topic messages, an application does not start on the new host until you deploy it again, so follow [its upgrade steps](queued-automation.md#upgrade-data-change-workflows).
The host writes an `unfinished` event without a status for each authenticated signed request, also for a request that succeeded.
The severity is `warn`, or `error` if the host knows an operation failure. The `log_level` of the connection still applies.
Do not read these events as failed requests until you deploy the application again. Events for refused requests are correct.

An old host cannot start the new ingress guest. If you roll back the hosts first, each application from step 3 has no instance until you deploy it again.
To roll back the hosts, do these steps in this order:

1. Run `wamn rollback <app> --revision <N> --env env.yaml` for each application. Select a revision from before step 3. It restores the old ingress guest, which runs on both hosts.
2. Run `wamn platform deploy` with the previous chart bundle.
3. Run `wamn platform rollout`.
4. If an application has no such revision, deploy it again now. It has no instance from the rollout until this deploy finishes.

After step 1 of the rollback, the `unfinished` events return until the old hosts run.
A revision from before step 3 can also contain an older package. Make sure that it works with the installed schema, as [rollback](#rollback-and-maintenance) describes.

## Local platform

Use Docker, kind 0.33.0, Helm, kubectl, OpenSSL, and the pinned KCL compiler on the deployment host.
Run `mise install` from the repository root to install the pinned kind and KCL binaries.
Make sure that `kcl` is on `PATH`. [Tool installation](building.md#repository-tasks-and-tools)
Keep registry, database, and broker credentials outside committed files.
Certificate subjects must match the endpoint names that their clients verify.

Set `CARGO_TARGET_DIR` before you build. [Checkout setup](building.md#building)
Build the `wamn` command in debug mode.
Add `$CARGO_TARGET_DIR/debug` to `PATH`.

```bash
cargo build --locked --offline -p wamn-cli
export PATH="$CARGO_TARGET_DIR/debug:$PATH"
```

From the source checkout, create the local cluster, OCI registry, and object store.

```bash
cargo xtask kind-cluster-create
```

The command reuses the `wamn-local` cluster and the registry at `localhost:5001` if they already exist.
It creates or reuses the RustFS container at `127.0.0.1:9100` and prepares the `wamn-files` and `wamn-web` buckets.
It also prepares the `wamn-logs` bucket for the [logs collector](../../deploy/charts/logs/README.md).
It installs one lifecycle rule for each retention class in [the retention file](../../deploy/charts/logs/files/retention).
Each rule deletes objects under `logs/retention=<days>d/` after that number of days.
It makes a writer account that can only put objects under `logs/` in `wamn-logs`.
It writes the writer keys to the Secret `wamn-logs/wamn-logs-writer` as `AWS_ACCESS_KEY_ID` and `AWS_SECRET_ACCESS_KEY`.
It first creates the `wamn-logs` namespace with the ownership metadata of the platform Helm release.
Each run replaces the writer account, so only the newest key is valid.
It uses the pinned node image when it creates a cluster. [Kind configuration](../../deploy/kind/kind-config.yaml)
Copy the kind values file to `platform-kind.yaml`.
Add the printed `registryEndpoint`, `objectStore`, and `postgres` blocks.
The S3 backup endpoint uses the RustFS container address and TCP port 9000.
The project NetworkPolicy permits this address and port through `objectStore.egress`.
Both `kind-cluster-create` and `journey-cluster` prepare the `wamn-backups-platform` bucket and the `platform` namespace.
To serve the console on kind, run [`cargo xtask journey-cluster --chart <bundle> --console`](running-tests.md#console-journey).
Before `env create`, the journey calls `cargo xtask journey-inputs <org>/<env>`.
Its `prepare_inputs` function prepares the `wamn-backups-<org>--<env>` bucket after it creates the environment namespace.
Each bucket has a separate user with access to that bucket only.
The command writes `ACCESS_KEY_ID` and `ACCESS_SECRET_KEY` to the `wamn-backups` Secret in the corresponding namespace.
Each run removes previous users for that bucket after it updates the Secret.
The kind values file sets the publishing address to `localhost:5001`.
If you set `registryEndpoint`, pods use the chart's registry Service by default.
Set `podRegistry` to override the address that pods use. [Kind values](../../deploy/charts/platform/values-kind.yaml)
Prepare the artifacts as [building](building.md#platform-artifacts) describes.

Select the `kind-wamn-local` Kubernetes context.
Install the infrastructure release to label the `platform` namespace.

```bash
kubectl config use-context kind-wamn-local
wamn platform deploy platform-kind.yaml --chart /var/tmp/wamn-platform-chart --only infrastructure --system-database new
```

Identity uses the `key` entry in `platform/wamn-oauth` to encrypt its signing keys.
If the Secret is missing, create it with a random 32-byte key.

```bash
(
  set -e
  secret=$(kubectl -n platform get secret wamn-oauth --ignore-not-found -o name)
  if [ -z "$secret" ]; then
    key_file=$(mktemp)
    trap 'rm -f "$key_file"' EXIT
    openssl rand -out "$key_file" 32
    kubectl -n platform create secret generic wamn-oauth --from-file="key=$key_file"
  fi
)
```

Create the `hosts` namespace with the ownership metadata for the platform Helm release.

```bash
kubectl --context kind-wamn-local apply --server-side -f - <<'EOF'
apiVersion: v1
kind: Namespace
metadata:
  name: hosts
  labels:
    app.kubernetes.io/managed-by: Helm
  annotations:
    meta.helm.sh/release-name: wamn
    meta.helm.sh/release-namespace: platform
EOF
```

Create or update `hosts/wamn-object-store` with the current keys from the RustFS container.

```bash
(
  set -euo pipefail
  umask 077
  key_dir=$(mktemp -d)
  trap 'rm -f -- "$key_dir/access-key" "$key_dir/secret-key"; rmdir -- "$key_dir"' EXIT
  store_env=$(docker inspect --format '{{range .Config.Env}}{{println .}}{{end}}' wamn-object-store)
  access_key=$(printf '%s\n' "$store_env" | sed -n 's/^RUSTFS_ACCESS_KEY=//p')
  secret_key=$(printf '%s\n' "$store_env" | sed -n 's/^RUSTFS_SECRET_KEY=//p')
  test -n "$access_key" && test -n "$secret_key" || exit 1
  printf '%s' "$access_key" > "$key_dir/access-key"
  printf '%s' "$secret_key" > "$key_dir/secret-key"
  kubectl --context kind-wamn-local -n hosts create secret generic wamn-object-store --dry-run=client -o yaml \
    --from-file="$key_dir/access-key" --from-file="$key_dir/secret-key" |
    kubectl --context kind-wamn-local -n hosts apply --server-side --force-conflicts --field-manager=wamn-object-store -f -
)
```

Install the platform. Helm adopts the `hosts` namespace.

```bash
wamn platform deploy platform-kind.yaml --chart /var/tmp/wamn-platform-chart --only platform
```

If `logs.enabled` is true in the values, the platform step also installs the `wamn-logs` release after the platform release.
The kind values file sets `logs.enabled` to true.
Before any install starts, the command makes sure that `logs.clusterName`, `logs.bucket`, `logs.storeDirLimitSize`, the `objectStore` address and egress, the `wamn-logs` namespace, and the `wamn-logs-writer` Secret with both keys exist.
If one of them is missing, the command stops and names it.
The command waits until the collector DaemonSet is ready.
If the logs install fails after the platform is installed, install the logs release again with `--only logs`.

```bash
wamn platform deploy platform-kind.yaml --chart /var/tmp/wamn-platform-chart --only logs
```

### Org log reader key

Control reads application logs of its org from the log store with a reader key.
When `logs.enabled` is true and `objectStore` is set, the platform chart writes `logsEnabled`, `logBucket`, `logEndpoint` and `logRegion` to `wamn-org-inputs`.
The org install and preflight build control's store settings from these inputs. The collector writes to the same store.
The environment install then sets `OTEL_LOGS_EXPORTER=none` on the host, because the collector reads the host's events.
It also mounts the Secret `wamn-logs-reader` from the org namespace at `/etc/wamn/log-reader`.
The org chart does not make this Secret. If it does not exist, `wamn logs read` refuses with `not_found` on the field `log_store`.
On kind, `cargo xtask journey-inputs` for the org makes a reader account and writes the Secret.
The store must list keys in sorted order, as S3 and RustFS do. The reader stops a listing at the first key past the requested hours.

To make the key on another S3 store, do these steps:

1. Write a policy file with the four application prefixes of the org. Take the days from [the retention file](../../deploy/charts/logs/files/retention).
   ```json
   {"Version":"2012-10-17","Statement":[
     {"Effect":"Allow","Action":["s3:GetObject"],"Resource":[
       "arn:aws:s3:::<bucket>/logs/retention=7d/apps/org=<org>/*",
       "arn:aws:s3:::<bucket>/logs/retention=14d/apps/org=<org>/*",
       "arn:aws:s3:::<bucket>/logs/retention=30d/apps/org=<org>/*",
       "arn:aws:s3:::<bucket>/logs/retention=90d/apps/org=<org>/*"]},
     {"Effect":"Allow","Action":["s3:ListBucket"],"Resource":["arn:aws:s3:::<bucket>"],
      "Condition":{"StringLike":{"s3:prefix":[
       "logs/retention=7d/apps/org=<org>/*",
       "logs/retention=14d/apps/org=<org>/*",
       "logs/retention=30d/apps/org=<org>/*",
       "logs/retention=90d/apps/org=<org>/*"]}}}]}
   ```
2. Add a user, create the policy from the file, and attach the policy to the user. With RustFS, use `rc`:
   ```bash
   rc admin user add <alias>/ "$ACCOUNT" "$SECRET"
   rc admin policy create <alias>/ logs-reader-<org> policy.json
   rc admin policy attach <alias>/ logs-reader-<org> --user "$ACCOUNT"
   ```
3. Write the key as JSON with the fields `ACCESS_KEY_ID` and `ACCESS_SECRET_KEY` to the key `credentials.json` of the Secret `wamn-logs-reader` in the org namespace. Do not put the key in Helm values.

If the key changes, replace the Secret. Kubernetes updates the mounted file, and the next query uses it. Control needs no restart.
On GCS, control uses its pod credentials and reads no key file. The GCS check is not done yet.

### Read application logs

An org admin, a project admin of the named environment, or a user with the `log.read` permission in the project environment reads the logs of one application with `wamn logs read`.
The command prints one JSON object for each event.

```bash
wamn logs read --project <project> --env <env> --app <app> \
  --start 2026-12-18T10:00:00Z --end 2026-12-18T11:00:00Z --lowest info --row-limit 100
```

The time range is at most 7 days. `--connection-id`, `--run` and `--trace-id` limit the result further.
If the result is incomplete, the command prints the rows, names the reason, and exits with an error.
To let a user read logs without admin rights, give one of the user's roles the `log.read` operation in the project environment.
The grant covers every app of that project environment.
Use the [role commands](#user-roles) to find the role and principal ID.
Replace `fixture`, `env.yaml` and `viewer` with your project, environment file and role.

```bash
wamn grant-permission --project fixture --env env.yaml --role viewer --operation wamn-control:log/read
wamn grant-role --project fixture --env env.yaml --role viewer --user-id "$PRINCIPAL_ID"
```

`wamn revoke-permission` with the same operation removes the permission.
Control reads the grant at each query, so the next query after a revoke is refused.
A caller without the permission, an unknown project or environment, and an inactive user all get the same `permission-denied` refusal.

For app file storage on kind, bind a connection with `integration_type` and `auth_type` set to `s3`.
Set the connection's `parameters` to these values. Use a nonempty `prefix` for the app's files.

```json
{
  "endpoint": "http://wamn-object-store.platform.svc.cluster.local:9000",
  "container": "wamn-files",
  "prefix": "my-app/files"
}
```

Set `ACCESS_KEY_ID` in the credential JSON to the `access-key` value from the `hosts/wamn-object-store` Secret.
Set `ACCESS_SECRET_KEY` to the `secret-key` value from the same Secret.
`wamn connection test` reports `storage health failed` for the kind store.
The control probe requires HTTPS and applies the cloud address rule, which refuses private addresses.

`cargo xtask build-platform` writes the bundle's digest reference to `chart.ref` in the bundle folder.
`wamn platform deploy` records the reference in `wamn-org-inputs`, and `wamn org create` uses it for control's `chart` setting.

If the chart registry uses private CAs, set `WAMN_OCI_CA_PATHS` to the colon-separated PEM file paths for preflight and deploy.

The published application bundle includes the infrastructure, platform, org, environment boundary, environment host, and project charts.
If either the cert-manager or CloudNativePG validating webhook lacks its CA bundle, Helm runs a first infrastructure pass.
This pass registers their custom resource types and disables trust-manager, Barman Cloud, and the system database templates.
The installer waits for both CA bundles. Then Helm applies the full infrastructure release and enables trust-manager, Barman Cloud, and the system database.
If the system database has backups and the ObjectStore resource type is missing, a pass without the database runs just before the full pass.
If this deploy creates a system database with 3 or more instances, this pass always runs, and Helm does not wait in the full pass.
In this case, the installer waits for the Certificates of the release and for the [database instances](#deployment).
Both passes include the network policy for system database clients.
Helm keeps the database, its certificates and issuers, and the SQL ConfigMap during a repeated first pass and on infrastructure uninstall.
The installer waits for the trust-manager webhook CA before it installs the platform chart. The webhook admits the platform's trust Bundles.
The platform chart runs the system SQL Job before it installs the database Poolers, shared identity, edge, NATS, the wasmCloud runtime operator, and the collector.
The org chart owns control, RBAC, and network policies.
On kind, create a registry file with `{"auths":{"localhost:5001":{},"wamn-registry.platform.svc.cluster.local:5000":{}}}`.
If you set `podRegistry`, use that address for the second entry.
Save the file as `/private/registry-auth.json`.
On kind, prepare the org namespace and image pull Secret before you create the org.
For GKE, start at [Google Cloud platform](#google-cloud-platform).
Set `org` to the org slug.
If the namespace is new, give Helm ownership when you create it.

```bash
kubectl create namespace "$org"
kubectl label namespace "$org" app.kubernetes.io/managed-by=Helm
kubectl annotate namespace "$org" meta.helm.sh/release-name=wamn-org \
  "meta.helm.sh/release-namespace=wamn-helm-$org"
kubectl -n "$org" create secret generic wamn-registry-pull \
  --type=kubernetes.io/dockerconfigjson \
  --from-file=.dockerconfigjson=/private/registry-auth.json
```

If removal of a pending org install deletes the namespace, prepare the namespace and its Secrets again.
A user can belong to only one org. Use an owner email that does not belong to a user in another org.
An inactive membership in another org also blocks the invitation.
After this update, run `wamn platform deploy` before `wamn org create`.
On Google Cloud, org creation now needs `clusterName` and `zone` from `wamn-org-inputs`.
Run `wamn org create <org> --owner <email>` with the admin kubeconfig.
On Google Cloud, the command first sets up the [certificate and DNS records](gcp.md#org-certificate-and-addresses) and the [org repository and grants](gcp.md#registry-access).
For a new org there, it can take an hour, because it waits for the certificate before it invites the owner.
If it stops, run the same command again. This is not enough for a failed certificate. In that case, follow the [steps for a failed certificate](gcp.md#failed-org-certificate).
The command reads the org chart from the pinned platform bundle and runs from any folder without a checkout.

Use the same kubeconfig to run `wamn org deactivate <org>` or `wamn org activate <org>`.
Deactivation stops hosts, application workloads, and capture readers in every environment with applied projects.
This includes inactive environments where an earlier shutdown failed.
The command then blocks new commands and logins, even if a worker Job fails.
It waits for earlier worker Jobs to finish and looks for remaining host and reader pods.
If the org is already inactive, the command repeats the inspection without starting worker Jobs.
The org keeps its control pod, namespaces, databases, streams, NATS accounts, Secrets, publications, and capture positions.

If a stop fails or pods remain, the error names the affected environments. The org stays inactive.
Run `wamn org activate <org>`. Correct the affected environments. Run `wamn org deactivate <org>` again.

Activation restores admission under the existing grants and restores compute from the stored settings.
Readers resume at their saved positions. Environments that were already inactive stay at zero.
If restoration fails in one environment, the command continues and reports all affected environments.

The org chart creates the control Secret.
Its platform Job writes the control username and password.
The command upgrades the org release and waits for control to restart before it runs the invitation Job.
The Job records its start and result as `org_create` in the system journal, including failures before the org is registered.
[Org chart](../../deploy/charts/org/README.md)

If the Job fails to update the Secret, the control login stays unusable until the Job succeeds.
To run the Job again, repeat `wamn org create <org> --owner <email>` with the same owner email.
For an active owner who already enrolled, control returns HTTP 204 without sending mail or changing the user or owner records.

If the owner email belongs to another org, control refuses the invitation with HTTP 409.
The command exits with `Error: Job <org>/wamn-org-invitation-<suffix> failed`. The invitation Job's log shows the HTTP 409.

Each of the three NATS members has its own 20 GiB JetStream volume and its own 1 GiB resolver volume.
The chart value `global.natsFileStoreBytes` sets a 16 GiB file store limit per member for NATS and identity. [Platform chart](../../deploy/charts/platform/README.md)

On kind, prepare the environment namespace and its Secrets before you create the environment.
For GKE, start at [Google Cloud platform](#google-cloud-platform).
Set `org` and `env` to the slugs in `env.yaml`.
If the namespace is new, give Helm ownership when you create it.

```bash
namespace="$org--$env"
kubectl create namespace "$namespace"
kubectl label namespace "$namespace" app.kubernetes.io/managed-by=Helm
kubectl annotate namespace "$namespace" "meta.helm.sh/release-name=env-boundary-$env" \
  "meta.helm.sh/release-namespace=wamn-helm-$org"
kubectl -n "$namespace" create secret generic wamn-registry-pull \
  --type=kubernetes.io/dockerconfigjson \
  --from-file=.dockerconfigjson=/private/registry-auth.json
```

If the platform uses local OAuth encryption and the environment key is missing, create a random 32-byte key.
Keep this key on retries.

```bash
(
  set -e -o pipefail
  openssl rand 32 | kubectl -n "$namespace" create secret generic wamn-oauth \
    --from-file=key=/dev/stdin
)
```

Set `WAMN_REGISTRY_AUTH_FILE` to the registry file for Helm's chart pull.
Set `prod: true` in the environment file to mark the environment as prod. An org can have one prod environment or none.
Before the first apply, run `wamn env create --env env.yaml` with the admin kubeconfig.
The first commit of the environment fixes this value in `registry.env.prod`.
The command checks that the names fit and commits the env and quota through a SQL Job in `platform`.
The same Job clears the recorded bundle and inputs digests before the command upgrades the environment boundary.
The command reads the environment boundary chart from the pinned platform bundle. It installs the chart in the org Helm storage namespace.
The chart adopts the workload namespace and creates the environment Helm storage namespace.
It adds `wamn.dev/prod=true` to the prod workload namespace.
The chart prepares the worker's basic-auth Secret and restores its fixed username if it is missing.
A second Job creates or repairs the login and writes the password if the login or either Secret key is missing after Helm runs.
A later `wamn env create` keeps the password when the login and password key exist, even if Helm restores the username.
The chart also prepares the NATS user Secrets. The worker fills the host credentials before Helm starts the host group.
For each new environment on kind, the chart sets the default container CPU request to `10m` (10 millicores).
If the chart supplies no value, the database sets the request to `100m`.
The chart supplies the environment account, worker configuration, network policies, and quotas.
The command also brings the environment to the current platform release.
If the environment has applied projects, the command starts an environment refresh Job and waits for its result.
For an active environment, the worker upgrades the project and host releases from the registry and runs pending platform project migrations.
The worker keeps application configuration and deployed application releases.
For an active environment, the worker records the bundle digest, the inputs digest and the successful refresh result in one transaction.
For an inactive environment, the worker stops hosts and readers and records only the refresh result.
If the refresh Job fails, `wamn env create` fails with its error.
Control reads the environment OAuth key when a user starts and finishes an authorization.
If the Job fails to publish the worker credentials, repeat `wamn env create` to complete the worker Secret.
If the worker cannot log in after an interrupted `wamn env create` from an older release, repair its Secret.
Remove the `password` key from the `wamn-apply-db` Secret, then rerun `wamn env create`.
If provisioning fails, repeat `wamn env create --env env.yaml` with the original environment file and `prod` value.
If Helm reports a pending boundary release, make sure that no installer is active.
On retry, the command uninstalls a pending first install or rolls back a pending upgrade.
If the quota changes in the system database, run the command again to apply it.

The system database stores each environment's NATS limits in `registry.env`.
The defaults are 64 connections, 2,000 consumers per stream, 10,000 subscriptions per connection, and 1 MiB per message.
Each project adds room for two streams and reserves 512 MiB on each member.
It also increases the account's JetStream storage limit by 512 MiB times the number of members.
Identity refuses requests that raise the account's storage limit above the platform limit.

Use the system database's administrative connection to update the `nats_*` columns.
Bind the provisioning actor in the same transaction so that PostgreSQL can record the edit.

```sql
BEGIN;
SET LOCAL ROLE wamn_system;
SELECT set_config('wamn.principal_id', wamn_authority.platform_principal('wamn:provisioning')::text, true),
       set_config('wamn.role', '', true), set_config('wamn.app', '', true),
       set_config('wamn.operation', 'wamn:provisioning', true);
UPDATE registry.env SET nats_connections = 96 WHERE org = 'acme' AND env = 'dev';
COMMIT;
```

Identity scans active environments every 30 seconds and retries account revisions until NATS acknowledges them.
Identity refuses to publish a decrease that conflicts with live use.
The previous revision continues to apply [until the new limits fit](#nats-cluster-timings-and-known-failure).
A decrease in the payload limit requires no active connections or stored messages.

The local collector uses debug export.

<a id="collector-url-queries"></a>

In every environment, the collector removes the query from `http.uri` and `url.full` on every span.
It removes the user name and password from `url.full`.
It removes the query from the `uri` attribute of span events and log records.
A host at debug level still writes the full URI to its own pod log.

Put trace statements in separate, explicit context groups.
A flat list that mixes span and span event contexts silently skips spans without events in collector version 0.166.0.

Kubernetes and its operators own running resources. Helm owns release revisions.
WAMN stores no generic installation-completion ConfigMaps and has no numbered resume steps.
SQLx records the system migrations that ran. Every apply runs pending migrations and reapplies system grants. [Apply order](#platform-database-initialization)

On upgrade, [migration 0013](../../deploy/sql/system/0013_project_admin_env.sql) replaces each project admin grant with one grant per active deployment of that project.
A project with no active environment keeps no grant. The migration preserves existing access without recording a loss.
Only org admins administer environments that you create later.

If migration history is missing from an existing database, restore its matching backup.
Follow the [system database recovery checks](backup-and-recovery.md#restore-the-system-database) before you resume traffic.
Rebuild old bootstrap databases on kind and in development. [Cleanup](#cleanup)

### Local access and owner invitation

When identity uses local mail, it writes invitations inside the identity pod.
An administrator sends invitations through the `user.invite` control route.
The local outbox is temporary pod storage. Keep invitation codes and passwords out of logs.

A port-forward connects a local port to a pod.
The control Service selects the org's control Deployment, `c-<org>`.
Use `mgmt.<org>.<base>`, where `<base>` is the platform chart's `platformDomain`.
The example uses org `local` and host `mgmt.local.wamn.localhost`.
Export the cluster access file to a private directory:

```bash
umask 077
mkdir -p /tmp/wamn-local-access
kind export kubeconfig --name wamn-local --kubeconfig /tmp/wamn-local-access/kubeconfig
kubectl --kubeconfig /tmp/wamn-local-access/kubeconfig -n local \
  port-forward deployment/c-local 8080:8080
```

Keep that command running while you use the service.
Send control requests to `http://127.0.0.1:8080` with `Host: mgmt.local.wamn.localhost`.
From another terminal, read the unauthenticated control response:

```bash
curl -i -H 'Host: mgmt.local.wamn.localhost' http://127.0.0.1:8080/wamn_control/control/mine
```

This request must return HTTP 401.
A permitted control query requires a password-login token for the org audience.
The local TLS ingress listens on host port 443.
Port 80 reaches the same ingress controller.
For the same control call through web on port 80, use `http://mgmt.local.wamn.localhost/wamn_control/control/mine`.
On port 443, the org certificate covers `local.wamn.localhost` and `*.local.wamn.localhost`.
To use HTTPS, export the public CA from the kind cluster and pass it to curl.
If you use HTTPS with `wamn` or a browser, add the CA to the client's trust store.

```bash
kubectl --context kind-wamn-local -n hosts get secret wamn-edge-ca \
  -o 'jsonpath={.data.tls\.crt}' | base64 --decode > /tmp/wamn-local-access/edge-ca.crt
curl -i --cacert /tmp/wamn-local-access/edge-ca.crt \
  https://mgmt.local.wamn.localhost/wamn_control/control/mine
```

Kind selects no hosted UI artifact.
After you trust the local CA, [sign in with the CLI](#sign-in-with-the-cli) at `https://mgmt.local.wamn.localhost`.

Call an application route through web at `/<project>/<app>/api/<route path>` on the environment host.
Web removes the app mount and the `/api` prefix before it forwards a route declared by the app.
Find the route paths in `wamn.http.routes` in the application's HTTP WorkloadDaemonSet.
This key is under `localResources.config` for the `ingress` component.
The platform fixture declares `/widget/list` in `routes.operations`. [Platform fixture manifest](../../packages/fixtures/platform_fixture/wamn.k)

After you deploy the platform fixture, call its widget list route without a token. This request returns HTTP 401.

```bash
curl -i 'http://dev.local.wamn.localhost/fixture/platform-fixture/api/widget/list?selector=%7B%7D'
```

The [smoke journey](../../tests/journey-tests/tests/smoke.rs) makes sure that an authorized widget list request returns HTTP 200.

`GET /<project>/<app>/` serves the pinned web client for that application.
If the app has no pinned web client, `GET` and `HEAD` at its mount return HTTP 404 with an empty body.

### Cleanup

Stop the port-forward with Ctrl-C.
Delete the local cluster when its databases are no longer needed. This deletes its platform data.
Keep the shared registry container and its volume for later builds.

```bash
kind delete cluster --name wamn-local
```

To rebuild a disposable platform, repeat the local platform steps.
A new platform starts with zero applications. Redeploy each required application through `wamn deploy`.

## Google Cloud platform

This procedure uses project `wamn-dev`, registry `us-central1-docker.pkg.dev/wamn-dev/wamn`, domain `wamn.dev`, and telemetry bucket `gs://wamn-dev-otel`.
For another installation, use its values in the configuration, commands, and linked tests.

Set up the edge address and certificate. [Edge setup commands](gcp.md#set-up-the-edge-address-and-certificate)
Provision the GKE cluster and select its administrator context. [Cluster commands](gcp.md#create-the-gke-cluster)
Before the tests, have the owner follow the private DNS setup. [Owner zone commands](gcp.md#private-dns-zones)
Run the [private DNS and HTTPS tests](gcp.md#test-private-dns-from-the-cluster).
For the first org and environment, start at step 1. Return here at step 3. [GKE org and environment procedure](gcp.md#fresh-install-procedure)

<a id="gke-platform-values"></a>

On the first install, copy the GCP values file to `platform-gcp.yaml`. [GCP values](../../deploy/charts/platform/values-gcp.yaml)
Set `gcp.projectId` and `gcp.projectNumber` together. Quote the project number as a string of digits without a leading zero.
On upgrades, keep `platform-gcp.yaml`. Add `gcp.projectNumber` and `edge.gateway.dnsZone` if they are missing. Update the mail fields in that file.
Set `edge.gateway.dnsZone` to the name of the Cloud DNS zone in `gcp.projectId` that holds the platform domain.
Set `registryEgress` to the restricted address range and port for Artifact Registry on GKE.

```yaml
registryEgress: [{cidr: 199.36.153.4/30, port: 443}]
```

Before the first registry pull, select the agent's `CLOUDSDK_CONFIG`. [Agent configuration](gcp.md#who-runs-these-commands)
Save the Docker configuration to a file. Use the hostname from your published chart reference as the `credHelpers` key.
The example shows the recorded hostname, `us-central1-docker.pkg.dev`.
Helm uses the helper to pull the pinned chart with the agent's credentials.

```json
{"credHelpers":{"us-central1-docker.pkg.dev":"gcloud"}}
```

Export `HELM_REGISTRY_CONFIG` with the absolute path to that file. Leave `WAMN_REGISTRY_AUTH_FILE` unset.
Use a published bundle built from a revision that includes commit `86e763fa0`.
Export `WAMN_RELEASE_CHART` with the published OCI digest reference before the deploy command.

```bash
export HELM_REGISTRY_CONFIG='/absolute/path/to/docker/config.json'
export WAMN_RELEASE_CHART='<published OCI digest reference>'
```

Before deploy, select a `gcloud` login with the [permissions for keys and backup buckets](gcp.md#operator-permissions).

<a id="prepare-the-platform-namespace"></a>

Prepare the `platform` namespace, so that you can create its Secrets before the deploy. The infrastructure release adopts this namespace.
If the namespace exists with other Helm ownership, the command fails. In this case, stop.

```bash
(
  set -e
  existing=$(kubectl get namespace platform --ignore-not-found -o name)
  if [ -n "$existing" ]; then
    ownership=$(kubectl get namespace platform \
      -o jsonpath='{.metadata.annotations.meta\.helm\.sh/release-name}{" "}{.metadata.annotations.meta\.helm\.sh/release-namespace}{" "}{.metadata.labels.app\.kubernetes\.io/managed-by}')
    if [ "$ownership" != "wamn-infrastructure platform Helm" ]; then
      printf 'Namespace platform has unexpected Helm ownership. Expected platform/wamn-infrastructure with app.kubernetes.io/managed-by=Helm.\n' >&2
      exit 1
    fi
  else
    kubectl create -f - <<'EOF'
apiVersion: v1
kind: Namespace
metadata:
  name: platform
  labels:
    app.kubernetes.io/managed-by: Helm
  annotations:
    meta.helm.sh/release-name: wamn-infrastructure
    meta.helm.sh/release-namespace: platform
EOF
  fi
)
```

Run the Resend setup on every deployment. [Resend setup](gcp.md#resend)
To change an existing key, follow [Rotate the Resend key](gcp.md#rotate-the-resend-key).
You can deploy with a published bundle that pins the platform UI digest.
If you build the bundle, pass the GCP values file with `--cluster` to `cargo xtask build-platform` to include the UI. [Platform UI on GKE](gcp.md#platform-ui-on-gke)
Deploy infrastructure and the platform with one command. For a new cluster, select the system database:

```bash
wamn platform deploy platform-gcp.yaml --system-database new
```

To recover a lost cluster, use `--system-database restore` instead. [Cluster recovery](backup-and-recovery.md#restore-a-lost-kubernetes-cluster)
On an upgrade, omit `--system-database`.
The kind setup in `xtask/src/kind.rs` uses the same order: namespace, Secrets, then one full deploy. It uses local mail, so it creates no Resend Secret.
This order works on kind, but we have not run it on GKE yet.

After platform deployment, run the [identity, image pull, and trace tests](gcp.md#gke-platform-tests).
On a first install, resume at step 4 only after steps 1 through 3 finish and the tests pass. [GKE org and environment procedure](gcp.md#fresh-install-procedure)
On an upgrade, run `wamn platform rollout` with the same administrator kubeconfig.
For the invitation failure and retry, see the [2026-12-06 GKE account](gcp.md#create-an-org-and-environment-on-gke).

The GCP collector uses a persistent queue and exports traces and logs to the telemetry bucket through its direct grants. See [owner input 5](gcp.md#1-owner-inputs).
The collector applies the same rules on GCP. [Collector URL rules](#collector-url-queries)

With only the platform and infrastructure charts installed, identity is the only service that sends telemetry.
Identity samples 10 percent of new traces by default and sets `OTEL_LOGS_EXPORTER=none`.
Log objects appear only after a workload sends logs over the OpenTelemetry Protocol (OTLP).

On 2026-12-07, cluster `wamn` ran GKE `1.36.4-gke.2377003` on three `e2-standard-2` nodes.
The 19 other pods in `platform`, `cert-manager`, `hosts`, and `dkk` ran. The `dkk/prod` environment had no pods.
GKE now logs and monitors system components only, with managed Prometheus disabled.
Each node offered 1930m CPU, 6,026 MiB memory, 17.5 GiB ephemeral storage, and space for 110 pods.
Each row shows the requests from all pods on one node.

| CPU request | Memory request |
| --- | --- |
| 1534m (79 percent) | 2,962 MiB (49 percent) |
| 1200m (62 percent) | 2,128 MiB (35 percent) |
| 1444m (74 percent) | 2,885 MiB (47 percent) |

The 36 GKE system pods all ran in `kube-system` and requested 1,898m CPU and 3,734 MiB memory in total.
The `gke-managed-*` and `gmp-system` namespaces had no pods.
`fluentbit-gke` collects system component logs only, and `gke-metrics-agent` collects GKE system metrics, which include CPU and memory use of workload containers.
The largest per-node system requests included `anetd` (200m, 200 MiB), `fluentbit` (105m, 230 MiB), and `gke-metadata-server` (100m, 100 MiB).
`kube-dns` requested 110m CPU and 115 MiB memory on each of two nodes.
The 19 other pods in `platform`, `cert-manager`, `hosts`, and `dkk` requested 2,280m CPU and 4,240 MiB memory in total.
The three nodes had about 1,612m CPU and 10,100 MiB memory available for more requests.

With GKE defaults on 2026-12-06, the third install of commit `45cecb18d` used only the platform and infrastructure charts. Per-node totals were 1539m CPU and 2,996 MiB, 1261m CPU and 2,275 MiB, and 1399m CPU and 2,695 MiB. The 41 system pods in `kube-system`, `gke-managed-*`, and `gmp-system` requested 2,001m CPU and 3,877 MiB memory in total.

Each node had a 45 GiB boot file system and used 11.1 to 11.4 GiB. Container images accounted for 4.6 to 4.8 GiB per node.
The `wamn-pg-1` volume used 10 GiB on `standard-rwo`. Three NATS resolver volumes used 1 GiB each on `standard-rwo`.
Three NATS JetStream volumes used 20 GiB each on `standard` (`pd-standard`). The collector queue used 1 GiB on `standard`.
With the boot disks, `pd-balanced` disks used 163 GB of the 200 GB SSD quota. See [owner input 2](gcp.md#1-owner-inputs).

After org and environment creation on 2026-12-06, GKE cluster `wamn` ran on three `e2-standard-2` nodes.
Each node offered 1930m CPU and 6,026 MiB memory for pods.

| Node | CPU request | Memory request |
| --- | --- | --- |
| `gke-wamn-default-pool-f52f7006-9w0k` | 1539m (79 percent) | 2,996 MiB (49 percent) |
| `gke-wamn-default-pool-f52f7006-kg7x` | 1311m (67 percent) | 2,307 MiB (38 percent) |
| `gke-wamn-default-pool-f52f7006-tsx1` | 1449m (75 percent) | 2,919 MiB (48 percent) |

The org added one control pod that requested 100m CPU and 256 MiB memory.
The environment had no projects and ran no pods.

On 2026-12-07, the owner applied project `inventory` to `dkk/prod` and deployed `wamn-inventory`. The cluster ran on three `e2-standard-2` nodes.
The project apply Job ran for 91 s, and the release deploy Job ran for 29 s.

| Node | CPU request | Memory request |
| --- | --- | --- |
| `gke-wamn-default-pool-f52f7006-36zz` | 1534m (79 percent) | 2,610 MiB (43 percent) |
| `gke-wamn-default-pool-f52f7006-cmrk` | 1760m (91 percent) | 3,427 MiB (56 percent) |
| `gke-wamn-default-pool-f52f7006-xdsm` | 1334m (69 percent) | 2,514 MiB (41 percent) |

The project added three pods that requested 450m CPU and 576 MiB memory in total.
The host requested 250m CPU and 64 MiB. The CDC reader and the database instance each requested 100m CPU and 256 MiB.
The three nodes had about 1,162m CPU and 9,526 MiB memory available for more requests.

On 2027-01-01, the GKE check ran on five `e2-standard-2` nodes without node roles.
It used 3 system database instances, one org, one environment, one project with 2 database instances and the fixture application.

| Node | CPU request | Memory request |
| --- | --- | --- |
| `gke-wamn-default-pool-757dc6ff-6vsb` | 1274m (66 percent) | 2,530 MiB (42 percent) |
| `gke-wamn-default-pool-757dc6ff-bgt5` | 1484m (76 percent) | 2,898 MiB (48 percent) |
| `gke-wamn-default-pool-757dc6ff-kmgl` | 1594m (82 percent) | 3,013 MiB (50 percent) |
| `gke-wamn-default-pool-757dc6ff-n7f5` | 1350m (69 percent) | 2,064 MiB (34 percent) |
| `gke-wamn-default-pool-757dc6ff-rtv7` | 1374m (71 percent) | 2,850 MiB (47 percent) |

The 30 WAMN and operator pods requested 4,130m CPU and 7,440 MiB memory. The 54 GKE system pods requested 2,946m CPU and 5,915 MiB memory.
After the loss of one node, all pods fit on the other four nodes.
These numbers are from before the second pods of the operator, the plugin and control. Each second pod requests 100m CPU and 256 MiB more.

### Node roles

The platform value `nodeRoles` puts project databases and environment hosts on their own nodes.
The default is `false`. With `false`, the charts render the same objects as before, and pods use the default placement.
The kind and GCP values files leave it off.

| Role | Pods | Node label | Node taint |
| --- | --- | --- | --- |
| `database` | Every CloudNativePG instance of a project database | `wamn.dev/role=database` | `wamn.dev/role=database:NoSchedule` |
| `host` | The environment host pods | `wamn.dev/role=host` | `wamn.dev/role=host:NoSchedule` |
| `platform` | All other pods: NATS, edge, control, identity, CDC reader, operators, and platform databases | `wamn.dev/role=platform` | None |

With `nodeRoles: true`, the database and host pods select the label of their role and tolerate its taint.
The other pods select no label. The taints keep them off the database and host nodes. Nothing reads the `platform` label.
Create the labeled and tainted nodes before you set the value. Otherwise the database and host pods stay `Pending`. [GKE node pools](gcp.md#node-pools-for-node-roles)

Add the value to the platform values file, for example `platform-gcp.yaml`.

```yaml
nodeRoles: true
```

The platform chart writes `nodeRoles` to `wamn-org-inputs`. The org install copies it to the control and worker settings as `node_roles`.
Control and the environment worker then add the selector and the toleration to the env chart `placement` values and the project chart `cluster` values.

To apply a change, run `wamn platform deploy platform-gcp.yaml --only platform`, then `wamn platform rollout`.
The rollout installs each org again. It refreshes each environment that has at least one applied project and whose applied bundle is not the deployed bundle.
The refresh renders the host and project releases again. An environment with no applied project has no host or database to move. CloudNativePG then restarts each database instance on a database node.
If the bundle did not change, the rollout skips the environment. To apply the value there, run `wamn env create --env <file>` for that environment again.
An environment apply is not needed.

### Host core instances

The platform value `hostCoreInstances` sets how many core instances each environment host pod admits at once. The env chart renders it as the host flag `--core-instances`, and the host reads the flag.
If the value is null, the chart renders no flag, and the host uses its default, `DEFAULT_CORE_INSTANCES` in `crates/engine/src/engine.rs`. A request holds the core instances of the ingress component and of the application component that serves it. When the pool is full, the host refuses the next instantiation.
The host sets no memory count, so wasmCloud sizes the memory, stack and component instance pools to the same count, and the table pool to four times it. Each unit of the setting therefore adds one linear memory slot, one fiber stack and four tables to the pool. A memory slot reserves 4 GiB of address space and a 32 MiB guard. A stack maps 2 MiB at startup, and a table reserves 160 KiB. Each of these uses physical memory only when a guest touches it. The guest memory budget of the host bounds the physical memory.

```yaml
hostCoreInstances: 768
```

The platform chart writes `hostCoreInstances` to `wamn-org-inputs`. The org install copies it to the control and worker settings as `host_core_instances`. Control and the environment worker add it to the env chart values as `coreInstances`.
Apply a change in the same way as `nodeRoles`.

## Sign in with the CLI

Set `WAMN_CONTROL_URL` to `https://mgmt.<org>.<domain>` for control commands.
Run `wamn login --url 'https://mgmt.<org>.<domain>'` with the same URL.
Enter your email at the prompt or pass `--email '<email>'`.
At the `Password:` prompt, type your password. The terminal hides what you type.
If you pipe the password through standard input, pass both `--password-stdin` and `--email`.

The CLI saves one JSON session file per HTTPS control URL, keyed by host and port.
It uses mode `0600` and writes to `$XDG_CONFIG_HOME/wamn/sessions/<url hash>.json`.
If `XDG_CONFIG_HOME` is unset or relative, the CLI uses `~/.config/wamn/sessions/<url hash>.json`.
The file contains `access_token`, `renewal_token`, `expires_at`, and `login_expires_at`.

The CLI renews a saved session before a request if its access token is expired or within 30 seconds of expiry.
If a request with a saved session returns HTTP 401, the CLI renews the session and retries the request once.
For scripts, CI, and journeys, supply `WAMN_TOKEN`. When set, it takes precedence over the saved session.

If a command takes `--app-url`, use HTTPS on the org host or one of its environment hosts.
Use the same port as `WAMN_CONTROL_URL` to reuse the management session.
Without `WAMN_CONTROL_URL`, the CLI uses the session for the application origin.

Run `wamn logout` to revoke the saved session for `WAMN_CONTROL_URL` and remove its file.
To select another org, run `wamn logout --url 'https://mgmt.<org>.<domain>'`.

## Apply projects to an environment

Before you start, provision the environment and create its projects in the org.
Sign in as an org administrator to apply the environment.

| Web | CLI |
| --- | --- |
| 1. Sign in at `https://mgmt.<org>.<domain>`. In *Projects*, select a project. Under *Environments*, enter the *Environment name*. Select *Open environment*. | 1. Run `wamn login --url 'https://mgmt.<org>.<domain>'`. Set `WAMN_CONTROL_URL` to the same URL. |
| 2. In *Projects in this environment*, select *Add project*. Select the project. Enter its database size and applications. Under *Backups*, select *Default*, *On* or *Off*. Select *Save project*. | 2. Add the project, its database size, and its applications to `projects` in [the environment file](#application-and-schema-operations). |
| 3. To change a project, select *Edit*. Update its fields. Select *Save project*. Select *Apply* to apply the projects. | 3. To change a project, edit its entry in `env.yaml`. Run `wamn env apply --env env.yaml` to apply the projects. |
| 4. To deactivate a project deployment, select *Remove from environment* for that project. | 4. To deactivate a project deployment, run `wamn env deactivate-project ORG/ENV/PROJECT`. If you apply the file again, omit that project. |

With *Default*, the console sends no backup setting. See [backup defaults](backup-and-recovery.md#schedule-and-status).
The project table and the form that opens when you select *Edit* show the saved backup settings.

## Application and schema operations

The native control service starts application operations as Kubernetes Jobs.
A Job runs one command to completion.
These routes require a password session and administrator authority for the requested project and environment.
The host supplies the organization.
Every request supplies `project` and `env`.
POST requests put those members under `value`.
GET requests use the existing read query parameters.
POST requests also supply `request_id` in the existing request envelope.

`POST /wamn_control/app/deploy` takes `app` and a published `release` digest.
The worker checks enabled workflows, applies the package SQL, then upgrades the application chart.
`POST /wamn_control/app/rollback` takes `app` and an optional `revision`.
It checks enabled workflows against the target and restores the chart content.

`POST /wamn_control/schema/diff` requires `app` and accepts an optional `release` digest.
`POST /wamn_control/schema/apply` requires both.
`POST /wamn_control/schema/reset` resets the selected project in a disposable environment.
These routes expose no system SQL operation.

Each start response returns `job`, the Kubernetes Job name.
`GET /wamn_control/operation/status` takes `project`, `env`, and that `job` reference.
It returns `state` and a log tail of at most 100 lines and 32 KiB.
States are `pending`, `running`, `succeeded`, and `failed`.
Every read repeats project authorization and compares the Job's target with the request.
Jobs stop after 15 minutes. The CLI and the console poll for up to 16 minutes.
If a status read gets no clear answer, both read again until that limit. A refusal ends the wait at once.
Neither of them sends the command that started the Job again.
Kubernetes removes completed Jobs after one hour.
The system database keeps an append-only journal for environment apply and project deactivation, deploy, rollback, schema apply and reset, and capture-gap repair.
Control records the authenticated caller and command start.
Control records dispatch failures and refusals, and workers record the results of operations they run.
After an upgrade fails, the worker reads Helm history once.
It records `rolled_back` if the two latest entries are `failed` then `deployed` and both timestamps fall within the upgrade command.
The journal remains after Kubernetes removes the Job and its logs.

The server selects the image, command, namespace, actor, chart, and credential references.
Operation workers stage the environment's apply login and system database CA in the Job's in-memory volume.
They stage project logins and the project CA as needed.
Reset keeps the replication position and removes package objects through their migration login.
SQL steps run inside the authorized operation Job with their owning role credentials.
The control image runs workers and reads the installed chart reference.
The installed control configuration names the pinned worker image and its configuration.
Project operations use the project operation ServiceAccount. It can read declared application workloads and stage named database credentials and CAs in the Job's database volume.
The project operation Job makes project and host chart changes under its own environment lifecycle lock.
Configure creates the CDC reader's ServiceAccount from `operations.capture`. The Deployment mounts the replication login and the project's database CA certificate. Data deletion removes the account with the reader.


[Sign in with the CLI](#sign-in-with-the-cli) before you run `wamn deploy` or `wamn rollback`.
The published `wamn schema diff`, deployed `schema apply`, and `schema reset` commands also use those routes.
The CLI starts the Job and polls `operation.status`.
It prints one line when the state changes and prints the log tail once when the Job ends.
A refused route or failed Job exits nonzero.
The CLI never retries a refused route through direct access.
Remote operations need no kubeconfig, target database URL, or local chart.
`mgmt` is not a valid environment name.
The environment file names the environment, its projects, and their applications.
An application command finds the project from the application name.
Control selects the runtime inputs.

Source publication stays local and returns the top package OCI digest.
Source builds use [committed PostgreSQL describe evidence](building.md#wamn-build).
To refresh the evidence during a source deploy, set `DATABASE_URL` and pass `--refresh-describe`.
For source deployment, set up [org registry access](building.md#org-registry-access).
The host takes one `--oci-ca-path` flag for each PEM file.
The worker uses the org origin for packages and application components. It uses the platform origin for integrations.
On kind, both origins use the local registry. The worker uses HTTP for its local registry reads.
`wamn publish` uses the existing build output and starts no Job.

Control selects the installed database, chart, registry and broker configuration.
The CLI sends database operations to the control service.
See [Native control](../architecture/control.md) for the service and worker configuration.

The registry stores applied project settings, web client versions, and connection aliases.
The shared environment owns its target, readiness budget, drain bound, project fact cache lifetime, and connection versions.
The top package pins its base packages by OCI digest.
Helm records the release history. A WorkloadDaemonSet exposes the applied package digest and Helm revision.

Use one `env.yaml` file for each environment. Each application name must be unique in the file.
Use 1 to 40 lowercase ASCII letters, digits, and single hyphens for application and project names.
Put hyphens between letters or digits.
See [Naming](../architecture/naming.md#environment-names) for the reserved project names.
The [environment schema](../../crates/env/env.schema.json) describes the YAML fields.
Set the optional top-level `host_pods` to a positive integer.
It sets the number of host pods that serve the environment. The default is 1.
Each host pod runs one instance of every application of the environment.
Set the optional top-level `guest_pool_size` to a positive integer.
It caps the guest SQL connections from each host pod to each project database.
The default is 16. Each project's app login limit is the pool size times `host_pods`.
Each project's platform login limit is 8 connections times `host_pods`, plus 4.
PostgreSQL `max_connections` is the sum of the project role limits plus 10, with a minimum of 100.
If you change `host_pods` or the pool size, apply checks the requested limits against the database budget.
For limits above 100, the budget allows one connection per 2 MiB of configured database memory.
PostgreSQL counts workers and WAL senders against its backend limit. The chart reserves room for those processes before it sets `max_connections`.
If a change would exceed a project's budget, `wamn env apply --env env.yaml` refuses before it changes the environment.
When you change `host_pods` or the guest pool size, include each hosted project that lacks saved sizing.
An apply changes every project database first and changes the host pods last.
When `host_pods` or `guest_pool_size` goes down, the database limits drop while the larger set of host pods still runs.
Until the host step ends, requests that need a new database connection can fail.
Scale down when the load is low.
Give each project its own `projects[].database` entry in the environment file.
Set `instances`, `storage`, `cpu`, and `memory` in each `database` entry.
Set `storage_class` in the same entry to select a Kubernetes StorageClass for the database disk.
If you omit `storage_class`, Kubernetes uses the default storage class for the disk.
Configure [the backup destination and network access](backup-and-recovery.md#configure-backups) before deployment.
Set `postgres.backup` to null, or supply `bucketPrefix` and `provider` in the platform values.
For `s3`, also supply `endpoint` and the Secret name in `secret`. For `gcs`, use pod identity.
Set `systemDatabase.backup.cadence` and `systemDatabase.backup.retention` to override the system defaults below.
Set `projects[].database.backup` to control backups for each project.
If you omit `backup`, WAMN uses the [backup defaults](backup-and-recovery.md#schedule-and-status).
Set `backup: {enabled: false}` to turn backups off.
Set `backup: {}` to turn backups on with the defaults. This requires a backup destination.
To change the schedule or retention, set these fields in the `database` entry.

```yaml
backup:
  enabled: true
  cadence: "0 0 2 * * *"
  retention: 14d
```

The example shows the defaults. Use six fields for the schedule, with seconds first.
For retention, use a positive integer followed by `d` for days, `w` for weeks, or `m` for months.
WAMN saves the effective settings when you apply the environment. A refresh uses the saved settings.

### Event retention

Set `projects[].event_retention` in the environment file. For example, add this setting alongside a project's `database` entry.

```yaml
event_retention: {data_change: none, topic: 7d}
```

Each field defaults to `none`. The stream then keeps only messages waiting for interested consumers, for up to seven days.
To retain delivered messages too, use a whole number of days from `1d` through `99999d`.
Each stream holds at most 256 MiB and drops the oldest messages first.
Environment apply changes the [streams](../architecture/platform-services.md#events) in place. Shortening retention can discard messages permanently.

### Project database parameters

Use `projects[].database.parameters` to override PostgreSQL defaults.
Use lowercase parameter names and string values, for example `parameters: {shared_buffers: "1GB", max_wal_size: "2GB"}`.
These defaults give you a starting policy. Measure your workload to find the best values.

| Parameter | Default |
| --- | --- |
| `shared_buffers` | One quarter of memory, at least 128 MB |
| `effective_cache_size` | Three quarters of memory |
| `maintenance_work_mem` | One sixteenth of memory, at least 64 MB |
| `max_wal_size` | One eighth of storage, at most 1024 MB |
| `wal_keep_size` | 512 MB |
| `io_method` | `worker` |
| `pg_stat_statements.max` | `10000` |
| `pg_stat_statements.track` | `all` |
| `pg_stat_statements.track_planning`, `track_io_timing` | `on` |
| `logical_decoding_work_mem` | 16 MB for two or more instances |

WAMN rounds sizes down to whole PostgreSQL MB (1 MiB).
Larger `shared_buffers` often needs a larger `max_wal_size`.
WAMN uses worker processes because the RuntimeDefault seccomp profile blocks `io_uring`.

WAMN refuses overrides for these parameters before Helm runs.

- The connection budget reserves `max_connections`, `max_worker_processes`, `max_wal_senders`, `autovacuum_worker_slots`, `reserved_connections`, and `superuser_reserved_connections`.
- Capture requires `wal_level`, `max_slot_wal_keep_size`, `max_replication_slots`, `wal_sender_timeout`, and `idle_replication_slot_timeout`.
- Failover requires `sync_replication_slots` and `hot_standby_feedback` on replicated databases. WAMN reserves both names for all instance counts.

Changes to `shared_buffers`, `io_method`, `pg_stat_statements.max`, `max_connections`, `max_worker_processes`, `max_wal_senders`, `autovacuum_worker_slots`, or `wal_level` require a restart.
A database CPU or memory change also restarts the database.
On the test cluster, an apply took 197 to 215 seconds with a primary restart and 6 to 8 seconds with a reload.
During shutdown, PostgreSQL refuses new connections while it waits up to 180 seconds for hosts to close their connections.
A database restart is downtime for the applications of the project.
Four ways to shorten it are untested, and they will be tested later: (a) stop the hosts first, (b) a low `smartShutdownTimeout`, (c) a switchover with two or more instances, and (d) a Pooler that pauses around the restart.
[Database restarts](../plan/audit.md#database-restarts) in the audit describes them.

For other parameters, query `pg_settings`. A row with `context = 'postmaster'` requires a restart.
If the database uses the PostgreSQL default of 128 MB, the first apply restarts it when the new `shared_buffers` exceeds 128 MB.
With whole MB rounding, this starts at `516Mi` of memory.

After Helm, WAMN waits for CloudNativePG to report the Ready condition for the current Cluster generation.
It also waits for the Database resource and certificates.
If connection limits increase or a capacity change is pending, apply waits for the new limits.
These waits share a 600-second limit.
The Ready condition does not mean that every configuration change is complete.
A later reload or restart can interrupt the remaining database work in the same apply.
The reload or restart can also occur after apply returns.
If apply fails during a reload or restart, wait for the database to recover.
Then run `wamn env apply --env env.yaml` again.

PostgreSQL can refuse to start with a value that WAMN and CloudNativePG accept, for example `huge_pages: "on"` on a node without huge pages.
If an apply changes the PostgreSQL parameters and the Cluster is not ready within the 600 seconds, the apply undoes its change:

1. It returns the project release to the revision that was deployed before the apply.
2. It deletes the database pods of this Cluster that are not ready. CloudNativePG makes new pods with the same volume.
3. It waits for the Ready condition and then fails with a message that names the replaced pods.

WAMN compares the new parameters with the ones of the apply before it, both for the new database size.
A change of only `instances`, `storage`, `cpu` or `memory` is thus not undone, also if it changes a derived default. Such an apply fails with the plain timeout, and the Cluster keeps the new size.
The undo returns all values of the project release, not only the parameters.
A healthy database that needs more than the 600 seconds to start after a parameter change is also undone. A long crash recovery can cause this.
The database is down from the restart until the end of the undo.
On the test cluster, the undo took 19 seconds and the failed apply returned after 631 seconds.
The message does not contain the PostgreSQL error, because PostgreSQL writes a start error as plain text.
Kubernetes removes the log together with the replaced pod, and the WAMN log archive does not hold PostgreSQL logs.
To see the cause, run the apply again and read the pod log while the apply waits:

```sh
kubectl -n "<org>--<env>" logs -l cnpg.io/podRole=instance -c postgres --tail=-1 | grep FATAL
```

Correct the value in the environment file and run the apply again.
The undo does not cover a worker that stops before the end, or a database that was down before the apply started.
For these cases, follow [Recover a project database that does not start](database-recovery.md).

### Application addresses and environment settings

Each app uses the path `/<project>/<app>/`.
If the environment file sets `prod: true`, web serves that app on `<org>.<domain>`.
Otherwise, web uses `<env>.<org>.<domain>`.
The `prod` and `disposable` fields both default to `false`.
The example uses `dev.local.wamn.localhost`. The platform's `platformDomain` value supplies the domain.
An application connection alias names a connection from the shared `connections` map.
Set `revocation_seconds` to an integer from 0 to 60 for the environment.
Deploy reads this value from the registry and sets the cache lifetime for environment status, subjects, PATs, and principal grants.
The grants include active roles and their permissions.
Grant changes take effect within that time, or on the next call when the value is zero.
Zero disables caching for these facts.
The optional `readiness_budget_seconds` field caps the readiness wait after Helm returns. The wait also ends when the operation phase ends.
It defaults to 600 seconds.
The optional `drain_bound_seconds` field sets how long the host can drain before shutdown.
It defaults to 300 seconds.
The environment chart requires a drain delay of at least five seconds and a drain bound of at least the delay plus 13 seconds.
If the delay includes a fraction of a second, round the minimum drain bound up to the next second.

On SIGTERM, the host goes unready and continues to serve requests for `--drain-delay`, which defaults to five seconds.
The host shares the drain bound across the delay, ingress wait, queue commits, workload stops, and native cleanup.
The host reserves five seconds for final teardown. Probe cleanup, runtime shutdown, and the log flush each get one second. The telemetry flush gets two seconds.
The draining host closes idle PostgreSQL connections at once and closes each active connection when its work ends.

Host pod readiness means that the host can accept workload placement.
With one host pod, an app route has no endpoint while that pod restarts (bead wamn-0vdmr).

Save this kind example as `env.yaml` in the repository root.
The platform registers the target named `cloud` on kind too.

```yaml
org: local
env: dev
target: cloud
revocation_seconds: 60
projects:
  - name: fixture
    database:
      instances: 1
      storage: 2Gi
      cpu: 200m
      memory: 256Mi
    apps:
      platform-fixture: {}
```

Helm installs, upgrades, and rollbacks use `--server-side=true`.
Environment and application installs and upgrades pass `--skip-crds`. The installation release provides the runtime resource types.
Org release records go in `wamn-helm-<org>`.
Host, project, and app release records go in `wamn-helm-<org>--<env>`.
Their workloads and credentials go in `<org>--<env>`. This layout requires a fresh installation.
The kstatus watcher retains `list` and `watch` on the non-Secret kinds that environment and application charts render.

`wamn env apply --env env.yaml` holds one environment lock.
The worker requires a provisioned environment with the same `prod` value as the file.
Before the first apply, create each project with the [`project.create` control route](../architecture/control.md#native-control).
The worker reserves the selected projects and clears the recorded bundle and inputs digests in the same transaction.
The worker asks identity to publish the environment account. It fills the shared host credential Secrets if they lack credentials.
After recovery and a second unfinished-run check, the worker writes the project's credential to `<project>.creds` in the shared CDC Secret.
The reader mounts only that key as `user.creds`.
The worker upgrades each selected project chart and runs its SQL in file order.
If the chart changes the running app login limit or `max_connections`, the worker checks for unfinished runs in every app in the project.
For a deployed project release, apply and refresh read both running limits before Helm recovery and again before chart submission.
If Helm has a pending revision, the worker also checks its limits and those of the rollback revision.
After any difference in these limits, the remaining checks in that apply cover every app in the project.
The same check protects chart updates that change capture or retain a reader during deactivation.
With `--data`, the worker requests foreground deletion of the reader Deployment with its checked UID.
The worker waits for the Deployment to disappear, then waits for any remaining reader ReplicaSets and Pods.
If the file no longer lists an application of a project, the worker stops that application. When one of these applications has unfinished runs, the worker refuses before it stops any of them, and names each unfinished run. Otherwise it prints `stopping <app> (release <name>)` and uninstalls each release. The project database and its data stay.
After the last selected project succeeds, the worker refreshes all active projects with saved chart settings.
During apply, both passes through the projects use the requested pool size for the app login limit.
If the pool grows, the worker waits for each primary PostgreSQL server to report the requested app login limit and `max_connections`.
It then uses the file's drain bound and guest pool size to upgrade the host.
After the host upgrade succeeds, the worker saves the pool size and timing settings.
On a full apply, the same transaction removes unused connection pins.
Only `env.refresh` on an active environment records the bundle and inputs digests.
If an earlier project configuration step fails, the worker stops and names the project. Fix the error and run the command again.
If the apply fails, the saved pool size stays at its last deployed value.
A refresh uses that pool size with the latest chart settings saved for each project.
A refresh uses the saved pool size without applying the budget check for a new request.
An omitted project schema mode follows the environment's disposable setting.
To allow schema reset, set `disposable: true` in the environment file.
Each apply writes this setting from the file.
The project chart declares one PostgreSQL Cluster and four managed logins per project.
The [PostgreSQL image](../../deploy/charts/infrastructure/postgres-image) sets the version for new system and project databases.
Installation does not upgrade existing databases.
Project upgrades omit the Helm wait flag. The worker saves the project's chart settings before it submits the chart.
Each project Cluster has a CA that signs four login certificates and a separate certificate for streaming replication.
See [Backup and recovery](backup-and-recovery.md) for backup settings.
The worker reads each required PostgreSQL cluster, Database, and reader Deployment by name.
The project chart declares a CloudNativePG Publication only when change data capture (CDC) includes tables.
During environment apply, the worker reads the publication tables from the installed package manifests.
It uses an empty list for a new project.
For each project, the worker waits for the database to be applied and allows up to 120 seconds for it to accept a SQL connection.
CloudNativePG creates the database and assigns ownership to `wamn_migration`. The worker installs the project schema.
For a new project, the worker temporarily grants `CREATE` on the database to `wamn_cdc`.
That login creates and owns the empty publication. The worker revokes `CREATE` before it creates the replication slot.
CloudNativePG updates the same publication when the first captured table appears.
When the last table drops, Helm removes the Publication object. The `retain` policy keeps the SQL publication.
The CDC reader waits up to 120 seconds for its slot before it starts replication.
The worker obtains a short-lived stream administration JWT from identity and creates both project streams. It then saves the project configuration, including app removals.
The reader stays paused while a capture gap is open.
The shared host group uses the runtime operator chart at version 2.14.0.
At startup, the host uses `POD_NAME` as its host ID and generates a scheduler user key in memory.
It sends the public key and its projected service account token to identity over HTTPS using `/etc/identity-ca/ca.crt`.
The host reads its other NATS credentials from `/etc/wamn/nats/` and trusts the broker CA at `/etc/wamn/nats-ca/ca.crt`.

Use an org admin session to stop or start a project or an entire environment.

```bash
wamn project deactivate PROJECT
wamn project activate PROJECT
wamn env deactivate ORG/ENV/PROJECT
wamn env activate ORG/ENV/PROJECT
```

On success, the CLI waits for each compute Job that Control returns.
A project command starts one Job in each active environment where the project has a deployment.
An environment command starts one Job for the whole environment.
If a Job fails or does not start, correct the error and run the same command again.

Use `wamn env deactivate-project ORG/ENV/PROJECT` to deactivate a project deployment.
Only an org administrator can run this command for an inactive project.
The registry keeps the inactive deployment and removes its project env memberships.
By default, deactivation keeps the Cluster, ObjectStore, and project certificate resources for recovery.
It deletes encrypted connection credential values from the retained database.
The worker sets the reader Deployment to zero replicas and waits for the reader pods to stop.
The next `wamn env apply` reuses the Cluster and publication and resumes the reader at the retained replication position.
Run `wamn env deactivate-project ORG/ENV/PROJECT --data` to remove kept resources for the active instance and older instances with a kept Cluster.
If the project release exists, the worker uninstalls it.
For each instance, the worker reinstalls the same release with the keep policy off, then uninstalls it and waits for deletion.
Type the same `ORG/ENV/PROJECT` at the terminal prompt, or pass `--confirm ORG/ENV/PROJECT` with `--data`.
Plain deactivation keeps both project streams and the registered reader credential. Identity revokes other project users.
The worker removes application access to the retained database.
For the last active project, the worker removes the host group. The environment boundary release keeps the shared host credentials.
With `--data`, the worker stops the reader and clears its registration.
It then removes both streams, the project credential from the shared Secret, the replication slot and the database.
The next apply creates a new Cluster and reader.

These lifecycle requests return Jobs. The CLI polls `env.operation_status`.
Use `wamn revoke-pat --project PROJECT --env env.yaml --prefix PREFIX` from an org admin session.
Other lifecycle operations take the coordinate and read the registry.
Helm history records the applied release. The top package's deploy section pins its dependencies, including indirect dependencies.
The configuration export contains no code selection.
Run `wamn env apply --env env.yaml` before deploying the application.
Use the source directory or set `RELEASE_DIGEST` to the full digest of a published release.

```bash
wamn deploy packages/fixtures/platform_fixture --app platform-fixture --env env.yaml
wamn deploy --release "$RELEASE_DIGEST" --app platform-fixture --env env.yaml
wamn rollback platform-fixture --env env.yaml
wamn rollback platform-fixture --revision 3 --env env.yaml
wamn status --env env.yaml
wamn status platform-fixture --env env.yaml
```

Status reports each project in the file. An application name selects its project.
For each workload, status reports the deployed package digest, content revision, and workload conditions.

Publication needs no destination database.
Each application owns its Helm history, workloads, and Services.
The environment chart owns one host for each org and environment. All projects share it.
Application workloads and file Services select that host. Database credentials and event bindings remain separate for each project.
Status reports application release state.
The application HTTP Service carries its route and release digest in the `wamn.dev/web-release` annotation.
A source deploy builds and publishes once. A digest deploy starts with the published package.
Both forms submit one operation. The operation Job resolves the package dependencies and environment bindings. It updates the project chart under its lifecycle lock.
Before deployment, the worker opens the packages and refuses a handler that was built with another [`wamn:event` version](../architecture/platform-services.md#data-change-handlers). It also refuses a package whose SQL needs more than one [runtime schema](../architecture/data-access.md#schema-ownership). Rollback does not make these checks.
Before deployment or explicit rollback, the worker recovers pending Helm releases.
It uninstalls an interrupted first install. If an upgrade or rollback is pending, it lets Helm select the previous revision.
It refuses if an enabled workflow calls a sibling or export absent from the candidate.
It allows up to 120 seconds for the project database to accept a SQL connection.
It applies pending SQL before running `helm upgrade --wait=watcher --rollback-on-failure`.
The worker starts the Helm upgrade only if at least 120 seconds remain in the Job.
The upgrade and readiness check share at most half of the remaining time. The worker reserves time for recovery and for reporting the result.
Helm uses the upgrade timeout for its own rollback.
The worker sets a separate process deadline that allows time for Helm to start, upgrade, roll back, and exit.
Configure checks for unfinished runs during its project steps.
Environment refresh upgrades project releases and applies platform migrations while runs are active.
When the env file omits an app, `wamn env apply` stops its release and marks the app inactive.
The app keeps its data. Add it back to the file and apply again to reactivate it.
Run `wamn deploy` to serve the app again.
Project deactivation checks all apps in the project env unless you pass `--data`.
When the worker deletes a Kubernetes object directly, the request has a 10-second deadline.
If the worker waits for the object to disappear, it waits up to two minutes.
Both steps end early if the Job needs time to report its result.
If the lifecycle lock session fails, the operation stops and returns an error.

### Recover after a failed deploy

If Helm fails or the process times out, the worker uses release history to identify a completed rollback.
If Helm reports success, the worker waits for each WorkloadDaemonSet to carry the selected package digest and content revision in its template.
The WorkloadDaemonSet must report Ready, and its status must show every desired host ready and updated.
The runtime operator does not record which generation that status describes, so the worker also reads the Workloads that the WorkloadDaemonSet controls.
The worker counts Ready Workloads that carry the selected package digest and content revision. It skips Workloads being deleted.
The count must equal the number of desired hosts times `replicasPerHost`.
A Workload on a host that is down does not count and does not fail the check.
If this check fails after an upgrade, the worker rolls back to the previous Helm revision and checks readiness for that revision.
After the restored workloads pass the check, the worker reports the deploy as failed and rolled back.
If the check fails after a first install, the worker uninstalls the release and reports the deploy as failed.

Committed migrations remain installed.
If the restored code cannot use the migrated schema, publish and deploy a corrective migration. [Application schema changes](../application-schema-changes.md)

### Select SQL independently

SQLx migration versions and checksums identify applied SQL.
Schema diff reports pending files, missing applied files, and checksum mismatches.
`schema.mode` accepts `reset` and `migrate`.
If omitted, the mode is `reset` only when `registry.env.disposable` is true. Otherwise, it is `migrate`.
An environment name or explicit `reset` mode grants no authority to discard data.
Editing the mode alone executes no SQL and changes no application selection.

Publish the package and save its digest for `wamn schema apply`.
To use the reset example, set `disposable: true` in the environment file and apply it.

```bash
wamn build packages/fixtures/platform_fixture
PACKAGE_DIGEST=$(wamn publish packages/target/wamn/platform_fixture)
wamn schema diff platform-fixture --env env.yaml
wamn schema apply platform-fixture --env env.yaml --release "$PACKAGE_DIGEST"
wamn schema reset --project fixture --env env.yaml
```

Schema diff uses the live package digest unless you supply `--release`.
Schema apply uses the supplied package digest and applies migrations in dependency order without upgrading the application chart.
An ordinary migration file and its completion record commit together.
`catalog.package` stores the current package version and artifact source.
A separate SQLx history table records each package and environment's applied versions and checksums.
Authored and generated history migrations run through the same SQLx sequence.
The restricted migration connection keeps its actor binding across commits.
The operation worker selects the migration login from its server-owned connection configuration.
Both connections retain their own credentials and TLS parameters.
Kubernetes callers use the managed migration login's client certificate.
A separate trusted connection records package completion and grants.
SQLx refuses edited or missing applied migrations.
A failed transactional file rolls back its effects and its history row together.
Earlier committed files remain applied.

### Reset target and recovery

An explicit schema reset selects the whole project database.
Type the project ID at the terminal prompt, or pass `--confirm PROJECT`. The reset affects every application in that project.
The registry must authorize data loss by recording the environment as disposable.
Reset stays within the selected project database.

Before a reset, pause writes and [let pending deliveries finish](queued-automation.md#let-pending-deliveries-finish).
Earlier versions of WAMN accepted a captured table with a parent, or with a generated column in its primary key. If an installed package still has such a table, [deploy a migration that corrects it](#deployment-ordering) before the reset.
Reset applies the packages again after it deletes the application data. A refusal at that point leaves the project without the refused package and the packages after it.

Before stopping users, WAMN resolves all retained package artifacts and validates their migration files.
It also checks the handlers and the capture settings of the installed packages. It refuses the reset, stops nothing and keeps all data in these cases:

- A handler role is inactive.
- A handler names a model that its installed source package does not capture. This can happen after a failed upgrade that installed the new base but not the new overlay. First deploy a corrected version of the package with the handler.
- A published table belongs to a model that its installed package excludes from capture.
- The project database lacks the event function `wamn_authority.event_transaction()`. Refresh the environment first.

A captured table that a failed upgrade dropped, renamed or changed does not stop the reset. Reset builds the tables again from the installed packages.

The lifecycle lock excludes application deployment during reset.
Reset stops application hosts and event users.
It drops the objects owned by the migration login and restores that login's grants.
It clears application catalog state and its history, runs, authored workflows, and application request claims.
Reset keeps both project streams and their consumers. A pending delivery from before reset can run a handler against the new tables, even if the handler committed before reset but had yet to acknowledge the message.
It starts all number counters again at 1 and keeps counter-set claims within the write log's retention period.
It clears package migration history and keeps platform migration history.
It then applies every selected package's migrations in dependency order.

Platform-owned schemas, database credentials, CDC publications, and replication slots remain.
The platform owner owns application schemas. The migration login owns the objects inside them.
Reset recreates application schemas and restores publication membership for the new tables.
Apply and reset use one helper to grant USAGE to both runtime roles and USAGE and CREATE to the migration login.
These grants name each model schema explicitly. Reset excludes the separate history schema from its model schema selection.
Each package restores its reader grants and relation maps.
The database keeps its identity.
After migrations succeed, WAMN resumes the existing application selections.
If a reset fails, users can remain stopped. Inspect the Job log before attempting recovery.

### Nontransactional SQL

A file that begins with `-- no-transaction` runs outside a transaction.
SQLx records it after it succeeds.
A crash before that record causes a retry to execute the file again.
Inspect and repair partial effects before retrying a failed nontransactional file.
WAMN has no separate adoption, started, or resolution state.
Session advisory locks exclude concurrent schema operations across commits.

## Existing application operations

Use an explicitly selected cluster, namespace, and environment for the commands below.
[Components](../architecture/components.md) defines their artifact boundary.

### Project integrations and environment connections

In the console, use the forms to create, edit or activate a connection, replace its credential or copy its parameters.
If you select a Google key file, only the browser reads the file.

[Sign in with the CLI](#sign-in-with-the-cli) as an org admin or a project admin of at least one environment of the project.

To list the platform integration types, save `{"project":"fixture"}` in `/private/project.json`.
Run `wamn integration-type list --file /private/project.json`.
For each authentication type, the command gives the title, the parameter schema and the credential schema.
These schemas describe the fields on the forms. Control still checks HTTP credentials in code.

To list external systems, save `{"project":"fixture","env":"dev"}` in `/private/environment.json`.
Run `wamn external-system list --file /private/environment.json`.
To create an external system, save `{"project":"fixture","env":"dev","name":"orders"}` in `/private/external-system.json`.
Run `wamn external-system write --file /private/external-system.json`.
To remove that external system, run `wamn external-system delete --file /private/external-system.json`.
Control refuses deletion while another record references the external system.

Review [outbound HTTP diagnostics](../architecture/execution.md#outbound-http-diagnostics) for defaults, severity levels and what log readers can see.
To change logging, set `log_level`, `log_payload` or both at the top level of the `connection.write` request alongside `name`.
Use `wamn connection get` to check the saved values.

The `connection.write` request accepts an optional integer, `expected_generation`.
If you omit it, the write replaces the current values as before.
If you set it to 0, the connection must not exist. If it exists, control returns `connection_exists`.
A positive value must equal the active generation. If the values differ, control returns `connection_changed`.
It gives the same answer if the connection does not exist or is disabled.
A write that changes only the log settings does not increase the generation.
The generation check cannot detect such a write.

Create the connection request in `/private/connection.json`. This example logs errors and critical failures without body content.

```json
{
  "project":"fixture",
  "env":"dev",
  "name":"orders-api",
  "log_level":"error",
  "log_payload":false,
  "integration_type":"http",
  "auth_type":"api_key",
  "parameters":{
    "primary-authority":"https://server.example",
    "tls-verification":"verify-authority",
    "auth":{"in":"header","name":"Authorization"}
  }
}
```

Store the credential JSON in `/private/credential.json`:

```json
{"key":"<replacement authorization value>"}
```

Restrict access to the credential file:

```bash
chmod 600 /private/credential.json
```

Write the connection with its first credential:

```bash
wamn connection write --file /private/connection.json --credential-file /private/credential.json
```

For a Google service account, give `--google-key-file /private/google-key.json` in place of `--credential-file`.
The CLI then fills the `oauth2_jwt_bearer` fields and the credential from the key file.
The [HTTPS package](../../packages/integrations/https/README.md#oauth2-jwt-bearer-and-google) shows the request.

A `gcs` connection opens a Google Cloud Storage bucket. It has two authentication types.
To use a bucket with a service account of the client, save this request in `/private/bucket.json`:

```json
{
  "project":"fixture",
  "env":"dev",
  "name":"files",
  "integration_type":"gcs",
  "parameters":{
    "provider":"gcs",
    "container":"<bucket>",
    "prefix":"app"
  }
}
```

Give the service account the role Storage Object User on the bucket. Then write the connection with its key file:

```bash
wamn connection write --file /private/bucket.json --google-key-file /private/google-key.json
```

The CLI sets `auth_type` to `google_service_account` and sends three fields of the key file as the credential.
These fields are `client_email`, `private_key_id` and `private_key`. A `gcs` request takes no `parameters.auth`.
To replace the key, run the same command with the new key file.

To use the Google account of the host, add `"auth_type":"none"` to the request and give no key file.
The Kubernetes service account of the host then needs access to the bucket.
The authentication type of a connection cannot change. Create a connection with a new name to change it.

For authentication types other than `oauth2_authorization_code`, test the connection after the first write.
Copy the project, environment, name, and parameters into `/private/connection-test.json`.

```bash
wamn connection test --file /private/connection-test.json
```

You must administer the named project environment. The command answers `{"ok":true}` or `{"ok":false,"error":"..."}`.
It writes no connection generation or credential and stops after ten seconds.
For the kind object store, it reports `storage health failed`.
The control probe requires HTTPS and applies the cloud address rule, which refuses private addresses.

An optional integer `version` in the request selects a published version.
Without it, control uses the version pinned in the environment.
If the connection has no environment pin, control uses the latest published version.
If you omit `--credential-file`, the host uses the existing credential when one exists.
Candidate parameters follow the connection write rules for immutable fields and live versions.

An HTTP candidate needs an HTTPS authority and `tls-verification` set to `verify-authority`.
Responses 401, 403 and 5xx fail with their status as the error. Other HTTP responses are healthy.
An `oauth2_authorization_code` candidate returns `needs an authorized token`.
The control host needs its existing component registry configuration for wasm and native candidates.
Registry, KMS and `gcs` connections with `auth_type` `none` share the pod metadata token service.
The service refreshes tokens thirty seconds before expiry. It reads no local Google credential file.
The test of a `gcs` connection lists at most one object under the prefix.
With `none`, the test uses the account of the control host, not the account of the application host.

For later credential changes, create `/private/target.json` with the project, `env`, and connection name:

```json
{"project":"fixture","env":"dev","name":"orders-api"}
```

Set the replacement credential:

```bash
wamn connection set-credential --file /private/target.json --credential-file /private/credential.json
```

For `oauth2_authorization_code`, set `parameters.auth` to `client_id`, `authorize_url`, `token_url`, and a `scopes` array.
Write the client secret through `--credential-file` as `{"client_secret":"..."}`.
After the write, read the connection metadata:

```bash
wamn connection get --file /private/target.json
```

Register its `redirect_uri` with the provider.
Use `https://mgmt.<org>.<domain>/oauth/callback`.
Update each existing provider registration to use this address.
Development uses the same path on its management hostname.
Start the authorization on the [connection page of the console](../../web/platform_ui/README.md) or with the CLI:

```bash
wamn connection authorize --file /private/target.json
```

The console opens the provider page. The CLI prints its address as `authorization_url`. Open that address within ten minutes.
After you give consent, the provider returns the browser to `/oauth/callback` on the management hostname.
The console shows a Finish button there. If you are not signed in, sign in as the user who started the authorization.
Select Finish only if you just gave consent at the provider.
When the console reports success, the connection can serve calls. Without an authorized token, calls return `unauthorized`.

Only the user who started an authorization can finish it. For another user, control answers as for an unknown authorization.
The user must administer the project environment or the org. Control checks this at the start of the request and again just before it saves the token.
If the user loses the right in between, control refuses the request and records the refusal.
In that case the current token and the pending authorization stay unchanged.
A successful finish uses up the pending authorization.
If the provider refuses, control records the refusal and the pending authorization stays.
If the authorization is unknown, used or expired, or if the connection changed, start the authorization again.
A secret-only `set-credential` retains the refresh token and forces refresh with the new secret.

Control encrypts each new credential before it starts the write transaction.
The transaction saves the credential record, the encrypted value, and the new generation together.
Control removes a retired value after its replacement generation is five minutes old.
Connection responses and CLI output include credential creation metadata.
The first project migration creates the tables for connection credentials.

You must administer the named project environment. To copy a connection, you must administer both the source and destination environments.
The `external_system.*` and `connection.*` routes manage those records.
The CLI sends each request to control with the session token.
Each verb reads its JSON request from `--file`.
The request names the project and environment.
The first connection write reads the credential value from `--credential-file`, except for authentication type `none`.
`connection set-credential` reads later values from that flag too.
Run `wamn connection deactivate --file /private/target.json` to refuse new calls.
The transaction removes the connection's OAuth records and encrypted credential values.
The connection, its bindings, and its credential and generation history stay.
`wamn connection activate --file /private/target.json --credential-file /private/new-credential.json` creates a generation with a fresh credential.
Omit `--credential-file` for authentication type `none`.

### Integration write interfaces

The system schema seeds integration types and their write interfaces through `wamn platform deploy`.
The Modbus type declares `wamn:modbus/write@1.0.0` as its write interface.
Host types use an empty list and enforce the declared mode at run time.
Environment apply refuses a read requirement that imports a declared write interface.

## Deployment ordering

Build and exercise the exact selected source and artifacts before publication.
Compilation and a successful upload do not establish deployed behavior.
Select the relevant tests from [running tests](running-tests.md) and interpret them through [test results](../testing/evidence.md).

Deploy the platform before using the separate application commands.
Platform deployment owns system initialization, the initial organization, and the identity issuer.

Application publication is independent of the destination database.
`wamn env apply` provisions shared environment resources.
The deploy Job reads each workload image manifest before it applies SQL.
If a manifest is missing, the Job reports the image reference and stops.
After SQL applies, the Job upgrades the application release.
Platform deployment performs no application pass.

The optional `client` field pins an application web artifact: `client = {package = "example", web = "<full web digest>"}`.
The web digest is `sha256:` and 64 lowercase hexadecimal digits, as `wamn web push` prints it.
Without `client`, the host serves no application web client, even when the release contains one client package.
`wamn web upload --web` pulls the artifact by digest from `<org-origin>/wamn/packages` and writes its files to the bucket.
The client version belongs to the environment configuration, not to the app release.
`wamn env apply` [makes it live](#web-client-files) without a deploy.

On the development machine, use the local RustFS port to upload a web client for kind.
Set `access_key` and `secret_key` to the keys from the RustFS container.
Set `WEB_DIGEST` to the digest that `wamn web push` printed.

```bash
AWS_ENDPOINT=http://127.0.0.1:9100 AWS_ALLOW_HTTP=true \
  AWS_ACCESS_KEY_ID="$access_key" AWS_SECRET_ACCESS_KEY="$secret_key" \
  wamn web upload --bucket s3://wamn-web --web "$WEB_DIGEST"
```

The same immutable web artifact can serve more than one environment.
Deploy a published release through control:

```bash
wamn deploy --env env.yaml --app platform-fixture --release "$RELEASE_DIGEST"
```

The operation worker holds the environment lock through SQL and the application rollout.
A CI completion order does not set deployment precedence.

Published tables must be permanent and have a primary key without generated columns, even with [REPLICA IDENTITY FULL](../application-schema-changes.md#capture-previous-values).
A partition or an inherited table [cannot be published](../architecture/data-access.md#event-capture).
If a table with a parent or with a generated column in its primary key is already published, WAMN refuses every later package deploy in that project.
To correct the key, add one migration file that [drops the primary key and adds one](../application-schema-changes.md#capture-previous-values) without generated columns.
To remove the parent, add a migration that runs `ALTER TABLE <parent> DETACH PARTITION <table>` or `ALTER TABLE <table> NO INHERIT <parent>`. The parent then no longer includes the rows of that table.
The check runs after the migrations of each package and covers all published tables. A release applies base packages first, so the check of a base package can refuse before a later package runs its migration.
The deployment worker accepts only DEFAULT and FULL. It names invalid tables, keeps published tables and skips invalid additions after a failure.
Before a platform upgrade that changes the event or handler contract, [disable all enabled Data change workflows](queued-automation.md#upgrade-data-change-workflows) in each affected environment.
Refresh updates the project readers before the environment host. It keeps application releases.
Wait for refresh to finish before you deploy any app. A host from before the refresh refuses the new app release.
Build and publish each package with a handler again before you redeploy its apps. Deploy refuses a package with a handler built for another `wamn:event` version, before it stops or changes anything. The error names the package and the handler.
Redeploy each app with the matching workflow service before enabling its workflows again. An app that you do not redeploy does not start on the new host.
After the first deploy with a handler, make sure that [its consumer exists](queued-automation.md#find-event-consumers) before you resume writes.
Refresh applies the project migration that supplies the [event trigger](../architecture/data-access.md#event-capture) function.
Deploy waits up to five seconds for a table lock to change the trigger. If the lock times out, let the blocking transaction finish and retry the deploy.
For [direct SQL](queued-automation.md#write-through-sql), bind the user before writing to a captured table.

The configure Job sets the replica count of both project streams to the number of NATS members (three by default in the platform chart).
It uses a 120-second duplicate detection window.
It compares an existing stream with its declaration before it starts the reader.
The release chart scopes application access to the two project streams and the `evt.<org>.<env>.<project>.>` and `topic.<org>.<env>.<project>.>` subjects. See [broker accounts and retention](../architecture/platform-services.md#events).

A physical schema change follows the selected mode and recorded disposable authorization described above.

Read each command's current required arguments with `--help`.

## Publish a package

Build the package and its bases. Set up [org registry access](building.md#org-registry-access).

```bash
wamn publish packages/target/wamn/platform_fixture
```

Publication pushes the bases first and records their OCI digests in the dependent packages.
The command prints the digest of the top package. [Package and component formats](building.md#reading-a-pushed-package)


## Web client files

Use [Web upload](web-upload.md#package-clients) to copy the pinned web artifact to a bucket.
Pass the environment document's `client.web` digest.
The uploader reads the package id and client name from `web.json`.
It writes `clients/<package>/<web digest hex>/` and skips all writes when the index already exists.
That page owns the command, required inputs, destination paths, output, and errors.
Web serves the app configuration at `/<project>/<app>/config.json` and the org configuration at `/config.json`.
Browser sign-in uses the web host over HTTPS.
For unsafe requests with a session cookie, web accepts `Sec-Fetch-Site: same-origin` or `Sec-Fetch-Site: none`.
If that header is absent, web requires an HTTPS `Origin` that matches the incoming `Host`.
On kind, the `wamn-web` bucket is private.
The edge reads `s3://wamn-web` with the keys from `hosts/wamn-object-store`.

The app HTTP Service carries native files, workflows, and other application calls.
Web translates `/<project>/<app>/api/files` and `/<project>/<app>/api/flow` to the host paths `/api/<app>/files` and `/api/<app>/flow`.
Web forwards [screen updates](screen-updates.md) from `/<project>/<app>/api/updates` to `/api/<app>/updates`.
Web forwards `HEAD /<project>/<app>/api/health` to `/api/health` on the app Service.
Use `https://<host>/<project>/<app>/api` as the base URL for the app OpenAPI paths.
The browser app loads its assets and configuration from the mount.
It sends identity requests to the host root.
The upstream Host is the app Service DNS name.

The Rust edge reads the live release and serves its bucket files.
For an application, it selects `clients/<package>/<web digest hex>/` from the client version of the project.
The digest uses `sha256:` and 64 lowercase hex digits. A missing or invalid web digest refuses.

The Rust web front generates [the application configuration](web-upload.md#package-clients) from the live release.
The `release` and `web` fields contain full `sha256:` digests. The edge serves this file with `no-cache`.
An apply that changes only the client version changes the bundle and `web`, while `release` stays the same.

The project chart keeps the client versions in one Service for each project, `e-<env>-<hash>-web-clients`.
The Service has no ports and no selector, so it carries no traffic.
Its `wamn.dev/web-clients` annotation gives the project, and the client package and web digest of each active app that has a client.
Web watches this Service and joins it to the app routes by namespace, project and app.
Web ignores a record that is malformed or that names another project than its Service. Other projects keep their routes.

To change the client version of an app:

1. [Upload the new web artifact](web-upload.md#package-clients) to the bucket.
2. Set `client` for the app in the environment document.
3. Run `wamn env apply --env env.yaml`.

If a release changes both the app and its client, deploy the app first. Then apply the new client.
The old client must work with the new app until the apply is done.
If the app needs other environment changes before its deploy, apply those first. Keep the old client version in that apply.

`wamn deploy`, `wamn rollback` and an app stop keep the client version.
After an app rollback, make sure that the client works with the older release.
To go back to an older client, set `client.web` to the older digest and run `wamn env apply --env env.yaml` again.
The files of the older client stay in the bucket.
To serve no client, remove `client` from the app and apply.

- An application never learns a deployment fact at build time. The same static files serve every environment.

## Platform UI files

Use [Web upload](web-upload.md#platform-ui) with the artifact digest that the prepared org chart pins in `control.platformUi`.
The command pulls the artifact from the platform registry and makes sure that its bytes match the digest before any bucket write.
Pass the bucket from the installation values with `--bucket`.
On GCP, use the bucket that `gcp.buckets.web` names.
The command writes to `platform-ui/sha256-<hex>/` under the specified bucket and optional prefix.
The chart puts the UI digest and org in the `wamn.dev/web-release` annotation on the control Service.
The edge selects shared files by that digest and generates the org configuration.
Deployment needs no source checkout, pnpm installation, or local UI output.
The kind deployment selects no platform UI.

The control root is `https://mgmt.<org>.<domain>`, where `<domain>` is the platform chart's `platformDomain`.
The org chart runs `wamn-control platform` in the org namespace.
The native service has no route guest or application release.
The control Service selects that Deployment.
Local platform deployment installs control without a UI upload.

Web discovers the management and application hostnames from the org and environment namespaces.
The management hostname serves all control routes under `/wamn_control/` and the console, which finishes OAuth authorizations.
Application hostnames serve only control routes with `Member` authority.
Web returns HTTP 404 for `/api/<path>` outside an application mount.
It forwards only listed browser routes under `/password/` to the identity password listener.
It returns 404 for unlisted paths, including `/password/logout-all`.
The Rust web front serves platform UI files and generates its org configuration.
Both host types serve `/invite`, `/recover` and `/reset`.
The application root opens the landing page. The management root redirects to the org console.
Applications on one hostname share a browser session. Administrators sign in separately on the management hostname.

## Google Cloud edge

The Google Cloud edge uses a GKE Gateway. [Gateway commands](gcp.md#inspect-the-edge-gateway)
On non-GCP clusters, the infrastructure chart installs the default ingress controller. The ingress terminates TLS with the serving certificate from cert-manager.
The Rust front owns response headers and proxies password requests to identity over HTTPS.
On GCP, the edge reaches its web bucket through the restricted Google API range. Set up [private DNS](gcp.md#private-dns-zones) first.
The edge keeps `/api` for native file requests and removes it for other API requests.
It makes sure of the identity certificate, as it does in kind.

## Identity password configuration

`wamn-identity serve --settings <path> --password-port <port>` reads one JSON file. The chart renders the issuer, public database connection, envelope provider, and mail mode into that file.
The chart gives the web proxy access to the password port. Configure it with `identity.passwordPort`, which defaults to 8444.
Identity accepts a forwarded client IP on that port. The general listener on 8443 uses the socket IP and returns 404 for password requests.
The pod mounts the database credentials and TLS keys as files.
For local encryption, the pod mounts the local wrapping key. If you set `identity.resendSecret`, the pod mounts the Resend key.
When you set `identity.authNats.tlsSecret`, the chart adds `global.nats.schedulerUrl`, the CA path, and the NATS limits to the identity configuration.
Identity mounts `ca.crt` from that Secret.
Identity creates the first session signing key at startup. CloudNativePG manages the issuer login. Identity uses the client certificate and key from `wamn-identity-db-tls`.

For Google Cloud mail, use [Resend setup](gcp.md#resend).
For kind, use the local mail file described in [local access](#local-access-and-owner-invitation).

Use `user.create` to add an org member without sending mail. Use `user.invite` to send an invitation.
After you change the Resend sender, deploy the updated platform values.
The chart puts the sender in the identity ConfigMap. The ConfigMap checksum changes in the pod template, so Kubernetes replaces the identity pods.

Control reads its projected service account token from `/var/run/secrets/wamn-identity/token`.
The org chart projects the token with audience `wamn-identity`. Identity uses Kubernetes TokenReview through the `wamn-token-reviewer` ClusterRole.

The route bodies and limits are in [password enrollment](../architecture/execution.md#password-enrollment-foundation).

## User roles

`apply-package` writes the built-in role `admin` in each project.
`admin` has no permission rows and holds every operation that the serving release serves.
Every other role is authored in the project and grants its stable operation references `<package>:<interface>/<operation>` while active.

[Sign in with the CLI](#sign-in-with-the-cli) as an org admin or a project admin of the target environment.
Control accepts only browser and CLI sessions. A personal access token (PAT) cannot administer roles.
Each command takes the project name and the environment file. Replace `fixture` and `env.yaml` with your values.

```bash
wamn list-roles --project fixture --env env.yaml
wamn list-role-users --project fixture --env env.yaml
```

The first command lists active and inactive roles. The second lists active users and active service principals with their roles.
Set `PRINCIPAL_ID` to the UUID of the user or service.
To assign an active role, replace `viewer` with its name and run the first command.
To remove the assignment, run the second command. You can also remove an inactive role.

```bash
wamn grant-role --project fixture --env env.yaml --user-id "$PRINCIPAL_ID" --role viewer
wamn revoke-role --project fixture --env env.yaml --user-id "$PRINCIPAL_ID" --role viewer
```

Control refuses direct assignment or removal of `admin`.
Grant or revoke `project-admin` for one project environment or `org-admin` for the entire org.
Control records `admin` in each project environment that the grant covers.
Revoking the last grant that covers the user removes that assignment.
The target needs an existing application user or service row.
Control refuses grants and revocations for unknown principals, inactive users and disabled services. A grant also refuses a missing or inactive role.
Service principal email addresses use `<subject>@<platform domain>`.
Create an API service and its access token through control with `wamn create-api-service`.

### Project environment membership

[Sign in with the CLI](#sign-in-with-the-cli) as an org admin or a project admin of the target environment.
Set `PRINCIPAL_ID` to the UUID of an active member of the organization.
Replace `fixture` and `env.yaml` with the target project and environment file.

To grant administration in that project environment, run this command.

```bash
wamn grant-project-admin --project fixture --env env.yaml --principal-id "$PRINCIPAL_ID"
```

To revoke that grant and keep explicit memberships, run this command.

```bash
wamn revoke-project-admin --project fixture --env env.yaml --principal-id "$PRINCIPAL_ID"
```

To grant membership, run this command.

```bash
wamn grant-project-env-membership --project fixture --env env.yaml --principal-id "$PRINCIPAL_ID"
```

To revoke membership, run this command.

```bash
wamn revoke-project-env-membership --project fixture --env env.yaml --principal-id "$PRINCIPAL_ID"
```

### Authored roles

Use a name of up to 64 bytes. Start with a lowercase letter or a digit.
Use lowercase letters, digits and hyphens for the rest of the name. Control reserves `admin`.

```bash
wamn create-role --project fixture --env env.yaml --role viewer
wamn list-permissions --project fixture --env env.yaml --role viewer
```

The list shows which apps serve each operation and which permissions the role holds.
To grant a permission, use its stable reference.
One grant covers all apps in the project environment that serve the operation.
If no app serves an application operation, the grant takes effect when an app serves it.

```bash
wamn grant-permission --project fixture --env env.yaml --role viewer --operation monitor:reading/live
```

To suspend the role without removing assignments or permissions, deactivate it.
Activate it to restore its grants.

```bash
wamn deactivate-role --project fixture --env env.yaml --role viewer
wamn activate-role --project fixture --env env.yaml --role viewer
```

To remove the permission, use the same reference. Control refuses the request if the role lacks that permission.

```bash
wamn revoke-permission --project fixture --env env.yaml --role viewer --operation monitor:reading/live
```

## Mailbox-loss recovery

An authorized administrator approves the replacement email and updates the existing user principal.
There is no separate trusted-contact channel or self-service email change.
The user then uses normal password recovery at the replacement address.

Use an authorized administrative connection to the identity service's `wamn_system` database.
The connection must permit `SET ROLE wamn_system`.
Do not use the targeted identity issuer credential, which cannot edit principals.
Use the administrator's existing principal UUID as the audit actor.
Use the affected user's existing principal UUID as the target.
Do not create another principal or change its subject, memberships, or roles.

Run this transaction in `psql` on that administrative connection:

```sql
\set ON_ERROR_STOP on
\prompt 'Administrator principal UUID: ' administrator_id
\prompt 'Affected user principal UUID: ' principal_id
\prompt 'Replacement email: ' replacement_email
BEGIN;
SET LOCAL ROLE wamn_system;
SELECT set_config('wamn.principal_id', :'administrator_id', true),
       set_config('wamn.role', '', true), set_config('wamn.app', '', true),
       set_config('wamn.operation', 'admin:change-email', true);
SELECT EXISTS (
    SELECT 1 FROM identity.principal
    WHERE id = :'principal_id'::uuid AND type = 'user'
    FOR UPDATE
) AS account_found \gset
\if :account_found
UPDATE identity.principal
SET email = lower(btrim(:'replacement_email'))
WHERE id = :'principal_id'::uuid AND type = 'user';
UPDATE identity.password_token
SET consumed_at = clock_timestamp()
WHERE principal_id = :'principal_id'::uuid AND consumed_at IS NULL;
UPDATE identity.password_login
SET revoked_at = clock_timestamp()
WHERE principal_id = :'principal_id'::uuid AND revoked_at IS NULL;
COMMIT;
\else
ROLLBACK;
\echo 'No matching user principal. Nothing changed.'
\endif
```

The database enforces email format and uniqueness. A failed statement leaves the transaction uncommitted.
If a statement fails, run `ROLLBACK` before correcting the input.
The principal lock serializes this update with password login, enrollment, reset, and renewal.
Old email secrets and renewal credentials cannot survive a successful correction.
Issued password tokens fail new admission after this transaction commits. PATs retain their separate revocation procedure.
The correction does not reactivate a disabled account or replace its password.

After commit, ask the user to request normal recovery with the replacement email.
The recovery endpoint and reset fields are in [password enrollment](../architecture/execution.md#password-enrollment-foundation).
Keep reset secrets and passwords out of command arguments and logs.
After reset, require normal login with the new email and password.
Control membership routes project committed authority into affected application databases.

## Identity target credentials

The identity Deployment in `platform` reads its database connection from the mounted settings file at startup.
The chart rolls the Deployment when the settings file changes.
The `/readyz` probe succeeds when identity can read the public key set, including during the replacement key delay.

## Platform database initialization

The `wamn-system-sql` Job runs `provision-system` in the `platform` namespace. It applies the numbered system migrations.
Helm runs the Job before platform install and upgrade. Helm deletes the previous Job before it creates the next one.
The Job sets up Pooler authentication and records the platform domain. It uses the infrastructure release's `wamn-system-sql` ConfigMap and database certificates.
Org and environment provisioning use the same ConfigMap after the Job completes.
`wamn env apply` runs the numbered project migrations before application migrations on every apply.

Both installers use this order.

1. For the system database, `postgres` makes sure that the required roles exist. Setup then switches to `wamn_system` to install the history helpers, apply the migrations, and apply the system grants. It restores `postgres` to revoke `CONNECT` from `PUBLIC` on other databases. For a project database, setup uses `wamn_migration` for all four steps.
2. Run `record-history.sql` and its caller function grants. Run `record-history-app-grants.sql` next.
3. Apply pending numbered SQL files through SQLx. The system uses `deploy/sql/system/` and each project uses `deploy/sql/project/`.
4. For a project, the installer updates counter storage and applies `project-grants.sql` in one transaction as the migration owner.
   For both databases, run `definer-privileges.sql` and apply the grants and revokes for that database as the migration owner.
   The system installer then restores the administrator role and revokes `CONNECT` from `PUBLIC` on other databases.

SQLx creates and uses `wamn_history.migration_69188a4ff81578b6af7d07f4d41774713796d810` in the system database.
It creates and uses `wamn_history.migration_f4c981355f757fa60b4ccb7578c0c5c2175c6b6e` in each project database.
Numbered files define and seed database objects.
For a platform schema change, add a new numbered file. Keep applied files intact.
Revoke `PUBLIC` access to each new function in the same migration file, right after its definition.
Run every migration that creates a function inside a transaction.
A migration must never commit privileges wider than those it is meant to leave in place.
Keep a revoke in the migration if it undoes a grant that the migration makes directly or through the history helper.
Put only grants and revokes for named roles in the step 4 grant files.
The installers run these files on every apply, even when no numbered file is pending.

## Rollback and maintenance

Use `wamn rollback APP --revision N --env env.yaml` to restore the content of revision N.
Without `--revision`, the worker selects the revision before the latest one in Helm history.
If that revision is absent, the command fails.
The worker refuses revisions whose application Service lacks the route label or a valid route annotation.
It reads the target package digest from the saved workload manifest, checks enabled workflows, and runs `helm rollback --wait=watcher` under the lifecycle lock.
The worker uses the same readiness check as deploy, with the package digest and content revision from the saved manifest.
The time available for rollback covers Helm and this check. The Helm process deadline also allows time for Helm to start and exit.
Rollback keeps installed SQL migrations.
It also keeps the web client. To go back to an older client, [apply its web digest](#web-client-files).
Choose a revision that works with the installed schema.

The WorkloadDaemonSet annotation `wamn.release-revision` names the revision whose content is live.
Helm restores the saved manifest when it creates a rollback revision.
Status reports the content revision from the restored annotation.
If revision 3 restored revision 1, a rollback to revision 3 makes status report revision 1.

Retention runs through its owning library interfaces.
For backup and recovery, use CloudNativePG backup and recovery on the cluster.
The procedure is in [backup and recovery](backup-and-recovery.md).
Use its `--help` output for the selected action and required credentials.
These maintenance verbs do not authorize shared development targets or a new schema lifecycle.

## Environment apply credentials

CloudNativePG declares the restricted apply login. The platform SQL Job grants its system database privileges.
The installer supplies that public apply connection object in the native control configuration.
The other apply phases use the restricted credential from the worker's database volume.

## PostgreSQL client TLS

On a fresh install, cert-manager issues the identity, NATS, and system database CAs in `platform`. trust-manager runs in `cert-manager` and copies the public roots to org ConfigMaps. It also gives the web proxy the public identity CA in `hosts`.
Before you replace a signing root, plan a coordinated rollout.
Include trust bundle updates, leaf certificate reissuance, and restarts for clients that load trust at startup.

Runtime pools and OAuth transactions use SQLx with verified TLS.
Component configuration names the database host, port, database, login Secret, and server CA source.
Control reads its system database username from the mounted Secret. Other clients get the username from their configuration.
The login and CA Secrets live in the consumer’s namespace. Shared identity, the platform SQL Job, and the org provisioning Jobs mount them in `platform`. Hosts and CDC readers mount their database credentials in the environment namespace. Control mounts its system login in the org namespace and reads project logins through Kubernetes.
Operation workers copy the selected Secret keys to a memory-backed volume as the database names become known.
The database client uses `ca.crt` from the login directory to validate the server certificate.
The chart puts the credential mount path in the process settings. Operation workers use `/etc/wamn/db`.
For a password login, the client reads `username` and `password` from that directory.
The client makes sure that the mounted username matches the username that it uses to connect.
For project logins and platform logins on the system database, SQLx reads `tls.crt` and `tls.key` on each new connection. PostgreSQL matches the certificate's common name to the configured login.
The namespaced system database issuer signs the platform certificates. The platform SQL Job and org provisioning Jobs mount the `postgres` certificate.
Project clients use `ca.crt` from their login Secret to verify the server.
Explicit operator connection strings must name a readable CA file through `sslrootcert`.
The database hostname must match the server certificate.
The provisioned CNPG clusters accept client connections only over TLS.

## Kubernetes network policies

Org network policies deny ingress and egress by default.
`wamn org create` finds the API server destinations and copies `registryEgress` from `wamn-org-inputs` into `networkPolicy.registry`.
The registry rules allow control, the environment worker, and hosts to reach those CIDR blocks and TCP ports.
The environment and project charts allow connections to their host group and database. The edge accepts ingress from Traefik on installations that use Traefik.
The infrastructure chart denies ingress by default in `platform` and allows traffic to the system database and its operators.
The platform chart allows specific callers of its shared services.
`wamn platform deploy` discovers Kubernetes API addresses for the CloudNativePG webhook and for edge egress.
The edge can reach org and environment host groups, org control, identity, the collector, DNS and the Kubernetes API.
If you set `objectStore.address`, edge egress also allows the listed CIDR blocks and TCP ports.
On GCP, the edge can also reach NodeLocal DNSCache, the metadata server and Cloud Storage on TCP port 443 through `199.36.153.4/30`.
Application deploy adds a public IPv4 egress policy for the TCP ports of that release's wasm integration authorities and HTTP connections.
A bound `gcs` connection adds port 443.
The rule excludes the platform's fixed private and special-use ranges. The runtime still checks each integration's allowed hosts.

## Connection credentials

The project database stores encrypted connection values in `platform.credential_value`.
Control and the host use the same encryption provider as OAuth tokens.
The provider uses a local key or Cloud KMS to protect each value's data key.
If the environment has no available key, control returns `credential_key_unavailable`.
The project platform login can read, insert, and delete values. Guest SQL cannot access the table.

The host uses cached credentials for active connections.
On a cache miss, concurrent calls share a read and decryption of the encrypted value.
After an integration returns HTTP 401 or 403, the host refreshes the credential before one retry.
The HTTP interface keeps its `credential-unavailable` result.

The environment chart renders a settings ConfigMap for each host group using the endpoints from the org control settings.
Hosts and control derive the JWKS URL and org audience from those settings.
They read the public identity CA from the org's `identity-ca` ConfigMap.
Control sends identity a projected service account token for the `wamn-identity` audience.

NATS runs in operator mode and authenticates clients with user JWTs.
Identity signs the `PLATFORM` account and one account for each environment. [NATS accounts](../architecture/platform-services.md#events)

### Credential retention

Each org's control service removes retired connection credential values every minute in a separate task.
Maintenance runs do not overlap. For each project database, connection and cleanup share a five-second limit.
The same task then has five seconds to copy current authority from the system database.
After that, it gives [record history and write log pruning](../architecture/data-access.md#retention-task) five seconds on the same project connection.
It logs a failed target and proceeds to the next project database.
Shutdown cancels the task before the service drains HTTP connections.
It connects to each configured project as `wamn_platform_login`.
