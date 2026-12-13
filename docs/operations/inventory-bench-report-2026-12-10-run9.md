# Inventory bench on GKE: run 9 on three node pools, runs 10 and 11 not run

Date: 2026-12-10 (UTC). Cluster `wamn` in project `wamn-dev`, zone `us-central1-a`, org `dkk`, environment `prod`, app `inventory`. Bead `wamn-23u18.5`.
This report continues [the run 8 report](inventory-bench-report-2026-12-09-run8.md). Run 7 is in [the runs 6 and 7 report](inventory-bench-report-2026-12-09-run6.md).

Marks: F is a fact from the cited file or output. I is an inference from facts. NV is not verified.
Evidence paths are on the agent machine under `/var/tmp/wamn-bench/` and `/var/tmp/wamn-rt/`. They are not committed, and no trace data is committed.
Burst and step numbers count from 0, as in `report.json`. `run.txt` counts from 1. The start time names each step.

## First lines

- Run 9: 1,688.0 replies per second at 128 workers (burst 2, step 7, 16:10:55Z) (F). The limit is the single edge pod (I, see "What limited run 9"). From the first 256-worker step, its `/healthz` answers slower than the 1 s readiness probe timeout (F, 69 probe failures from 16:07:16Z to 16:22:19Z). The pod then leaves the load balancer backends. The load balancer answers 503 `failed_to_pick_backend` until the pod is ready again (F, load balancer log). This makes the swings (I, from the timing match). The edge and host p50 stay at 6 to 8 ms, and no node pool goes above 42 percent CPU (F). Why `/healthz` is slow under load is NV. Bead `wamn-vqkgd`.
- Run 10: not run. At the best rate the guest connection wait is 0.25 ms per read and 0.22 ms per write (F, `/var/tmp/wamn-bench/otel/r9/stage.out`, all 128-worker steps). This is under the 5 ms trigger of block V item 6 (F).
- Run 11: skipped. The product cannot run two host pods. `HOST_REPLICAS` is the constant 1 in `crates/env/src/platform_env.rs:14`. The app `WorkloadDeployment` has `replicas: 1` in `deploy/charts/app/templates/workloads.yaml:17`. Both lines are the same at `origin/main` (`f1ab93631`) and at the deployed build `877f14123` (F). Bead `wamn-xo1dv`.
- Run 7, for comparison: 196.9 replies per second at 128 workers. Its limit was the database node at 95 percent CPU (I, from the run 7 report).

## Platform 0.1.152 and placement

| Item | Result |
|---|---|
| Build | Platform 0.1.152 from main `877f14123` (F, orchestrator record) |
| Deploy | Start 15:37:22Z. `wamn platform deploy` exit 0 at 15:39:37Z (F, `/var/tmp/wamn-rt/gke/p152-deploy.txt`) |
| Rollout, try 1 | Exit 1 at 15:40:39Z. The database said it was shutting down during the database move (F, `p152-deploy.txt`). Bead `wamn-gmddn` |
| Rollout, try 2 | Start 15:44:29Z. Exit 0 at 15:46:03Z after 94 s (F, orchestrator command output) |
| Reads before the bench | 200 reads by id in a row, all 200, from 15:55:27Z (F, `/var/tmp/wamn-rt/gke/p152-reads/reads.txt`) |

Node pools (F, `p152-reads/pods-by-pool.txt`):

| Pool | Nodes | Machine type | Taint |
|---|---|---|---|
| database | 1, `lpf3` | t2d-standard-8 | `wamn.dev/role=database` |
| host | 2, `l8j2` and `f86c` | t2d-standard-4 | `wamn.dev/role=host` |
| platform | 3, `6dng`, `7r3s`, `zvgw` | n2-standard-4 | none |
| default-pool | 0 | | |

The T2D quota of 24 CPUs refused t2d machines for the platform pool, so it uses n2-standard-4 (F, orchestrator record).

Pods of each role, the same at 16:04:18Z and 16:25:57Z (F, `/var/tmp/wamn-bench/run9/placement.txt`):

| Node | Pods |
|---|---|
| `lpf3` (database) | the inventory database, `anetd` |
| `l8j2` (host) | the host pod, `anetd` |
| `f86c` (host) | `anetd` only |
| `6dng` (platform) | `wamn-edge`, `wamn-nats-2`, `wamn-pg-1`, `wamn-pg-apply`, `wamn-pg-control`, one identity pod, `anetd` |
| `7r3s` (platform) | CDC reader, `wamn-nats-0`, one identity pod, `anetd` |
| `zvgw` (platform) | `wamn-nats-1`, `wamn-pg-apply-transaction`, OpenTelemetry collector, `anetd` |

