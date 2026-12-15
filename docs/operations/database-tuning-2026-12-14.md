# Decision 26 part 1: report, 2026-12-14

Branch `db-tuning` from main `2bc324ea3`, pushed, not merged.

The report has the state after the owner's answer of 2026-12-14. That answer removed the comparison of running settings.

| Commit | Content |
| --- | --- |
| `aa8381a0f` | parameters map, resolved map, derived defaults, refused names |
| `45999e5f6` | wait for the Cluster after Helm |
| `98271ff59` | documentation |
| `9f81a663d` | database test |
| `6d723efe8` | row check and measured times |
| `350061cc8` | issues and the first version of this report |
| `32a0d3f73` | removal of the comparison: 392 lines removed, 20 added |
| `633ebfee8` | `effective_cache_size` without a minimum |
| `690aaa676` | test and documentation for the new completion contract |
| `f8563bbbe` | the interrupted step observes the settings across its retries |

From `6d723efe8` to `f8563bbbe`, code, tests and documentation lost 551 lines and gained 268. The removal includes `crates/env/src/env/release/settings.rs` with 325 lines.

## Resolved map

For one instance, 10Gi of storage and the host capacity of the test fixture:

| Name | 512Mi | 8Gi | 64Gi | Can the user change it |
| --- | --- | --- | --- | --- |
| shared_buffers | 128MB | 2048MB | 16384MB | yes |
| effective_cache_size | 384MB | 6144MB | 49152MB | yes |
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

## Completion of an apply

After Helm, WAMN waits for the Ready condition of CloudNativePG for the current Cluster generation. It also waits for the Database resource and the certificates. If the role limits rise or capacity is pending, it waits for the role limits and `max_connections`. One limit of 600 s covers these waits. The worker Job keeps 15 minutes.

WAMN does not compare PostgreSQL settings. The Ready condition does not prove that every configuration change is complete. A later reload or restart can interrupt the remaining database work in the same apply, or happen after apply completes. This residual is on `wamn-q0bwz`, which stays open at P1.

## Kind run

The test ran once, on an existing database, with the platform and the test from `f8563bbbe`. It passed in 1,525 s. Both times start when the command starts. The settings time is the first reading of a stable period of 30 s. The test reads the settings about once each second.

| Step | Change | Apply returned | Settings arrived | Restart | At return |
| --- | --- | ---: | ---: | --- | --- |
| cpu | cpu 100m to 200m | 201.5 s | 186.1 s | new pod | new settings |
| reload | work_mem 8MB | 6.2 s | 3.1 s | no | new settings |
| restart | shared_buffers 64MB | 197.2 s | 184.1 s | yes | new settings |
| cache | effective_cache_size 160MB | 7.3 s | 3.1 s | no | new settings |
| remove_override | work_mem removed, no other change | 8.4 s | 3.1 s | no | new settings |
| replica | one to two instances | 39.7 s | 28.1 s | no | both with the new settings |
| restart_pair | shared_buffers 80MB | 211.6 s | 196.1 s | both, standby first | both with the new settings |
| interrupt, attempt 1 | shared_buffers 96MB, worker Job deleted after 2.5 s | 33.6 s, exit 1 | - | in progress | primary unreadable, standby with the new settings |
| interrupt, attempts 2 to 18 | the same | 3 to 9 s each, exit 1 | - | in progress | - |
| interrupt, attempt 19 | the same | 14.3 s, 214.3 s from the first start | 196.9 s from the first start | both | both with the new settings |
| defaults | all parameters removed | 214.5 s | 196.1 s | both, standby first | both with the new settings |

At each successful return, every instance was ready, ran the new settings and had no pending restart. No instance restarted in the observation after a return. In this run, CloudNativePG reported Ready false before WAMN read the condition. That order is an observation and not a guarantee.

The first attempt of the interrupted step failed with `env.operation_status refused: {"code":"not_found","detail":{"field":"job"}}`, because the test deleted the Job. The 17 attempts after it failed in `Configure project fixture` before Helm, with `Connection refused` or a login timeout of 5 s. This is `wamn-fim46`. Only this step repeats a failed apply.

The test creates a widget before the steps. The last check read that widget through the application, with a valid selector.

All values are in [steps.json](database-tuning-2026-12-14/steps.json). A search of the results found no token, password or private key.

The run before it used `9f81a663d`, which still compared the settings. Its times were similar: 198 to 211 s with a restart and 6 to 7 s with a reload. It ended red on the last check, because the list request had no selector.

## Changed assertions

These assertions changed because the completion contract is weaker, not because the defect is fixed.

| Assertion | Before | Now |
| --- | --- | --- |
| Settings and pending restart | correct when apply returns | correct for 30 s without a break, within 10 minutes after return |
| Number of instances | correct when apply returns | correct during that period of 30 s |
| Stability after return | 30 s without a change of the Cluster or a pod | 30 s of correct readings without a restart |
| Start of PostgreSQL | before apply returns | a later restart is recorded and allowed |

These changes have another cause:

| Assertion | Change | Cause |
| --- | --- | --- |
| Default of effective_cache_size | at least 4096MB, now three quarters of memory, 192MB in the test | the minimum is gone |
| Override of effective_cache_size | 192MB, now 160MB | it must differ from the new default |
| Moment of the interruption | any change of phase, readiness or pods, now a new specification with a changed phase or Ready false | the Job must stop during the database change |
| Removal of an override | new step | the order asks for it |

A failed apply in an ordinary step still fails the test, also if the settings arrive later.

## Tests

Added: memory_defaults_and_project_overrides, environment_refuses_reserved_or_invalid_parameter_names, cluster_needs_ready_for_its_current_generation, database_tuning (kind).
Rewritten: recovery_accepts_saved_cluster_values_without_wal_parameters is now recovery_requires_the_saved_parameter_map. project_storage_sets_the_volume_and_wal_limits, deletion_renders_only_kept_objects_without_keep, the two WAL size tests and the capacity test read the new map.
Test rules touched: 1, 2, 3 and 4.

The complete live selection ran once on `f8563bbbe`, without the cluster tests. All 152 entries passed: 1,129 tests passed and none failed. The build of all tests in both workspaces passed. The summary is [selection-summary.tsv](database-tuning-2026-12-14/selection-summary.tsv). Only documentation and issues changed after that commit.

## Not done

- The other cluster tests did not run. The selection names them because `.beads/issues.jsonl` changed, which selects every package. The order permits only the database test and the two handover cases.
- The branch is not merged. The merge waits for the review.
- `wamn-q0bwz` (P1) stays open with the residual above.
- `wamn-gmddn` (P2) stays open. The run has no placement step.
- `wamn-fim46` (P1): a database that does not accept connections blocks an apply before Helm.
- `wamn-w7hla` (P2): a restart of the primary refuses new connections for about three minutes.
- `wamn-0rx53` (P3): apply does not wait for the removal of an override. This now holds for each parameter that needs a reload only.
- `wamn-n3v90` (P3): two journey tests accept a refused list request as a good read.
- `wamn-ea7dx` (P1): the corrected handover test and its runs are on the branch `handover-reads`.
- A saved restore-values.json without cluster.parameters is refused. There is no path for old values.
