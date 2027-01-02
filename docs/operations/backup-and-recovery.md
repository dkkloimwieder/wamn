# Backup and recovery

CloudNativePG uses the Barman Cloud plugin for base backups and continuous write-ahead log (WAL) archiving.
Recovery needs a base backup and uninterrupted WAL through the target time.
This procedure covers database loss and Kubernetes cluster loss within one region.
It does not cover loss of a Google region.

## Configure backups

Set `postgres.backup` in the platform values. Set it to null to supply no destination.
Choose one of these configurations.

### Google Cloud Storage

```yaml
postgres:
  backup:
    bucketPrefix: acme-backups
    provider: gcs
```

Use GKE Workload Identity Federation. The chart sets `googleCredentials.gkeEnvironment: true`. It stores no Google key.

### S3

```yaml
postgres:
  backup:
    bucketPrefix: acme-backups
    provider: s3
    endpoint: https://storage.example.org
    secret: wamn-backups
```

Create the named Secret in `platform` and separately in each environment namespace before database creation.
Supply `ACCESS_KEY_ID` and `ACCESS_SECRET_KEY` through your Secret manager.
Use separate credentials for each bucket. Keep all credential values out of Helm values and logs.

### Buckets and access

Environment creation rejects bucket names longer than 63 bytes.

| Namespace | Bucket | Database service account |
| --- | --- | --- |
| `platform` | `<bucketPrefix>-platform` | `wamn-system-database` |
| `<org>--<env>` | `<bucketPrefix>-<org>--<env>` | `wamn-database` |

All project databases in an environment share its account. Reserve these accounts for database pods.
Give no WAMN account permission to change bucket settings.

For `gcs`, `wamn platform deploy` creates the platform bucket and `wamn env create` creates the environment bucket.
Both use the platform region, uniform bucket-level access and public access prevention.
They keep deleted objects recoverable for 30 days.
They never change an existing bucket's settings or delete the bucket.
They grant `roles/storage.objectUser` and `roles/storage.legacyBucketReader` only to the database account for that bucket.
Barman needs `storage.buckets.get` to read the bucket itself before it archives.

For S3, create the buckets yourself. Allow each database account to list, read, write and delete objects only in its bucket.
Keep deleted objects recoverable for 30 days. For both providers, this protection is separate from the database recovery window.

### Backup egress

