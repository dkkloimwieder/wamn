# Inventory bench report of 2026-12-08: traces, database resize, second run

Marks: F is a fact, with the command or file that shows it. I is an inference. NV is not verified.
Evidence folders are on the agent machine: `/var/tmp/wamn-bench/otel`, `/var/tmp/wamn-bench/resize`, `/var/tmp/wamn-bench/run1` and `/var/tmp/wamn-bench/run2`.
The tables of record are in [Inventory bench on GKE](gcp.md#inventory-bench-on-gke).

## Result in brief

- With the database at 500m and 1Gi, the bench held 16 workers at 64 to 79 replies per second with no error. Run 1 held 8 workers at 45 to 49 replies per second (F, `run1/report.json`, `run2/report.json`).
- The first limit in the traces is one shared row lock. Every write takes the next transaction number with `platform.bump_counter`, which updates one row of `platform.number_counter` and keeps its lock until the commit (F, `deploy/sql/project/0001_initial.sql:913`, `packages/crates/guest/src/postgres_statements/numbering.rs`). At 32 workers, this one statement had a p50 of 232 to 402 ms (F, `otel/q4.out`).
- The second limit is the host's guest-sql pool of 16 connections for each project (F, `crates/postgres/src/pool.rs:13`). At 32 workers, the wait for a guest-sql connection had a p50 of 246 ms (F, `otel/q3.out`). The requests that hold a connection wait for the counter row, so the other requests wait for a connection (I).
- The larger database made each locked section shorter. At 8 workers, `platform.bump_counter` took 6.3 ms in run 2 against 34.1 ms in run 1 (F, `otel/r2.out`, `otel/q4.out`). The 8-worker requests took 47 ms against 96 ms (F). From 16 workers on, the counter wait is again most of the request time (F).
- Above 16 workers in run 2, the SQL time stays near 200 ms, and only the guest-sql connection wait grows (F, `otel/r2.out`). That wait is 133 ms at 32 workers and 540 ms at 64 workers (F). So more than 16 workers in one host only add queue time (I).
- In both runs at 1 worker, 76 to 85 ms of the bench latency is outside the host (F, `otel/q3.out`, `otel/r2.out`). The bench latency was 105 to 115 ms. That time covers the network, the Google load balancer and the edge pod.
- The resize reached 500m and 1Gi, but its configure Job failed. The steps of the Job after the error did not run (F, `resize/apply.txt`). Which steps those are is NV.

## Traces of run 1 (section 2)

Source: 49 objects of `gs://wamn-dev-otel/traces/year=2026/month=12/day=08/hour=16/`, loaded with DuckDB as `docs/operations/observability.md` "Query one hour" shows (F, `otel/load.sql`).
The objects hold 2219 inventory requests in the run window. The bench completed 22221 replies, so the traces hold 10.0 percent, which matches the 10 percent sampler (F, `otel/q1.sql`, `run1/report.json`).
All 2219 requests reached the host `r-prod-f81fcd3160c4e467a7d1-http` in `dkk--prod` (F, `otel/q2.sql`).

### a. Every span name

Times in ms, whole run window (F, `otel/q3.out`).

| Span | Count | p50 | p95 |
|---|---|---|---|
| `wamn.postgres` | 6849 | 12.75 | 84.04 |
| `wamn.postgres.acquire` | 4439 | 1.24 | 7.97 |
| `wamn.auth.permissions` | 2219 | 2.88 | 9.98 |
| `invoke_component_handler` | 2219 | 82.30 | 434.84 |
| `wamn.operation.http` | 2219 | 70.78 | 418.64 |
| `wamn.auth.perm.query` | 2217 | 1.21 | 5.75 |
| `wamn.postgres.bind_identity` | 2217 | 1.63 | 7.12 |
| `POST` | 1545 | 93.87 | 534.26 |
| `GET` | 674 | 55.63 | 248.81 |

The spans nest as follows (F, `otel/q2.sql`, parent of each span name).

```text
POST or GET                       the host's request span
  invoke_component_handler
    wamn.operation.http
      wamn.auth.permissions
        wamn.postgres.acquire     platform class
        wamn.auth.perm.query
      wamn.postgres.acquire       guest-sql class
      wamn.postgres.bind_identity
      wamn.postgres               one per application SQL statement
```

### b. The host's request span

| Steps | Requests | p50 | p95 |
|---|---|---|---|
| 1 worker, bursts 1 to 3 | 28 | 21.2 | 63.2 |
| 32 workers, bursts 1 to 3 | 123 | 487.4 | 1333.4 |

Per operation (F, `otel/q3.out`):

| Operation | 1 worker p50 | 1 worker p95 | 32 workers p50 | 32 workers p95 |
|---|---|---|---|---|
| move | 22.6 | 70.2 | 520.9 | 1183.0 |
| adjust | 21.6 | 58.8 | 722.1 | 1447.6 |
| status change | 36.5 | 50.8 | 712.4 | 1310.9 |
| current read | 18.0 | 33.5 | 300.8 | 478.7 |

The status change has 2 samples at 1 worker, so its numbers there are weak (F).

### c. Where the time goes

Mean ms of each stage per request, status 200 only. A step that follows a drop in workers is left out, because it still completes requests of the larger step (F, `otel/q4.sql`, `otel/q4.out`).

| Workers | Requests | Request | Permissions | Guest connection wait | Bind identity | SQL statements | Component and operation, other |
|---|---|---|---|---|---|---|---|
| 1 | 28 | 28.0 | 1.5 | 0.8 | 1.2 | 13.9 | 11.8 |
| 2 | 51 | 32.3 | 2.0 | 1.0 | 1.1 | 16.9 | 12.4 |
| 4 | 116 | 38.3 | 2.2 | 1.1 | 1.5 | 22.9 | 11.9 |
| 8 | 1696 | 95.5 | 4.0 | 1.9 | 2.5 | 71.6 | 16.8 |
| 16 | 125 | 318.9 | 7.4 | 4.6 | 3.6 | 284.2 | 20.5 |
| 32 | 123 | 637.5 | 4.8 | 261.2 | 2.9 | 351.9 | 18.0 |

- From 1 to 16 workers, the SQL statements grow from 14 ms to 284 ms, and the other stages stay under 25 ms (F).
- At 32 workers, the guest connection wait grows from 4.6 ms to 261 ms. The SQL time grows less, because the pool lets only 16 requests into the database at once (I, from `pool.rs:13`).
- The last column joins the component time outside the operation and the operation time outside its children. For a current read, the SQL span ends after the operation span (F, negative "operation other" in `otel/q4.out`). So only the sum of the two parts is meaningful. The rows stream after the operation returns (I).
- The handler span ends about 1 ms after the request span (F, `otel/q4.out`, "outside handler" is -0.9 to -1.6 ms).
- The time from the request span start to the handler start is 0.05 ms at p50 and at most 0.19 ms at p95 (F).

Share of the request time (F, `otel/q3.out`):

| Span | 1 worker | 32 workers |
|---|---|---|
| `invoke_component_handler` | 1.036 | 1.002 |
| `wamn.operation.http` | 0.683 | 0.976 |
| `wamn.postgres` | 0.496 | 0.552 |
| `wamn.postgres.acquire` | 0.053 | 0.414 |
| `wamn.auth.permissions` | 0.052 | 0.008 |
| `wamn.postgres.bind_identity` | 0.041 | 0.005 |
| `wamn.auth.perm.query` | 0.025 | 0.003 |

The SQL statements of a write, in order, p50 in ms (F, `otel/q4.out`). The order comes from `packages/apps/wamn_inventory/component/src/posting.rs:84-100` and `numbering.rs` (F).

| Position | Statement | Operation | 1 worker | 8 workers | 32 workers | 32 workers p95 |
|---|---|---|---|---|---|---|
| 1 | `plan.sql` | move | 3.7 | 14.9 | 14.4 | 41.9 |
| 2 | number sequence lookup | move | 1.5 | 4.5 | 3.8 | 20.0 |
| 3 | `platform.bump_counter` | move | 1.9 | 34.1 | 231.5 | 837.1 |
| 4 | `post.sql` | move | 4.5 | 13.2 | 18.7 | 32.8 |
| 1 | `plan.sql` | adjust | 3.3 | 11.6 | 8.7 | 45.1 |
| 2 | number sequence lookup | adjust | 1.7 | 4.2 | 2.8 | 12.2 |
| 3 | `platform.bump_counter` | adjust | 2.0 | 31.0 | 365.9 | 1147.4 |
| 4 | `post.sql` | adjust | 5.4 | 13.0 | 18.3 | 33.9 |
| 1 | `plan.sql` | status change | 5.2 | 12.8 | 7.7 | 36.7 |
| 2 | number sequence lookup | status change | 2.2 | 5.0 | 4.3 | 11.3 |
| 3 | `platform.bump_counter` | status change | 3.4 | 34.3 | 402.4 | 1016.3 |
| 4 | `post.sql` | status change | 8.3 | 13.6 | 16.2 | 41.5 |
| 1 | current query | current read | 10.3 | 38.4 | 35.4 | 93.8 |

- Only statement 3 grows with the worker count. The other statements stay under 20 ms at p50 (F).
- Every move, adjustment and status change updates the same counter row, because the pattern `IT{seq:n,width=6}` has no key (F, `packages/apps/wamn_inventory/wamn.k:13`). The row lock lasts until the commit, so the writes run one after another from statement 3 to the commit (I, from PostgreSQL row locks).
- The time that a write holds the lock is `post.sql` plus the commit, which has no span. That is about 13 to 19 ms at p50 plus the commit, which allows roughly 50 to 70 writes per second (I).
- The gap between two statements, which is component code, has a p50 of 0.15 to 0.18 ms (F).
- The counter contention is filed as `wamn-te3qs`.

### d. SQL statement spans per request

| Operation | Requests | Mean | Least | Most |
|---|---|---|---|---|
| move | 672 | 4.00 | 4 | 4 |
| adjust | 640 | 3.99 | 0 | 4 |
| status change | 233 | 4.00 | 4 | 4 |
| current read | 674 | 1.00 | 0 | 1 |

The two requests with no statement replied 503 at 16:20:02Z and 16:20:03Z, during the OOM restart of run 1. Each ended after 2 s inside `wamn.postgres.acquire` of the platform class (F, `otel/q4.out`).
Each request also has 2 `wamn.postgres.acquire` spans, 1 `wamn.postgres.bind_identity` and 1 `wamn.auth.perm.query` (F).

### e. Wait for a database connection

| Class | 1 worker p50 | 1 worker p95 | 32 workers p50 | 32 workers p95 |
|---|---|---|---|---|
| guest-sql | 0.55 | 1.90 | 245.5 | 395.0 |
| platform | 0.59 | 1.12 | 1.6 | 8.2 |
| both | 0.59 | 1.73 | 45.0 | 348.9 |

(F, `otel/q3.out`.)

### f. Time outside the host

| Burst | Bench p50 at 1 worker | Request span p50 | Outside the host |
|---|---|---|---|
| 1 | 105.6 | 23.8 | 81.8 |
| 2 | 105.6 | 21.0 | 84.6 |
| 3 | 104.2 | 20.6 | 83.7 |

(F, `otel/q3.out`.) The path is the bench, the Google load balancer, `hosts/wamn-edge`, then the host Service (F, `docs/operations/gcp.md` "Inspect the edge Gateway"). The bench machine is outside Google Cloud, so most of the 83 ms is probably network round trips (I).

### Stages with no span

- the bench client, the network and the Google load balancer
- the edge pod `hosts/wamn-edge`: the hour holds spans only from `wamn-host` and `wamn-identity` (F, `otel/load.sql` resource attributes)
- the host's write-log claim, result record and commit: `crates/plugin/src/operation_sql` creates no span (F, no `span` or `instrument` in that folder)
- the component code between statements, and the component work outside the operation span
- the response body after the request span ends

## Traces of run 2

Source: 46 objects of hour 17 and 42 objects of hour 18, loaded the same way into a separate database (F, `otel/load2.sql`, `otel/r2.sql`, `otel/r2.out`).
The run window 17:41:39Z to 18:02:43Z holds 7795 inventory requests, 10.0 percent of the 77582 replies. All replied 200, and all reached the same host (F).
The services in the window are again only `wamn-host` and `wamn-identity` (F).

### a. Every span name

| Span | Count | p50 | p95 |
|---|---|---|---|
| `wamn.postgres` | 22421 | 11.58 | 185.80 |
| `wamn.postgres.acquire` | 15612 | 1.46 | 8.39 |
| `wamn.auth.perm.query` | 7795 | 1.30 | 4.88 |
| `wamn.auth.permissions` | 7795 | 3.02 | 9.01 |
| `wamn.postgres.bind_identity` | 7795 | 1.63 | 5.54 |
| `wamn.operation.http` | 7795 | 88.31 | 515.38 |
| `invoke_component_handler` | 7795 | 99.81 | 529.49 |
| `POST` | 4875 | 152.28 | 609.18 |
| `GET` | 2920 | 44.26 | 167.83 |

### b. The host's request span

| Workers | Requests | p50 | p95 |
|---|---|---|---|
| 1 | 38 | 29.95 | 35.29 |
| 2 | 85 | 30.28 | 57.23 |
| 4 | 147 | 31.05 | 53.63 |
| 8 | 245 | 40.10 | 88.39 |
| 16 | 6522 | 97.09 | 394.98 |
| 32 | 314 | 256.85 | 904.69 |
| 64 | 223 | 704.87 | 1410.78 |

Per operation, p50 and p95 (F, `otel/r2.out`):

| Operation | 1 worker | 16 workers | 32 workers | 64 workers |
|---|---|---|---|---|
| move | 31.3, 37.3 | 152.0, 465.7 | 360.3, 965.1 | 775.0, 1496.5 |
| adjust | none ran | 151.1, 455.7 | 458.5, 1214.4 | 840.9, 1527.5 |
| status change | 28.9, 31.5 | 150.9, 425.4 | 302.2, 1056.4 | 796.0, 1424.6 |
| current read | 21.7, 31.2 | 44.1, 98.1 | 166.8, 271.6 | 594.3, 787.5 |

The 1-worker request span p50 was 30 ms in run 2 against 21 ms in run 1 (F). The 1-worker sets are small: 28 and 38 requests. Run 2 had no adjustments there and more moves (F). The cause of the 9 ms difference is NV.

### c. Where the time goes

Mean ms of each stage per request (F, `otel/r2.out`):

| Workers | Requests | Request | Permissions | Guest connection wait | Bind identity | SQL statements | Component and operation, other |
|---|---|---|---|---|---|---|---|
| 1 | 38 | 28.4 | 2.0 | 1.1 | 1.2 | 15.8 | 9.4 |
| 2 | 85 | 34.5 | 2.2 | 1.0 | 1.2 | 18.2 | 12.8 |
| 4 | 147 | 34.0 | 2.3 | 1.2 | 1.4 | 18.8 | 11.6 |
| 8 | 245 | 47.3 | 2.8 | 1.6 | 1.7 | 28.9 | 13.9 |
| 16 | 6522 | 138.7 | 4.0 | 2.2 | 2.3 | 113.3 | 18.8 |
| 32 | 314 | 357.5 | 3.9 | 133.0 | 2.2 | 201.0 | 19.2 |
| 64 | 223 | 778.5 | 4.5 | 539.5 | 2.1 | 214.2 | 19.9 |

Per operation at the held count of 16 workers, mean ms (F):

| Operation | Requests | Request | Permissions | Guest connection wait | Bind identity | SQL statements | Component and operation, other |
|---|---|---|---|---|---|---|---|
| move | 2445 | 193.5 | 4.1 | 2.3 | 2.4 | 164.9 | 21.7 |
| adjust | 804 | 193.6 | 4.0 | 2.2 | 2.3 | 166.3 | 20.8 |
| status change | 827 | 182.2 | 4.1 | 2.3 | 2.4 | 153.7 | 21.6 |
| current read | 2446 | 51.3 | 3.9 | 2.1 | 2.1 | 30.6 | 14.3 |

Share of the request time (F):

| Span | 1 worker | 16 workers | 32 workers | 64 workers |
|---|---|---|---|---|
| `invoke_component_handler` | 1.038 | 1.013 | 1.005 | 1.002 |
| `wamn.operation.http` | 0.770 | 0.877 | 0.958 | 0.981 |
| `wamn.postgres` | 0.555 | 0.817 | 0.562 | 0.275 |
| `wamn.postgres.acquire` | 0.074 | 0.030 | 0.377 | 0.696 |
| `wamn.auth.permissions` | 0.072 | 0.029 | 0.011 | 0.006 |
| `wamn.postgres.bind_identity` | 0.043 | 0.016 | 0.006 | 0.003 |
| `wamn.auth.perm.query` | 0.033 | 0.014 | 0.005 | 0.003 |

The statements of a write, p50 in ms, with p95 at 64 workers (F):

| Position | Statement | Operation | 1 | 8 | 16 | 32 | 64 | 64, p95 |
|---|---|---|---|---|---|---|---|---|
| 1 | `plan.sql` | move | 5.3 | 7.9 | 11.1 | 8.9 | 9.0 | 19.4 |
| 2 | number sequence lookup | move | 2.7 | 3.0 | 4.5 | 4.3 | 4.2 | 10.9 |
| 3 | `platform.bump_counter` | move | 3.0 | 6.3 | 90.9 | 145.1 | 202.5 | 813.6 |
| 4 | `post.sql` | move | 6.8 | 7.5 | 10.5 | 10.2 | 10.4 | 19.9 |
| 1 | `plan.sql` | adjust | none | 6.5 | 8.7 | 7.9 | 6.5 | 19.8 |
| 2 | number sequence lookup | adjust | none | 3.4 | 4.4 | 5.0 | 4.3 | 8.8 |
| 3 | `platform.bump_counter` | adjust | none | 7.5 | 95.6 | 257.9 | 178.5 | 965.5 |
| 4 | `post.sql` | adjust | none | 7.5 | 10.6 | 11.4 | 10.4 | 23.7 |
| 1 | `plan.sql` | status change | 4.4 | 6.6 | 9.2 | 7.5 | 8.1 | 17.0 |
| 2 | number sequence lookup | status change | 2.4 | 3.0 | 4.6 | 4.7 | 4.1 | 9.3 |
| 3 | `platform.bump_counter` | status change | 3.0 | 5.6 | 91.2 | 142.9 | 143.2 | 888.1 |
| 4 | `post.sql` | status change | 5.9 | 7.9 | 10.6 | 11.7 | 8.8 | 17.6 |
| 1 | current query | current read | 10.4 | 16.1 | 24.5 | 23.1 | 21.7 | 53.5 |

- At the 16-worker hold, `platform.bump_counter` takes about 91 to 96 ms of a write's 154 to 166 ms of SQL time. The other three statements take about 26 ms together (F).
- At 64 workers, the counter wait is lower than at 32 workers for adjustments and equal for status changes. The pool lets only 16 requests into the database, so the queue moves to the pool (I).
- The gap between two statements has a p50 of 0.17 to 0.20 ms (F).

Run 1 and run 2 side by side, mean ms per request (F, `otel/q4.out`, `otel/r2.out`):

| Stage | Run 1, 8 workers | Run 2, 8 workers | Run 1, 16 workers | Run 2, 16 workers | Run 1, 32 workers | Run 2, 32 workers |
|---|---|---|---|---|---|---|
| Request | 95.5 | 47.3 | 318.9 | 138.7 | 637.5 | 357.5 |
| SQL statements | 71.6 | 28.9 | 284.2 | 113.3 | 351.9 | 201.0 |
| Guest connection wait | 1.9 | 1.6 | 4.6 | 2.2 | 261.2 | 133.0 |
| Permissions | 4.0 | 2.8 | 7.4 | 4.0 | 4.8 | 3.9 |
| Component and operation, other | 16.8 | 13.9 | 20.5 | 18.8 | 18.0 | 19.2 |

### d. SQL statement spans per request

| Operation | Requests | Mean | Least | Most |
|---|---|---|---|---|
| move | 2925 | 4.0 | 4 | 4 |
| adjust | 961 | 4.0 | 4 | 4 |
| status change | 989 | 4.0 | 4 | 4 |
| current read | 2920 | 1.0 | 1 | 2 |

(F, `otel/r2.out`.) The current reads with 2 statements read a second page (I).

### e. Wait for a database connection

| Workers | guest-sql p50 | guest-sql p95 | platform p50 | platform p95 |
|---|---|---|---|---|
| 1 | 0.99 | 1.54 | 1.00 | 1.40 |
| 2 | 0.94 | 1.66 | 0.97 | 1.64 |
| 4 | 0.97 | 2.67 | 0.92 | 2.54 |
| 8 | 1.18 | 3.89 | 1.09 | 3.50 |
| 16 | 1.53 | 5.72 | 1.40 | 5.28 |
| 32 | 120.98 | 221.52 | 1.34 | 4.65 |
| 64 | 527.06 | 725.82 | 1.56 | 4.86 |

(F, `otel/r2.out`.) The guest-sql wait starts above 16 workers, which matches the pool size of 16 (F, `crates/postgres/src/pool.rs:13`).

### f. Time outside the host

| Burst | Bench p50 at 1 worker | Request span p50 | Outside the host |
|---|---|---|---|
| 1 | 109.6 | 31.8 | 77.8 |
| 2 | 107.9 | 29.7 | 78.2 |
| 3 | 105.9 | 29.9 | 75.9 |
| 4 | 115.1 | 30.8 | 84.3 |

(F, `otel/r2.out`.) The stages with no span are the same as in run 1 (F).

## Database resize (section 3)

Before (F, `resize/pre.txt`, 17:34:57Z): three nodes Ready, `wamn-nats-0` to `wamn-nats-2` Ready 2/2, health 204.
Each node: 1930m CPU and 6170232Ki memory allocatable, all in `us-central1-a`. The database pod was on `gsz4`, with requests 100m and 256Mi and a memory limit of 256Mi.

| Node | Requested CPU | Requested memory | Free CPU | Free memory |
|---|---|---|---|---|
| `3zc7` | 1424m | 2877855360 bytes | 506m | 3281Mi |
| `b270` | 1475m | 3141Mi | 455m | 2884Mi |
| `gsz4`, database request freed | 1729m less 100m | 2665Mi less 256Mi | 301m | 3616Mi |

Size before: cpu 100m, memory 256Mi. Size after: cpu 500m, memory 1Gi. Nothing failed to fit: 500m fit on `3zc7` only, and 1Gi fit on all three nodes (F).

The apply (F, `resize/apply.txt`): 17:36:47.5Z to 17:37:01.9Z, 13.5 s, exit 1, with "Configure project inventory failed" and "the database system is shutting down at line 346". Job `op-9a4f7192-9662-4a1b-87c6-b3ee44bd8ef4` stays in `Failed` state (F, `run2/after.txt`).

| Time (UTC) | Event | Source |
|---|---|---|
| 17:36:57.9 | old pod Terminating | F, `resize/pod-poll.txt` |
| 17:37:03.3 | first read answers 503 | F, `resize/apply.txt` |
| 17:39:59.3 | old pod Completed | F, `resize/pod-poll.txt` |
| 17:40:04.4 | new pod in init on `3zc7` | F |
| 17:40:51.5 | new pod Ready | F |
| 17:40:52.8 | read answers 200 with 100 rows | F, `resize/apply.txt` |
| 17:41:01 | change capture reader exits 1, "connection closed by server", and restarts | F, `resize/cdc-restart.txt` |

- Health answered 204 in all polls at 1 s. The health route does not need the database (I).
- Reads failed for at most 235 s (F). The old pod took 3 minutes to stop. The change capture reader kept its replication stream open until 17:39 (F, its log), and PostgreSQL waits for such a stream before it stops (I).
- After (F, `resize/apply.txt`): the pod is on `3zc7`, requests 500m and 1Gi, memory limit 1Gi, 0 restarts, and the Cluster reports `Cluster in healthy state`. `env.document` returns 500m and 1Gi (F, `resize/env-document-after.json`).
- The Job steps after SQL line 346 did not run (F). Which settings they apply is NV. One more `wamn env apply` with the same file can finish them. This block authorized only one apply.

## Run 2 (section 4)

Window: 2026-12-08T17:41:39Z to 18:02:42Z, configuration `long.yaml`, commit 9f93cc7c2, HTTP/2 with `MAX_CONCURRENT_STREAMS: 100` (F, `run2/run.txt`, `run2/h2-settings.txt`).

| Burst | Window (UTC) | Break step | Rule | Workers held |
|---|---|---|---|---|
| 60 s | 17:41:41 to 17:42:41 | none, ended at 32 workers | none | none |
| 180 s | 17:43:11 to 17:46:11 | step 7, 64 workers | throughput gain | 16 |
| 300 s | 17:46:41 to 17:51:41 | step 7, 64 workers | throughput gain | 16 |
| 600 s | 17:52:11 to 18:02:12 | step 7, 64 workers | throughput gain | 16 |

Step table (F, `run2/report.json`), latency in ms:

```text
burst step workers peak completed req/s  p50    p95     p99
1     1    1       1    92        9.2    109.6  120.1   216.5
1     2    2       2    186       18.6   105.2  132.7   172.9
1     3    4       4    383       38.3   102.0  139.3   175.6
1     4    8       8    674       67.4   112.5  165.3   196.4
1     5    16      16   747       74.7   163.8  464.8   680.0
1     6    32      32   806       77.8   312.2  975.2   1440.7
2     1    1       1    90        9.0    107.9  124.1   307.0
2     2    2       2    190       19.0   105.2  123.7   148.6
2     3    4       4    377       37.7   102.8  133.8   192.5
2     4    8       8    659       65.9   114.1  177.8   239.5
2     5    16      16   748       74.8   169.7  445.7   677.1
2     6    32      32   743       74.3   310.9  996.7   1579.9
2     7    64      64   745       74.5   763.2  1419.5  1720.8
2     8-18 16      16   per step  69.1-78.8  163-177  433-533  617-952
3     1    1       1    91        9.1    105.9  120.6   353.4
3     2    2       2    193       19.3   102.5  133.1   144.2
3     3    4       4    378       37.8   102.9  137.6   177.4
3     4    8       8    672       67.2   111.5  172.6   206.8
3     5    16      16   723       72.3   178.4  460.0   715.1
3     6    32      32   747       74.7   323.8  953.4   1393.2
3     7    64      64   738       73.8   765.9  1379.0  1921.6
3     8-30 16      16   per step  66.1-78.0  161-185  429-581  608-912
4     1    1       1    86        8.6    115.1  141.5   256.7
4     2    2       2    173       17.3   112.6  156.9   178.7
4     3    4       4    356       35.6   107.7  154.2   193.9
4     4    8       8    656       65.6   115.2  168.1   219.0
4     5    16      16   706       70.6   181.7  509.1   681.2
4     6    32      32   709       70.9   328.4  1036.4  1539.7
4     7    64      64   735       73.5   774.6  1434.0  1740.0
4     8-60 16      16   per step  63.7-78.6  163-207  413-597  566-996
```

The held step ranges include the drain step after the break (F).

| | Run 1 | Run 2 |
|---|---|---|
| Database | 100m, 256Mi | 500m, 1Gi |
| Break step and rule | step 6, 32 workers, throughput gain, bursts 2 and 3 | step 7, 64 workers, throughput gain, bursts 2 to 4 |
| Workers held | 8 | 16 |
| Highest replies per second | 49.2 at 8 workers, burst 3 step 10 | 79.1 at 16 workers, burst 2 step 8 |
| p50, p95, p99 of that step | 153.9, 250.0, 302.5 ms | 182.7, 721.9, 1079.6 ms |
| 8-worker step, longest burst | 47.4 per second, p50 152.8 ms | 65.6 per second, p50 115.2 ms |
| Highest in flight | 32 | 64 |
| Client capped steps | 0 | 0 |
| Refusals, unknown results | 5 `retry`, 26 unknown | 0, 0 |
| Replies | 22221 | 77582 |
| Write share | 70 percent | 62 percent |

(F, `run1/report.json`, `run2/report.json`.)

- Run 2 was not client capped before a break, so no run with more clients followed (F).
- Run 2 had fewer adjustments: 9595 of 77582 replies, against 6665 of 22221 in run 1 (F). The bench adjusts a row only when its starting quantity differs from 1000, and run 1 left many rows at 1000 (F, `xtask/src/inventory_bench/stock.rs:318-321`). The 1-worker and 2-worker steps of run 2 ran no adjustment (F). So the two runs do not have the same mix. This is a bench defect, filed as `wamn-nj53w`.
- At the 16-worker hold, run 2 sent about 47 writes per second (I, 75 replies per second times the 62 percent write share). This is close to the counter limit estimated above (I).

## Pods (section 4)

- No pod restarted during run 2 (F, `run2/before.txt` and `run2/after.txt` restart counts are equal).
- Between run 1 and run 2, the change capture reader `wamn-cdc-dkk--prod--inventory-59686b876b-d7hfp` restarted once at 17:41:01Z (F, `resize/cdc-restart.txt`). Its exit code was 1, with reason `Error` and the log line "Transient connection error: connection closed by server". The database restart of the resize caused it (I).
- The pod with the highest CPU use at the break was the database pod `wamn-pg-8980fc3ca70ae258448ee563b29465f1-1`: 1172m at 17:44:35Z, 1169m at 17:48:06Z and 1149m at 17:53:37Z. The host group pod used 621m, 652m and 627m (F, `run2/top-pods.txt`). The metrics sample about every 60 s, so these samples cover the 32-worker and 64-worker steps together (I).
- Database memory grew from 70Mi to 544Mi, under its 1Gi limit (F, `run2/top-pods.txt`).
- After run 2: three nodes Ready, health 204 over HTTP/2 (F, `run2/after.txt`).

## Decisions that the block did not state

1. The DuckDB load keeps span and resource attributes as extra columns. It also sets `threads=1` and a 64 MiB object size. The documented load failed with "Out of Memory Error: failed to allocate data of size 1.8 GiB".
2. "Requests to the inventory app" means traces whose root span is a host `GET` or `POST` with a `url.path` under `/inventory/`. All requests in the window met this condition.
3. A request belongs to the step in which its request span starts. Stage tables leave out a step that follows a drop in workers.
4. The 32-worker set joins the 32-worker steps of all three bursts, and the 1-worker set joins the three 1-worker steps.
5. The node fit check also read the node zone labels, because the database volume must attach on the new node. All nodes are in one zone.
6. The environment file is the `value` of the `env.document` reply in JSON, with only the two fields changed.
7. After the failed apply, I did not run a second apply. The app read rows again, so run 2 went ahead.
8. I read `env.document` a second time after the apply, to record the stored size.
9. The read check after the resize was one `GET /inventory/current` with the agent session.
10. `long.yaml` is the default configuration with a 600 s fourth burst. The README names it in one line.
11. This report is a file in the branch, so that the owner can review it in the commit.
12. The owner asked for detailed trace information in the report after run 2. I took that as the authorization to read the trace objects of hours 17 and 18, which hold run 2.