## Run 9

| Item | Value |
|---|---|
| Configuration | `long.yaml` with `clients: 8`, protocol HTTP/2, stream limit 100 (F, `config.diff`, `run.txt`) |
| Guest pool | 32. The role limit of `wamn_app_login` is 32 (F, orchestrator record) |
| Statement statistics reset | 15:58:17Z (F, `statements-reset.txt`) |
| Bench | 16:04:20Z to 16:25:47Z, exit 0 (F, `run.txt`) |
| Bench machine | This workstation, 8 cores (F) |
| Workers held | 128 in bursts 1, 2 and 3. Step 9 (501 workers) broke the error share and the throughput gain rules (F, `report.json`) |
| Pod restarts during the bench | none (F, `before.txt`, `after.txt`) |

Affected steps:

- Burst 0 ran while a parallel branch build loaded the workstation. The machine was 7.52 to 7.86 of 8 cores busy, and every step has `bench_near_limit` (F). Its figures are affected and are out of the best rate (F, `run.txt`).
- Burst 1, steps 0 to 2 (1 to 4 workers), also have `bench_near_limit`, with the machine at 6.49 to 7.67 cores busy (F). I treat them as affected (I).
- The 501-worker steps of bursts 1 and 3 have `bench_near_limit` (F). The 501-worker step of burst 2 does not (F).

### Rate and latency beside run 7

For each worker count, the step with the highest reply rate. Run 9 leaves out burst 0 and the steps with `bench_near_limit`. Rates are replies per second, and the other columns are milliseconds (F, `report.json` of each run).

| Workers | Rate 7 | Rate 9 | p50 7 | p50 9 | p95 7 | p95 9 | p99 7 | p99 9 |
|---|---|---|---|---|---|---|---|---|
| 1 | 10.6 | 10.4 | 92.2 | 97.7 | 115.3 | 107.3 | 167.8 | 113.0 |
| 2 | 23.3 | 21.6 | 84.4 | 89.8 | 105.1 | 112.4 | 120.2 | 130.5 |
| 4 | 50.2 | 45.8 | 79.2 | 85.2 | 96.2 | 100.0 | 107.7 | 127.8 |
| 8 | 100.0 | 90.7 | 77.8 | 85.2 | 101.3 | 101.4 | 119.8 | 160.4 |
| 16 | 149.9 | 222.0 | 97.2 | 67.5 | 170.9 | 97.0 | 221.1 | 115.9 |
| 32 | 165.2 | 435.3 | 177.0 | 69.4 | 344.7 | 100.2 | 457.9 | 121.5 |
| 64 | 195.5 | 894.9 | 324.2 | 66.5 | 486.3 | 100.7 | 539.7 | 107.4 |
| 128 | 196.9 | 1688.0 | 638.3 | 68.3 | 874.1 | 106.7 | 981.8 | 124.1 |
| 256 | 182.7 | 1540.7 | 1387.6 | 69.6 | 1806.7 | 108.9 | 1941.1 | 129.2 |
| 501 | 174.5 | 1366.0 | 2560.3 | 62.9 | 3700.7 | 154.6 | 3802.9 | 3721.2 |

- In run 9 the rate doubles with the workers up to 128 (F). From 16 workers up, the p50 stays at 66 to 70 ms (F).
- The run 9 rows at 256 and 501 workers include 41 and 12,850 unknown results (F). The percentiles count the fast 5xx replies, because the bench times them through the response headers (F, `report.json` note).
- At 1 to 8 workers, run 9 is 6 to 10 percent slower at the p50 than run 7 (F). At 1 worker, about 83 ms of a request passes between the bench and the edge (F). This is the bench p50 minus the edge p50 in `stage.out`. At 16 to 64 workers this part is about 61 ms (F).
- Run 9 differs from run 7 in node sizes and placement, in the bench connections (bead `wamn-u2511`) and in the platform version. The share of each change in the gain is NV.

### Refusals, unknown results and transport errors

