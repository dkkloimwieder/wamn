# Backup and recovery

The project chart owns the PostgreSQL Cluster and its backup resources.
CloudNativePG uses the Barman Cloud plugin to archive write-ahead logs (WAL).
WAL records changes between base backups.

## Configure backups

In the project's `database` settings, set `backup.cadence` to a six-field CNPG schedule.
Set `backup.retention` in those settings to the recovery window, such as `14d`.
Each project's ScheduledBackup uses that cadence. Each ObjectStore uses that retention window.
Omit `database.backup` to leave backups disabled for the project.

Set `postgres.backup.endpoint`, `postgres.backup.bucket`, and `postgres.backup.secret` in the installation values before enabling backups.
These values have no defaults.
After a platform upgrade that changes these values, rerun `wamn env create --env env.yaml` before you apply the environment.
The named Secret must be present in the project's environment namespace with keys `ACCESS_KEY_ID` and `ACCESS_SECRET_KEY`.
Make sure that network policy allows the database Pods to reach the backup endpoint.
Clusters share the bucket. Each project generation uses its own prefix at `s3://<bucket>/wal/<cluster>`.

## Recover authority after a system database restore

A backup can restore older values of `identity.project_authority_version` and `registry.org.status_version`.
Project databases skip older copies of user authority and environment status.

Before you restore the system database, pause application traffic in each affected environment.
Stop control and keep it stopped until you finish the reset in every project database.
Run the commands from the repository root with the connection settings for the database in each step.

1. After the restore, run this command in each project database as its owner, `wamn_migration`.

   ```bash
   psql -X -v ON_ERROR_STOP=1 -U wamn_migration -f deploy/sql/restore-reset-project.sql
   ```

   The reset clears `platform.user_authority_version` and returns `platform.env.version` to its default of `-1`.
   This lets the next status copy apply even if the restored version is zero.
   After the reset, a user who still has access keeps the authored roles, because no earlier version is stored.
   A user without access is disabled and loses all roles, as always.

2. Start control with access for the operator only.
   At startup and every minute, control copies status and user authority to each deployed project database.
   This includes the databases of inactive environments (`retention::identities` in `services/control/src/retention.rs`).
   If a copy of user authority fails, control logs `project authority reconciliation failed` and tries again after one minute.
3. Run `wamn env apply --env env.yaml` for each affected active environment to refresh user authority immediately.
   Do not apply an inactive environment. Apply refuses it, and control already copies its user authority.
4. After all apply commands succeed, run this command on the restored system database with access to all affected organizations.

   ```bash
   psql -X -v ON_ERROR_STOP=1 -f deploy/sql/restore-check-system.sql
   ```

5. For each active deployment, use the organization, project, environment and instance suffix to identify its project database.
   Run this command in that database.

   ```bash
   psql -X -v ON_ERROR_STOP=1 -U wamn_migration -f deploy/sql/restore-check-project.sql
   ```

   Compare `active` and `version` with the system database row for that deployment.
   If a row is missing or either value differs, keep traffic paused. Check control maintenance and repeat both checks.
6. When every project database matches, reopen control to normal traffic and resume application traffic.

## Restore to a separate Cluster

CloudNativePG loads a base backup and replays WAL to the time you choose.
This recovers the project database and PostgreSQL roles in a separate Cluster.
During a row copy, the live endpoint stays at `<cluster>-rw.<org>--<env>.svc.cluster.local:5432`.

Use the project chart version from the live release.
In this example, the org is `acme` and the environment is `prod`.
Helm stores the release in `wamn-helm-acme--prod`. The chart puts the resources in `acme--prod`.
Set `project_release` to the live project release name, which starts with `e-prod-`.
Read the project database name from `database.name` and the Cluster name from `cluster.name`.
The Cluster name is `wamn-pg-` followed by the first 32 hex characters of the database name's SHA-256 hash.
Pass only the source `cluster` values to the recovery release.

