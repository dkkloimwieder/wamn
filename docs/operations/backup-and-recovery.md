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

A backup can restore `identity.project_authority_version` to older values. Project databases skip authority changes with versions older than those they store.

Before you restore the system database, pause application traffic in each affected environment.
After the system database restore, keep control stopped while you clear the project authority versions.

1. Connect to each project database as its owner, `wamn_migration`.
2. Delete all rows from the authority version table in each project database.

   ```sql
   DELETE FROM platform.user_authority_version;
   ```

3. Start control with access for the operator only.
4. Run `wamn env apply --env env.yaml` for each affected environment.
5. When all environment apply commands succeed, reopen control to normal traffic.
6. Resume application traffic.

Environment apply fills the project version tables from the restored system database.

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
If the saved values lack `cluster.walParameters`, the recovery release uses the previous 1 GiB replication allowance.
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
This example uses `inventory.widget` from the platform fixture. [PostgreSQL pg_dump and row security](https://www.postgresql.org/docs/18/app-pgdump.html)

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
The next `wamn env apply` creates a new database generation with a new Cluster.
When you no longer need the kept data, run `wamn env deactivate-project ORG/ENV/PROJECT --data`.
If an older instance's Cluster is gone, its other kept resources remain.

## Recover after total loss of the live Cluster

1. Follow [Restore to a separate Cluster](#restore-to-a-separate-cluster) to recover the archive into `<cluster>-restore`.
2. Read the restored superuser URI as shown above. Dump the entire project database.

   ```bash
   pg_dump --dbname="$restored_db_uri" --format=custom --file=project.dump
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

The project is down from the loss until the load finishes.
Writes after the last archived WAL segment are lost.
The new generation uses new logins and a new CDC slot.
The old archive prefix stays in the bucket.
After you account for the recovered data, remove the old prefix by hand.

## Recover a lost CDC slot

The change data capture (CDC) reader uses a replication slot in the project Cluster.
The project chart sets the replication allowance (`max_slot_wal_keep_size`) to 6.25% of `database.storage`, rounded down to whole MiB, with a 1 GiB minimum.
Upgrades keep at least the previous 1 GiB allowance on small volumes.
If the reader falls behind that limit, PostgreSQL can invalidate its slot.
The chart sets the minimum standby retention (`wal_keep_size`) to 512 MiB.
It sets the checkpoint target (`max_wal_size`) to 1/8 of the volume, up to 1 GiB.
Environment provisioning rejects volumes below 1 GiB.

The plan reserves 60% of the volume for tables, indexes, and other non-WAL files.
The total includes those files and both WAL targets.

| Volume | Non-WAL files | Checkpoints | Replication | Planned total | 80% of volume |
| --- | --- | --- | --- | --- | --- |
| 10 GiB | 6 GiB | 1 GiB | 1 GiB | 8 GiB (80%) | 8 GiB |
| 100 GiB | 60 GiB | 1 GiB | 6.25 GiB | 67.25 GiB (67.25%) | 80 GiB |
| 500 GiB | 300 GiB | 1 GiB | 31.25 GiB | 332.25 GiB (66.45%) | 400 GiB |

At 60% non-WAL use, the planned total reaches 80% on a 10 GiB volume and exceeds 80% on smaller volumes.
To plan for less than 80%, use a larger volume or reduce the non-WAL share.
No platform quota or alert enforces that share.
Monitor actual disk use because [PostgreSQL can exceed the checkpoint target](https://www.postgresql.org/docs/18/runtime-config-wal.html#GUC-MAX-WAL-SIZE).
Actual use stays below 80% only when non-WAL files and all retained WAL together stay below that threshold.

If the slot is missing or invalidated, the reader logs `CDC_CAPTURE_GAP` and exits.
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
The Job accepts a missing or invalidated slot, or an inactive slot with a reported publish-order gap. An existing slot must use `pgoutput` in the project database.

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
| `start_lsn` | For ordinary slot loss, the newest valid CDC event's commit position. For a publish-order gap, the slot's `confirmed_flush_lsn`. If the applicable position is unavailable, this field is null. |
| `start_at` | Reader registration time if publish order is unconfirmed. For other gaps, recovery uses the last valid CDC commit time when available. |
| `reason` | `publish order unconfirmed` when the reader reports a publish-order gap for a valid slot or the slot disappears after that report. For other lost capture, recovery records `missing`, the invalidation reason, or `wal_status lost`. |
| `end_lsn` | First position of the new slot. This field stays null until recovery records that position. |
| `resync_at` | Time that the operator closes the gap. This field stays null while the gap is open. |

For ordinary slot loss, the Job reads the source stream with a NATS JWT from identity. The JWT expires at the Job deadline.
Recovery checks the envelope against its message ID and skips invalid CDC events.
The reader can advance its confirmed position past the last commit when it has no unacknowledged changes.
Use `start_at` as the earliest time for the resync, because it can precede the start of the gap.

The reader loads its publication and slot names from its JSON configuration file.
It has no system database login. Environment provisioning creates its initial slot.

## Recover after a CDC stream sequence error

The reader reports `CDC_CAPTURE_GAP` when it cannot establish publish order.
It holds the replication position and reports the gap on the project stream's reader control subject.
A replacement checks the stored events against PostgreSQL before it publishes.
If the check fails, the replacement also stays unready.

Collect the reader logs before you scale the Deployment to zero.
Record the slot's `confirmed_flush_lsn`.
Record the expected and observed stream sequences if the reader logged them.

Inspect the stream from the NATS pod with your authorized platform Kubernetes access.
Set `nats_pod` to a NATS pod in the `platform` namespace.
Set `org`, `env`, and `project` to the affected deployment's IDs.
The NATS loopback monitor returns the stream's sequence range and message count without a NATS credential.

```bash
stream="EVT_${#org}_${org}_${#env}_${env}_${#project}_${project}"
kubectl -n platform exec "$nats_pod" -c nats -- wget -qO- \
  'http://127.0.0.1:8222/jsz?accounts=true&streams=true&stream-leader-only=true&limit=2147483647' |
  jq -e --arg stream "$stream" '
    .account_details[]?.stream_detail[]? | select(.name == $stream) |
    .state | {first_seq, last_seq, messages}'
```

If the command returns no stream, try the other NATS members to locate the stream leader.
Compare the reported range with the reader logs and the application's resync records.
For a valid slot, get the owner's approval before you run `wamn recover-capture-gap`.
The command reads the stream control record and slot again after the reader stops.
It records the recovery start before it replaces the slot.
Resynchronize from the recorded position or an earlier known good point.
If the position is null, resynchronize from the recorded reader registration time.
Close the gap after resynchronization. Control restarts the reader.

JetStream retains duplicate message IDs for 120 seconds after each publish.
After restart, the reader reads up to 531 retained records to find a trusted boundary.
It reads up to 16 records at a time and allows 30 seconds to acquire ownership and verify replay.
It compares the stored identities with PostgreSQL and confirms each transaction in order.
If the reader cannot establish order within these limits, it reports a capture gap and holds its confirmed position.
During shutdown, the reader waits up to 15 seconds for the open commit and outstanding acknowledgements.
During an outage, the reader keeps retrying while it can establish safe publish order.
The restart check reads retained records directly. It can find them after their message IDs expire from the duplicate cache.
If the reader loses a batch commit reply, the replacement checks those records before it publishes.

Count `CDC_PUBLISH_DUPLICATE_IN_PROCESS` entries in the reader log to measure NATS error 10158.
The reader allows five retries for that error before it reopens the session.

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