| Item | Run 9 | Where (F, `report.json`) |
|---|---|---|
| Requests sent | 1,355,215 | |
| Completed | 535,006 | |
| Refusals | 2, both `stale_revision` | the 256-worker steps of bursts 2 and 3 |
| Unknown results | 819,877 | 729,448 in the 128-worker holds. 87,336 in the 501-worker steps. 3,093 in the 256-worker steps. 0 in the ramp steps at 1 to 128 workers |
| Header-only status replies | 819,877, equal to the unknown results in every step | |
| Transport errors | 330 | 319 in the first two hold steps after a 501-worker step |
| HTTP 401 | 0 | |

The bench counts a reply as unknown with header-only latency only for a status from 500 to 599 (F, `xtask/src/inventory_bench/stock.rs:475`). So all 819,877 unknown results are 5xx replies (I). `report.json` does not store the status code (F). The load balancer log shows 503 `failed_to_pick_backend` for them (F, see "The limit").
Run 7 had 0 refusals, 77 unknown results and 0 transport errors (F, run 7 report).

### Bench machine and requests in flight

Bursts 1 to 3 (F, `report.json`):

| Workers | Connections | Highest in flight per connection | Bench process cores | Busiest thread cores | Machine busy, of 8 cores | Steps near limit |
|---|---|---|---|---|---|---|
| 1 | 1 | 1 | 0.02 to 0.03 | 0.01 | 0.93 to 7.67 | 1 of 3 |
| 2 | 2 | 1 | 0.03 to 0.06 | 0.02 | 0.40 to 7.28 | 1 of 3 |
| 4 | 4 | 1 | 0.06 to 0.12 | 0.05 | 0.55 to 6.49 | 1 of 3 |
| 8 | 8 | 1 | 0.11 to 0.20 | 0.08 | 0.54 to 4.86 | 0 of 3 |
| 16 | 8 | 2 | 0.24 to 0.40 | 0.15 | 1.42 to 5.77 | 0 of 3 |
| 32 | 8 | 4 | 0.37 to 0.70 | 0.27 | 1.15 to 5.54 | 0 of 3 |
| 64 | 8 | 8 | 0.71 to 1.01 | 0.39 | 1.78 to 4.69 | 0 of 3 |
| 128 | 8 | 16, and up to 62 in the first step after a 501-worker step | 0.00 to 1.95 | 0.70 | 0.99 to 5.85 | 0 of 81 |
| 256 | 8 | 32 | 1.48 to 1.74 | 0.63 | 2.85 to 3.97 | 0 of 3 |
| 501 | 8 | 63 | 1.86 to 2.87 | 0.97 | 2.44 to 5.20 | 2 of 3 |

- Burst 0 used 1 to 8 connections with 1 to 4 in flight per connection, at 7.52 to 7.86 busy cores (F).
- No step went above the stream limit of 100 per connection (F). At the best step the bench process used 1.59 cores, and the machine was 2.59 of 8 cores busy (F). The bench machine did not limit the best rate (I).

### CPU per reply

`kubectl top` takes a sample every 10 s, but its values change only about every 35 s (F, `top-pods.txt`, repeated values). So a 10 s step has no CPU value of its own (I). The table uses long windows: the 128-worker hold of burst 3, 16:16:57Z to 16:25:17Z, and the whole bench (F, `top-pods.txt` and `report.json`). The per-reply column divides the mean CPU by the mean reply rate (I).

| Role | Hold of burst 3, 471.9 replies per second | Whole bench, 415.6 replies per second | Run 7, 128 held workers |
|---|---|---|---|
| Database (inventory database pod) | 1407 m, 2.98 ms per reply | 1164 m, 2.80 ms | 7.3 ms |
| Host | 870 m, 1.84 ms | 706 m, 1.70 ms | 4.8 ms |
| NATS, 3 pods | 832 m, 1.76 ms | 697 m, 1.68 ms | 3.99 ms |
| `anetd`, 6 pods | 224 m, 0.47 ms | 213 m, 0.51 ms | 4.01 ms |
| Edge | 147 m, 0.31 ms | 128 m, 0.31 ms | 1.2 ms |
| CDC reader | 144 m, 0.31 ms | 119 m, 0.29 ms | NV |

- Run 7 values are from the run 7 report (F). That report has no CDC value at 128 workers.
- The 6 `anetd` pods use 183 m at 16 workers and 224 m in the hold (F). Most of their CPU does not grow with the load (I).
- The platform databases use 13 to 17 m, and the identity pods 2 m, in every window (F).