```bash
set -euo pipefail
umask 077
org=acme
env=prod
namespace="${org}--${env}"
helm_namespace="wamn-helm-${namespace}"
project_release='<live-project-release>'
helm get values "$project_release" --namespace "$helm_namespace" --output json > project-values.json
project_database="$(jq -er '.database.name' project-values.json)"
jq -e '{cluster: .cluster} | select(.cluster.backup != null)' project-values.json > restore-values.json
cluster="$(jq -er '.cluster.name' restore-values.json)"
restored_cluster="${cluster}-restore"
restore_release="$restored_cluster"
```

Make sure that `<cluster>-store` still points to `s3://<bucket>/wal/<cluster>`.
The recovery Cluster reads that ObjectStore with `<cluster>` as the Barman server name.
The chart creates `<cluster>-restore-store` at `s3://<bucket>/wal/<cluster>-restore`.
It also creates `<cluster>-restore-backup` as the ScheduledBackup for the recovery Cluster.
Make sure that the recovery prefix is empty before you reuse the recovery Cluster name.

The recovery release supplies no NetworkPolicies.
In an environment with default-deny rules, arrange temporary network access for the recovery pods before you install the release.
Allow access to object storage.
Allow access from the CloudNativePG operator.
If the recovery Cluster has multiple instances, allow replication between its pods.

