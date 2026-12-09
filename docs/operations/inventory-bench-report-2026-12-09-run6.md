# Inventory bench on GKE: runs 6 and 7, fewer database trips and a guest pool of 32

Date: 2026-12-09 (UTC). Cluster `wamn` in project `wamn-dev`, org `dkk`, environment `prod`, app `inventory`.
This report continues [the run 5 report](inventory-bench-report-2026-12-09-run5.md). The tables also stand in [gcp.md, "Inventory bench on GKE"](gcp.md#inventory-bench-on-gke).

Marks: F is a fact from the cited file or output. I is an inference from facts. NV is not verified.
Evidence paths are on the agent machine under `/var/tmp/wamn-bench/` and `/var/tmp/wamn-rt/`. They are not committed, and no trace data is committed.

## Result in brief

- A read now makes 3 round trips to the database, against 5 in run 5. A write makes 4, against 11 (F).
- Run 6 used the guest pool of 16, as run 5 did. Run 7 used a guest pool of 32 after one `wamn env apply` (F).
- Run 6 served fewer replies than run 5 above 16 workers: 158.1 against 176.6 replies per second at its best (F). Its host and edge shared one node, and that node ran at 92 to 100 percent CPU in the holds (F). The node was the limit of run 6 (I).
- Run 7 reached 196.9 replies per second at 128 workers, the highest rate of runs 5 to 7 (F). Its host pod ran on another node than the edge (F).
- In run 7 the database node runs at 95 percent CPU in the holds, and 7 to 9 database sessions are on CPU (F). The database CPU is now the limit (I).
- The apply did not restart the database (F). The role limit of `wamn_app_login` went from 16 to 32, and `max_connections` stayed 100 (F).
- Reads failed with 502 for 95 s during the apply, and for 9 s during the platform rollout (F).
- In run 7, the draining old host pod still held 16 connections (F). PostgreSQL refused 509 new connections for the role in 20 s (F). The bench counted 77 unknown results in that step (F). This is bead `wamn-7nlox.7`.
- The changes moved runs 6 and 7 together with a change of pod placement. The share of each change in the result is NV.

## Code on main

| Change | Commit | Bead |
|---|---|---|
| No transaction check after each guest statement | `f9e91874a` | `wamn-7nlox.1` |
| PostgreSQL renders numbers in `platform.next_number`, and a generated create calls it in its `INSERT` | `fa159a358` | `wamn-7nlox.2` |
| The write-log claim goes in the begin batch | `de1b830af` | `wamn-7nlox.3` |
| A read gets the WAL position in the begin batch | `39ab772c1` | `wamn-7nlox.4` |
| The guest pool size is one environment setting, `guest_pool_size`, default 16 | `2dc0749c0` | `wamn-7nlox.5` |
| The edge device fixture follows the rebuilt guest | `b1fc74173` | `wamn-7nlox.2` |
| Version bump of the five platform charts to 0.1.150 | `61c535766` | `wamn-7nlox.6` |

Inventory 0.5.0 calls `platform.next_number` in all seven statements that take a number (F, lane 2 review).
The role limit of the app role is `HOST_REPLICAS` times `guest_pool_size` (F, `crates/env/src/roles.rs:43`). `max_connections` is the sum of the role limits plus 10, at least 100 (F, lane 5).

## Platform 0.1.150 and inventory 0.5.0

| Step | Start | End | Result |
|---|---|---|---|
| `gcloud auth list` | 20:03Z | 20:03Z | Only `wamn-agent@wamn-dev.iam.gserviceaccount.com` (F) |
| Build from main `61c535766` | 20:03:42Z | 20:35:09Z | `build-platform` exit 0 after 1713 s (F) |
| `wamn platform deploy` | 20:35:28Z | 20:36:30Z | Exit 0 after 60 s, first try (F) |
| `wamn platform rollout` | 20:36:30Z | 20:37:57Z | Exit 0 after 81 s, first try. NATS 3 of 3 (F) |
| `wamn web upload` of the platform UI | 20:38:11Z | 20:38:16Z | UI digest `sha256:ffec5040…` replaces `sha256:1fa25a4f…` (F) |
| Publish inventory 0.5.0 | 20:38:20Z | 20:38:54Z | Release `sha256:9d491890…` (F) |
| Deploy inventory 0.5.0 | 20:39:01Z | 20:39:24Z | Exit 0, first try. Health 204, `inventory.current` 100 rows, client page 200, client pin `sha256:a600d723…` kept (F) |

### Read failures during the rollout and the apply

A poller sent one HEAD to health and one read of `inventory.current` every second (F, `/var/tmp/wamn-rt/gke/p150-rollout-poll.txt` and `/var/tmp/wamn-rt/gke/apply32/apply-poll.txt`).

| Event | First failed read | Last failed read | Failed polls | Codes |
|---|---|---|---|---|
| Platform rollout 0.1.150 | 20:37:53.364Z | 20:38:02.354Z | 8 reads of 104 polls | 502 on health and read (F) |
| `wamn env apply` with `guest_pool_size` 32 | 21:09:20.568Z | 21:10:55.298Z | 74 reads of 100 polls | 502 on health and read (F) |

During the apply, health timed out once at 21:09:02.979Z while the read answered 200 (F).
The new host pod was Running at 21:09:19Z and Ready at 21:09:24Z, and the old pod went to Terminating at 21:09:24Z (F). Reads still failed for 91 s after the new pod was Ready (F). The cause is NV.
These failures match bead `wamn-in5yf`, which saw 96 s at an earlier apply (I). The note is on that bead.

## Checks before run 6

The checks ran from 20:41:20Z to 20:47:00Z (F, `/var/tmp/wamn-bench/item10-150/item10.txt` and `/var/tmp/wamn-bench/item10-150b/item10.txt`).

| Check | Result |
|---|---|
| Host image | The one host pod runs `wamn-host:0.1.150` (F) |
| `inv_trx` numbers made since the deploy | 412, all by a 60 s move burst (F) |
| Repeated `inv_trx` numbers | 0 (F) |
| Counter minus rows, `inv_trx` and `inventory` | 1 and 1, before and after the burst (F) |
| Trips of a read by id, 4 traces | 3: `bind_identity`, one guest statement, `commit` (F) |
| Trips of a first page, 6 traces | 3: the same names (F) |
| Trips of a move, 13 traces | 4: `bind_identity`, two guest statements, `commit` (F) |

The bench configuration merges the default mix, so the "moves only" burst also sent adjusts, status changes and reads (F). I matched moves to traces by the host path `/inventory/move`. The first try sent the read id without JSON quotes, so 20 reads by id answered 400 (F). I corrected my script and ran the reads again in `item10-150b`.

## The apply for run 7

`wamn env apply` with the stored environment document and `guest_pool_size` 32 (F, `/var/tmp/wamn-rt/gke/apply32/apply32.txt`). The diff of the two documents is the one line of `guest_pool_size`, 16 to 32 (F).

| Item | Before | After |
|---|---|---|
| Apply | 21:08:53Z start | Exit 0 at 21:09:24Z after 32 s (F) |
| Role limit `wamn_app_login` | 16 | 32 (F) |
| Role limits `wamn_platform_login`, `wamn_cdc`, `wamn_migration` | 12, 4, 4 | 12, 4, 4 (F) |
| `max_connections` | 100 | 100 (F) |
| `superuser_reserved_connections` | 3 | 3 (F) |
| Database start time (`pg_postmaster_start_time`) | 12:19:48Z | 12:19:48Z, no restart (F) |
| Database pod | uid `ede628b6`, 0 restarts | the same (F) |
| Host pod | `…76d87b49b5-p8m56` on node `79gv` | `…7bb87d974f-clrlx` on node `k77b` (F) |

The database stayed Ready, and reads failed from 21:09:20Z to 21:10:55Z, as in the table above (F).
The scheduler put the new host pod on node `k77b` (F). I did not choose or change the placement.

## Runs 6 and 7

Configuration: `long.yaml` from `inv-bench` with `clients: 8` (F, `config.diff`). Protocol HTTP/2, stream limit 100, as in run 5. Each run had one statement statistics reset and a new sign-in.

| | Run 6 | Run 7 |
|---|---|---|
| Guest pool | 16 | 32 |
| Statement statistics reset | 20:47:16Z | 21:12:29Z |
| Bench | 20:47:29Z to 21:08:31Z | 21:12:42Z to 21:33:47Z |
| Replies | 138 873 | 177 698 |
| Refusals, unknown results, transport errors | 0, 0, 0 | 0, 77, 0 |
| Workers held in bursts 2, 3 and 4 | 16, 32, 16 | 64, 128 (p95 rule), 64 |
| Host pod node | `79gv`, with the edge | `k77b`, without the edge |
| Pod restarts | none | none |

All 77 unknown results of run 7 fall in burst 1, step 6, at 32 workers, from 21:13:33Z (F). See "Connections refused in run 7".

### Runs 5, 6 and 7 side by side

For each worker count, the step with the highest reply rate. Rates are replies per second, and the other columns are milliseconds (F, `report.json` of each run).

| Workers | Rate 5 | Rate 6 | Rate 7 | p50 5 | p50 6 | p50 7 | p95 5 | p95 6 | p95 7 | p99 5 | p99 6 | p99 7 |
|---|---|---|---|---|---|---|---|---|---|---|---|---|
| 1 | 9.3 | 10.3 | 10.6 | 106.2 | 95.2 | 92.2 | 123.3 | 117.6 | 115.3 | 235.1 | 134.8 | 167.8 |
| 2 | 21.0 | 23.1 | 23.3 | 95.6 | 86.7 | 84.4 | 115.4 | 100.2 | 105.1 | 126.0 | 120.1 | 120.2 |
| 4 | 43.3 | 47.2 | 50.2 | 91.9 | 82.7 | 79.2 | 114.9 | 102.9 | 96.2 | 125.2 | 151.7 | 107.7 |
| 8 | 86.6 | 95.1 | 100.0 | 89.6 | 82.1 | 77.8 | 118.0 | 108.4 | 101.3 | 164.9 | 126.9 | 119.8 |
| 16 | 139.1 | 145.2 | 149.9 | 108.1 | 103.8 | 97.2 | 170.7 | 161.0 | 170.9 | 228.7 | 191.6 | 221.1 |
| 32 | 172.7 | 158.1 | 165.2 | 182.2 | 202.6 | 177.0 | 276.8 | 768.7 | 344.7 | 323.1 | 925.9 | 457.9 |
| 64 | 176.6 | 157.9 | 195.5 | 348.5 | 391.7 | 324.2 | 498.9 | 563.8 | 486.3 | 575.3 | 646.0 | 539.7 |
| 128 | 165.1 | 154.6 | 196.9 | 762.4 | 786.0 | 638.3 | 942.0 | 1078.8 | 874.1 | 1047.7 | 1256.6 | 981.8 |
| 256 | 161.5 | not reached | 182.7 | 1586.6 | | 1387.6 | 1812.8 | | 1806.7 | 1884.6 | | 1941.1 |
| 501 | not reached | not reached | 174.5 | | | 2560.3 | | | 3700.7 | | | 3802.9 |

Up to 16 workers, runs 6 and 7 are 4 to 14 percent faster than run 5 at the p50 (F). Run 6 reached 128 workers only once, and run 7 reached 501 once (F).
The run 6 p95 of 768.7 ms at 32 workers is from the step with the highest rate. The other steps of its 32-worker hold had a p95 of 295 to 421 ms (F, `report.json`).

### Round trips per read and per write

Counted from the traces. A `prepare_statement` span over 0.1 ms counts as a trip, as in run 5 (F, `/var/tmp/wamn-bench/otel/r6/r3.out` and `/var/tmp/wamn-bench/otel/r7/r3.out`).

| Request | Run 5 | Run 6 | Run 7 | Named trips in runs 6 and 7 |
|---|---|---|---|---|
| Read (`inventory.current`) | 5.0 | 3.0 | 3.0 | begin batch with identity and WAL position, guest statement, commit batch |
| Write | 11.0 to 11.1 | 4.0 to 4.1 | 4.0 | begin batch with identity and write-log claim, 2 guest statements, commit batch |

- The identity check after each guest statement is gone (F, lane 1). The write-log claim and the WAL position now travel in the begin batch (F, lanes 3 and 4).
- A write has 2 guest statements, against 4 in run 5 (F). The number now comes from `platform.next_number` inside the `INSERT` (I, lane 2).
- At 1 worker a read makes 3.5 to 3.9 trips and a write 4.7 to 4.8 (F). A new connection pings, and the first statements prepare (I).
- About 2 percent of `prepare_statement` spans took more than 0.1 ms at 16 to 64 workers (F).

### Stage tables for 1, 16 and 64 workers

Mean milliseconds per request from the traces. Bench p50 is the p50 of `current_read` for reads and of `move` for writes (F, `stage.out` of each run). It comes from the step with the highest rate.
The stages `Write-log claim`, `Identity checks after statements` and `WAL position` of run 5 have no span of their own any more. Their work is inside `Bind identity` and `Commit` (F).

Run 5 (from the run 5 report):

| Stage | 1, read | 1, write | 16, read | 16, write | 64, read | 64, write |
|---|---|---|---|---|---|---|
| Bench p50 | 93.9 | 108.0 | 90.6 | 115.1 | 301.4 | 362.9 |
| Edge p50 | 16.5 | 34.4 | 28.6 | 67.8 | 263.6 | 342.1 |
| Edge connect | 2.7 | 2.1 | 5.2 | 5.0 | 19.8 | 15.8 |
| Host request | 13.2 | 33.4 | 24.6 | 76.9 | 259.8 | 342.0 |
| Operation | 11.8 | 28.2 | 21.0 | 72.2 | 252.2 | 329.3 |
| Guest-sql connection wait | 0.4 | 0.3 | 0.5 | 1.8 | 208.4 | 209.3 |
| Bind identity | 1.9 | 2.1 | 4.2 | 6.4 | 8.4 | 8.9 |
| Write-log claim | 0.0 | 2.1 | 0.0 | 4.3 | 0.0 | 7.2 |
| Guest statements, execute and rows | 2.3 | 11.7 | 4.9 | 33.6 | 8.7 | 55.5 |
| Identity checks after statements | 1.0 | 3.6 | 2.3 | 10.0 | 4.6 | 19.7 |
| WAL position | 0.8 | 0.0 | 2.2 | 0.0 | 5.6 | 0.0 |
| Commit | 1.9 | 4.4 | 3.8 | 9.8 | 7.4 | 16.7 |

Run 6, guest pool 16:

| Stage | 1, read | 1, write | 16, read | 16, write | 64, read | 64, write |
|---|---|---|---|---|---|---|
| Bench p50 | 88.9 | 96.6 | 96.0 | 107.6 | 368.5 | 401.5 |
| Edge p50 | 11.0 | 20.7 | 36.0 | 54.9 | 270.0 | 309.8 |
| Edge connect | 1.8 | 2.0 | 20.8 | 18.5 | 91.8 | 87.7 |
| Edge to host and back | 0.8 | 1.2 | 5.1 | 6.2 | 74.2 | 77.3 |
| Host request | 8.2 | 20.2 | 19.7 | 40.4 | 113.2 | 150.9 |
| Operation | 7.0 | 15.3 | 16.2 | 36.6 | 99.3 | 131.7 |
| Guest-sql connection wait | 0.3 | 0.3 | 0.6 | 0.6 | 50.6 | 50.4 |
| Bind identity | 1.7 | 2.4 | 4.0 | 4.7 | 10.2 | 11.2 |
| Component invoke | 1.6 | 7.2 | 5.3 | 21.3 | 20.3 | 51.6 |
| Guest statements, execute and rows | 1.2 | 6.6 | 3.8 | 18.3 | 12.2 | 36.2 |
| Commit | 1.4 | 3.4 | 3.7 | 7.5 | 9.6 | 15.0 |

Run 7, guest pool 32:

| Stage | 1, read | 1, write | 16, read | 16, write | 64, read | 64, write |
|---|---|---|---|---|---|---|
| Bench p50 | 86.0 | 93.1 | 84.0 | 104.7 | 228.7 | 344.6 |
| Edge p50 | 12.4 | 21.1 | 27.6 | 53.0 | 187.2 | 320.2 |
| Edge connect | 2.0 | 2.1 | 5.2 | 4.8 | 17.8 | 17.1 |
| Edge to host and back | 1.1 | 1.1 | 3.0 | 3.6 | 18.4 | 19.3 |
| Host request | 9.1 | 20.2 | 23.5 | 51.0 | 169.5 | 297.0 |
| Operation | 7.6 | 16.0 | 19.5 | 46.9 | 153.1 | 270.9 |
| Guest-sql connection wait | 0.4 | 0.3 | 0.6 | 0.5 | 71.6 | 71.5 |
| Bind identity | 1.8 | 2.1 | 4.6 | 6.0 | 19.6 | 22.3 |
| Component invoke | 2.0 | 7.9 | 6.7 | 28.5 | 31.8 | 136.0 |
| Guest statements, execute and rows | 1.6 | 7.3 | 4.8 | 25.0 | 20.5 | 110.3 |
| Commit | 1.5 | 3.6 | 5.3 | 9.8 | 20.2 | 38.7 |

Traced requests per cell: run 6 has 9 and 24 at 1 worker, 2590 and 6105 at 16, 133 and 317 at 64 (F). Run 7 has 11 and 26, 186 and 427, 3214 and 7442 (F). Run 6 held no burst at 64 workers, and run 7 held none at 16 (F).

- At 16 workers, a write operation takes 36.6 ms in run 6 and 46.9 ms in run 7 (F). In run 5 it took 72.2 ms (F).
- In run 6 the edge connect takes 20.8 ms at 16 workers and 91.8 ms at 64 (F). In runs 5 and 7 it takes 5 ms at 16 workers and 16 to 20 ms at 64 (F). Run 6 had the host and the edge on the busy node `79gv` (F). The slow connect comes from that node (I).
- In run 7 at 64 workers, a write spends 110.3 ms in guest statements, against 55.5 ms in run 5 (F). The database has more work in flight with 32 connections (I).

### Connection wait, sessions idle in transaction and sessions on CPU

Guest-sql connection wait from the traces, mean milliseconds per request (F, `r3.out` of each run).

| Workers | Run 5 | Run 6 | Run 7 |
|---|---|---|---|
| 16 | 1.4 | 0.6 | 0.6 |
| 32 | 21.7 | 7.2 | 33.1 |
| 64 | 208.1 | 49.5 | 71.4 |
| 128 | 438.0 | 73.9 | 255.5 |

The run 7 value at 32 workers includes the refused connections of burst 1 (I).

Wait events of the inventory database sessions, mean sessions per 5 s sample, in the held steps (F, `waits.out` of each run).

| Run, burst, held workers | Pool | On CPU | Client read | WAL waits | Lock waits | Idle in transaction | Idle |
|---|---|---|---|---|---|---|---|
| 5, 2, 64 | 16 | 3.44 | 0.50 | 1.78 | 0.06 | 8.83 | 10.39 |
| 5, 3, 32 | 16 | 3.27 | 0.50 | 0.75 | 0.07 | 7.91 | 12.50 |
| 5, 4, 64 | 16 | 3.41 | 0.45 | 0.63 | 0.07 | 9.08 | 11.42 |
| 6, 2, 16 | 16 | 1.09 | 0.00 | 0.14 | 0.00 | 1.05 | 17.77 |
| 6, 3, 32 | 16 | 2.16 | 0.18 | 0.43 | 0.05 | 4.55 | 17.73 |
| 6, 4, 16 | 16 | 2.32 | 0.18 | 0.29 | 0.08 | 1.67 | 20.46 |
| 7, 2, 64 | 32 | 6.94 | 1.72 | 1.72 | 1.61 | 14.61 | 14.33 |
| 7, 3, 128 | 32 | 8.60 | 1.27 | 2.03 | 1.35 | 14.25 | 13.55 |
| 7, 4, 64 | 32 | 8.97 | 1.21 | 1.62 | 1.32 | 13.61 | 14.22 |

The idle column counts every idle session of the database, also the platform and CDC sessions (I).
In run 6 at 32 held workers, 4.6 of 16 guest sessions hold an open transaction, against 7.9 in run 5 (F). Fewer trips leave a transaction open for less time (I).

### CPU per reply and the database node

The table divides the mean pod CPU in the held steps by the reply rate of those steps (I, `cpu.out` of each run). `kubectl top` gives a sample every 10 s. Samples at 1 to 8 workers are too few and lag the step.

| Run, held workers | Database | Host | Edge |
|---|---|---|---|
| 5, 32 | 1231 m, 7.8 ms per reply | 918 m, 5.8 ms | 203 m, 1.3 ms |
| 5, 64 | 1306 m, 8.3 ms per reply | 971 m, 6.1 ms | 211 m, 1.3 ms |
| 6, 16 | 874 m, 6.8 ms per reply | 629 m, 4.9 ms | 170 m, 1.3 ms |
| 6, 32 | 984 m, 6.6 ms per reply | 688 m, 4.6 ms | 175 m, 1.2 ms |
| 7, 64 | 1377 m, 7.8 ms per reply | 891 m, 5.0 ms | 229 m, 1.3 ms |
| 7, 128 | 1320 m, 7.3 ms per reply | 878 m, 4.8 ms | 225 m, 1.2 ms |

Node CPU in the holds, from `kubectl top nodes` (F, `netcpu.out` of each run). Each node has 2 vCPU. The percent is of the node's allocatable CPU.

| Run, held workers | `79gv` | `fpjm` (database) | `k77b` |
|---|---|---|---|
| 6, 16 | 1.78 cores, 92 % | 1.31 cores, 67 % | 0.54 cores, 27 % |
| 6, 32 | 1.95 cores, 100 % | 1.45 cores, 75 % | 0.57 cores, 29 % |
| 7, 64 | 1.33 cores, 68 % | 1.84 cores, 95 % | 1.79 cores, 92 % |
| 7, 128 | 1.34 cores, 69 % | 1.85 cores, 95 % | 1.82 cores, 94 % |

Run 5 has no node samples (NV). Database CPU per reply is 6.6 to 7.8 ms, against 7.8 to 8.3 ms in run 5 (I). Fewer trips cut the database CPU per reply by less than they cut the trips (I).

### Network agent and NATS

The table gives the CPU of the 3 `anetd` pods in `kube-system` and the 3 `wamn-nats` pods (F, `netcpu.out` of each run). They have a sample every 10 s, as the database and host pods.

| Run, held workers | `anetd`, cores | `anetd`, ms per reply | NATS, cores | NATS, ms per reply | Replies per second |
|---|---|---|---|---|---|
| 6, 16 | 0.423 | 3.28 | 0.569 | 4.41 | 129.0 |
| 6, 32 | 0.443 | 2.95 | 0.627 | 4.16 | 150.5 |
| 7, 64 | 0.716 | 4.05 | 0.717 | 4.05 | 177.0 |
| 7, 128 | 0.729 | 4.01 | 0.725 | 3.99 | 181.8 |

CPU of each node in the holds, by role on that node, in cores:

| Run, held workers | Node | Node total | Roles on the node |
|---|---|---|---|
| 6, 32 | `79gv` | 1.947 | host 0.750, `anetd` 0.336, NATS 0.223, edge 0.190, CDC 0.095 |
| 6, 32 | `fpjm` | 1.451 | database 1.059, NATS 0.152, `anetd` 0.047 |
| 6, 32 | `k77b` | 0.568 | NATS 0.253, `anetd` 0.060 |
| 7, 64 | `79gv` | 1.332 | `anetd` 0.356, NATS 0.276, edge 0.235, CDC 0.111 |
| 7, 64 | `fpjm` | 1.836 | database 1.393, NATS 0.179, `anetd` 0.054 |
| 7, 64 | `k77b` | 1.786 | host 0.903, `anetd` 0.306, NATS 0.262 |

Pods of these roles on each node at the first held step (F, `placement.txt`):

| Node | Run 6 | Run 7 |
|---|---|---|
| `79gv` | `wamn-nats-1`, `wamn-edge`, host, CDC, `anetd` | `wamn-nats-1`, `wamn-edge`, CDC, `anetd` |
| `fpjm` | `wamn-nats-0`, the inventory database, `wamn-pg-1`, `anetd` | the same |
| `k77b` | `wamn-nats-2`, the platform databases `wamn-pg-apply`, `wamn-pg-apply-transaction`, `wamn-pg-control`, `anetd` | the same and the host |

The `anetd` pod on a node with the host or the edge uses 0.31 to 0.37 cores (F). The `anetd` pod on the database node uses about 0.05 cores (F). NATS uses 4.0 to 4.4 ms of CPU per reply, almost as much as the host (F). Which NATS messages a request sends is NV here. The measurement block answers it.

### Connections refused in run 7

From 21:13:30Z to 21:13:49Z, PostgreSQL logged 509 `too many connections for role` (SQLSTATE 53300) for `wamn_app_login` and 22 for `wamn_platform_login` (F, database log).
The host logged 65 `pool checkout failed` lines for the guest-sql pool and 3 for the platform pool in the same seconds (F, host log). The only other host lines of run 7 are 3 `project subject read unavailable` lines from the platform pool (F).
The old host pod, with its pool of 16, was Terminating from 21:09:24Z to about 21:14:16Z (F). `drain_bound_seconds` is 300 (F). At 21:14:18Z the database logged 16 `wamn_app_login` connections that closed (F).
So the new pool of 32 and the draining pool of 16 met a role limit of 32 (I). The role limit does not count the old pod during a rollout (I). This is bead `wamn-7nlox.7`.
After the run, `pg_stat_activity` holds 32 idle `wamn_app_login` sessions and 8 idle `wamn_platform_login` sessions (F).

### Where requests wait in run 7

At 64 held workers:

- Database CPU: the database node runs at 95 percent, and 6.9 to 9.0 database sessions are on CPU on average (F). The database pod uses 1.38 cores (F). The database is the limit (I).
- Pool: a read waits 71.6 ms for a guest-sql connection out of a 153.1 ms operation (F). A write waits 71.5 of 270.9 ms (F). All 32 connections are in use at this load (I).
- Guest statements: a write spends 110.3 ms in its 2 statements, and its commit takes 38.7 ms (F). These times grow with the sessions on CPU (I).
- Idle in transaction: 13.6 to 14.6 of the 32 guest sessions hold an open transaction (F). The host runs guest code or waits between the 3 or 4 trips (I).
- Locks and WAL: 1.2 to 1.6 sessions wait for a lock and 1.6 to 2.0 for WAL (F). Both are higher than in run 5 (F). Neither is the first wait (I).
- Host node: the host node `k77b` runs at 92 to 94 percent (F). The host pod uses 0.9 cores, and `anetd` and NATS use 0.57 cores on the same node (F).
- Edge: connect and the hop to the host take 17.8 and 18.4 ms of a read (F). The edge node is at 68 percent (F).

## What still has no timing

- The time outside the edge span, in the client and the load balancer: 24 to 98 ms (F). Its parts have no timing (NV).
- The cause of the 91 s of 502 after the new host pod was Ready (NV, bead `wamn-in5yf`).
- The share of run 6 and run 7 results that comes from the pool size and the share that comes from the placement (NV).
- The NATS messages of one request (NV, the measurement block answers it).

## Decisions

1. Run 6 kept the default guest pool of 16, so that it differs from run 5 only by the round trips (F, block item 8).
2. The apply changed only `guest_pool_size`. For a diff of more than 2 lines, the script stopped (F, `apply32.txt`).
3. The apply moved the host pod to node `k77b` by the scheduler. I did not pin the pod back, because that is a change to a workload that no rule names. I report the placement beside each result.
4. The 502 window of the apply did not block the run. I added it to bead `wamn-in5yf` and filed no new bead.
5. The connections refused in run 7 did not block the run, because they stopped when the old pod left. I filed bead `wamn-7nlox.7` and went on.
6. Run 7 started at 21:12:42Z, while the old pod was still draining (F). I did not wait for it. A start after 21:14:18Z keeps the refusals out of the run (I).
7. The item 10 reads by id first went without JSON quotes. I fixed my script and ran them again.
8. Run 5 has no node and `anetd` samples. The network table has runs 6 and 7 only.
9. `dkk/prod` stays at `guest_pool_size` 32, as the block says.

## Stops and retries

- No stop. Only one gcloud account, no data deleted, no rollback, the database stayed Ready, and run 7 ended at 21:33:47Z, before 07:45Z (F).
- Build, platform deploy, rollout, UI upload, inventory publish and deploy each succeeded at the first try (F).
- Item 10 checks: try 1 from 20:41:20Z to 20:44:19Z had the script defect for reads by id. Try 2 from 20:44:45Z to 20:47:00Z passed (F).
- Apply: one try, from 21:08:53Z to 21:11:14Z. The precondition check passed at try 1 (F).
- Run 6: one try, from 20:47:29Z to 21:08:31Z. Run 7: one try, from 21:12:42Z to 21:33:47Z (F).

## Commits

- The lane commits and the 0.1.150 bump on main, in the table "Code on main".
- This report and the `gcp.md` tables (branch `inv-bench`, not merged).