### Node pool CPU at the best rate

The reading at 16:11:10Z is the first one after the best step started (F, `top-nodes.txt`). Its window covers the best step and parts of the steps around it (I). Pool percent is of the summed allocatable CPU, which I estimate from the cores and percent that `kubectl top nodes` gives (I).

| Pool | At 16:11:10Z | Highest reading of the bench |
|---|---|---|
| database | 1.88 cores, 23 % of about 8.1 | 3.36 cores, 42 %, at 16:11:45Z |
| host | 1.10 cores, about 14 % of 8.0. Node `l8j2` 1.05 cores, 26 %. Node `f86c` 0.05 cores, 1 % | `l8j2` 2.63 cores, 67 %, at 16:11:45Z |
| platform | 2.12 cores, 17 % of about 12.1. `6dng` 23 %, `7r3s` 19 %, `zvgw` 11 % | 3.33 cores, 27 %, at 16:07:39Z |

The readings at 16:11:45Z cover the 501-worker step (I). The host pod is on `l8j2`, and `f86c` stays idle because the product runs one host pod (F).

### Guest connection wait, database wait events and lock waits

Guest connection wait, mean milliseconds per request (F, `r3.out`, `stage.out`, and the stage query below):

| Workers | Run 9 | Run 7 |
|---|---|---|
| 16 | 0.04 | 0.6 |
| 64 | 0.05 | 71.4 |
| 128, all steps | 0.25 per read, 0.22 per write | 255.5 |
| 128, the three best-rate steps | 0.44 per read, 0.50 per write | |
| 256 | 1.3 | |
| 501 | 3.6 | |

Wait events of the inventory database sessions, mean sessions per 5 s sample (F, `/var/tmp/wamn-bench/otel/r9/waits.out`):

| Run, steps | On CPU | Client read | WAL waits | Lock waits | Idle in transaction |
|---|---|---|---|---|---|
| 9, best-rate steps, 128 workers, 2 samples each | 2.5 to 5.0 | 0.0 to 1.0 | 0.0 to 2.0 | 0.0 to 2.5 | 1.5 to 11.5 |
| 9, holds at 128 workers | 0.71 to 0.92 | 0.00 to 0.05 | 0.14 to 0.65 | 0.00 to 0.03 | 0.43 to 0.52 |
| 7, burst 3, 128 held workers | 8.60 | 1.27 | 2.03 | 1.35 | 14.25 |

- The lock waits of run 9 are all `LWLock` `BufferContent`, in 3 samples (F, `activity.tsv`). No sample of the run shows a session that waits for a heavyweight lock (F).
- The hold rows are low because many hold steps carry almost no replies (I, see below).

### Stage table for 1 worker, 16 workers and the best rate

Mean milliseconds per request from the traces, except the rows named p50. The 1-worker column uses step 0 of bursts 2 and 3. The 16-worker column uses step 4 of bursts 1 to 3. The best-rate column uses step 7 (128 workers) of bursts 1 to 3. For reads, bench p50 is the median of the `current_read` p50 over those steps. For writes, it is the median of the `move` p50 (F, `spans.db`, `report.json`).

| Stage | 1, read | 1, write | 16, read | 16, write | 128, read | 128, write |
|---|---|---|---|---|---|---|
| Bench p50 | 92.9 | 97.7 | 73.0 | 73.0 | 62.7 | 69.2 |
| Edge p50 | 3.91 | 9.12 | 2.36 | 6.43 | 3.22 | 9.12 |
| Edge mean | 4.06 | 20.84 | 2.42 | 12.07 | 4.65 | 18.74 |
| Edge connect | 0.00 | 0.00 | 0.02 | 0.02 | 0.11 | 0.07 |
| Edge to host and back | 0.61 | 0.69 | 0.49 | 0.50 | 0.65 | 0.62 |
| Host request | 3.27 | 19.96 | 1.77 | 11.39 | 3.52 | 17.56 |
| Host time outside the operation | 0.58 | 12.69 | 0.34 | 6.01 | 0.81 | 9.43 |
| Operation | 2.69 | 7.27 | 1.43 | 5.38 | 2.71 | 8.13 |
| Guest connection wait | 0.06 | 0.06 | 0.04 | 0.04 | 0.44 | 0.50 |
| Component invoke | 1.52 | 4.46 | 0.97 | 3.41 | 1.75 | 4.83 |
| Guest statements | 1.37 | 4.23 | 0.85 | 3.21 | 1.27 | 3.96 |
| Commit and session reset | 0.77 | 1.74 | 0.65 | 1.54 | 1.21 | 2.32 |
| Traced requests | 7 | 10 | 182 | 384 | 1449 | 3564 |

