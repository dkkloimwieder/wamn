# Inventory bench on GKE: run 4, prepared statements kept across guest transactions

Date: 2026-12-09 (UTC). Cluster `wamn` in project `wamn-dev`, org `dkk`, environment `prod`, app `inventory`.
This report continues [the run 3 report](inventory-bench-report-2026-12-08-run3.md). The tables also stand in [gcp.md, "Inventory bench on GKE"](gcp.md#inventory-bench-on-gke).

Marks: F is a fact from the cited file or output. I is an inference from facts. NV is not verified.
Evidence paths are on the agent machine under `/var/tmp/wamn-bench/` and `/var/tmp/wamn-rt/`. They are not committed, and no trace data is committed.

## Result in brief

- Platform 0.1.148 keeps prepared statements on a guest connection between transactions. The guest `prepare_statement` span now takes 8 to 30 µs, which is an SQLx cache hit with no round trip (F).
- A read makes 5 round trips to the database, against 7 in run 3. A write makes 11, against 16 (F).
- The highest rate rose from 105.2 to 121.9 replies per second, and the bench held 64 workers in its last burst (F). Run 3 with 8 clients held 16 (F).
- `current.sql` still plans on every call: plans equal calls at every worker count. Its planning time is 10 ms at 1 worker and 69 ms at 64 workers (F). PostgreSQL chooses a custom plan for it on each call (I).
- About 74 percent of all statement calls ran without planning, against almost none in run 3 (F for the counts, I for the meaning).
- Requests now wait first for one of the 16 guest-sql connections: 262 ms of a 392 ms operation at 64 workers (F). The database CPU behind that wait is mostly planning `current.sql` (I).
- Database CPU per reply fell from about 14 ms to 10 to 12 ms at the held worker counts (I, from `kubectl top` samples).
- No refusal, no unknown result, no transport error and no pod restart in run 4 (F).
- Reads failed for at least 22 s during the host rollout, the same defect as bead `wamn-in5yf` (F).
- The run 4 step ran twice. The first try lost its 5 s statement snapshots through an error in my sampling script, so the tables use the second try (F). Decision 6.

## Platform 0.1.148

| Step | Start | End | Result |
|---|---|---|---|
| `gcloud auth list` | 05:02Z | 05:02Z | Only `wamn-agent@wamn-dev.iam.gserviceaccount.com` (F) |
| Version bump, commit `a882bc3c2`, main fast-forwarded | 05:02Z | 05:02Z | The five charts at 0.1.148 (F) |
| `cargo xtask build-platform` from main `a882bc3c2` | 05:02:43Z | 05:31:11Z | Exit 0 after 1708 s (F) |
| `wamn platform deploy` | 05:31:28Z | 05:32:27Z | Exit 0 after 58 s, first try (F) |
| `wamn platform rollout` | 05:32:27Z | 05:33:54Z | Exit 0 after 81 s, first try (F) |
| `wamn web upload` of the platform UI | 05:34:01Z | 05:34:06Z | UI digest `sha256:650a6936…` replaces `sha256:40bca5c4…`, org page and assets answer 200 (F) |

The host image of the new pod is `wamn-host:0.1.148@sha256:898747b4…` (F, `/var/tmp/wamn-rt/gke/p148-checks-5`).
The table `wamn_authority.project_schema_revision` exists in the inventory database, and its value is 6, an even number (F).

### Read failures during the rollout

A poller sent one HEAD to health and one read of `inventory.current` every second from 05:31:28Z to 05:33:54Z (F, `/var/tmp/wamn-rt/gke/p148-rollout-poll.txt`).

| Time | Health | Read |
|---|---|---|
| 05:32:17Z | 503 | 503 |
| 05:32:23Z | 503 | 200 |
| 05:33:50Z to 05:33:53Z, 3 polls | 502 | 502 |
| 05:34:11Z to 05:34:12.6Z, 10 reads of the first check | not sent | 502 |
| 05:35:45Z | 204 | 200 |

`wamn platform rollout` reported success at 05:33:54Z while reads still failed (F). The new host pod was Ready, and the old pod was still Terminating at 05:35:45Z (F). The window ends between 05:34:12.6Z and 05:35:45Z, so it lasted at least 22 s (F). The exact end is NV. The note is on bead `wamn-in5yf`.

## Statement reuse before the bench

The block asked for ten reads in a row. From the seventh read on, a trace must have no `wamn.postgres.prepare_statement` span and no `wamn.postgres.clear_statement_cache` span.

- The edge starts its own trace and does not take the `traceparent` that a client sends (F, check 2). I matched each read to the trace whose root span starts inside the read (decision 3).
- The collector keeps about one trace in five (F, 2 of 10 reads traced in check 3). Check 4 and check 5 used 40 reads in a row (decision 4).
- Every traced read has one `prepare_statement` span and no `clear_statement_cache` span, also from the seventh read on (F).
- The span is not a round trip. `query.rs` opens it around `sqlx::Executor::prepare`, and SQLx answers that call from its statement cache when the text is known (F, `crates/plugin/src/operation_sql/query.rs:38`, `sqlx-postgres-0.9.1/src/connection/executor.rs::get_or_prepare`).
- In check 5, the span took 8 to 10 µs on reads 3, 4, 23, 29 and 35 (F). A prepare that reaches PostgreSQL takes more than 1 ms in this cluster (I, from run 3).

So statements are reused, but the check as written cannot pass while the span wraps the cache lookup (I). The bench started after check 5.

## Run 4

Configuration: `long.yaml` from `inv-bench` with `clients: 8`. That is the only change (F, `config.diff`). Protocol HTTP/2, stream limit 100, as in run 3.

| | Try 1 | Try 2 |
|---|---|---|
| Statement statistics reset | 05:43:24Z, the one reset | none |
| Bench | 05:43:25Z to 06:04:27Z | 06:05:31Z to 06:26:34Z |
| Replies | 116770 | 114413 |
| Refusals, unknown results, transport errors | 0, 0, 0 | 0, 0, 0 |
| Workers held in bursts 2, 3 and 4 | 32, 32, 32 | 16, 32, 64 |
| 5 s statement snapshots | none, the query failed | 24319 rows |
| Pod restarts | none | none |

Only try 2 has statement snapshots. So the tables below use try 2 (decision 6).

### Run 4 beside run 3 with 8 clients

For each worker count, the step with the highest reply rate, in replies per second and milliseconds (F, `report.json` of both runs).

| Workers | Run 3 rate | Run 4 rate | Run 3 p50 | Run 4 p50 | Run 3 p95 | Run 4 p95 | Run 3 p99 | Run 4 p99 |
|---|---|---|---|---|---|---|---|---|
| 1 | 10.1 | 9.4 | 97.4 | 104.9 | 111.5 | 116.6 | 116.9 | 139.1 |
| 2 | 22.1 | 21.1 | 88.4 | 95.9 | 107.0 | 111.0 | 120.9 | 125.5 |
| 4 | 44.2 | 41.2 | 89.8 | 91.9 | 107.1 | 120.6 | 126.8 | 142.9 |
| 8 | 79.6 | 76.9 | 96.2 | 99.2 | 135.8 | 135.9 | 162.8 | 159.4 |
| 16 | 105.0 | 106.5 | 147.8 | 139.8 | 223.1 | 217.7 | 254.5 | 268.5 |
| 32 | 105.2 | 119.2 | 293.8 | 256.8 | 410.2 | 348.2 | 490.3 | 413.8 |
| 64 | 102.8 | 121.9 | 615.4 | 510.7 | 709.1 | 640.3 | 737.5 | 688.7 |
| 128 | 104.8 | 108.8 | 1182.4 | 1144.7 | 1383.0 | 1362.8 | 1431.7 | 1529.0 |
| 256 | 101.7 | 115.5 | 2428.3 | 2141.4 | 2696.4 | 2317.4 | 2761.5 | 2364.7 |

Try 1 gave 124.5 replies per second at 32 workers and 118.0 at 64 workers (F). Up to 8 workers, the rates differ by less than the step-to-step spread (I).

### Round trips per read and per write

Counted from the traces of try 2. A `prepare_statement` span over 0.1 ms counts as a trip (decision 5).

| Request | Trips in run 3 | Trips in run 4 | Run 4 trips at 16 workers |
|---|---|---|---|
| Read (`inventory.current`) | 7 | 5.0 | bind identity, guest statement, identity check, WAL position, commit |
| Write | 16 | 11.0 to 11.1 | bind identity, write-log claim, 4 guest statements, 4 identity checks, commit |

At 1 worker a read makes 6 trips and a write 12 (F). A new connection pings, and the first statements prepare (I). Of 34 770 traced `prepare_statement` spans in try 2, 615 took more than 0.1 ms (F). Two traced requests ran `clear_statement_cache` (F).

### Stage tables for 1, 16 and 64 workers

Mean milliseconds per request from the traces of try 2. Bench p50 is the p50 of `current_read` for reads and of `move` for writes in the step with the highest rate (F, `/var/tmp/wamn-bench/otel/r4b/stage.out`).

| Stage | 1, read | 1, write | 16, read | 16, write | 64, read | 64, write |
|---|---|---|---|---|---|---|
| Bench p50 | 99.7 | 105.8 | 138.3 | 140.0 | 509.1 | 507.7 |
| Edge p50 | 22.0 | 28.9 | 79.1 | 87.4 | 463.1 | 478.0 |
| Bench p50 minus edge p50 | 77.6 | 77.0 | 59.2 | 52.6 | 46.1 | 29.8 |
| Edge connect | 2.0 | 2.0 | 20.6 | 21.6 | 44.3 | 42.8 |
| Host request | 18.9 | 27.5 | 65.6 | 70.2 | 400.5 | 417.0 |
| Operation | 17.6 | 22.4 | 61.7 | 65.8 | 392.4 | 403.3 |
| Guest-sql connection wait | 0.3 | 0.3 | 0.8 | 0.7 | 262.3 | 265.1 |
| Connection ping | 0.8 | 0.9 | 0.0 | 0.0 | 0.0 | 0.0 |
| Bind identity | 2.1 | 2.3 | 5.9 | 6.6 | 11.9 | 12.7 |
| Write-log claim | 0.0 | 1.0 | 0.0 | 3.8 | 0.0 | 9.3 |
| Component invoke | 10.5 | 13.3 | 45.1 | 42.9 | 91.6 | 95.6 |
| Guest statements, execute and rows | 9.1 | 9.0 | 40.2 | 28.1 | 80.0 | 60.3 |
| Guest prepare | 0.01 | 0.04 | 0.03 | 0.07 | 0.02 | 0.09 |
| Identity checks after statements | 0.9 | 3.0 | 2.9 | 11.1 | 6.0 | 22.9 |
| WAL position | 0.7 | 0.0 | 2.7 | 0.0 | 8.0 | 0.0 |
| Commit | 1.8 | 3.4 | 4.0 | 9.3 | 8.8 | 17.8 |
| Clear statement cache | 0.0 | 0.0 | 0.0 | 0.0 | 0.0 | 0.0 |

In run 3, the guest statements of a read took 68.2 ms at 16 workers and 121.7 ms at 64 workers. In run 4 they take 40.2 and 80.0 ms (F).

### Per statement: plans against calls

From the 5 s snapshots of try 2, per worker count, summed over the steps with that worker count (F, `/var/tmp/wamn-bench/otel/r4b/snap-compact.out`). Times are server milliseconds per call.

| Statement | Workers | Calls | Plans | Planning | Execution |
|---|---|---|---|---|---|
| `current.sql` (the read) | 1 | 70 | 68 | 10.07 | 0.35 |
| | 16 | 4437 | 4437 | 33.43 | 0.43 |
| | 64 | 18383 | 18385 | 68.85 | 0.83 |
| `move post.sql` (insert of the movement header) | 1 | 62 | 30 | 0.36 | 2.37 |
| | 16 | 4440 | 21 | 0.01 | 10.50 |
| | 64 | 18261 | 227 | 0.06 | 22.66 |
| `move plan.sql` (the lines of a movement) | 1 | 63 | 30 | 0.58 | 0.50 |
| | 16 | 4457 | 28 | 0.05 | 1.52 |
| | 64 | 18381 | 174 | 0.15 | 2.66 |
| Identity check after a guest statement | 16 | 102434 | 53 | 0.00 | 0.06 |
| | 64 | 422325 | 237 | 0.00 | 0.12 |
| Begin batch: owner read of the statement cache | 16 | 14828 | 14829 | 0.07 | 0.90 |
| | 64 | 61211 | 61212 | 0.14 | 1.81 |
| Begin batch: schema revision `DO` block | 16 | 14829 | 0 | 0.00 | 1.02 |
| | 64 | 61212 | 0 | 0.00 | 1.88 |
| Commit batch: write-log result | 16 | 10392 | 10392 | 0.31 | 0.26 |
| | 64 | 42829 | 42828 | 0.47 | 0.47 |

In run 3, `current.sql` planned for 8.2 ms at 1 worker, 57.8 ms at 16 and 103.7 ms at 64. `move post.sql` executed for 2.1, 17.0 and 32.4 ms (F, run 3 report).
The begin and commit batches use the simple protocol, so PostgreSQL plans them on every call (I).
Under load, the schema revision `DO` block costs 1.0 to 1.9 ms of server time per begin (F). On an idle server it cost 0.07 ms (F).

### Share of calls with a generic plan

This `pg_stat_statements` (extension 1.12 on PostgreSQL 18) has no `generic_plan_calls` column (F, the query failed in try 1). The share of calls without planning stands in for it (decision 7).

| Workers | Calls | Plans | Calls without planning |
|---|---|---|---|
| 1 | 12410 | 3625 | 70.8 percent |
| 16 | 836753 | 220134 | 73.7 percent |
| 32 | 1613841 | 427971 | 73.5 percent |
| 64 | 3450428 | 909223 | 73.7 percent |

A protocol statement that runs without planning uses a cached plan, which is the generic plan once PostgreSQL chooses it (I). For `current.sql` the share is 0 at every worker count (F). PostgreSQL compares the generic plan cost with the mean custom plan cost after five runs. The generic plan of `current.sql` scans `inventory` in full (F, run 3 section 2), so PostgreSQL keeps planning a custom plan (I). The cost comparison itself is NV.

### Connections closed by the statement guard

The host logs `guest database prepared statements changed` when the reset guard closes a connection (F, `identity.rs`, `write_log.rs`). The host log has no such line in try 1 or in try 2 (F, `host-log-counts.txt`). The host pod wrote only 29 lines since it started, at DEBUG and INFO level (F).
On SQLSTATE 26000 or 0A000, the host closes a connection without a log line (F). So those closes are not counted (NV).

### CPU per reply

Mean pod CPU from `kubectl top` every 10 s inside the steps, divided by the reply rate of those steps (I, `/var/tmp/wamn-bench/otel/r4b/cpu.out`). Samples at 1 to 8 workers are too few and lag the step, so the table shows the held worker counts only.

| Workers | Run 3 database | Run 4 database | Run 3 host | Run 4 host | Run 4 edge |
|---|---|---|---|---|---|
| 16 | 1363 m, 14.0 ms per reply | 974 m, 9.7 ms per reply | 625 m, 6.4 ms | 585 m, 5.9 ms | 128 m, 1.3 ms |
| 32 | not held | 1171 m, 10.6 ms per reply | not held | 641 m, 5.8 ms | 143 m, 1.3 ms |
| 64 | 1410 m, 14.3 ms per reply | 1365 m, 12.1 ms per reply | 656 m, 6.6 ms | 745 m, 6.6 ms | 164 m, 1.5 ms |

### Where requests wait now

Wait events of the inventory database sessions, mean sessions per 5 s sample, in the held steps of try 2 (F, `/var/tmp/wamn-bench/otel/r4b/waits.out`).

| Burst, held workers | On CPU | WAL waits | Lock waits | Idle in transaction | Idle |
|---|---|---|---|---|---|
| 2, 16 | 2.70 | 0.43 | 0.00 | 2.04 | 17.52 |
| 3, 32 | 4.41 | 0.48 | 0.05 | 6.16 | 11.95 |
| 4, 64 | 3.98 | 0.40 | 0.22 | 9.31 | 9.76 |

- Pool: at 64 workers a request waits 262 ms for a guest-sql connection out of a 392 ms operation (F). The pool has 16 connections (F, `crates/postgres/src/pool.rs`).
- CPU: inside a connection, the largest server cost of a read is planning `current.sql`, 68.9 ms at 64 workers (F). Planning time grows with load while execution stays under 1 ms, so the planner waits for CPU (I).
- WAL: under 0.5 sessions on average wait for WAL (F). WAL is not the limit (I).
- Lock: at most 0.22 sessions wait for a lock (F). No row lock limits the run (I).
- Idle in transaction: at 32 and 64 workers, 6 to 9 sessions hold an open transaction (F). The host runs guest code or waits between round trips (I).

## What still has no timing

- The time outside the edge span, in the client and the load balancer: 30 to 78 ms (F). Its parts have no timing (NV).
- The exact end of the read failure window after the rollout (NV).
- The count of connections closed on SQLSTATE 26000 or 0A000 (NV, no log line).

## Decisions

1. The version bump went on a new branch `platform-148` from main, and main moved to it by fast-forward, as for 0.1.147.
2. The UI upload ran because the built UI digest differed from the deployed one.
3. The edge ignores the client's `traceparent`. So reads and traces are matched by the start time of the root span.
4. The collector keeps about one trace in five. So the reuse check used 40 reads in a row.
5. The `prepare_statement` span wraps the SQLx cache lookup and exists on every call. So reuse is judged by the duration of the span. A span over 0.1 ms counts as a round trip.
6. Try 1 of run 4 lost its 5 s snapshots through my script: it asked for `generic_plan_calls`, which this extension does not have. I counted the run 4 step as failed and ran it once more as try 2. The block allows one statistics reset, so try 2 had none. Snapshot differences give per-step numbers without a reset. The statement totals in `statements.tsv` cover both tries.
7. The share of calls without planning stands in for the generic plan share.
8. The read failures during the rollout did not block the run. I added them to bead `wamn-in5yf` and did not file a new bead.

## Stops and retries

- No stop. No other gcloud account, no data deleted, no rollback, the database stayed Ready, and both tries ended before 07:45Z (F).
- Deploy, rollout and UI upload each succeeded at the first try (F).
- The reuse check ran five times from 05:34:09Z to 05:43:11Z (F). The first try met the 502 window. The second matched no trace. The third and fourth showed the sampling.
- The run 4 step ran twice: try 1 from 05:43:24Z to 06:04:34Z, try 2 from 06:05:18Z to 06:26:44Z (F).

## Commits

- `a882bc3c2` build: bump the platform version to 0.1.148 (main).
- The 0.1.148 build contains `0992b0f29`, keep prepared statements across guest transactions, and `03452511a`, the describe refresh (main).
- This report and the `gcp.md` tables (branch `inv-bench`, not merged).
