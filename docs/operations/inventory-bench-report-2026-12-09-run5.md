# Inventory bench on GKE: run 5, a statement for reads by id and the written join order

Date: 2026-12-09 (UTC). Cluster `wamn` in project `wamn-dev`, org `dkk`, environment `prod`, app `inventory`.
This report continues [the run 4 report](inventory-bench-report-2026-12-09-run4.md) and [the plan check of `current.sql`](inventory-plan-check-2026-12-09.md). The tables also stand in [gcp.md, "Inventory bench on GKE"](gcp.md#inventory-bench-on-gke).

Marks: F is a fact from the cited file or output. I is an inference from facts. NV is not verified.
Evidence paths are on the agent machine under `/var/tmp/wamn-bench/` and `/var/tmp/wamn-rt/`. They are not committed, and no trace data is committed.

## Result in brief

- Inventory 0.4.0 answers a read with only an id through the new statement `by_id.sql`. The bench reads by id, so `by_id` serves almost all bench reads (F).
- `by_id` made 436 plans in 47 727 calls during run 5 (F). A connection plans it 5 or 6 times and then runs a cached plan (I).
- With the written join order, 20 first pages ran `current.sql` with no new plan (F).
- The highest rate rose from 121.9 to 176.6 replies per second at 64 workers. The p50 at 64 workers fell from 510.7 to 348.5 ms (F).
- A read still makes 5 round trips to the database, and a write makes 11 (F).
- The guest statements of a read take 8.7 ms at 64 workers, against 80.0 ms in run 4 (F).
- Requests still wait first for one of the 16 guest-sql connections: 208 ms of a 252 ms read operation at 64 workers (F). The largest server cost is now the execution of the write header insert, about 22 ms per call at 64 workers (F).
- Database CPU per reply fell from 12.1 to 8.3 ms at the 64-worker hold (I, from `kubectl top` samples).
- No refusal, no unknown result, no transport error and no pod restart in run 5 (F).
- Read failures during the platform rollout are not measured, because the poller's saved sign-in had expired (F). Health failed at 15:10:48Z and from 15:12:36Z to 15:12:39Z (F).

## Code on main

| Change | Commit | Bead |
|---|---|---|
| `written_join_order` per component: the guest begin batch sets both collapse limits to 1 | `255b47e95` | `wamn-b7hwt.2` |
| Inventory 0.4.0: `by_id.sql` for a read with only an id, and `written_join_order = True` on the inventory component | `394e7b2f5` | `wamn-b7hwt.1` |
| Version bump of the five platform charts to 0.1.149 | `e0ca19ba2` | `wamn-b7hwt.3` |

`by_id.sql` has the select list and the view of `current.sql` and the one filter `stock.id = $1` (F). It has no `ORDER BY` and no `LIMIT`, because the id is unique (F).

## Platform 0.1.149 and inventory 0.4.0

| Step | Start | End | Result |
|---|---|---|---|
| `gcloud auth list` | 14:40Z | 14:40Z | Only `wamn-agent@wamn-dev.iam.gserviceaccount.com` (F) |
| `cargo xtask build-platform` from main `e0ca19ba2` | 14:40:15Z | 15:09:44Z | Exit 0 after 1741 s (F) |
| `wamn platform deploy` | 15:09:55Z | 15:11:07Z | Exit 0 after 72 s, first try (F) |
| `wamn platform rollout` | 15:11:12Z | 15:12:40Z | Exit 0 after 87 s, first try. All pods Ready, NATS 3 of 3 (F) |
| `wamn web upload` of the platform UI | 15:12:52Z | 15:12:57Z | UI digest `sha256:1fa25a4f…` replaces `sha256:650a6936…`. The org page and assets answer 200 (F) |
| Publish inventory 0.4.0 | 15:12:58Z | 15:13:25Z | Release `sha256:7d0674fa…` (F) |
| Deploy inventory 0.4.0, try 1 | 15:13:35Z | 15:13:35Z | Failed: `renew the saved sign-in: session answered HTTP 401 Unauthorized` (F) |
| Deploy inventory 0.4.0, try 2 | 15:13:52Z | 15:14:18Z | Exit 0. Health 204, `inventory.current` 100 rows, client page 200, client pin `sha256:a600d723…` kept (F) |

The host image of the new pod is `wamn-host:0.1.149@sha256:2a802f36…` (F, `/var/tmp/wamn-rt/gke/r5-checks`).
The old 0.1.148 host pod stayed Terminating until its grace period ended at 15:17:36Z (F). Its 4 restarts date from 12:19Z (F). At 15:17:37Z the only host pod ran 0.1.149 (F, `host-pods-final.txt`).
The table `wamn_authority.project_schema_revision` does not exist in the inventory database (F, `to_regclass` is null).

### Failures during the rollout

A poller sent one HEAD to health and one read of `inventory.current` every second from 15:09:55Z to 15:12:40Z (F, `/var/tmp/wamn-rt/gke/p149-rollout-poll.txt`).
The saved sign-in had expired, so 114 of 119 reads answered 401 (F). The read failure window of this rollout is therefore NV.

| Time | Health | Read |
|---|---|---|
| 15:10:48.973Z | 503 | 503 |
| 15:10:49.395Z | 503 | 401 |
| 15:10:55.188Z | 204 | 503 |
| 15:12:36.719Z to 15:12:39.306Z, 3 polls | 502 | 502 |

At 15:13:42Z health answered 502 once more, while the new host pod started (F, state check before deploy try 2). At 15:14:16Z health answered 204 (F). These failures match bead `wamn-in5yf` (I). The note is on that bead.

## Checks before the bench

The checks read `pg_stat_statements` before and after 20 reads by id in a row and 20 first pages in a row (F, `/var/tmp/wamn-rt/gke/r5-checks/checks.txt`). The counts are cumulative since an earlier reset, so only the differences count.

| Set | Statement | Calls before | Calls after | Plans before | Plans after | New plans |
|---|---|---|---|---|---|---|
| 20 reads by id | `by_id` | 20 | 40 | 12 | 18 | 6 |
| 20 first pages | `current.sql` | 69 468 | 69 488 | 66 810 | 66 810 | 0 |

- All 40 reads answered 200 (F). A read by id took 134 to 170 ms at the client, and a first page took 196 to 284 ms (F).
- `by_id` planned 6 times in 20 calls, so it stops planning after the sixth read on a connection (I). The block's condition for a cause search does not apply.
- `current.sql` ran 20 first pages without a new plan (F). PostgreSQL used a plan that it kept from an earlier call (I). The plan check showed that a fixed join order gives the same plans at a lower planning cost (F, plan check report).

The first try of the checks sent the id without quotes and got 400 `invalid-target` on all 20 reads (F, `/var/tmp/wamn-rt/gke/r5-checks-1`). A read query value is JSON (F, `crates/routes/src/read_query.rs`). This was a defect of my check script, not of the product. Decision 6.

## Run 5

Configuration: `long.yaml` from `inv-bench` with `clients: 8`. That is the only change (F, `config.diff`). Protocol HTTP/2, stream limit 100, as in run 4.

| | Run 5 |
|---|---|
| Statement statistics reset | 15:17:40Z, the one reset |
| Bench | 15:17:54Z to 15:38:57Z |
| Replies | 159 293 |
| Refusals, unknown results, transport errors | 0, 0, 0 |
| Workers held in bursts 2, 3 and 4 | 64 (p95 rule), 32, 64 |
| 5 s statement snapshots | present |
| Pod restarts | none |

### Run 5 beside run 4

The table shows, for each worker count, the step with the highest reply rate. Rates are replies per second, and the other columns are milliseconds (F, `report.json` of run 4 try 2 and run 5).

| Workers | Run 4 rate | Run 5 rate | Run 4 p50 | Run 5 p50 | Run 4 p95 | Run 5 p95 | Run 4 p99 | Run 5 p99 |
|---|---|---|---|---|---|---|---|---|
| 1 | 9.4 | 9.3 | 104.9 | 106.2 | 116.6 | 123.3 | 139.1 | 235.1 |
| 2 | 21.1 | 21.0 | 95.9 | 95.6 | 111.0 | 115.4 | 125.5 | 126.0 |
| 4 | 41.2 | 43.3 | 91.9 | 91.9 | 120.6 | 114.9 | 142.9 | 125.2 |
| 8 | 76.9 | 86.6 | 99.2 | 89.6 | 135.9 | 118.0 | 159.4 | 164.9 |
| 16 | 106.5 | 139.1 | 139.8 | 108.1 | 217.7 | 170.7 | 268.5 | 228.7 |
| 32 | 119.2 | 172.7 | 256.8 | 182.2 | 348.2 | 276.8 | 413.8 | 323.1 |
| 64 | 121.9 | 176.6 | 510.7 | 348.5 | 640.3 | 498.9 | 688.7 | 575.3 |
| 128 | 108.8 | 165.1 | 1144.7 | 762.4 | 1362.8 | 942.0 | 1529.0 | 1047.7 |
| 256 | 115.5 | 161.5 | 2141.4 | 1586.6 | 2317.4 | 1812.8 | 2364.7 | 1884.6 |

Up to 4 workers, the rates differ by less than the step-to-step spread (I). The run 5 p99 of 235.1 ms at 1 worker comes from one step with few replies (I).

### Round trips per read and per write

Counted from the traces of run 5. A `prepare_statement` span over 0.1 ms counts as a trip, as in run 4 (F, `/var/tmp/wamn-bench/otel/r5/r3.out`).

| Request | Trips in run 4 | Trips in run 5 | Trips at 16 workers |
|---|---|---|---|
| Read (`inventory.current`) | 5.0 | 5.0 | bind identity, guest statement, identity check, WAL position, commit |
| Write | 11.0 to 11.1 | 11.0 to 11.1 | bind identity, write-log claim, 4 guest statements, 4 identity checks, commit |

At 1 worker a read makes 6.3 trips and a write 11.9 (F). A new connection pings, and the first statements prepare (I). Of 48 353 traced `prepare_statement` spans, 591 took more than 0.1 ms (F). Three traced requests ran `clear_statement_cache` (F).

### Stage tables for 1, 16 and 64 workers

Mean milliseconds per request from the traces of run 5. Bench p50 is the p50 of `current_read` for reads and of `move` for writes in the step with the highest rate (F, `/var/tmp/wamn-bench/otel/r5/stage.out`).

| Stage | 1, read | 1, write | 16, read | 16, write | 64, read | 64, write |
|---|---|---|---|---|---|---|
| Bench p50 | 93.9 | 108.0 | 90.6 | 115.1 | 301.4 | 362.9 |
| Edge p50 | 16.5 | 34.4 | 28.6 | 67.8 | 263.6 | 342.1 |
| Bench p50 minus edge p50 | 77.4 | 73.7 | 62.1 | 47.3 | 37.8 | 20.8 |
| Edge connect | 2.7 | 2.1 | 5.2 | 5.0 | 19.8 | 15.8 |
| Host request | 13.2 | 33.4 | 24.6 | 76.9 | 259.8 | 342.0 |
| Operation | 11.8 | 28.2 | 21.0 | 72.2 | 252.2 | 329.3 |
| Guest-sql connection wait | 0.4 | 0.3 | 0.5 | 1.8 | 208.4 | 209.3 |
| Connection ping | 1.1 | 0.9 | 0.0 | 0.0 | 0.0 | 0.0 |
| Bind identity | 1.9 | 2.1 | 4.2 | 6.4 | 8.4 | 8.9 |
| Write-log claim | 0.0 | 2.1 | 0.0 | 4.3 | 0.0 | 7.2 |
| Component invoke | 3.9 | 16.4 | 8.1 | 47.9 | 15.9 | 85.1 |
| Guest statements, execute and rows | 2.3 | 11.7 | 4.9 | 33.6 | 8.7 | 55.5 |
| Guest prepare | 0.01 | 0.05 | 0.01 | 0.72 | 0.02 | 0.06 |
| Identity checks after statements | 1.0 | 3.6 | 2.3 | 10.0 | 4.6 | 19.7 |
| WAL position | 0.8 | 0.0 | 2.2 | 0.0 | 5.6 | 0.0 |
| Commit | 1.9 | 4.4 | 3.8 | 9.8 | 7.4 | 16.7 |
| Clear statement cache | 0.0 | 0.0 | 0.0 | 0.02 | 0.0 | 0.0 |

In run 4, the guest statements of a read took 9.1, 40.2 and 80.0 ms at 1, 16 and 64 workers. In run 5 they take 2.3, 4.9 and 8.7 ms (F).
The traced sample at 16 workers is small in run 5: 131 reads and 350 writes, because no burst held 16 workers (F).

### Per statement: plans against calls

From the 5 s snapshots of run 5, per worker count, summed over the steps with that worker count (F, `/var/tmp/wamn-bench/otel/r5/snap-compact.out` and `cur.sql`). Times are server milliseconds per call.

| Statement | Workers | Calls | Plans | Planning | Execution |
|---|---|---|---|---|---|
| `by_id.sql` (read by id) | 1 | 63 | 24 | 0.388 | 0.112 |
| | 16 | 1 244 | 54 | 0.391 | 0.258 |
| | 32 | 12 201 | 99 | 0.074 | 0.443 |
| | 64 | 29 884 | 197 | 0.095 | 0.460 |
| | all, since the reset | 47 727 | 436 | | |
| `current.sql` (first page and filters) | 1 | 7 | 0 | 0.000 | 4.435 |
| | all, since the reset | 7 | 0 | | |
| `move post.sql` (insert of the movement header) | 1 | 63 | 29 | 0.416 | 3.055 |
| | 16 | 1 238 | 54 | 0.205 | 9.864 |
| | 64 | 29 884 | 281 | 0.080 | 21.977 |
| `move plan.sql` (the lines of a movement) | 1 | 62 | 30 | 0.659 | 0.568 |
| | 16 | 1 238 | 54 | 0.733 | 1.867 |
| | 64 | 29 813 | 192 | 0.126 | 3.451 |
| Identity check after a guest statement | 16 | 28 524 | 11 | 0.010 | 0.057 |
| | 64 | 687 507 | 404 | 0.001 | 0.103 |
| Begin batch: owner read of the statement cache | 16 | 4 145 | 4 145 | 0.056 | 0.806 |
| | 64 | 99 617 | 99 618 | 0.107 | 1.200 |
| Commit batch: write-log result | 16 | 2 888 | 2 888 | 0.326 | 0.296 |
| | 64 | 69 748 | 69 747 | 0.562 | 0.500 |

In run 4, `current.sql` served the reads by id. It planned on every call, for 33.4 ms at 16 workers and 68.9 ms at 64 workers (F, run 4 report). In run 5, `by_id` plans for 0.1 to 0.4 ms on less than 1 call in 50 at 16 workers and above (F).
At 1 worker, `by_id` planned 24 times in 63 calls (F). The pool opens new connections at the start of each burst, and each new connection plans 5 or 6 times (I).
The bench reads only by id, so it sent `current.sql` only 7 times (F). Its planning under load in run 5 is not measured (NV).
The begin and commit batches use the simple protocol, so PostgreSQL plans them on every call (I). The schema revision `DO` block is gone from the begin batch (F, no such statement in `statements.tsv`).

### Share of calls without planning

| Workers | Calls | Plans | Calls without planning |
|---|---|---|---|
| 1 | 11 711 | 2 990 | 74.5 percent |
| 16 | 220 714 | 49 357 | 77.6 percent |
| 32 | 2 167 553 | 469 122 | 78.4 percent |
| 64 | 5 317 228 | 1 149 883 | 78.4 percent |

Run 4 had 73.5 to 73.7 percent at 16 to 64 workers (F). The remaining plans are mostly the begin and commit batches (I).

### Connections closed by the statement guard

The host log has no line since the bench start at 15:17:39Z (F, `host-log-counts.txt`). So it also has no `guest database prepared statements changed` line (F). Closes on SQLSTATE 26000 or 0A000 write no line and are not counted (NV).

### CPU per reply

Mean pod CPU from `kubectl top` every 10 s inside the steps, divided by the reply rate of those steps (I, `/var/tmp/wamn-bench/otel/r5/cpu.out`). Samples at 1 to 16 workers are too few and lag the step, so the table shows the held worker counts only. Run 5 held no burst at 16 workers.

| Workers | Run 4 database | Run 5 database | Run 4 host | Run 5 host | Run 4 edge | Run 5 edge |
|---|---|---|---|---|---|---|
| 32 | 1171 m, 10.6 ms per reply | 1231 m, 7.8 ms per reply | 641 m, 5.8 ms | 918 m, 5.8 ms | 143 m, 1.3 ms | 203 m, 1.3 ms |
| 64 | 1365 m, 12.1 ms per reply | 1306 m, 8.3 ms per reply | 745 m, 6.6 ms | 971 m, 6.1 ms | 164 m, 1.5 ms | 211 m, 1.3 ms |

The database uses about the same CPU as in run 4 and serves about 45 percent more replies (I).

### Where requests wait now

Wait events of the inventory database sessions, mean sessions per 5 s sample, in the held steps (F, `/var/tmp/wamn-bench/otel/r5/waits.out`).

| Burst, held workers | On CPU | Client read | WAL waits | Lock waits | Idle in transaction | Idle |
|---|---|---|---|---|---|---|
| 2, 64 | 3.44 | 0.50 | 1.78 | 0.06 | 8.83 | 10.39 |
| 3, 32 | 3.27 | 0.50 | 0.75 | 0.07 | 7.91 | 12.50 |
| 4, 64 | 3.41 | 0.45 | 0.63 | 0.07 | 9.08 | 11.42 |

- Pool: at 64 workers a read waits 208 ms for a guest-sql connection out of a 252 ms operation (F). A write waits 209 of 329 ms (F). The pool has 16 connections (F, `crates/postgres/src/pool.rs`). The pool is the first wait (I).
- CPU: 3.3 to 3.4 sessions are on CPU on average (F). Planning of reads no longer takes the CPU, so the database is not CPU-bound at this load (I).
- WAL: 0.6 to 1.8 sessions wait for WAL on average (F). This is more than in run 4, with more writes per second (I). WAL is not yet the limit (I).
- Lock: under 0.1 sessions wait for a lock (F). No row lock limits the run (I).
- Idle in transaction: 8 to 9 of the 16 guest-sql sessions hold an open transaction (F). The host runs guest code or waits between round trips (I). A write spends 85 ms in guest code and statements at 64 workers, and the header insert executes for 22 ms per call (F). Why the insert takes 22 ms with few lock and WAL waits is NV.

## What still has no timing

- The time outside the edge span, in the client and the load balancer: 21 to 77 ms (F). Its parts have no timing (NV).
- The read failure window of the 0.1.149 rollout (NV, the poller's sign-in had expired).
- `current.sql` planning under load with the written join order (NV, the bench sends it only at start).
- The count of connections closed on SQLSTATE 26000 or 0A000 (NV, no log line).

## Decisions

1. The lane A merge run reported `check-describe` red: `build base wamn_integration first`. The new worktree had no fingerprint of the base app. A full refresh changed no file, and the check then passed. This is bead `wamn-b7hwt.4`, which does not block the run.
2. The lane A merge run found one new Clippy error, `needless_pass_by_value`, in the test helper of `current.rs`. The fix is commit `394e7b2f5` with a clean review. The second merge run had only the reds that main already has.
3. The version bump went on a new branch `platform-149` from main, and main moved to it by fast-forward, as for 0.1.148.
4. The UI upload ran because the built UI digest differed from the deployed one.
5. Deploy try 1 failed because the saved sign-in had expired. I signed in again and checked the K8s API, the 3 NATS members and the database before try 2.
6. The first checks sent the id without JSON quotes. I corrected my script and ran the checks again. The block's cause search did not apply, because `by_id` stopped planning after 6 calls.
7. The bench waited until the old 0.1.148 host pod was gone, so that every host pod ran 0.1.149.
8. The rollout failures did not block the run. I added them to bead `wamn-in5yf` and filed no new bead.
9. The share of calls without planning stands in for the generic plan share, as in run 4.

## Stops and retries

- No stop. Only one gcloud account, no data deleted, no rollback, the database stayed Ready, and the bench ended at 15:38:57Z, before 07:45Z (F).
- Platform deploy, rollout, UI upload and inventory publish each succeeded at the first try (F).
- Inventory deploy: try 1 at 15:13:35Z failed, try 2 at 15:13:52Z succeeded (F).
- Checks: try 1 at 15:14:22Z had the script defect, try 2 at 15:15:15Z passed (F).
- Bench: one try, from 15:17:54Z to 15:38:57Z (F).

## Commits

- `255b47e95` written join order per component (main).
- `394e7b2f5` inventory 0.4.0 with `by_id.sql` and the written join order (main).
- `e0ca19ba2` build: bump the platform version to 0.1.149 (main).
- This report and the `gcp.md` tables (branch `inv-bench`, not merged).