- A write spends 6 to 13 ms in the host outside the operation on average (F). At 128 workers the median of that time is 0.6 ms (F, `r3.out`). A few writes wait long there. The cause is NV.
- The edge connects for few requests. Edge connect per request is under 0.12 ms (F). In run 7 it was 5 ms at 16 workers (F, run 7 report).

### Database trips per read and per write

Trips from the traces. A guest prepare counts as a trip only for a time over 0.1 ms (F, `r3.out`).

| Request | Run 7 | Run 9, 4 to 501 workers | Run 9, 1 worker |
|---|---|---|---|
| Read | 3.0 | 2.00 to 2.02 | 2.86 |
| Write | 4.0 | 3.00 to 3.01 | 3.67 |

- A read is one guest statement and the finish batch. A write is two guest statements and the finish batch (F, span names in `r3.out`). The finish batch is one simple query with the commit and a session reset of 9 statements (F, `crates/plugin/src/operation_sql/identity.rs:129` to `:146` at `877f14123`).

From `pg_stat_statements` since 15:58:17Z (F, `statements.tsv`):

| Item | Value |
|---|---|
| Read transactions (`BEGIN ISOLATION LEVEL REPEATABLE READ`) | 181,984 |
| Write transactions (`BEGIN ISOLATION LEVEL READ COMMITTED`) | 353,079 |
| All transactions against bench replies | 535,063 against 535,008 (completed and refused) |
| Statements with one call per request, read | 21 (I) |
| Statements with one call per request, write | 21 (I) |
| All statement calls per request, nested calls included | 48.3 |

- I sort statements by their call count: 15 run once for every request, 6 more for every read, and 6 more for every write (I). This file has no top-level flag. Whether some of them run inside a function is NV.
- A read has 2 `COMMIT` calls, because `COMMIT` has 717,042 calls, which is the requests plus the reads (F). Why a read commits twice is NV.

## What limited run 9

### The swings at 128 workers

- In the holds, 29 of 78 steps complete fewer than 50 replies per second, and 14 complete over 1,000 (F, `report.json`). The pattern repeats about every 4 to 6 steps (F).
- In the low steps, 429,401 of 429,716 unknown results are reads (F). A read that fails marks its row for a new read before any write (F, `stock.rs:419` to `:423`). So the workers repeat reads while the failures last (I).
- These reads fail fast, with a p50 of 53 to 61 ms (F). In 28 of the 29 low steps, the slowest write operation has a p95 of 21.6 to 29.9 s (F). No request of the bench took longer than 30.02 s (F). The bench client has a 30 s timeout (F, `crates/http-client/src/lib.rs:222`). So the longest stalls end at that timeout (I).
- Example: burst 2, step 14 at 16:12:05Z completed 1,478 replies and had 7,121 unknown results. Step 15 at 16:12:15Z completed 186 and had 12,654 unknown results (F).
- In every burst, the 128-worker ramp step before the first 256-worker step completes with 0 unknown results (F). The swings start only after a step at 256 or 501 workers (F). After each 30 s cooldown, the ramp is clean again up to 128 workers (F).

### The failed requests never reach the edge forward span, the host or the database

- The edge traces about 10 percent of requests. It traced 53,486 requests for 535,006 completed replies (F, `r3.out`, `report.json`). The root span of each trace is `wamn.edge.forward` (F, `spans.db`).
- In the example steps, the edge traced 135 and 20 requests for 1,478 and 186 completed replies (F). If the 7,121 and 12,654 failed requests reach the forward span, about 712 and 1,265 more traced requests must show. They do not show (I).
- Every traced host request answered 200 (F, `r3.out`). No edge or host span takes longer than 302 ms in the whole bench (F, `spans.db`). So the 20 to 30 s stalls happen before the forward span starts (I).
- The database ran 535,063 transactions for 535,008 completed and refused replies (F). In the step at 16:12:15Z it ran 203 transactions for 186 completed replies (F, 5 s snapshots in `snap.tsv`). The failed requests made no database work (I).
- The identity service has one traced request in the bench, a JWKS read that answered 200 at 16:19:46Z (F). Its pods use 2 m of CPU (F). Identity is not on the failed path (I).
- The run folder has host log counts only: 20 host lines in the bench time (F, `host-log-counts.txt`). It has no edge, identity or database log (F). The load balancer log and the edge pod events name the component (F, see "The limit").