For S3, set a nonempty `objectStore.egress` list in the platform values. Allow the S3 endpoint on its service port.
Use one `{cidr: <network>, port: <number>}` entry per TCP destination.
For `gcs`, project databases can reach `199.36.153.4/30` on TCP port 443 and the [metadata server](https://docs.cloud.google.com/kubernetes-engine/docs/how-to/network-policy) by default.
Set up [private DNS](gcp.md#private-dns-zones) before you apply the policies.
An explicit `objectStore.egress` replaces the defaults. Include the metadata destinations for your network.

| Network | CIDR | TCP ports |
| --- | --- | --- |
| GKE Dataplane V2 | `169.254.169.254/32` | 80, 8080 |
| Other current GKE networks | `169.254.169.252/32` | 988, 987 |

Each ObjectStore uses `gs://<bucket>/<cluster>` or `s3://<bucket>/<cluster>`.
The plugin parameter `serverName` selects the archive within that path.
The first archive uses the Cluster name.
Each project restore adds `-r` and the UTC start time to the Cluster name.
For example, `<cluster>-r20261229t195000123456` starts at 19:50:00.123456 UTC on 29 December 2026.
Each replacement Cluster gets a new archive name, also when you repeat a command after a failure.
A Cluster that is still recovering keeps its archive.
Record each new archive name outside Kubernetes.

### Schedule and status

With a destination, the system database and production projects default to daily backups at 02:00 with 14 days of retention.
Other projects default to backups off.
Use `systemDatabase.backup` for the system schedule and retention.
The system ScheduledBackup uses `<archive>-backup`. A new archive starts an immediate backup.
The project ScheduledBackup uses `<cluster>-backup`.
Helm removes the schedule when you turn backups off. A recovered project keeps its ObjectStore.
Set `projects[].database.backup` in the environment file to `{}` to enable defaults or `{enabled: false}` to disable backups.
See [deployment](deployment.md) for the six-field schedule and retention syntax.
After destination changes, deploy the platform and repeat `wamn env create --env env.yaml` before environment apply.
Recreate old development databases. CloudNativePG cannot change `spec.serviceAccountName` on an existing Cluster.

```bash
wamn platform status
wamn status --env env.yaml
wamn status platform-fixture --env env.yaml
```

The commands check the system database, all projects in the file, or one application's project.
Check `backup.enabled`, `archiving`, `last_success` and `problem`.
A reported backup problem causes a nonzero exit.
A new archive can have no reported problem and no successful base backup yet.
Verify the first successful backup before you rely on recovery.

## Credentials after recovery

A restore can bring back credentials that you revoked or removed after the recovery time.
WAMN does not automatically revoke these credentials.
Compare the restored state with independent records.

- For service tokens, use the [`pat.list` route](../architecture/platform-services.md#pat-issuance).
  To revoke a token, run `wamn revoke-pat --project PROJECT --env env.yaml --prefix PREFIX`.
- For connections, read the metadata with [`wamn connection get`](deployment.md#project-integrations-and-environment-connections).
  To remove credentials, run `wamn connection deactivate --file /private/target.json`.
- For an edge device, use [`wamn edge-device revoke`](edge.md#connect-to-the-platform) to revoke access.

## Restore one project database

Use this procedure for a lost or live database. For individual rows, use a [separate Cluster](#restore-to-a-separate-cluster).
**A restore to a specific time discards every row change after `--to` across the whole project.**
Plan downtime for the full restore Job. On kind with a small database, the Job took 4 to 5 minutes on 2027-01-01. On GKE on the same day, it took 5 minutes 7 seconds.
A larger database takes longer. The Job also waits 2 minutes until the IDs of old messages expire in the NATS stream.
If the stream never held a message, the Job skips this wait. For example, this is the case after the loss of the whole cluster with its NATS data.

1. Pause traffic and writers for the project. Keep control available to operators.
2. Check the archive and recovery window. Choose the latest available WAL or a specific time.
   The project needs saved database settings and a capture registration.
   With `--to`, the command selects the newest known archive that started at or before the target time.
   It never falls back to an older archive.

   If ObjectStore status shows no base backup at or before the target, the command stops before it changes anything.
   The message gives the archive start time and the first possible recovery time.
   For the first archive, it identifies the archive by name instead of a start time.
   If no base backup exists, it reports that fact instead of a recovery time.
   Without ObjectStore status, the command replaces only a missing Cluster or a Cluster from an unfinished restore.
   The command then knows only the saved archive, and it refuses a target time before the start of that archive.
   In that case, make sure that the archive contains a suitable base backup before you start.

   After database loss, recovery can fail after the command removes the old Cluster.
   This can occur if the target time is later than the last archived write. WAMN keeps the archives.
   If this occurs, repeat the command with an earlier `--to` time.
   If a replacement Cluster exists, include `--confirm PROJECT`.
   Until a restore finishes, the command never reads from the new archive of an unfinished restore.
   Without `--to`, it uses the saved source archive again.

   A recovery Job can also fail for a temporary reason, for example if the object storage is unavailable.
   If the target time is correct, delete the failed Cluster and repeat the same command.
   The error message gives the name of the Cluster. Set `namespace` to `<org>--<env>`.
   Delete only the Cluster of the failed recovery Job. This command deletes the Cluster and its volumes.

   ```bash
   kubectl -n "$namespace" delete clusters.postgresql.cnpg.io "$cluster" --cascade=foreground
   ```

   If you do not delete the failed Cluster, the same command finds the failed Job and stops again.
3. Sign in as an administrator of the target organization.
   For a missing Cluster, run the first command. For an existing Cluster, repeat the project name with `--confirm PROJECT`.
   The second example replaces a live database at a specific recovery time.

   ```bash
   wamn env restore acme/prod --project fixture
   wamn env restore acme/prod --project fixture --confirm fixture --to 2026-12-28T13:15:00Z
   ```

   Both commands accept `--to` with an RFC 3339 time and offset. Omit it for the end of the archive.
   A live database needs backups and an active WAL archiver.
   The command stops the project and archives the last writes.
   If archiving fails, the command refuses to replace the database.
   If the database is unreachable, a confirmed restore can proceed without the last writes.
   The command deletes the old Cluster and its volumes.
   Recovery uses the same database endpoint. With backups on, it writes to a new archive.
   Recovery leaves inactive projects and retained deployments inactive.

   If you lose the response, read the Job result first.
   Use `env.operation_status` with the project, environment and the Job name that the CLI prints.
   Wait for a running Job. Repeat the same command to resume an interrupted restore.
   **After recovery finishes, another confirmed request replaces the database again.**
4. If the Job lists pending deployments, run each listed command with the live release digest.
   Each deploy migrates the database. The host still excludes the project.
   Repeat the same `wamn env restore` command to check the packages and finish recovery.
   Repeat this step if the Job lists more deployments.
   After recovery, use the [package list](#find-the-last-deployed-packages) for missing applications.
5. Review [service tokens and connection credentials](#credentials-after-recovery) that you revoked or removed after the recovery time.
   Revoke or remove them again. The Job result reminds you to do this.
6. Restore records a [capture gap](#recover-a-lost-cdc-slot) and repairs capture. Resynchronize affected applications.
   Run `wamn close-capture-gap --project fixture --env env.yaml` after resynchronization.
7. Check application data and backup status before you resume traffic.

For a lost database, recovery to the latest WAL can lose about five minutes of writes with healthy archiving.
An archive interruption increases that interval.
An orderly delete of the Cluster does not archive the last writes. On GKE, such a delete lost 3 minutes 28 seconds of writes (147 writes).
Restore purges waiting NATS messages from the project Data change stream. Reconcile pending work with the restored data.

`wamn env deactivate-project acme/prod/fixture --data` removes project data but keeps the archive.
Do not use it to start recovery. The operator removes unwanted archives manually from object storage.

## Restore the system database

1. Block normal traffic.
   To stop control, delete Deployment `c-<org>` in each org namespace. Step 5 creates it again.
   Wait until no control pod of any org is left. A second pod that still runs can write during the recovery.
   To stop Identity, delete the `identity` Deployment in `platform`. The deploy in step 4 creates it again.
   Do not scale these Deployments, because a changed replica count conflicts with the next Helm upgrade.
   Wait for the last Identity pod to stop. Record that time.
   Stop all other system database writers.
   The signing key stays the same. Access tokens that Identity issued before recovery stay valid for up to 900 seconds.
   Keep normal traffic blocked until at least 15 minutes after Identity stopped.
2. Verify the source archive and the last available WAL. Confirm that the lost Cluster no longer exists.
   Wait until Kubernetes removes its database Pods, persistent volume claims and volumes. The pooler Pods stay.
3. Keep the original destination. Set the source and an unused output archive in the platform values.
   Use only lowercase letters, digits, hyphens and periods in the archive name, and at most 56 characters.
   Do not use the capital `T` of a timestamp. Deploy refuses a wrong name before it changes anything.

   ```yaml
   systemDatabase:
     archive: wamn-pg-r20261229t195000000000
     recovery:
       archive: wamn-pg
       targetTime: "2026-12-28T13:15:00Z"
   ```

   Omit `targetTime` for the latest available WAL. Use the actual source archive for subsequent restores.
4. With the administrator kubeconfig, run `wamn platform deploy platform.yaml --chart "$CHART_DIGEST" --system-database restore`.
   See [deployment](deployment.md#deployment) for the system database choices.
   With recovery settings, deploy checks an existing system Cluster before it changes anything.
   It refuses the deploy if the Cluster did not start from the requested source or writes to a different archive.
   Keep the recovery settings for later deployments.
   Infrastructure starts `platform/wamn-pg` from the archive.
   With 3 or more instances, the platform install starts when the primary and one standby are ready. The command then waits for all instances.
   On kind with 3 instances on 2027-01-01, the platform was ready after 158 s, and all instances were ready after 175 s.
   Before the change of that day, the platform was ready after 60 s. The time is longer because the platform step now waits for the primary and one standby.
   The load on the computer differed between the two runs.
   Platform SQL ends sign-in sessions and advances organization status and project authority versions once per new archive.
   All open invitations expire. Users created after the recovery time need [new invitations](../architecture/data-access.md#actors).
5. For every org, run `wamn org create <org> --owner <email>`. Use the email of an org administrator in the restored state.
   This is the original owner, unless an administrator revoked that access. The command refuses another email.
   The command creates control again. It sets a new password only if the Secret does not fit the restored login.
   Check for changes of the environment worker passwords after the recovery time. The restored passwords can differ from the Secrets.
   For each affected environment worker, remove only the `password` entry from the `wamn-apply-db` Secret in the environment namespace.
   Then run `wamn env create --env env.yaml` with that environment's file.
6. Make sure that Identity and the control of every org run again. Keep access limited to operators. Sign in again.
   Compare restored access with independent records. Disable users again if administrators disabled them after the recovery time.
   Review later role changes and revocations.
   Review [edge devices and connections](#credentials-after-recovery) that you revoked or removed after the recovery time.
   Revoke or remove them again.
7. Let control copy status and authority to the project databases.
   Users without access in the restored state lose their application-defined roles in the affected projects.

   Run `deploy/sql/restore-check-system.sql` on the system database with read access across the affected organizations.
   Run `deploy/sql/restore-check-project.sql` on each listed project database.
   Compare `active` and `version` for each deployment. Keep traffic paused until they match.
   These values do not show the copy of user authority. Control repeats that copy every minute.
   To compare it, run the first query on the system database and the second query on each listed project database.

   ```sql
   SELECT principal_id, version FROM identity.project_authority_version WHERE org = 'acme' ORDER BY principal_id;
   SELECT principal_id, version FROM platform.user_authority_version ORDER BY principal_id;
   ```

   Keep traffic blocked until each project database has every row of the first result with the same version.
   If a row stays different, read the logs of every control pod for `project authority reconciliation failed`.
8. Run `wamn platform status`. Make sure that project access is correct.
   After the checks pass and the 15-minute wait ends, reopen normal traffic.

Allow for about five minutes of lost system writes with healthy archiving.
Surviving project databases and NATS streams can contain later changes. Check them against the restored registry.

## Restore a lost Kubernetes cluster

### Keep these inputs outside Kubernetes

- Platform values, chart bundle digest, registry access, application packages by digest and environment files.
- Organization names, owner emails, domain names, DNS records, TLS certificates and issuer configuration.
- Bucket names, endpoints, access grants, Cluster names, archive names and recovery times.
- Original local wrapping key files for Identity and each environment, or their Cloud KMS keys, versions and access grants.
- Operator Secrets in secure storage. Include `wamn-registry-pull`, `wamn-logs-writer`, `wamn-logs-reader`, `wamn-object-store`, the S3 Secret, `identity.resendSecret` and external TLS inputs.
- For local encryption, preserve each namespace's original `wamn-oauth` separately.

### Rebuild in dependency order

1. Isolate the lost cluster. Keep public traffic off throughout recovery.
   On GKE, step 4 creates the Gateway with the same reserved address, so the public address answers again before recovery is complete.
   The CLI needs this address for steps 8 and 9. WAMN has no setting that admits only operators.
   Before step 4, restrict access to the address outside WAMN. After step 10, remove this restriction. The GKE check did not test a restriction.
   Identity stopped with the lost cluster. Record the time of that loss for the [system recovery wait](#restore-the-system-database).
2. Recreate Kubernetes and the [deployment prerequisites](deployment.md), including storage, network policies, DNS and TLS.
   On GKE, use the [cluster command](gcp.md#create-the-gke-cluster). The certificates, the map, the reserved address, the DNS zones and the key and bucket grants outlive the cluster.
3. Restore bucket access, key access and operator Secrets before their consumers start.
   Prepare the `platform` namespace with Helm ownership. [Namespace command](deployment.md#prepare-the-platform-namespace)
   If the namespace exists with other ownership, stop.
   Then create its Secrets. If identity uses Resend, include the [Resend Secret](gcp.md#resend).
   Step 4 then runs one full deploy with `--system-database restore`.
   This order works on kind, but we have not run it on GKE yet.
4. Complete steps 2 through 4 of [system recovery](#restore-the-system-database).
   Defer project checks until the databases exist.
5. Prepare the namespaces of each org and environment with Helm ownership. [Namespace commands](gcp.md#fresh-install-procedure)
   Then run `wamn org create <org> --owner <email>` for each restored organization. Use the email of an org administrator in the restored state.
   This command needs no project database. Control copies the access of the owner to each project database every minute.
   Until a project database is back, control logs `project authority reconciliation failed` for it. This is expected.
6. Complete the password and access checks in steps 5 and 6 of system recovery for the available resources.
7. Run `wamn env create --env env.yaml` for each environment with its original configuration.
   The command installs the environment boundary and publishes the worker login before refresh.
   A missing registered database for an active deployment blocks refresh and apply, even with backups off.
   In this case, the command prepares the environment, then stops with `Missing database Cluster` and names the next command. Continue with step 8.
   You can still stop the environment with `wamn env deactivate acme/prod/fixture`.
   The worker stops hosts and readers without creating the missing database.
   Refresh of an inactive environment also stops compute. Stop recovery for other errors.
8. For each org, set `WAMN_CONTROL_URL` and [sign in again](deployment.md#sign-in-with-the-cli), because recovery ended all sessions.
   [Restore each lost project](#restore-one-project-database) that has a usable archive.
   Check retained deployments before you select them for apply. Restore them before reactivation.

   Some projects have no archive. Examples include development projects and projects with backups off.
   If you accept permanent data loss, remove its registration and retained resources.
   For example, run `wamn env deactivate-project acme/prod/fixture --data --confirm acme/prod/fixture`.
   This removes the project database, reader registration, both project streams and project credentials.
   It leaves archives in object storage. The next apply that selects the project creates a new empty database and reader.

   Repeat environment creation to complete any interrupted refresh.
9. Run `wamn env apply --env env.yaml` for active environments.
   The new cluster has no application workloads, also if you restored the database. Until you deploy an application again, its address returns HTTP 404.
   Deploy each package from the [package list](#find-the-last-deployed-packages).
   For each new database, also reload the data from other sources.
   After the applications run, resynchronize them and close the capture gap of each restored project.
   Verify deployments.
10. Complete all deferred checks. Make sure that sign-in works.
    To restore public traffic, complete steps 7 and 8 of system recovery.

On 2027-01-01, the agent followed this procedure on GKE with one org, one environment and one small project.
All five nodes lost power at the same time while writes ran. The agent then deleted the cluster.

| Step | Time |
| --- | --- |
| Create the cluster with 5 nodes | 441 s |
| Deploy the platform and restore the system database | 354 s |
| Create the org (failed, `wamn-der5n.38`, now fixed) | 363 s |
| Create the environment (stops at the missing database) | 29 s |
| Restore the project | 273 s |
| Create the environment again, apply it and close the capture gap | 66 s |
| Create the org again (not necessary after the fix) | 41 s |
| Deploy the application | 20 s |

The application answered 22 minutes 43 seconds after the cluster was ready, and 38 minutes 47 seconds after the loss.
This time includes the failed org creation and 144 seconds for a wrong archive name. Both faults are fixed, but we did not measure the procedure again.
The project database lost 60 seconds of writes (61 writes). The system database lost at most 107 seconds of writes (76 writes).
The users, the project, the connection credential and all older writes were there. Old sessions were refused, and a new sign-in worked.
A user whose access an administrator removed before the loss stayed without access.

Each database can lose about five minutes of writes with healthy archiving.
Recovery points can differ across databases. Waiting NATS messages disappear with the NATS volumes.
Reconcile outstanding work and rebuild affected application state from authoritative data.

### Find the last deployed packages

Run this query on the restored system database with read access to the affected organizations.
Successful rollbacks also select a package. The event ID resolves equal timestamps.

```sql
SELECT DISTINCT ON (org, env, project, app)
       org, env, project, app, package_digest
FROM provisioning.platform_event
WHERE event_type IN ('deploy', 'rollback')
  AND outcome = 'succeeded'
  AND package_digest IS NOT NULL
ORDER BY org, env, project, app, occurred_at DESC, id DESC;
```

Compare the results with the restored environment files. Exclude retired applications and projects.
Deploy each required package with the corresponding file.

```bash
wamn deploy --env env.yaml --app "$APP" --release "$PACKAGE_DIGEST"
```

## Restore to a separate Cluster

Use this manual procedure only to repair individual rows.
Keep the live Cluster in service. Choose a time before the unwanted change.
Use the live project chart and its Helm namespace, `wamn-helm-<org>--<env>`.
Set `namespace`, `helm_namespace`, `project_release`, `project_chart` and `target_time` for that deployment.
Check that the `<cluster>-restore` archive name is unused.

```bash
set -euo pipefail
helm get values "$project_release" -n "$helm_namespace" -o json |
  jq -e 'select(.cluster.backup != null) | {cluster, networkPolicy: {objectStorage: .networkPolicy.objectStorage}}' |
  helm install row-repair "$project_chart" -n "$helm_namespace" --server-side=true -f - \
    --set-string "namespace=$namespace" --set-string "recovery.targetTime=$target_time"
```

The chart starts `<cluster>-restore` from the source archive and writes to a separate archive under the original Cluster path.
For an earlier archive, add `--set-string recovery.archive=<source>` with the actual name.
Allow operator access and replication for the temporary pods. Verify storage access and wait for Cluster readiness.
Connect through an approved database client. Select only the affected rows and compare them with live data.
Pause conflicting writes. Check constraints and dependent rows before applying the repair in a transaction.
Verify the result before you commit. Resume writes after verification.
Run `helm uninstall row-repair -n "$helm_namespace"` and remove temporary network permissions.
Remove only the repair archive when you no longer need it.

## Recover a lost CDC slot

The change data capture (CDC) reader uses a replication slot in the project Cluster.
The project chart sets the replication allowance (`max_slot_wal_keep_size`) to 6.25% of `database.storage`, rounded down to whole MiB, with a 1 GiB minimum.
Upgrades keep at least the previous 1 GiB allowance on small volumes.
If the reader falls behind that limit, PostgreSQL can invalidate its slot.
The default minimum standby retention (`wal_keep_size`) is 512 MiB.
The default checkpoint target (`max_wal_size`) is one eighth of the volume, up to 1 GiB.
To override either default, set it in `projects[].database.parameters` in the environment file.
Environment provisioning rejects volumes below 1 GiB.

The table uses the defaults and reserves 60% of the volume for tables, indexes, and other non-WAL files.
Add the checkpoint target to the larger of the replication allowance and minimum standby retention.
Both retention settings cover the same WAL.

| Volume | Non-WAL files | Checkpoints | Replication | Planned total | 80% of volume |
| --- | --- | --- | --- | --- | --- |
| 10 GiB | 6 GiB | 1 GiB | 1 GiB | 8 GiB (80%) | 8 GiB |
| 100 GiB | 60 GiB | 1 GiB | 6.25 GiB | 67.25 GiB (67.25%) | 80 GiB |
| 500 GiB | 300 GiB | 1 GiB | 31.25 GiB | 332.25 GiB (66.45%) | 400 GiB |

With 60% non-WAL use, the default plan reaches 80% on a 10 GiB volume. Smaller volumes exceed 80%.
To plan for less than 80%, use a larger volume or reduce the non-WAL share.
No platform quota or alert enforces that share.
Monitor actual disk use because [PostgreSQL can exceed the checkpoint target](https://www.postgresql.org/docs/current/runtime-config-wal.html#GUC-MAX-WAL-SIZE).
Actual use stays below 80% only when non-WAL files and all retained WAL together stay below that threshold.

At startup, the reader allows 120 seconds for the slot to appear.
If the slot stays missing or PostgreSQL invalidates it, the reader logs `CDC_CAPTURE_GAP` once.
It stays live but unready and repeats the start check. Only control repairs the slot.
For a database connection or broker failure at startup, the reader logs `CDC_START_FAILED` with the affected service and retries.
After a temporary database outage with a valid slot, the reader resumes at `confirmed_flush_lsn`.

Set `namespace` to `<org>--<env>`.
Read the project Cluster name from `cluster.name` in the live Helm release values.
This example uses instance 1. If the primary changed, use the current primary pod name.

```bash
namespace='<org>--<env>'
cluster='<project-cluster>'
kubectl -n "$namespace" exec "${cluster}-1" -c postgres -- psql -U postgres -Atc \
  "select slot_name, active, wal_status, invalidation_reason from pg_replication_slots"
```

Start recovery through authenticated control. This example uses the `fixture` project in `env.yaml`.

```bash
wamn recover-capture-gap --project fixture --env env.yaml
```

The recovery Job stops the reader Deployment and records the gap before it repairs the slot.
It creates a failover slot of the same name and records its position.
If the Job stops before it records that position, run recovery again to finish the same gap.
The retry keeps an already repaired slot.
The Job accepts a missing or invalidated slot. An existing slot must use `pgoutput` in the project database.

The new slot starts at the current WAL position. Changes in the gap produce no events.
Keep the reader stopped while you resynchronize the affected application data.
After resynchronization, close the gap to record `resync_at`.
If the application has no resync procedure, get the owner's approval before you close the gap.

```bash
wamn close-capture-gap --project fixture --env env.yaml
```

Control refuses to close a gap without a recorded end position.
Control restarts the reader only when the project has no open gap in that environment.
If you close the same gap again, control keeps the original `resync_at`.

The system database stores one `registry.capture_gap` row per gap.
The key contains the org, project, environment, and recovery time (`created_at`).

| Field | Value |
| --- | --- |
| `slot` | Name of the lost slot. |
| `start_lsn` | The last `confirmed_flush_lsn` that PostgreSQL reports, or null if unavailable. |
| `start_at` | The time that control registered the reader. |
| `reason` | `missing`, the PostgreSQL invalidation reason, or `wal_status lost`. |
| `end_lsn` | First position of the new slot. This field stays null until recovery records that position. |
| `resync_at` | Time that the operator closes the gap. This field stays null while the gap is open. |

Resynchronize from `start_lsn` or an earlier known good position.
If `start_lsn` is null or the application uses time, resynchronize from `start_at`.
The highest event position in the stream is an observation only.
An earlier event can still be missing, even within the same commit.

The reader loads its publication and slot names from its JSON configuration file.
It has no system database login. Environment provisioning creates its initial slot.

## Retry after a broker outage

The reader holds the PostgreSQL position and retries each unacknowledged event with the same message ID.
If the reader logs `CDC_PUBLISH_STALLED`, restore JetStream publishing and preserve the replication slot.
The reader logs `CDC_PUBLISH_RECOVERED` when the stalled publish succeeds.
During shutdown, the reader waits up to 15 seconds for the open commit and outstanding acknowledgements.
The reader resumes at the confirmed PostgreSQL position. Consumers can receive repeated events in any order.
