# Decision 26 part 1: report, 2026-12-14

Branch `db-tuning` from main `2bc324ea3`, pushed, not merged.

Commits: `aa8381a0f` (items 1 to 4), `45999e5f6` (item 5), `98271ff59` (item 6), `9f81a663d` (item 7), and the last commit of the branch (row check and measured times).

## Resolved map

For one instance, 10Gi of storage and the host capacity of the test fixture:

| Name | 512Mi | 8Gi | 64Gi | Can the user change it |
| --- | --- | --- | --- | --- |
| shared_buffers | 128MB | 2048MB | 16384MB | yes |
| effective_cache_size | 4096MB | 6144MB | 49152MB | yes |
| maintenance_work_mem | 64MB | 512MB | 4096MB | yes |
| io_method | worker | worker | worker | yes |
| max_wal_size | 1024MB | 1024MB | 1024MB | yes |
| wal_keep_size | 512MB | 512MB | 512MB | yes |
| pg_stat_statements.max | 10000 | 10000 | 10000 | yes |
| pg_stat_statements.track | all | all | all | yes |
| pg_stat_statements.track_planning | on | on | on | yes |
| track_io_timing | on | on | on | yes |
| max_connections | 100 | 100 | 100 | no, from the role limits |
| max_worker_processes | 32 | 32 | 32 | no |
| max_wal_senders | 10 | 10 | 10 | no |
| autovacuum_worker_slots | 16 | 16 | 16 | no |
| max_slot_wal_keep_size | 1024MB | 1024MB | 1024MB | no, from the storage |
| wal_level | logical | logical | logical | no |

Two or more instances add logical_decoding_work_mem 16MB (the user can change it), sync_replication_slots on and hot_standby_feedback on (both required).

## Refused names

The table `REQUIRED` in crates/env/src/platform_env.rs owns the names and the reasons. The check is in `Database::require_valid`, so the client and the worker refuse before Helm. The names of the first group come from the block. The others are additions.

| Name | Reason | Code that depends on it |
| --- | --- | --- |
| max_connections, max_worker_processes, max_wal_senders, autovacuum_worker_slots | connection and backend budget | platform_env.rs, roles.rs |
| max_slot_wal_keep_size, wal_level, sync_replication_slots | capture slot | capture.rs:73, capture_sql.rs:18, env_sql_effects.rs:1221-1296 |
| added: superuser_reserved_connections, reserved_connections | the budget keeps 10 connections above the role limits | platform_env.rs `max_connections` |
| added: max_replication_slots, idle_replication_slot_timeout | a paused reader must keep its slot | capture_sql.rs:18, env_sql_effects.rs |
| added: hot_standby_feedback | a standby needs it for the slot synchronization | cluster.yaml `synchronizeLogicalDecoding` |
| added: wal_sender_timeout | the reader sends feedback each 5 s, and each 500 ms while it is blocked | services/cdc-reader/src/replication.rs:32-33 |

A name that is not lower case is also refused.

## Wait limits

The limit was 120 s for the Cluster and 120 s for the role limits. Now one limit of 600 s covers the Cluster, the applied databases, the credentials and the comparison of the running settings. The longest measured apply took 211 s. The worker Job keeps 15 minutes. `client::ready` did not change.

## Kind run (one run, existing database, platform built from 9f81a663d)

| Step | Change | Apply returned after | Restart |
| --- | --- | --- | --- |
| 1 | cpu 100m to 200m, same PostgreSQL settings | 203.7 s | yes, new pod |
| 2 | work_mem 8MB | 6.4 s | no |
| 3 | shared_buffers 64MB (override of a default) | 198.5 s | yes |
| 4 | effective_cache_size 192MB (override of a default) | 7.2 s | no |
| 5 | one to two instances | 37.7 s | no |
| 6 | shared_buffers 80MB with two instances | 209.6 s | both, standby first |
| 7 | shared_buffers 96MB, worker Job deleted after 33.7 s | first retries failed for about 3 minutes (15 retries), then 7.2 s | both |
| 8 | parameters removed | 210.8 s | both |

After each successful apply, each instance ran the wanted values at once, no restart was pending, and no restart began later. Read values: shared_buffers 128, 64, 80, 96 and 128 MB; effective_cache_size 4 GB, then 192 MB, then 4 GB; work_mem 4 MB, then 8 MB, then 4 MB; maintenance_work_mem 64 MB; io_method worker; max_connections 100; max_wal_size 128 MB (1Gi volume); wal_keep_size 512 MB; max_slot_wal_keep_size 1024 MB; wal_level logical.

The test ended red on the last check. Its list request had no `selector`, so the route refused it with HTTP 200. A SQL read showed the row in the database. The request is corrected, and the corrected check did not run on a cluster.

All values are in /var/tmp/wamn-rt/dt/kind/results/database-tuning/steps.json.

## Tests

Added: memory_defaults_and_project_overrides, environment_refuses_reserved_or_invalid_parameter_names, the two tests of release/settings.rs, cluster_needs_ready_for_its_current_generation, database_tuning (kind).
Rewritten: recovery_accepts_saved_cluster_values_without_wal_parameters is now recovery_requires_the_saved_parameter_map. project_storage_sets_the_volume_and_wal_limits, deletion_renders_only_kept_objects_without_keep, the two WAL size tests and the capacity test read the new map.
Test rules touched: 1, 2, 3 and 4. Passed: all tests with the live ones of wamn-env, wamn-kubernetes, wamn-test-infrastructure, wamn-control, wamn-cli and xtask, and the build of all tests in both workspaces.

## Not done

- The complete live selection did not run. The chart file selects every package. It belongs to the merge.
- wamn-fim46 (P1): a database that does not accept connections blocks an apply before Helm.
- wamn-w7hla (P2): a restart of the primary refuses new connections for about three minutes.
- wamn-0rx53 (P3): apply does not wait for the removal of a reload-only override.
- wamn-n3v90 (P3): two journey tests accept a refused list request as a good read.
- wamn-ea7dx (P1): the host handover report of the last block counts refused requests as good reads.
- A saved restore-values.json without cluster.parameters is refused. There is no path for old values.