### The limit

The best rate is 1,688.0 replies per second at 128 workers (F). At 256 workers the p50 stays at 65 to 70 ms, but the rate falls to 1,473 to 1,541 replies per second (F). The requests in flight double. The edge and host p50 stay at 6 to 8 ms (F). The database, host and platform pools stay at 42 percent CPU or less (F). Requests stall for up to 12 s in the 256-worker steps, with no edge span over 302 ms (F). The stalled requests hold workers, so the rate cannot grow (I). The limit is the single edge pod (I). Bead `wamn-vqkgd`.

The coordinator read the load balancer log and the edge pod events with the agent account after the bench.

Load balancer log, `resource.type` `http_load_balancer` (F):

| Time | Sampled entries | 503 `failed_to_pick_backend` | 200 `response_sent_by_backend` |
|---|---|---|---|
| 16:11:50Z to 16:12:30Z | 2000 | 2000 | 0 |
| 16:17:30Z to 16:17:50Z | 3000 | 3000 | 0 |
| 16:20:00Z to 16:20:20Z | 3000 | 2976 | 24 |

The edge pod (F):

- `hosts/wamn-edge-59cb7765fd-qkb6g` is the only replica of the `wamn-edge` deployment. It runs on node `6dng`, with a CPU request of 50m and a memory limit of 128Mi.
- Its readiness probe is `GET /healthz` on port 8080, with a period of 10 s, a timeout of 1 s and a failure threshold of 3.
- Kubernetes logged the event `Unhealthy` 69 times, first at 16:07:16Z and last at 16:22:19Z. The message is "Readiness probe failed ... context deadline exceeded (Client.Timeout exceeded while awaiting headers)".
- The HealthCheckPolicy `wamn-edge` points the load balancer health check at `/healthz` on port 8080.
- The edge logged no line from 16:04Z on.

What follows (I):

- The first probe failure, at 16:07:16Z, falls in the first 256-worker step, 16:07:12Z to 16:07:22Z. From then on, the edge sometimes answers `/healthz` slower than 1 s.
- After 3 failures the pod is not ready and leaves the load balancer backends. The load balancer has no other backend, so it answers 503 `failed_to_pick_backend` at once. These are the fast unknown results.
- When the probe passes again, the pod returns, and the rate goes back up. This repeats and makes the swings.
- The cooldown of 30 s lets the pod become ready again, so each ramp up to 128 workers is clean.

Why `/healthz` is slow under load is NV. The edge request path holds three candidates (F, `services/web/src/lib.rs` at `877f14123`):

- The edge accepts at most 256 connections (`lib.rs:34` and `:578`). It serves HTTP/1.1 only (`lib.rs:620`), so each request in flight from the load balancer holds one connection (I). The edge takes a permit before it accepts a connection (`lib.rs:589` to `:591`). So a probe connection over the limit waits in the listen queue (I). Run 9 is the first run that sent more than 256 requests in flight (F, bead `wamn-u2511`).
- The runtime threads of the edge can be busy (NV).
- The CPU request of 50m can let the node throttle the edge pod (NV).

The 20 to 30 s write stalls have no edge span over 302 ms (F). Requests that wait in the edge listen queue fit this (I). It is not verified (NV).

## Not verified

- Why the edge answers `/healthz` slower than 1 s under load: the limit of 256 connections, busy runtime threads, or CPU throttling at a 50m request (NV, bead `wamn-vqkgd`).
- Where the 20 to 30 s write stalls wait (NV).
- The cause of the long host time outside the operation for some writes (NV).
- Why a read commits twice in `pg_stat_statements` (NV).
- The share of node sizes, bench connections and platform version in the gain over run 7 (NV).

## Decisions

1. Run 10 did not run, because the guest connection wait at the best rate is under 5 ms (F). `dkk/prod` stays at guest pool 32.
2. Run 11 did not run, because the product runs one host pod per environment (F). Two host pods need a product change, bead `wamn-xo1dv`.
3. Burst 0 and the steps with `bench_near_limit` are out of the best rate and the rate table (F).
4. CPU per reply uses long windows, because `kubectl top` values change only about every 35 s (F).
