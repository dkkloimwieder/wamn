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

Create the buckets outside Kubernetes. Environment creation rejects bucket names longer than 63 bytes.

| Namespace | Bucket | Database service account |
| --- | --- | --- |
| `platform` | `<bucketPrefix>-platform` | `wamn-system-database` |
| `<org>--<env>` | `<bucketPrefix>-<org>--<env>` | `wamn-database` |

All project databases in an environment share its account. Reserve these accounts for database pods.
Allow each database account to list, read, write and delete objects only in its bucket.
Give no WAMN account permission to change bucket settings.
Configure the storage service to retain deleted objects for recovery for 30 days.
This protection is separate from the database recovery window.

Set a nonempty `objectStore.egress` list in the platform values.
Use one `{cidr: <network>, port: <number>}` entry per TCP destination.
Allow the S3 endpoint or the Google storage API on its service port.
For GKE, also allow the applicable [metadata server destinations](https://docs.cloud.google.com/kubernetes-engine/docs/how-to/network-policy).

| Network | CIDR | TCP ports |
| --- | --- | --- |
| GKE Dataplane V2 | `169.254.169.254/32` | 80, 8080 |
| Other current GKE networks | `169.254.169.252/32` | 988, 987 |

Each ObjectStore uses `gs://<bucket>/<cluster>` or `s3://<bucket>/<cluster>`.
The plugin parameter `serverName` selects the archive within that path.
The first archive uses the Cluster name.
Each project restore adds `-r` and the UTC start time to the Cluster name.
For example, `<cluster>-r20261229t195000123456` starts at 19:50:00.123456 UTC on 29 December 2026.
An interrupted restore keeps its saved archive name when it resumes.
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

## Restore one project database

Use this procedure for a lost or live database. For individual rows, use a [separate Cluster](#restore-to-a-separate-cluster).
**A restore to a specific time discards every row change after `--to` across the whole project.**
Allow up to two extra minutes of downtime. The Job waits for old message IDs to expire in the NATS stream.

1. Pause traffic and writers for the project. Keep control available to operators.
2. Check the archive and recovery window. Choose the latest available WAL or a specific time.
3. Sign in as an administrator of the target organization.
   For a missing Cluster, run the first command. For an existing Cluster, repeat the project name with `--confirm PROJECT`.
   The second example replaces a live database at a specific recovery time.

   ```bash
   wamn env restore acme/prod --project fixture
   wamn env restore acme/prod --project fixture --confirm fixture --to 2026-12-28T13:15:00Z
   ```

   Both commands accept `--to` with an RFC 3339 time and offset. Omit it for the end of the archive.
   The project needs saved database settings and a capture registration.
   Only a missing Cluster can use the saved archive without ObjectStore status. Check its base backup before you start.

   A live database needs backups and an active WAL archiver.
   The command stops the project and archives the last writes.
   If archiving fails, the command refuses to replace the database.
   If the database is unreachable, a confirmed restore can proceed without the last writes.
   The command deletes the old Cluster and its volumes. It keeps the old archive.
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
5. Restore records a [capture gap](#recover-a-lost-cdc-slot) and repairs capture. Resynchronize affected applications.
   Run `wamn close-capture-gap --project fixture --env env.yaml` after resynchronization.
6. Check application data and backup status before you resume traffic.

For a lost database, recovery to the latest WAL can lose about five minutes of writes with healthy archiving.
An archive interruption increases that interval.
Restore purges waiting NATS messages from the project Data change stream. Reconcile pending work with the restored data.

`wamn env deactivate-project acme/prod/fixture --data` removes project data but keeps the archive.
Do not use it to start recovery. The operator removes unwanted archives manually from object storage.

## Restore the system database

1. Block normal traffic. Stop control and other system database writers.
2. Verify the source archive and the last available WAL. Confirm that the lost Cluster no longer exists.
   Wait until Kubernetes removes its Pods, persistent volume claims and volumes.
3. Keep the original destination. Set the source and an unused output archive in the platform values.

   ```yaml
   systemDatabase:
     archive: wamn-pg-r20261229t195000000000
     recovery:
       archive: wamn-pg
       targetTime: "2026-12-28T13:15:00Z"
   ```

   Omit `targetTime` for the latest available WAL. Use the actual source archive for subsequent restores.
4. Run `wamn platform deploy platform.yaml --chart "$CHART_DIGEST"` with the administrator kubeconfig.
   With recovery settings, deploy checks an existing system Cluster before it changes anything.
   It refuses the deploy if the Cluster did not start from the requested source or writes to a different archive.
   `--only platform` requires an existing Cluster that passes both checks. It cannot create the recovery Cluster.
   Keep the recovery settings for later deployments.
   Infrastructure starts `platform/wamn-pg` from the archive.
   Without recovery settings, the chart uses `initdb` for a new Cluster.
   Platform SQL ends sign-in sessions and advances organization status and project authority versions once per new archive.
   All open invitations expire. Users created after the recovery time need new invitations.
5. Check for database password changes after the recovery time. The restored passwords can differ from the Secrets.
   For each affected control login, run `wamn org create <org> --owner <email>` with the original owner email.
   For each affected environment worker, remove only the `password` entry from the `wamn-apply-db` Secret in the environment namespace.
   Then run `wamn env create --env env.yaml` with that environment's file.
6. Restart control with operator access only. Sign in again.
   Compare restored access with independent records. Disable users again if administrators disabled them after the recovery time.
   Check later role changes and revocations.
7. Let control copy status and authority to the project databases.
   Users without access in the restored state lose their application-defined roles in the affected projects.

   **Known fault.** A project can retain an inactive user row with the same email address as a new invitation.
   The new user ID conflicts with that row. Control cannot copy authority for any user in that project.
   Check control logs for `project authority reconciliation failed`. Report the failure and keep traffic blocked until the copy succeeds.

   Run `deploy/sql/restore-check-system.sql` on the system database with read access across the affected organizations.
   Run `deploy/sql/restore-check-project.sql` on each listed project database.
   Compare `active` and `version` for each deployment. Keep traffic paused until they match.
8. Check `wamn platform status` and project access before reopening traffic.

Allow for about five minutes of lost system writes with healthy archiving.
Surviving project databases and NATS streams can contain later changes. Check them against the restored registry.

## Restore a lost Kubernetes cluster

### Keep these inputs outside Kubernetes

- Platform values, chart bundle digest, registry access, application packages by digest and environment files.
- Organization names, owner emails, domain names, DNS records, TLS certificates and issuer configuration.
- Bucket names, endpoints, access grants, Cluster names, archive names and recovery times.
- Original local wrapping key files for Identity and each environment, or their Cloud KMS keys, versions and access grants.
- Operator Secrets in secure storage. Include `wamn-registry-pull`, `wamn-logs-writer`, `wamn-logs-reader`, `wamn-object-store`, the S3 Secret, `identity.resendSecret` and external TLS inputs.
- For local encryption, preserve each namespace's original `wamn-oauth` separately. Keep each organization's `wamn-oauth-state` separately.

### Rebuild in dependency order

1. Isolate the lost cluster. Keep public traffic off throughout recovery.
2. Recreate Kubernetes and the [deployment prerequisites](deployment.md), including storage, network policies, DNS and TLS.
3. Restore bucket access, key access and operator Secrets before their consumers start.
4. Follow [system recovery](#restore-the-system-database) through platform deployment. Defer project checks until the databases exist.
5. Run `wamn org create <org> --owner <email>` for each restored organization with its original owner.
6. Sign in again and review disabled users and access changes.
7. Run `wamn env create --env env.yaml` for each environment with its original configuration.
   The command installs the environment boundary and publishes the worker login before refresh.
   A missing registered database for an active deployment blocks refresh and apply, even with backups off.
   You can still stop the environment with `wamn env deactivate acme/prod/fixture`.
   The worker stops hosts and readers without creating the missing database.
   Refresh of an inactive environment also stops compute. Stop recovery for other errors.
8. [Restore each lost project](#restore-one-project-database) that has a usable archive.
   Check retained deployments before you select them for apply. Restore them before reactivation.

   Some projects have no archive. Examples include development projects and projects with backups off.
   If you accept permanent data loss, remove its registration and retained resources.
   For example, run `wamn env deactivate-project acme/prod/fixture --data --confirm acme/prod/fixture`.
   This removes the project database, reader registration, both project streams and project credentials.
   It leaves archives in object storage. The next apply that selects the project creates a new empty database and reader.

   Repeat environment creation to complete any interrupted refresh.
9. Run `wamn env apply --env env.yaml` for active environments.
   For each new database, redeploy the applications and reload their data from other sources.
   Verify deployments and resynchronize applications.
10. Complete the system recovery checks. Test sign-in, application access and backup status before you restore public traffic.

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