Review the instance count, storage size, and optional storage class in `restore-values.json`.
Recovery requires the saved `cluster.parameters` map in `restore-values.json`.
The map reflects the saved memory, storage, and instance count.
If you change memory, adjust `shared_buffers`, `effective_cache_size`, and `maintenance_work_mem`.
If you change storage, review `max_wal_size` and `max_slot_wal_keep_size`.
Use the [project database defaults](deployment.md#project-database-parameters) and retain intentional overrides.
If you increase the count from one to multiple instances, set `sync_replication_slots` and `hot_standby_feedback` to `"on"`.
Set `logical_decoding_work_mem` to `"16MB"` unless you use an override.
If you return to one instance, remove both replication settings and the default `logical_decoding_work_mem` entry.
Set `recovery.targetTime` to the recovery time in UTC.
Wait for the recovery Cluster to report Ready.

```bash
helm install "$restore_release" deploy/charts/project --namespace "$helm_namespace" --server-side=true \
  -f restore-values.json --set-string "namespace=$namespace" \
  --set-string recovery.targetTime=2026-11-18T12:00:00Z
kubectl -n "$namespace" wait --for=condition=Ready "cluster/$restored_cluster" --timeout=30m
```

## Copy rows back to the live database

Read the `uri` key from the Secret `<cluster>-restore-superuser`.
The URI connects as `postgres` through the recovery Cluster's `<cluster>-restore-rw` service. [CloudNativePG connection Secrets](https://cloudnative-pg.io/docs/1.28/applications/)

Use a local port forward to reach that service.
In a second terminal, set `namespace` and `restored_cluster` to the same values.
Leave the port forward running while you dump the data.

```bash
kubectl -n "$namespace" port-forward "svc/${restored_cluster}-rw" 15432:5432
```

In your first terminal, use the project database name in the URI.

```bash
restored_uri="$(kubectl -n "$namespace" get secret "${restored_cluster}-superuser" \
  -o jsonpath='{.data.uri}' | base64 -d)"
restored_userinfo="${restored_uri#*://}"
restored_userinfo="${restored_userinfo%@*}"
restored_db_uri="postgresql://${restored_userinfo}@127.0.0.1:15432/${project_database}?sslmode=require"
```

Dump the selected table as the restored superuser to read all rows.
Use `pg_restore` to extract its table data as SQL.
This example uses `inventory.widget` from the platform fixture. [PostgreSQL pg_dump and row security](https://www.postgresql.org/docs/current/app-pgdump.html)

```bash
pg_dump --dbname="$restored_db_uri" --format=custom --data-only \
  --table=inventory.widget --file=widget.dump
pg_restore --data-only --schema=inventory --table=widget --file=widget.sql widget.dump
```

Load the rows into a temporary table first. A direct data-only load adds rows and can hit duplicate keys.
In `widget.sql`, change the `COPY` target from `inventory.widget` to `pg_temp.recovery_widget`.
Write the SQL that moves the wanted rows into `inventory.widget` in `merge-widget.sql`.
Review that SQL for conflicts with existing rows and for trigger effects.
Pause writes to the affected tables before you run the copy.

If the table has audit triggers, start `merge-widget.sql` with the statement below.
Use the operator's principal ID from the live `platform."user"` table.

```sql
SELECT set_config('wamn.principal_id', '<operator-principal-id>', true),
       set_config('wamn.role', '', true), set_config('wamn.app', '', true),
       set_config('wamn.operation', 'admin:restore', true);
```

The live Cluster disables password access for `postgres`.
Its database owner is `wamn_migration`, which authenticates over the network with a client certificate.
Run the copy through the local PostgreSQL socket on the live primary as `postgres`.
The temporary load and the merge run in one transaction. [CloudNativePG local authentication](https://cloudnative-pg.io/docs/1.28/bootstrap/)

```bash
cat widget.sql merge-widget.sql |
  kubectl -n "$namespace" exec -i "svc/${cluster}-rw" -c postgres -- \
    psql -X --username=postgres --dbname="$project_database" --set=ON_ERROR_STOP=1 \
    --single-transaction \
    --command='CREATE TEMP TABLE recovery_widget AS SELECT * FROM inventory.widget WITH NO DATA' \
    --file=-
```

Make sure that the live database contains the expected rows before you resume writes.

## Recover after deactivation

`wamn env deactivate-project ORG/ENV/PROJECT` keeps the Cluster and ObjectStore for a manual dump.
Plain deletion pauses the reader and keeps its publication, its replication slot and both project streams.
The next `wamn env apply` reuses the Cluster and resumes the reader at the retained position.
When you no longer need the kept data, run `wamn env deactivate-project ORG/ENV/PROJECT --data`.
If an older instance's Cluster is gone, its other kept resources remain.

## Recover after total loss of the live Cluster

1. Follow [Restore to a separate Cluster](#restore-to-a-separate-cluster) to recover the archive into `<cluster>-restore`.
2. Read the restored superuser URI as shown above. Exclude the old publication from the project dump.

   ```bash
   pg_dump --dbname="$restored_db_uri" --format=custom --no-publications --file=project.dump
   ```

3. After the restore and dump finish, delete the old project generation. This deletes the old ObjectStore.
   With `--data`, deactivation accepts an unreachable project database and reports that it skipped the database-side steps.
   Set `coordinate` to the project's org, environment, and project. Confirm the coordinate when prompted.

   ```bash
   coordinate='<org>/<env>/<project>'
   wamn env deactivate-project "$coordinate" --data
   ```

4. Apply the environment file. This creates a new generation with a new database, Cluster, archive prefix, login Secrets, and CDC slot.

   ```bash
   wamn env apply --env env.yaml
   ```

5. Load the dump into the new project database with `pg_restore`.
   Connect as `wamn_migration`, the database owner.
   Read the database, Cluster, and login certificate Secret names from the Helm release values.
   Save the client certificate, private key, and server CA certificate in a private directory.

   ```bash
   new_values="$(helm get values "$project_release" --namespace "$helm_namespace" --output json)"
   new_database="$(jq -er '.database.name' <<< "$new_values")"
   new_cluster="$(jq -er '.cluster.name' <<< "$new_values")"
   new_user="$(jq -er '.database.owner' <<< "$new_values")"
   new_login_secret="$(jq -er --arg user "$new_user" '.cluster.roles[] | select(.name == $user) | .certificateSecret' <<< "$new_values")"
   new_tls="$(mktemp -d)"
   trap 'rm -r -- "$new_tls"' EXIT
   (
     umask 077
     kubectl -n "$namespace" get secret "$new_login_secret" --output jsonpath='{.data.tls\.crt}' | base64 -d > "$new_tls/tls.crt"
     kubectl -n "$namespace" get secret "$new_login_secret" --output jsonpath='{.data.tls\.key}' | base64 -d > "$new_tls/tls.key"
     kubectl -n "$namespace" get secret "$new_login_secret" --output jsonpath='{.data.ca\.crt}' | base64 -d > "$new_tls/ca.crt"
   )
   new_db_uri="host=${new_cluster}-rw.${namespace}.svc.cluster.local hostaddr=127.0.0.1 port=15433 dbname=$new_database user=$new_user sslmode=verify-full sslcert='$new_tls/tls.crt' sslkey='$new_tls/tls.key' sslrootcert='$new_tls/ca.crt'"
   ```

   In a second terminal, set `namespace` and `new_cluster` to the same values.
   Leave the port forward running until the load finishes.

   ```bash
   kubectl -n "$namespace" port-forward "svc/${new_cluster}-rw" 15433:5432
   ```

   Run the load in the first terminal.

   ```bash
   pg_restore --list project.dump > project.list
   grep -vE ' EXTENSION - (btree_gist|pg_stat_statements) *$| COMMENT - EXTENSION (btree_gist|pg_stat_statements) *$' project.list > load.list
   pg_restore --dbname="$new_db_uri" --clean --if-exists --no-owner --single-transaction --exit-on-error --use-list=load.list project.dump
   ```

   The list excludes `btree_gist` and `pg_stat_statements` because the Database resource installs them.
   The `wamn_migration` login cannot drop those extensions.
   Each of those `pg_restore -l` entries ends with a space. The pattern ` *$` matches that space.
   The `--single-transaction` and `--exit-on-error` flags load all the data or none of it.
   The `--clean --if-exists` flags replace objects that `env apply` installed in the new generation.
   This replaces the seeded rows in `platform."user"` and `platform.login_principal`.
   After the load, `wamn_migration` owns every restored relation.
   The two existing `pg_stat_statements` views belong to the extension.

6. Before you resume writes, apply the environment file again.
   The worker reads the restored package manifests and updates the new publication.

   ```bash
   wamn env apply --env env.yaml
   ```

The project is down from the loss until the second apply finishes.
Writes after the last archived WAL segment are lost.
The new generation uses new logins and a new CDC slot.
The old archive prefix stays in the bucket.
After you account for the recovered data, remove the old prefix by hand.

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
To recalculate the planned total, add the checkpoint target and the larger of the replication allowance and minimum standby retention.
Both retention settings cover the same WAL.

| Volume | Non-WAL files | Checkpoints | Replication | Planned total | 80% of volume |
| --- | --- | --- | --- | --- | --- |
| 10 GiB | 6 GiB | 1 GiB | 1 GiB | 8 GiB (80%) | 8 GiB |
| 100 GiB | 60 GiB | 1 GiB | 6.25 GiB | 67.25 GiB (67.25%) | 80 GiB |
| 500 GiB | 300 GiB | 1 GiB | 31.25 GiB | 332.25 GiB (66.45%) | 400 GiB |

With the defaults and 60% non-WAL use, the planned total reaches 80% on a 10 GiB volume and exceeds 80% on smaller volumes.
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

## Remove the recovery Cluster

After you confirm the copy, uninstall the recovery release.

```bash
helm uninstall "$restore_release" --namespace "$helm_namespace"
```

Remove the temporary NetworkPolicies you added for the recovery pods.
Helm removes the recovery Cluster, ObjectStore, and ScheduledBackup.
Objects under `s3://<bucket>/wal/<cluster>-restore` stay in the bucket.
If you no longer need those objects, remove them with the object-store client.

## Limits

Each project database has its own live CloudNativePG Cluster and, when configured, its own backup prefix.
Each recovery uses one project's backup. It leaves the system database and other projects outside the recovery.
A project needs a base backup and archived WAL through the target time for point-in-time recovery.
