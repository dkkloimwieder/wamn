# Inventory bench on GKE: run 8, the edge keeps connections and the host hands over

Date: 2026-12-10 (UTC). Cluster `wamn` in project `wamn-dev`, org `dkk`, environment `prod`, app `inventory`.
This report continues [the runs 6 and 7 report](inventory-bench-report-2026-12-09-run6.md). The tables also stand in [gcp.md, "Inventory bench on GKE"](gcp.md#inventory-bench-on-gke).

Marks: F is a fact from the cited file or output. I is an inference from facts. NV is not verified.
Evidence paths are on the agent machine under `/var/tmp/wamn-bench/` and `/var/tmp/wamn-rt/`. They are not committed, and no trace data is committed.

## Result in brief

- The edge now reuses its connections to the host. At 16 workers, 4.3 percent of traced requests open a connection, against 100 percent in run 7 (F).
- Edge connect time per request fell from 4.8 to 5.2 ms to 0.09 to 0.12 ms at 16 workers (F).
- Edge CPU per reply fell from 1.24 to 1.30 ms to 0.60 ms, and `anetd` CPU per reply from 4.0 ms to 1.9 ms (F).
- Run 8 reached 122.6 replies per second at best, at 16 workers. Run 7 reached 196.9 at 128 workers (F).
- In run 8 the host pod ran on node `fpjm` with the database, and that node ran at 100 percent CPU (F). This placement set the limit of run 8 (I). Bead `wamn-ox23w`.
- The host restart lost reads: 113 of 186 polled reads failed from 02:41:32Z to 02:44:12Z (F). The target was none, so the check missed.
- The operator dropped and placed the workload twice, and this caused the missed target (I). Bead `wamn-5irew`, priority 1.
- The database refused 0 connections during the restart, against 509 in run 7 (F).
- Traced reads by id spend 9.7 and 10.5 ms in the edge on average, against 15.4 ms in the read cost measurement (F).
- Run 8 had 16 unknown results and 1 transport error, all from 03:10:43Z to 03:11:03Z (F). Their cause is NV.

## Code on main

| Change | Commit | Commit time | Bead |
|---|---|---|---|
| The edge keeps and renews upstream connections | `2e42e4f3f` | 00:19:49Z | `wamn-4fnb2.1` |
| Host handover, work in progress after review round 3 | `6b703be6c` | 00:57:10Z | `wamn-4fnb2.2` |
| The host goes unready first and hands over cleanly | `dc2d4a0a4` | 01:19:32Z | `wamn-4fnb2.2` |
| Each shutdown phase has a bound, and the drain delay stays supervised | `22f6b890a` | 01:44:02Z | `wamn-4fnb2.2` |
| Version bump of the five platform charts to 0.1.151 | `e043ac28f` | 01:57:41Z | `wamn-4fnb2.4` |

Commit times are the author times on 2026-12-10 (F, `git show`).
The edge keeps at most 32 idle sockets and renews each socket after 3 s by default (F, commit `2e42e4f3f`).
On SIGTERM the host goes unready and keeps serving for the drain delay. Then it refuses new requests (F, commit `dc2d4a0a4`).
A draining host closes every idle PostgreSQL connection at once. It closes each active one at the end of its work (F, commit `dc2d4a0a4`).

## Platform 0.1.151

| Step | Start | End | Result |
|---|---|---|---|
| `gcloud auth list` | 01:57:51Z | 01:57:51Z | Only `wamn-agent@wamn-dev.iam.gserviceaccount.com` (F) |
| Build from main `e043ac28f` | 01:57:51Z | 02:37:58Z | `build-platform` exit 0 after 2354 s, first try (F) |
| `wamn platform deploy` | 02:38:13Z | 02:39:03Z | Exit 0 after 49 s, first try. Pods settled at 02:39:07Z, NATS 3 of 3 (F) |
| `wamn platform rollout` | 02:39:08Z | 02:40:35Z | Exit 0 after 86 s, first try. NATS 3 of 3 (F) |
| `wamn web upload` of the platform UI | 02:41:00Z | 02:41:05Z | UI digest `sha256:81f7082d…` replaces `sha256:ffec5040…`. The org page answers 200 (F) |
| Host restart, `kubectl rollout restart` | 02:41:30Z | 02:41:43Z | Rollout status exit 0. Host pods settled at 02:45:41Z (F) |
| Checks before the bench | 02:47:14Z | 02:52:57Z | Two tries of the read check, see below (F) |

Sources: `/var/tmp/wamn-rt/gke/p151-build.txt`, `p151-deploy.txt`, `p151-ui.txt`, `r8/restart.txt`, `r8/checks/checks.txt`, `r8/checks2/checks.txt`.

### Reads during the platform rollout

A poller sent one HEAD to health and one read of `inventory.current` about every 1.3 s (F, `p151-rollout-poll.txt`).

| Time | Health | Read |
|---|---|---|
| 02:38:59.653Z and 02:39:00.943Z | 503 | 503 (F) |
| 02:40:30.470Z | 503 | 503 (F) |
| 02:40:31.802Z | no reply | 502 (F) |

4 of 95 polls failed (F). The poll ended at 02:40:31.802Z on a failed read (F). The restart poller started at 02:41:10Z, and its 16 polls before the restart all failed with 502 (F).
So reads failed from 02:40:30Z into the restart, except for the 39 s without a poll (I). That gap has no sample (NV).
The old host pod `…7bb87d974f-clrlx` ran 0.1.150 and got SIGTERM at 02:40:29Z (F, `events.txt`). Its old code refused requests at once on SIGTERM (I, block item 3a).

## The handover checks

| Check | Target | Result |
|---|---|---|
| Host and edge images | 0.1.151 | Host `…558c4f494b-5cbk9` runs `wamn-host:0.1.151`. Edge `wamn-edge-67875ffccc-dxshr` runs `wamn-edge-web:0.1.151` (F) |
| Failed reads during the host restart | none | 113 of 186 polled reads. Failures from 02:41:32.804Z to 02:44:12.820Z. Missed (F) |
| Connections refused by the database during the restart | none | 0 lines with SQLSTATE 53300 or "too many connections" (F) |
| `wamn.edge.connect` on traced reads, first try | absent on a reused connection | 0 of 12 traced reads. Edge forward mean 9.676 ms, p50 8.659 ms (F) |
| The same, second try | absent on a reused connection | 5 of 21 traced reads, mean connect 3.094 ms. Edge forward mean 10.45 ms, p50 8.578 ms (F) |

Each read check sent 200 reads by id, one at a time, and all 200 answered 200 (F). The collector keeps about 10 percent of traces (I, `observability.md`).
The read cost measurement had an edge forward mean of 15.405 ms over 23 traces, with a new connection per request (F, [read cost report](inventory-read-cost-2026-12-09.md)).

### The read failures of the restart

Sources: `r8/restart.txt`, `r8/r8-restart-poll.txt`, `r8/events.txt`, `r8/operator.log`.

| Time | Event |
|---|---|
| 02:40:29Z | SIGTERM to old host `7bb87` on node `k77b`, by the platform rollout (F) |
| 02:41:29Z | The operator logs "failed to stop workload on an unavailable host, dropping it" for host `7bb87` (F) |
| 02:41:30Z | `kubectl rollout restart`. New pod `558c` scheduled to node `fpjm` (F) |
| 02:41:32.804Z to 02:41:34.764Z | 3 failed polls (F) |
| 02:41:36.834Z to 02:41:47.225Z | Reads answer 200. The workload runs on host `6867` (I) |
| 02:41:42Z | SIGTERM to host `6867` on node `79gv` (F) |
| 02:41:48.621Z | Reads fail again with 502 (F) |
| 02:44:06Z | The operator drops the workload again, this time for host `6867` (F) |
| 02:44:12Z | The operator starts the workload. The first good read is at 02:44:12.820Z (F) |

The drop at 02:41:29Z came 60 s after the SIGTERM of host `7bb87` (F). Host `6867` refused new starts while it drained (I, bead `wamn-5irew`).
The new host `558c` was Ready at about 02:41:42Z, but it held no workload until 02:44:12Z (I). Bead `wamn-5irew` holds this, priority 1.
Host `6867` served for about 6 s after its SIGTERM, then refused (F). This matches the drain delay of the new code (I).
Earlier host moves lost reads for at least 9 s, at least 22 s, and 95 to 96 s (F). These are the 0.1.150 rollout, the run 4 rollout and the applies (F, runs 3, 4 and 6 reports).
The brief names 13 s as the low end. No file I read shows 13 s (NV).

The operator log has 22 lines from 02:40:00Z to 02:46:34Z (F). 16 lines say that a pending stop is unconfirmed and its record stays. 2 lines drop the workload.
2 lines fail to update the Host status. 2 lines reject a status patch from a stale read and requeue it (F).
The database log has 34 lines from 02:41:30Z (F). It has 0 refusals and 2 checkpoint lines. 16 pairs of lines report a connection reset by the client and an SSL end of file (F). The pairs come from `wamn_cdc` 8, `wamn_platform_login` 7 and `wamn_app_login` 1.
In run 7, PostgreSQL refused 509 connections for `wamn_app_login` (F, run 7 report). The draining host now gives its idle connections back (I, commit `dc2d4a0a4`).

## Run 8 beside run 7

Configuration: `long.yaml` from `inv-bench` with `clients: 8` (F, `run8/config.diff`). No `wamn env apply` ran after run 7, so the guest pool stayed 32 (I, state notes).

| | Run 7 | Run 8 |
|---|---|---|
| Platform | 0.1.150 | 0.1.151 |
| Statement statistics reset | 21:12:29Z | 02:53:07.982Z |
| Bench | 21:12:42Z to 21:33:47Z | 02:53:21Z to 03:14:23Z |
| Replies | 177 698 | 110 667 |
| Refusals, unknown results, transport errors | 0, 77, 0 | 0, 16, 1 |
| Workers held in bursts 1, 2, 3 and 4 | none, 64, 128 (p95 rule), 64 | 8 named, 16, 16, 16 |
| Host pod node | `k77b`, without the database | `fpjm`, with the database |
| Host log lines from the reset to the end | 80 | 0 |
| Pod restarts | none | none |

Sources: `compare.out`, `run7/run.txt`, `run8/run.txt`, and `host-log-counts.txt` of each run (F).
Burst 1 of run 8 named a hold of 8 workers. Its 60 s ended at the break step, so no step ran at that hold (F). In run 8 every hold is at 16 workers (F).

### Rate and latency per worker count

For each worker count, the step with the highest reply rate. Rates are replies per second, and the other columns are milliseconds (F, `otel/r8/compare.out`).

| Workers | Rate 7 | Rate 8 | p50 7 | p50 8 | p95 7 | p95 8 | p99 7 | p99 8 |
|---|---|---|---|---|---|---|---|---|
| 1 | 10.6 | 10.4 | 92.2 | 94.8 | 115.3 | 108.5 | 167.8 | 137.7 |
| 2 | 23.3 | 21.9 | 84.4 | 90.1 | 105.1 | 111.8 | 120.2 | 123.4 |
| 4 | 50.2 | 45.2 | 79.2 | 86.0 | 96.2 | 115.0 | 107.7 | 130.3 |
| 8 | 100.0 | 85.3 | 77.8 | 85.0 | 101.3 | 135.7 | 119.8 | 204.5 |
| 16 | 149.9 | 122.6 | 97.2 | 125.2 | 170.9 | 200.7 | 221.1 | 277.7 |
| 32 | 165.2 | 104.7 | 177.0 | 297.1 | 344.7 | 458.7 | 457.9 | 540.2 |
| 64 | 195.5 | 93.2 | 324.2 | 646.5 | 486.3 | 1012.5 | 539.7 | 1173.2 |
| 128 | 196.9 | not reached | 638.3 | | 874.1 | | 981.8 | |
| 256 | 182.7 | not reached | 1387.6 | | 1806.7 | | 1941.1 | |
| 501 | 174.5 | not reached | 2560.3 | | 3700.7 | | 3802.9 | |

At 1 and 2 workers, run 8 is within 3 ms of run 7 at the p50 (F). From 4 workers up, run 8 is slower, and its rate falls above 16 workers (F).

### Unknown results in run 8

All 16 unknown results and the 1 transport error fall in burst 4, steps 42 and 43, at 16 workers (F, `run8/run.txt`). These steps ran from 03:10:43Z to 03:11:03Z (F).
Step 43 had a p99 of 7209.7 ms and 14 header-only replies (F). The edge traced almost no requests from 03:10:55Z to 03:11:00Z, and its spans stayed under 270 ms (F, `spans.db`).
So the requests waited before they reached the edge (I). The host logged nothing during the bench (F). The cause is NV.

## CPU per reply

Run 8 held only 16 workers, and run 7 held 64 and 128 (F). So the table compares the holds per reply, not at one worker count.
Run 7 had only 4 samples at 16 workers, too few and too late in each step (F, `otel/r7/cpu.out`).
The table divides the mean pod CPU in the held steps by the reply rate of those steps (I, `cpu.out` of each run). `anetd` comes from `netcpu.out`, with its own sample set.

| Run, held workers | Replies per second | Database | Host | Edge | CDC reader | NATS | `anetd` |
|---|---|---|---|---|---|---|---|
| 7, 64 | 176.7 | 1377 m, 7.79 ms | 891 m, 5.04 ms | 229 m, 1.30 ms | 110 m, 0.62 ms | 702 m, 3.97 ms | 716 m, 4.05 ms |
| 7, 128 | 181.8 | 1320 m, 7.26 ms | 878 m, 4.83 ms | 225 m, 1.24 ms | 110 m, 0.60 ms | 688 m, 3.79 ms | 729 m, 4.01 ms |
| 8, 16 | 107.7 | 882 m, 8.19 ms | 546 m, 5.07 ms | 65 m, 0.60 ms | 77 m, 0.72 ms | 434 m, 4.04 ms | 205 m, 1.90 ms |

The database role counts every `wamn-pg-*` pod, also the platform databases (F, `cpu.sql`). NATS counts the 3 `wamn-nats` pods, and `anetd` the 3 `anetd` pods (F).

Node CPU in the holds, from `kubectl top nodes` (F, `netcpu.out` of each run). Each node has 2 vCPU, and the percent is of allocatable CPU. Milliseconds per reply are I.

| Run, held workers | `79gv` | `fpjm` | `k77b` | All three nodes |
|---|---|---|---|---|
| 7, 64 | 1.332 cores, 68 %, 7.53 ms | 1.836 cores, 95 %, 10.37 ms | 1.786 cores, 92 %, 10.09 ms | 4.954 cores, 27.99 ms |
| 7, 128 | 1.340 cores, 69 %, 7.37 ms | 1.854 cores, 95 %, 10.20 ms | 1.819 cores, 94 %, 10.01 ms | 5.013 cores, 27.57 ms |
| 8, 16 | 0.610 cores, 31 %, 5.64 ms | 1.935 cores, 100 %, 17.90 ms | 0.422 cores, 21 %, 3.90 ms | 2.967 cores, 27.45 ms |

Roles on each node in the holds, in cores (F, `netcpu.out`):

| Run, held workers | `79gv` | `fpjm` | `k77b` |
|---|---|---|---|
| 7, 64 | `anetd` 0.356, NATS 0.276, edge 0.235, CDC 0.111 | database 1.393, NATS 0.179, `anetd` 0.054 | host 0.903, `anetd` 0.306, NATS 0.262 |
| 8, 16 | NATS 0.172, CDC 0.081, `anetd` 0.072, edge 0.068 | database 0.919, host 0.572, NATS 0.153, `anetd` 0.072 | NATS 0.127, `anetd` 0.061 |

- The edge uses half the CPU per reply of run 7 (F). It opens about one connection per 23 replies instead of one per reply (I, see "Connections per second").
- `anetd` uses 1.90 ms per reply, against 4.0 ms (F). Fewer edge connections and a host beside its database both cut that work (I). The share of each is NV.
- The database uses 8.19 ms per reply, against 7.26 to 7.79 ms (F). The host uses 5.07 ms, about the same as run 7 (F).
- NATS uses 4.0 ms per reply in both runs (F).
- The three nodes together use 27.5 ms per reply in both runs (I). The edge and `anetd` savings went to the database and other node work (I).

## Pod placement

Pods of these roles on each node at the first held step (F, `run7/placement.txt`, `run8/placement.txt`, `netcpu.out`):

| Node | Run 7 | Run 8 |
|---|---|---|
| `79gv` | `wamn-nats-1`, `wamn-edge`, CDC reader, `anetd` | the same |
| `fpjm` | `wamn-nats-0`, the app database `wamn-pg-8980…-1`, `wamn-pg-1`, `anetd` | the same and the host |
| `k77b` | `wamn-nats-2`, `wamn-pg-apply`, `wamn-pg-apply-transaction`, `wamn-pg-control`, the host, `anetd` | the same without the host |

At the start of run 7, the draining host `…76d87b49b5-p8m56` was still on `79gv` (F). The scheduler put host `558c` on `fpjm` at the restart (F, `events.txt`). I did not choose or change the placement.
Bead `wamn-ox23w` holds the placement of the host beside the database.

Effect on the result (I):

- On `fpjm` the database and the host share 2 vCPU. With 8.19 and 5.07 ms per reply, and NATS and `anetd` beside them, the node allows about 129 replies per second.
- The bench held 104 to 110 replies per second at 16 workers (F). So the node set the limit of run 8, not the code changes.
- At 16 workers, bind identity takes 8.2 ms against 4.6 ms in run 7 (F). Edge to host and back takes 4.4 to 4.8 ms against 3.0 to 3.6 ms (F). Both wait for CPU on `fpjm`.
- Run 8 does not show the rate effect of the edge and host changes. It shows their CPU effect per reply.

## Stage tables for 1, 16 and 64 workers

Mean milliseconds per request from the traces. Bench p50 is the p50 of `current_read` for reads and of `move` for writes (F, `stage.out` of each run). It comes from the step with the highest rate.
`stage.out` gives the edge connect mean only over requests that have the span. I counted the requests with the span and the mean per request from `spans.db` (F, tables `sg` and `k`).

Run 7:

| Stage | 1, read | 1, write | 16, read | 16, write | 64, read | 64, write |
|---|---|---|---|---|---|---|
| Bench p50 | 86.0 | 93.1 | 84.0 | 104.7 | 228.7 | 344.6 |
| Edge p50 | 12.4 | 21.1 | 27.6 | 53.0 | 187.2 | 320.2 |
| Edge mean | 12.7 | 24.1 | 33.9 | 62.0 | 216.9 | 344.8 |
| Requests with edge connect | 11 of 11 | 26 of 26 | 186 of 186 | 427 of 427 | 3214 of 3214 | 7442 of 7442 |
| Edge connect per request | 1.96 | 2.05 | 5.22 | 4.78 | 17.76 | 17.12 |
| Edge to host and back | 1.09 | 1.10 | 2.99 | 3.63 | 18.42 | 19.26 |
| Host request | 9.1 | 20.2 | 23.5 | 51.0 | 169.5 | 297.0 |
| Operation | 7.6 | 16.0 | 19.5 | 46.9 | 153.1 | 270.9 |
| Guest-sql connection wait | 0.4 | 0.3 | 0.6 | 0.5 | 71.6 | 71.5 |
| Bind identity | 1.8 | 2.1 | 4.6 | 6.0 | 19.6 | 22.3 |
| Component invoke | 2.0 | 7.9 | 6.7 | 28.5 | 31.8 | 136.0 |
| Guest statements, execute and rows | 1.6 | 7.3 | 4.8 | 25.0 | 20.5 | 110.3 |
| Commit | 1.5 | 3.6 | 5.3 | 9.8 | 20.2 | 38.7 |

Run 8:

| Stage | 1, read | 1, write | 16, read | 16, write | 64, read | 64, write |
|---|---|---|---|---|---|---|
| Bench p50 | 87.7 | 97.9 | 99.4 | 132.5 | 548.2 | 679.6 |
| Edge p50 | 9.3 | 17.9 | 45.3 | 88.6 | 484.9 | 690.3 |
| Edge mean | 10.3 | 21.4 | 53.7 | 101.0 | 508.4 | 707.8 |
| Requests with edge connect | 1 of 17 | 1 of 23 | 102 of 2843 | 309 of 6679 | 18 of 107 | 38 of 174 |
| Edge connect, mean of the requests with the span | 1.91 | 5.68 | 2.57 | 2.51 | 1.92 | 5.34 |
| Edge connect per request | 0.11 | 0.25 | 0.09 | 0.12 | 0.32 | 1.17 |
| Edge to host and back | 1.05 | 1.12 | 4.75 | 4.43 | 14.54 | 22.23 |
| Host request | 8.8 | 19.6 | 43.6 | 90.5 | 453.1 | 652.3 |
| Operation | 7.4 | 16.2 | 34.7 | 76.2 | 410.3 | 572.8 |
| Guest-sql connection wait | 0.3 | 0.3 | 1.0 | 0.9 | 195.2 | 190.9 |
| Bind identity | 1.6 | 2.1 | 8.2 | 9.2 | 38.1 | 43.3 |
| Component invoke | 2.3 | 8.6 | 14.5 | 48.6 | 88.1 | 269.6 |
| Guest statements, execute and rows | 1.9 | 8.0 | 9.1 | 37.8 | 44.7 | 191.5 |
| Commit | 1.5 | 3.5 | 7.2 | 14.2 | 43.6 | 58.4 |

Run 7 holds 64 workers and run 8 holds 16 (F). The other cells come from ramp steps with fewer traces (F).
At 1 worker, the edge mean of a read is 10.3 ms against 12.7 ms (F). The saved connect time explains most of the 2.4 ms (I).
At 64 workers, run 8 requests wait 195 ms for a guest-sql connection, against 72 ms in run 7 (F). The pool of 32 serves a slower database (I).

### Round trips, connection wait and sessions

Round trips per request, a guest prepare counted only above 0.1 ms (F, `r3.out` of each run):

| Request | Run 7, 64 workers | Run 8, 16 workers | Run 8, 1 worker |
|---|---|---|---|
| Read | 3.02 | 3.02 | 3.65 |
| Write | 4.04 | 4.04 | 4.78 |

The calls that skip planning are 82 percent in both runs (F, `snap-compact.out`).

Guest-sql connection wait, mean milliseconds per request (F, `r3.out` of each run):

| Workers | Run 7 | Run 8 |
|---|---|---|
| 16 | 0.55 | 0.91 |
| 32 | 33.11 | 6.00 |
| 64 | 71.43 | 189.83 |
| 128 | 255.47 | not reached |

The run 7 value at 32 workers includes the refused connections of its burst 1 (I, run 7 report).

Wait events of the app database sessions, mean sessions per 5 s sample, in the held steps (F, `waits.out` of each run):

| Run, burst, held workers | On CPU | Client read | WAL waits | Lock waits | Idle in transaction | Idle |
|---|---|---|---|---|---|---|
| 7, 2, 64 | 6.94 | 1.72 | 1.72 | 1.61 | 14.61 | 14.33 |
| 7, 3, 128 | 8.60 | 1.27 | 2.03 | 1.35 | 14.25 | 13.55 |
| 7, 4, 64 | 8.97 | 1.21 | 1.62 | 1.32 | 13.61 | 14.22 |
| 8, 2, 16 | 3.05 | 0.45 | 0.32 | 0.05 | 3.50 | 28.64 |
| 8, 3, 16 | 3.16 | 0.56 | 0.22 | 0.02 | 4.80 | 30.18 |
| 8, 4, 16 | 2.75 | 0.41 | 0.42 | 0.07 | 2.75 | 32.60 |

The idle column counts every idle session of the database, also the platform and CDC sessions (I).

## Connections per second

Host side: the pinned `wash-runtime` counts connections offered to the host ingress in the metric `http.ingress.connections` (F, `crates/wash-runtime/src/host/http.rs:3919` at `d3c15be`).
The collector writes no metrics (F, `docs/operations/observability.md:16`). So no values of that counter exist for run 8 (I). Connections accepted per second by the host are NV.
I searched `services/host/src`, `services/web/src`, `crates/observability` and `observability.md` in the worktree, and `services` and `crates` at `e043ac28f`. Neither holds an accepted-connection metric of its own (F).

Edge-side estimate: I counted `wamn.edge.connect` spans in the held windows of run 8 (F, `otel/r8/spans.db`). This counts connections the edge opens, not connections the host accepts.

| Burst | Held seconds | Replies per second | Traced share of replies | Connect spans per traced request | Estimated connections opened per second |
|---|---|---|---|---|---|
| 2 | 110.1 | 103.7 | 0.101 | 0.039 | 4.1 |
| 3 | 230.1 | 106.8 | 0.099 | 0.049 | 5.1 |
| 4 | 530.1 | 109.7 | 0.100 | 0.043 | 4.7 |

The first four columns are F. The estimate divides the connect spans per second by the traced share (I).
In run 7 every traced request had a connect span (F). So the edge opened about one connection per reply, 177 to 182 per second at the holds (I).
With a renewal time of 3 s, 4.7 connections per second keep about 14 connections in use, close to the 16 workers (I).

## What still has no timing

- Connections accepted per second by the host (NV). See "Connections per second".
- The cause of the 16 unknown results and the transport error at 03:10:43Z to 03:11:03Z (NV).
- The rate of run 8 with the host on a node without the database (NV, bead `wamn-ox23w`).
- The share of the `anetd` saving that comes from fewer edge connections, and the share from the placement (NV).
- Reads between 02:40:31Z and 02:41:10Z. No poller ran in that time (NV).

## Decisions

1. The bench ran although the restart target was missed, as block item 8 says.
2. The first read check traced 12 reads, fewer than the 20 of block item 8. I ran the read check a second time and report both.
3. The operator drop during the restart got bead `wamn-5irew`, priority 1. The run went on, as block item 6 says for a defect that does not block the run.
4. I did not move the host pod off `fpjm`. That is a change to a workload that no rule names. Bead `wamn-ox23w` holds it.
5. Run 8 held 16 workers and run 7 held 64 and 128. I compare CPU per reply at the holds, and say so beside each table.
6. The platform UI digest changed, so I uploaded it, as block item 6 says.
7. The unknown results of run 8 did not stop the run, because no rule of block item 7 names them.

## Stops and retries

- No stop. Only one gcloud account, no data deleted, no rollback, the database stayed Ready, and the bench ended at 03:14:23Z, before 07:45Z (F).
- Build, platform deploy, rollout, UI upload, host restart and the bench each succeeded at the first try (F).
- The read check ran twice: 02:47:14Z to 02:50:03Z, and 02:50:09Z to 02:52:57Z (F).
- Run 8: one try, from 02:53:21Z to 03:14:23Z. The run driver ended at 03:14:38Z with no pod restart (F, `run8.out`).

## Commits

- The edge and host changes and the 0.1.151 bump on main, in the table "Code on main".
- This report and the `gcp.md` tables (branch `inv-bench`, not merged).
