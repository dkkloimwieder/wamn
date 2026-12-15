# Inventory bench on GKE: run 3, round trip timings and numbering without the row lock

Date: 2026-12-08 and 2026-12-09 (UTC). Cluster `wamn` in project `wamn-dev`, org `dkk`, environment `prod`, app `inventory`.
This report continues [the run 2 report](inventory-bench-report-2026-12-08.md). The tables also stand in [gcp.md, "Inventory bench on GKE"](gcp.md#inventory-bench-on-gke).

Marks: F is a fact from the cited file or output. I is an inference from facts. NV is not verified.
Evidence paths are on the agent machine under `/var/tmp/wamn-bench/` and `/var/tmp/wamn-rt/`. They are not committed, and no trace data is committed.

## Result in brief

- Lane B removed the row lock from numbering. At 16 workers, the number statement p50 fell from 91.8 ms in run 2 to 4.2 ms (F).
- At the 16-worker hold, the highest rate rose from 79.1 to 106.4 replies per second (F). The p95 of that step fell from 721.9 to 228.5 ms (F).
- Run 3 was client capped from 128 workers. The second run with 8 clients was not capped, and it gave the same 100 to 105 replies per second (F).
- The new limit is the CPU of the database node, an `e2-standard-2` at 100 percent (F). The largest server cost is planning, because every guest statement plans again on every call (I). Bead `wamn-kx5cb`.
- `current.sql` plans for 8 ms at 1 worker and for about 100 ms at 64 workers, against 0.2 to 1.4 ms of execution (F).
- Requests queue for the 16 guest-sql connections. At 64 workers the wait is 410 to 415 ms (F). Each request holds a connection for about 155 ms (I).
- A read makes 7 round trips to the database and a write 16 (F). Inside the cluster one trip costs about 0.5 to 1 ms at 1 worker (I).
- Both runs had no refusal, no unknown result and no pod restart. The second run had 1 transport error in 102097 replies (F).
- Section 6 stopped twice: a database restart during the refresh Job, and one Kubernetes API TLS timeout. The third rollout succeeded (F). Beads `wamn-q0bwz` and `wamn-in5yf`.

## Platform 0.1.147 on GKE (section 6a)

### Timeline, stops and recovery

All times are UTC. The build, deploy and rollout commands follow `docs/operations/gcp.md` "Platform UI on GKE".

| Time | Step | Result |
|---|---|---|
| 2026-12-08 23:02 to 23:26 | Build of bundle 0.1.147 from main `6a5e13ca3` and later train commits | OK. The platform UI digest changed from `sha256:6678…` to `sha256:40bca5c4…` (F, `gke/p147-build.txt`) |
| 23:26:57 to 23:27:48 | `wamn platform deploy` | Exit 0 after 50.6 s. Platform pods settled at 23:27:48, NATS 3 of 3 (F, `gke/p147-deploy.txt`) |
| 23:27:48 to 23:28:44 | `wamn platform rollout`, try 1 | Exit 1: "refresh project dkk/prod/inventory … the database system is shutting down at line 346 … Job …/op-959fd33c-705d-404e-9e99-7f53c3f9aebb failed" (F, `gke/p147-deploy.txt`) |
| 23:29:30 | State read | Three nodes Ready, NATS 3 of 3, health 204. Cluster phase "Primary instance is being restarted in-place". Database pod 0/1. The CDC reader restarted (F, `gke/after-rollout-fail.txt`) |
| 23:29 | Stop 1 | Reported to the owner. Nothing rolled back |
| 23:31:45 | Database cluster Ready again | `Ready True 2026-12-08T23:31:45Z ClusterIsReady` (F, `gke/wait-conditions.txt`) |
| 2026-12-09 00:58:29 | Owner block "Continue section 6 after the failed rollout", wait step | Cluster healthy 1/1, NATS 3 of 3, health 204 (F, `gke/wait-1.txt`) |
| 00:59:33 to 01:00:08 | `wamn env apply` for dkk/prod, stored document unchanged | Exit 0 after 35.8 s. Configure Job `op-85487055-…` succeeded (F, `gke/apply.txt`) |
| 01:00:02 to 01:01:38 | Reads during the apply | Health and `inventory.current` failed for 96 s, see below (F, `gke/apply-poll.txt`) |
| 01:02:16 to 01:02:35 | `wamn platform rollout`, try 2 | Exit 1: "install org dkk … helm failed: Error: kubernetes cluster unreachable: Get "https://34.59.15.43/version": net/http: TLS handshake timeout" (F, `gke/p147-rollout-2.txt`) |
| 01:02:39 | State read | The API answered again. Nodes Ready, NATS 3 of 3 (F, `gke/after-rollout2-fail.txt`) |
| 01:02 | Stop 2 | Reported to the owner. Nothing rolled back |
| 01:06:29 to 01:06:40 | Owner block "Third rollout", API check | Three answers, 5 s apart: `v1.36.4-gke.2377003` (F, `gke/p147-rollout-3.txt`) |
| 01:06:40 to 01:07:36 | `wamn platform rollout`, try 3 | Exit 0 after 56.4 s. Refresh Job `op-aece5439-…` succeeded. No read failed (F, `gke/p147-rollout-3.txt`, `gke/rollout3-poll.txt`) |
| 01:07:52 to 01:07:56 | Platform UI upload | `platformUi` `sha256:40bca5c4…` in the `c-dkk-http` web release. `GET /` 200, assets 200 (F, `gke/p147-ui.txt`) |

Stop 1, cause. The project chart of 0.1.147 sets `pg_stat_statements.track_planning`, `track_io_timing`, `pg_stat_statements.track` and `pg_stat_statements.max`. CNPG restarts the primary in place to apply them. The rollout started the refresh Job at once, and the Job ran its migrations while PostgreSQL shut down (F, `gke/after-rollout-fail.txt`). Nothing waits for the database between the chart upgrade and the migrations in `crates/env/src/env/refresh.rs` (I, from the code). The resize on the morning of 2026-12-08 failed the same way (F, owner note). Bead `wamn-q0bwz`, priority 1.

Stop 2, cause. The Kubernetes API did not finish a TLS handshake for one request at 01:02:35. It answered 4 s later (F). The cause at the GKE control plane is NV. The env SQL Job `wamn-env-sql-2nz8s` of that try succeeded before the failure (F, `gke/after-rollout2-fail.txt`).

Recovery. The env apply ran the project refresh again with the new chart. The third rollout refreshed dkk/prod and set the stored digest (I: the rollout printed no `skipped` line, and `crates/platform-install/src/env_install.rs:55` sets `applied_bundle_digest` with `RETURNING 1` after a successful refresh). No read of the platform database confirms the stored value, because the block authorizes no such read (NV).

### Reads during the env apply

The 1 s poller sent a health `HEAD` and one `inventory.current` read (F, `gke/apply-poll.txt`):

| From | To | Health | Read | Samples |
|---|---|---|---|---|
| 00:59:33 | 01:00:01 | 204 | 200 | 21 |
| 01:00:02 | 01:00:07 | 204 | timeout (5 s) | 1 |
| 01:00:08 | 01:01:38 | 502 | 502 | 69 |
| 01:01:39 | 01:01:53 | 204 | 200 | 8 |

- The database did not restart during the apply or the third rollout. Its Ready condition kept the time 23:31:45, and its restart count stayed 0 (F, `gke/apply.txt`, `gke/after-rollout3.txt`).
- The apply moved the host to the 0.1.147 image. The new pod `hostgroup-…-746b5c7455-nbnls` was scheduled at 00:59:47, started at 00:59:52 and Ready at 01:00:04. The old pod `hostgroup-…-6f67c65fdf-pwwk2` got `Killing` at 01:00:04 and stayed `Terminating` with readiness 503 until after 01:02:52 (F, events in `gke/apply.txt` run, `gke/after-rollout2-fail.txt`).
- So reads failed for 94 s while the new pod was Ready (F). The edge or the load balancer still sent requests to the stopped pod, or had no ready endpoint (I). Bead `wamn-in5yf`, priority 2.
- The third rollout caused no read failure: 55 samples, all 204 and 200 (F, `gke/rollout3-poll.txt`).

### Checks after the apply

| Check | Result |
|---|---|
| Configure Job | `op-85487055-8707-4dae-b880-4acb944ab137` succeeded, completed 01:00:07 (F) |
| Extension in the inventory database | `pg_stat_statements` 1.12 (F) |
| Settings | `track_io_timing` on, `pg_stat_statements.track_planning` on, `pg_stat_statements.track` all, `pg_stat_statements.max` 10000, `shared_preload_libraries` pg_stat_statements (F) |
| Host image in dkk/prod | `wamn-host:0.1.147` for the host group and the CDC reader (F, `gke/after-rollout3.txt`) |

Counters (F, `gke/counters-before.tsv`, `gke/counters-after.tsv`):

| Sequence | Counter | Next value before the move | `last_issued` after | `next_value` after | Sequence object | Companion `_previous` |
|---|---|---|---|---|---|---|
| `inv_trx` | `n` | 64052 | 64051 | 64052 | `platform.number_counter_01a257fcdfe274138d814068ddbce2a7`, not yet called | 64051 |
| `inventory` | `n` | 502 | 501 | 502 | `platform.number_counter_01a257fcdfef7f00ac6c7ec09f758071`, not yet called | 501 |

Both sequences have increment 1 and cache 1 (F, `pg_sequences`). The first `nextval` returns the start value, which the move set to the committed next value (I, from `deploy/sql/project-numbering.sql::ensure_number_counter_sequences`). The bench's first posting shows a new number (section [Run 3](#run-3-section-6d)).

## Inventory app 0.3.0 (section 6b)

| Time | Step | Result |
|---|---|---|
| 01:08 | Version 0.3.0 in `packages/apps/wamn_inventory/wamn.k`, describe evidence refreshed | Commit `ef82bac12` on main, pushed (F) |
| 01:08 | `wamn build` and `wamn publish` from main `ef82bac12` | Package `wamn_inventory 0.3.0`, release `sha256:68f59b96bad8dd731d4bd3db0a98e7d3b559f96dd973605060098cf3e0b39724` (F, `gke/inv-digest.txt`) |
| 01:09:05 to 01:09:25 | `wamn deploy` to dkk/prod with the env file from `env.document` | Exit 0 after 19.7 s, Job `op-e3b82b07-…` succeeded (F, `gke/inv-deploy.txt`) |
| 01:09:25 | Checks | Health 204, `inventory.current` 200 with 100 rows, client index 200 (`<title>Inventory</title>`), `config.json` 200 (F) |

The client pin stayed `web: sha256:a600d723943fa3ac115e11ca282887f7070f81a21b845716f16e2e237ec391ca` (F, `gke/inv-deploy.txt`).

### One trace through the edge

The edge starts its own trace and does not take a `traceparent` header from the internet. A request with such a header gave no trace with that ID (F, first try of `gke/trace-check`). I found the trace by its root span time (decision 6).

Trace `748c1a6e9c00099218f1a69a7ba58356`, one `inventory.current` read at 01:11:33.88, curl total 268.6 ms (F, `gke/trace-check/spans.txt`):

```text
start ms  duration ms  service    span
0         60.724       wamn-edge  wamn.edge.forward
0.031     0.014        wamn-edge  wamn.edge.session
0.221     60.502       wamn-edge  wamn.edge.outbound
0.233     6.278        wamn-edge  wamn.edge.connect
6.525     53.275       wamn-edge  wamn.edge.first_byte
7.136     52.187       wamn-host  GET
7.199     52.463       wamn-host  invoke_component_handler
8.004     47.832       wamn-host  wamn.operation.http
8.077     3.503        wamn-host  wamn.postgres.acquire
8.293     3.263        wamn-host  wamn.postgres.ping
11.591    1.417        wamn-host  wamn.auth.env.query
13.296    0.850        wamn-host  wamn.postgres.acquire
13.522    0.608        wamn-host  wamn.postgres.ping
14.157    0.847        wamn-host  wamn.auth.subject.query
15.030    2.479        wamn-host  wamn.auth.permissions
15.089    0.931        wamn-host  wamn.postgres.acquire
15.259    0.747        wamn-host  wamn.postgres.ping
16.026    1.457        wamn-host  wamn.auth.perm.query
17.724    0.290        wamn-host  wamn.postgres.acquire
18.032    1.322        wamn-host  wamn.postgres.bind_identity
19.504    0.312        wamn-host  wamn.component.start
19.847    28.346       wamn-host  wamn.component.invoke
19.990    26.170       wamn-host  wamn.postgres
20.130    1.048        wamn-host  wamn.postgres.prepare_statement
46.180    0.938        wamn-host  wamn.postgres.check_transaction_identity
49.384    1.729        wamn-host  wamn.postgres.wal_position
53.321    1.776        wamn-host  wamn.postgres.commit
55.112    0.703        wamn-host  wamn.postgres.clear_statement_cache
60.029    0.694        wamn-host  wamn.edge.body
```

One trace holds 6 edge spans and 23 host spans, 14 of them database round trips (F). This request came after an idle time, so three of the four connection checkouts pinged the connection (I, from `crates/postgres/src/checkout.rs::build_pool` and `pool.rs::POOL_PING_IDLE_TIME`).

## Network (section 6c)

Twenty `HEAD` requests to `https://dkk.wamn.dev/inventory/wamn-inventory/api/health` on one reused HTTP/2 connection, then twenty on new connections, from the agent machine at 01:13:30 to 01:13:34. All replied 204 over HTTP/2. Times are curl's own write-out fields in ms (F, `net/reused.tsv`, `net/new.tsv`):

| Request | Reused: DNS | connect | TLS | first byte | total | New: DNS | connect | TLS | first byte | total |
|---|---|---|---|---|---|---|---|---|---|---|
| 1 | 16.8 | 42.7 | 75.9 | 132.5 | 132.6 | 19.0 | 42.2 | 79.9 | 134.3 | 134.3 |
| 2 | 0 | 0 | 0 | 53.1 | 53.1 | 17.3 | 43.6 | 79.4 | 132.0 | 132.1 |
| 3 | 0 | 0 | 0 | 52.8 | 52.9 | 17.7 | 42.5 | 77.7 | 129.3 | 129.4 |
| 4 | 0 | 0 | 0 | 46.9 | 47.0 | 15.3 | 39.9 | 74.7 | 132.6 | 132.7 |
| 5 | 0 | 0 | 0 | 51.7 | 51.8 | 19.4 | 43.3 | 77.8 | 130.4 | 130.4 |
| 6 | 0 | 0 | 0 | 48.0 | 48.0 | 15.3 | 38.9 | 73.9 | 127.9 | 128.0 |
| 7 | 0 | 0 | 0 | 44.8 | 44.8 | 16.9 | 42.7 | 74.5 | 132.4 | 132.5 |
| 8 | 0 | 0 | 0 | 51.9 | 52.0 | 18.1 | 42.0 | 76.9 | 143.0 | 143.1 |
| 9 | 0 | 0 | 0 | 49.9 | 50.0 | 17.6 | 41.5 | 78.8 | 133.2 | 133.3 |
| 10 | 0 | 0 | 0 | 48.9 | 49.0 | 22.8 | 63.8 | 97.6 | 153.6 | 153.7 |
| 11 | 0 | 0 | 0 | 47.7 | 47.8 | 14.6 | 38.0 | 70.2 | 120.2 | 120.3 |
| 12 | 0 | 0 | 0 | 49.9 | 50.0 | 20.7 | 44.1 | 81.5 | 139.0 | 139.1 |
| 13 | 0 | 0 | 0 | 51.8 | 51.8 | 16.5 | 41.8 | 79.6 | 133.9 | 134.0 |
| 14 | 0 | 0 | 0 | 48.2 | 48.3 | 16.6 | 41.4 | 75.6 | 129.3 | 129.4 |
| 15 | 0 | 0 | 0 | 47.6 | 47.7 | 19.1 | 44.9 | 77.4 | 133.2 | 133.3 |
| 16 | 0 | 0 | 0 | 49.8 | 49.9 | 16.7 | 40.9 | 77.2 | 131.5 | 131.6 |
| 17 | 0 | 0 | 0 | 46.9 | 46.9 | 17.0 | 39.1 | 72.8 | 129.0 | 129.1 |
| 18 | 0 | 0 | 0 | 45.8 | 45.9 | 17.1 | 41.0 | 78.8 | 131.1 | 131.2 |
| 19 | 0 | 0 | 0 | 47.9 | 48.0 | 17.6 | 40.3 | 71.7 | 134.2 | 134.3 |
| 20 | 0 | 0 | 0 | 47.8 | 47.9 | 15.6 | 37.6 | 67.1 | 116.4 | 116.5 |

The curl times are cumulative from the start of each request (F, curl manual). On a reused connection, a request takes 44.8 to 53.1 ms (F). A new connection adds DNS (about 17 ms), TCP (about 24 ms) and TLS (about 35 ms) (I, from the differences). It takes 116 to 154 ms in total (F).

The health route answers `HEAD` with 204 and `GET` with 404 (F, `net/get404`). The first set used `GET`. I kept that set and ran the timing again with `HEAD` (decision 7).

## Run 3 (section 6d)

Window: 2026-12-09T01:14:30Z to 01:35:33Z (F, `run3/run.txt`).
Configuration: `long.yaml` from `inv-bench` `284987a6f`, HTTP/2 with a stream limit of 100, 1 client (F, `run3/config.yaml`).
The statement statistics reset ran at 01:14:24.317Z. The agent signed in at 01:14:25Z (F, `run3/statements-reset.txt`, `run3/login.txt`).
The app held 501 rows, so the bench lowered the worker maximum from 512 to 501 (F).

| Burst | Window (UTC) | Break step | Rule | Workers held |
|---|---|---|---|---|
| 60 s | 01:14:32 to 01:15:32 | none, ended at 32 workers | none | none |
| 180 s | 01:16:02 to 01:19:02 | step 7, 64 workers | throughput gain | 16 |
| 300 s | 01:19:32 to 01:24:32 | step 7, 64 workers | throughput gain | 16 |
| 600 s | 01:25:02 to 01:35:03 | step 10, 501 workers | p95 | 128, client capped |

Step table (F, `run3/report.json`), latency in ms. "Capped" is the bench's `client_capped`, here always for the reason `stream limit`:

```text
burst step workers in_flight completed req/s  p50     p95     p99     capped
1     1    1       1         105       10.5   94.1    104.9   124.0   no
1     2    2       2         210       21.0   93.0    116.0   144.5   no
1     3    4       4         405       40.5   94.0    129.0   200.0   no
1     4    8       8         669       66.9   109.7   183.9   237.7   no
1     5    16      16        948       94.8   153.4   252.2   347.5   no
1     6    32      32        1054      102.6  302.3   403.7   452.5   no
2     1    1       1         81        8.1    116.4   171.2   213.7   no
2     2    2       2         194       19.4   100.6   131.3   162.1   no
2     3    4       4         424       42.4   92.4    115.1   131.1   no
2     4    8       8         776       77.6   99.6    143.0   159.6   no
2     5    16      16        921       92.1   156.2   298.7   377.2   no
2     6    32      32        929       92.9   313.7   524.9   710.2   no
2     7    64      64        886       88.6   718.9   888.6   934.9   no
2     8-18 16      16        per step  86.9-104.1  146.7-174.2  222.3-630.9  259.8-684.7  no
3     1    1       1         102       10.2   95.8    106.5   125.9   no
3     2    2       2         214       21.4   92.7    111.1   119.9   no
3     3    4       4         418       41.8   92.2    128.0   163.9   no
3     4    8       8         756       75.6   99.7    152.9   219.8   no
3     5    16      16        1018      101.8  149.0   229.0   303.5   no
3     6    32      32        1046      104.6  296.4   388.4   412.8   no
3     7    64      64        1075      107.5  587.4   721.9   760.5   no
3     8-30 16      16        per step  86.8-106.4  143.4-174.1  222.7-520.1  257.9-556.3  no
4     1    1       1         95        9.5    96.8    134.8   420.9   no
4     2    2       2         214       21.4   91.9    108.3   117.7   no
4     3    4       4         420       42.0   92.1    121.5   167.5   no
4     4    8       8         770       77.0   98.4    143.3   175.1   no
4     5    16      16        1001      100.1  150.3   253.3   313.1   no
4     6    32      32        957       95.7   317.0   481.4   628.4   no
4     7    64      64        1017      101.7  621.7   754.0   929.2   no
4     8    128     128       1050      105.0  1190.1  1361.1  1422.6  yes
4     9    256     256       1058      105.8  2331.3  2552.3  2587.9  yes
4     10   501     501       1041      104.1  4701.7  5104.6  5150.3  yes
4     11-60 128    128       per step  94.7-108.3  1169.8-1374.9  1325.8-1963.3  1368.6-2021.4  yes
```

The held step ranges include the drain step after the break (F).

### Run 3 beside run 2

| | Run 2 | Run 3 |
|---|---|---|
| Database | 500m request, 1Gi | the same |
| Numbering | one row lock per counter, `platform.bump_counter` updates `platform.number_counter` | a sequence per counter, no row lock |
| Break step and rule | step 7, 64 workers, throughput gain, bursts 2 to 4 | step 7, 64 workers, throughput gain, bursts 2 and 3, and step 10, 501 workers, p95, burst 4 |
| Workers held | 16 | 16 in bursts 2 and 3, and 128 in burst 4, client capped |
| Highest replies per second at the 16-worker hold | 79.1, burst 2 step 8 | 106.4, burst 3 step 25 |
| p50, p95, p99 of that step | 182.7, 721.9, 1079.6 ms | 146.2, 228.5, 268.6 ms |
| Highest replies per second of an uncapped step | 79.1 | 107.5, 64 workers, burst 3 step 7 |
| 8-worker step, longest burst | 65.6 per second, p50 115.2 ms | 77.0 per second, p50 98.4 ms |
| Highest in flight | 64 | 501 |
| Client capped steps | 0 | 53, all in burst 4 from 128 workers |
| Refusals, unknown results, transport errors | 0, 0, 0 | 0, 0, 0 |
| Replies | 77582 | 104030 |
| Write share | 62 percent | 70 percent |
| Adjustments | 9595 | 31200 |

(F, `run2/report.json`, `run3/report.json`.)

- At the same 16-worker hold, run 3 sent 34 percent more replies per second (F). Its p95 was under a third of the run 2 p95 (F).
- The bench adjust fix of lane C worked. Adjustments are 30 percent of replies again, as in run 1 (F).
- So run 3 has more writes than run 2. For the same mix, its higher rate is a lower bound (I).
- From 128 workers on, the bench has more than 100 requests open on its one HTTP/2 connection. The stream limit then holds requests in the client (F, `cap_reason`).
- Burst 4 held 128 workers while client capped. So the block's rule required one more run with more clients, see [Run 3 with 8 clients](#run-3-with-8-clients).

### The number statement at every worker count

The third guest statement of every write is `SELECT platform.bump_counter($1::text::uuid, $2, $3)` (F, `packages/crates/guest/src/postgres_statements/numbering.rs::counter_value`). Host span `wamn.postgres` in ms (F, `otel/r3/number.out`, run 2 from `otel/spans2.db`, the 8-client run from `otel/r3c8/stage8.out`):

| Workers | Run 2 count | Run 2 p50 | Run 2 mean | Run 2 p95 | Run 3 count | Run 3 p50 | Run 3 mean | Run 3 p95 | 8 clients count | 8 clients p50 | 8 clients mean | 8 clients p95 |
|---|---|---|---|---|---|---|---|---|---|---|---|---|
| 1 | 24 | 3.01 | 3.18 | 4.34 | 25 | 1.67 | 1.65 | 1.83 | 33 | 1.66 | 1.69 | 2.14 |
| 2 | 49 | 3.22 | 3.62 | 6.02 | 44 | 1.56 | 1.63 | 2.29 | 56 | 1.62 | 1.72 | 2.49 |
| 4 | 85 | 3.14 | 4.70 | 12.27 | 123 | 1.65 | 1.87 | 3.46 | 112 | 1.61 | 1.72 | 2.45 |
| 8 | 153 | 6.10 | 11.73 | 37.02 | 193 | 1.97 | 2.54 | 5.33 | 166 | 2.07 | 2.59 | 5.37 |
| 16 | 4076 | 91.79 | 132.02 | 387.87 | 2428 | 4.24 | 5.19 | 12.14 | 4615 | 4.34 | 5.32 | 12.60 |
| 32 | 201 | 174.60 | 272.04 | 872.94 | 270 | 6.29 | 8.10 | 22.67 | 264 | 7.51 | 8.48 | 17.78 |
| 64 | 153 | 179.61 | 273.64 | 920.37 | 224 | 6.63 | 7.47 | 15.81 | 1603 | 6.81 | 7.97 | 17.49 |
| 128 | none | | | | 3586 | 6.59 | 7.57 | 16.24 | 79 | 6.62 | 7.14 | 12.44 |
| 256 | none | | | | 78 | 5.56 | 7.31 | 20.20 | 77 | 7.88 | 8.44 | 17.33 |
| 501 | none | | | | 87 | 6.40 | 7.49 | 13.86 | none | | | |

On the server, `platform.bump_counter` ran 72854 times (F, `run3/statements.tsv`). Each call took 0.081 ms planning and 0.908 ms execution, as a run mean (F). Its nested sequence lookup took 0.54 ms (F). The number statement is no longer a queue: at 16 workers its p50 fell from 91.8 ms to 4.2 ms (F).

`inv_trx.number` has the constraint `inv_trx_number_key UNIQUE` (F, `packages/apps/wamn_inventory/migrations/0001_initial.sql:245`). The run committed 72854 writes that each took a new number, with no refusal and no error (F, `run3/report.json`, `run3/statements.tsv`). So no new number repeated an old one or another new one (I, from the constraint). The bench's first posting at 01:14:32Z was the first new number after the move, so no posting by hand was made (F).

## Run 3 with 8 clients

Run 3 was client capped in burst 4 before its break. So the block's rule required one more run with more clients, and no third run.
The second run used `long.yaml` with `clients: 8` and no other change (F, `run3-clients8/long-clients-8.yaml`).
It ran with no second statistics reset, because the block allows one reset (decision D14).
Window: 2026-12-09T01:36:11Z to 01:56:43Z. The bench exited 0 at 01:57:13Z (F, `run3-clients8/run.txt`).

| Burst | Window (UTC) | Break step | Rule | Workers held |
|---|---|---|---|---|
| 60 s | 01:36:11 to 01:37:11 | none, ended at 32 workers | none | none |
| 180 s | 01:37:41 to 01:40:42 | step 7, 64 workers | throughput gain | 16 |
| 300 s | 01:41:12 to 01:46:12 | step 9, 256 workers | throughput gain and p95 | 64 |
| 600 s | 01:46:42 to 01:56:43 | step 7, 64 workers | throughput gain | 16 |

Step table (F, `run3-clients8/report.json`), latency in ms. No step was client capped:

```text
burst step  workers in_flight completed req/s       p50           p95           p99
1     1     1       1         101       10.1        97.8          107.9         132.5
1     2     2       2         221       22.1        88.4          107.0         120.9
1     3     4       4         442       44.2        89.8          107.1         126.8
1     4     8       8         730       73.0        100.9         168.4         233.7
1     5     16      16        821       82.1        180.2         325.6         396.6
1     6     32      32        902       88.0        354.6         487.8         534.7
2     1     1       1         100       10.0        95.9          118.7         182.3
2     2     2       2         215       21.5        91.1          116.2         132.9
2     3     4       4         413       41.3        92.9          123.8         151.9
2     4     8       8         796       79.6        96.2          135.8         162.8
2     5     16      16        1011      101.1       149.6         252.2         304.9
2     6     32      32        1052      105.2       293.8         410.2         490.3
2     7     64      64        1015      101.5       614.3         766.9         847.8
2     8-18  16      16        per step  90.5-104.4  147.8-166.9   220.5-576.0   261.5-664.5
3     1     1       1         99        9.9         97.3          127.1         236.4
3     2     2       2         191       19.1        92.9          119.8         155.4
3     3     4       4         424       42.4        91.2          123.8         148.3
3     4     8       8         709       70.9        99.4          155.5         199.8
3     5     16      16        894       89.4        160.6         308.0         412.9
3     6     32      32        940       94.0        323.9         449.2         524.6
3     7     64      64        1008      100.8       597.8         904.9         1484.7
3     8     128     128       1048      104.8       1182.4        1383.0        1431.7
3     9     256     256       1017      101.7       2428.3        2696.4        2761.5
3     10-30 64      64        per step  90.2-102.8  604.7-671.0   709.1-2572.8  737.5-2628.7
4     1     1       1         101       10.1        97.4          111.5         116.9
4     2     2       2         217       21.7        90.8          112.6         129.1
4     3     4       4         424       42.4        91.8          118.8         131.2
4     4     8       8         779       77.9        97.6          140.6         164.7
4     5     16      16        977       97.7        156.1         239.8         283.2
4     6     32      32        983       98.3        309.8         432.9         515.1
4     7     64      64        1010      101.0       623.0         751.8         814.7
4     8-60  16      16        per step  87.5-105.0  145.6-170.5   217.6-643.0   253.3-715.0
```

Totals: 102097 replies, 0 refusals, 0 unknown results, 1 transport error at burst 4 step 46 (16 workers) (F).
The bench records no cause for a transport error, so the cause of this one is not known (F, the step has `transport_error_kinds: null`).

- With 8 clients, no step was client capped (F). From 16 workers up, the rate still stayed at 100 to 105 replies per second (F). So the limit of run 3 is in the platform, not in the bench (I).
- The 128-worker step gave 104.8 replies per second at p50 1182 ms (F). The capped run 3 step gave 105.0 at 1190 ms, the same (F). So the stream limit did not change the result of run 3 (I).
- Pods: no restart (F, `before.txt` and `after.txt` equal). The database pod reached 1536m CPU at 01:39:09Z, and the host pod 727m at 01:43:02Z (F, `run3-clients8/top-pods.txt`).
- After the run: three nodes Ready, NATS 3 of 3, health 204 over HTTP/2 (F, `run3-clients8/after.txt`).

### Server time per worker count

The 5 s snapshots of `pg_stat_statements` give the server time inside each step window (F, `run3-clients8/snap.tsv`, `otel/r3/snap.sql`).
Means in ms per call, summed over all steps at one worker count:

| Workers | `current.sql` plan | `current.sql` exec | `move plan.sql` plan | `move plan.sql` exec | `move post.sql` plan | `move post.sql` exec | `bump_counter` plan | `bump_counter` exec |
|---|---|---|---|---|---|---|---|---|
| 1 | 8.16 | 0.19 | 1.21 | 0.47 | 0.68 | 2.11 | 0.04 | 0.28 |
| 2 | 10.98 | 0.13 | 1.46 | 0.60 | 0.84 | 2.91 | 0.03 | 0.31 |
| 4 | 10.39 | 0.13 | 1.79 | 0.80 | 0.94 | 2.89 | 0.04 | 0.32 |
| 8 | 17.61 | 0.22 | 2.89 | 1.24 | 1.40 | 5.28 | 0.05 | 0.44 |
| 16 | 57.75 | 0.69 | 8.17 | 3.81 | 3.39 | 17.00 | 0.08 | 0.79 |
| 32 | 99.78 | 1.13 | 13.14 | 6.16 | 5.05 | 29.74 | 0.08 | 1.14 |
| 64 | 103.71 | 1.44 | 13.95 | 7.25 | 5.58 | 32.43 | 0.09 | 1.09 |
| 128 | 95.08 | 1.27 | 12.73 | 6.93 | 4.77 | 29.49 | 0.06 | 0.83 |
| 256 | 98.38 | 1.14 | 12.65 | 7.14 | 6.03 | 31.12 | 0.12 | 1.09 |

- With one worker, `current.sql` spends 8 ms planning and 0.19 ms executing (F). Planning time grows 12 times from 1 to 64 workers while the database node is at full CPU (F). So planning is the largest server cost of a read, and CPU is short at the hold (I). Bead `wamn-kx5cb`.
- `move post.sql` execution grows from 2.1 ms to 32 ms (F). Its wait events show `WALWrite` and `WalSync` in up to 1 of about 10 active sessions (F, wait events below). So most of the growth is CPU, not the disk (I).

## Pods and health (section 6d)

- No pod restarted during run 3 or the 8-client run. The restart counts in `before.txt` and `after.txt` are equal, and the 30 s pod watch reported no change (F, `run3/before.txt`, `run3/after.txt`, `r3-watch.sh` output).
- After run 3: three nodes Ready, NATS 3 of 3, health 204 over HTTP/2 (F, `run3/after.txt`).
- Highest CPU and memory per pod in the 10 s samples of run 3 (F, `run3/top-pods.txt`):

| Pod | Node | Highest CPU | At | Highest memory |
|---|---|---|---|---|
| `dkk--prod/wamn-pg-8980fc3ca70ae258448ee563b29465f1-1` | `3zc7` | 1561m | 01:27:02 | 673Mi |
| `dkk--prod/hostgroup-…-746b5c7455-nbnls` | `b270` | 721m | 01:29:04 | 236Mi |
| `platform/wamn-nats-2` | | 201m | 01:26:40 | 107Mi |
| `hosts/wamn-edge-cd9d5bb48-hp2g4` | | 168m | 01:30:10 | 18Mi |
| `platform/wamn-nats-0` | | 164m | 01:35:10 | 116Mi |
| `dkk--prod/wamn-cdc-…-hjvzr` | `gsz4` | 91m | 01:30:10 | 2Mi |
| `platform/otel-collector-…-rl5tw` | | 53m | 01:30:32 | 188Mi |

- The nodes are `e2-standard-2` with 1930m allocatable CPU each (F, `kubectl get nodes`). At about 01:40Z the 8-client run held 16 workers. Then node `3zc7`, which holds the database, used 1934m, 100 percent (F, `kubectl top nodes`).
- The database pod requests 500m CPU and has no CPU limit, and a 1Gi memory limit (F). So the database can use all free CPU of its node, and the node is full at the hold (I).
- Database memory stayed under its 1Gi limit, at most 673Mi (F).

## Round trips per read and per write

A round trip is one message batch from the host to the database and its reply.
The host sends each span below as one round trip (F, `/var/tmp/wamn-rt/map-spans.md`). A read-only codex review mapped the spans to the source and to the statement texts.
If the pooled connection was idle for a time, the connection check (`wamn.postgres.ping`) adds one trip (lane "pool ping").
If the grants cache misses, the grants read adds trips (lane "grants cache"). At 16 workers no request had a ping or an auth query in its trace (F, `otel/r3/r3.out`).

| Order | Span | Batch | Read | Write |
|---|---|---|---|---|
| 1 | `wamn.postgres.bind_identity` | `BEGIN`, `platform.tx_identity` insert, `SET TRANSACTION READ ONLY` for a read, three `set_config`, the causation message for a write | 1 | 1 |
| 2 | `wamn.postgres.write_log.claim` | `platform.write_log` insert | 0 | 1 |
| 3 | `wamn.postgres.prepare_statement` | prepare of one guest statement | 1 | 4 |
| 4 | `wamn.postgres` (execute part) | bind and execute of one guest statement | 1 | 4 |
| 5 | `wamn.postgres.check_transaction_identity` | `pg_current_xact_id` after each guest statement | 1 | 4 |
| 6 | `wamn.postgres.wal_position` | `pg_current_wal_lsn` for a read | 1 | 0 |
| 7 | `wamn.postgres.commit` | identity check, `SET LOCAL`, `platform.write_log` result update for a write, `COMMIT`, then the `RESET` statements and `DEALLOCATE ALL` in the same batch | 1 | 1 |
| 8 | `wamn.postgres.clear_statement_cache` | SQLx `clear_cached_statements`, protocol Close messages that `pg_stat_statements` does not count | 1 | 1 |
| | Total | | 7 | 16 |

The four guest statements of a write are, in order: `plan.sql` of the operation, the number sequence lookup, `platform.bump_counter`, and `post.sql` (F, `packages/crates/guest/src/postgres_statements/numbering.rs`, `packages/apps/wamn_inventory/command/inventory/*/`).
The read has one guest statement, `current.sql` (F).

- At 1 worker, a trip with little server work took 0.5 to 0.8 ms on the host (F, host means, run 3). Examples: `clear_statement_cache` 0.55 ms, `check_transaction_identity` 0.65 to 0.80 ms. This is the network and driver cost of one trip inside the cluster (I).
- So the 16 trips of a write cost about 9 to 13 ms at 1 worker before any server work (I). The 7 trips of a read cost about 4 to 6 ms (I).
- At 16 workers the same light trips took 2.0 to 3.0 ms (F). The database node was at full CPU, so each trip waits for CPU on the server (I).

## Stage tables

A stage table follows one request from the bench to the database and back.
Each column is a worker count and a request class, read or write. Values are mean ms per request, except the three p50 rows at the top.
The edge and host rows come from the traces (F, `otel/r3c8/spans.db`, `otel/r3/spans.db`). The bench p50 is the count-weighted p50 of the bench steps at that worker count (F, `report.json`).
The row `outside_edge_p50` is the bench p50 minus the p50 of the edge root span. It holds the network, the Google load balancer and the bench client (I).
Indented names in the table below are parts of the row above them:

- `edge_mean` is `wamn.edge.forward`. Its parts are `edge_session`, `edge_connect`, `edge_to_host_and_back` (first byte minus the host span), `edge_body` and `edge_other`.
- `host_request` is the host `GET` or `POST` span. Its parts are `host_outside_operation` and `operation` (`wamn.operation.http`).
- The parts of `operation` run from `connection_wait` (acquire minus ping) to `operation_unexplained`.
- The parts of `component_invoke` are `guest_execute_and_rows`, `guest_prepare`, `check_identity` and `guest_code_unexplained`.

### Run 3 with 8 clients: 1 worker and the held counts 16 and 64

Server times in the trip tables come from the 5 s snapshots of the same run (decision 12).

|         stage          | 0001 read | 0001 write | 0016 read | 0016 write | 0064 read | 0064 write |
|------------------------|----------:|-----------:|----------:|-----------:|----------:|-----------:|
| bench_p50              | 89.47     | 98.7       | 148.11    | 156.39     | 623.31    | 633.03     |
| edge_p50               | 21.75     | 30.99      | 90.78     | 102.36     | 569.57    | 573.33     |
| outside_edge_p50       | 67.72     | 67.71      | 57.33     | 54.03      | 53.73     | 59.7       |
| edge_mean              | 24.01     | 33.4       | 98.46     | 110.74     | 582.63    | 590.31     |
| edge_session           | 0.02      | 0.01       | 0.03      | 0.03       | 0.03      | 0.03       |
| edge_connect           | 2.12      | 2.26       | 5.54      | 5.5        | 7.07      | 7.63       |
| edge_to_host_and_back  | 1.16      | 1.34       | 2.39      | 2.74       | 3.65      | 3.51       |
| edge_body              | 0.52      | 0.7        | 1.21      | 1.33       | 1.59      | 1.66       |
| edge_other             | 0.13      | 0.14       | 0.26      | 0.29       | 0.25      | 0.31       |
| host_request           | 20.05     | 28.93      | 89.02     | 100.84     | 570.03    | 577.17     |
| host_outside_operation | 1.13      | 2.37       | 2.17      | 3.3        | 2.77      | 4.28       |
| operation              | 18.92     | 26.57      | 86.85     | 97.54      | 567.26    | 572.89     |
| connection_wait        | 0.24      | 0.26       | 0.4       | 0.41       | 414.69    | 410.61     |
| ping                   | 0.75      | 0.9        | 0.0       | 0.0        | 0.0       | 0.0        |
| permissions            | 0.01      | 0.01       | 0.02      | 0.02       | 0.29      | 0.16       |
| auth_queries           | 0.0       | 0.0        | 0.0       | 0.01       | 0.04      | 0.06       |
| bind_identity          | 1.21      | 1.3        | 3.13      | 3.35       | 3.71      | 3.91       |
| write_log_claim        | 0.0       | 1.59       | 0.0       | 5.34       | 0.0       | 8.73       |
| component_start        | 0.25      | 0.3        | 0.35      | 0.33       | 0.4       | 0.37       |
| component_invoke       | 12.34     | 17.56      | 72.03     | 74.98      | 129.1     | 126.34     |
| guest_execute_and_rows | 9.56      | 9.92       | 63.66     | 48.17      | 114.41    | 83.53      |
| guest_prepare          | 1.62      | 3.88       | 4.56      | 13.09      | 7.33      | 19.62      |
| check_identity         | 0.79      | 2.76       | 3.11      | 11.84      | 6.18      | 20.61      |
| guest_code_unexplained | 0.37      | 1.0        | 0.71      | 1.87       | 1.18      | 2.57       |
| wal_position           | 1.34      | 0.0        | 4.09      | 0.0        | 7.15      | 0.0        |
| commit                 | 1.25      | 3.18       | 3.11      | 9.6        | 5.09      | 17.13      |
| clear_statement_cache  | 0.52      | 0.6        | 2.26      | 2.32       | 3.85      | 4.21       |
| operation_unexplained  | 1.0       | 0.87       | 1.46      | 1.18       | 2.94      | 1.35       |

Requests in the traces per column: 1 worker 23 reads and 33 writes, 16 workers 1889 and 4615, 64 workers 699 and 1603 (F).

Each database round trip: host span mean per call, beside the server's mean planning and execution time at the same worker count.
`trip_ms` is the host span minus the server time. It holds the network, the SQLx client and the server work outside planning and execution (I).
A span with no server time sends no statement that `pg_stat_statements` counts, for example a guest `prepare_statement` or `clear_statement_cache`. Its whole host time is in `trip_ms`.
`wamn.postgres` is the whole guest statement here. The next table splits it by position.

| workers | class |                   span                   | per_request | host_mean_ms | server_plan_ms | server_exec_ms | trip_ms |
|--------:|-------|------------------------------------------|------------:|-------------:|---------------:|---------------:|--------:|
| 1       | read  | wamn.auth.permissions                    | 1.0         | 0.01         | NULL           | NULL           | 0.01    |
| 1       | read  | wamn.postgres                            | 1.0         | 11.182       | NULL           | NULL           | 11.182  |
| 1       | read  | wamn.postgres.acquire                    | 1.0         | 0.994        | NULL           | NULL           | 0.994   |
| 1       | read  | wamn.postgres.bind_identity              | 1.0         | 1.209        | 0.056          | 0.161          | 0.992   |
| 1       | read  | wamn.postgres.check_transaction_identity | 1.0         | 0.789        | 0.019          | 0.007          | 0.763   |
| 1       | read  | wamn.postgres.clear_statement_cache      | 1.0         | 0.518        | NULL           | NULL           | 0.518   |
| 1       | read  | wamn.postgres.commit                     | 1.0         | 1.254        | 0.071          | 0.176          | 1.006   |
| 1       | read  | wamn.postgres.ping                       | 1.0         | 0.751        | NULL           | NULL           | 0.751   |
| 1       | read  | wamn.postgres.prepare_statement          | 1.0         | 1.619        | NULL           | NULL           | 1.619   |
| 1       | read  | wamn.postgres.wal_position               | 1.0         | 1.343        | 0.03           | 0.01           | 1.303   |
| 1       | write | wamn.auth.permissions                    | 1.0         | 0.01         | NULL           | NULL           | 0.01    |
| 1       | write | wamn.postgres                            | 4.0         | 3.451        | NULL           | NULL           | 3.451   |
| 1       | write | wamn.postgres.acquire                    | 1.0         | 1.166        | NULL           | NULL           | 1.166   |
| 1       | write | wamn.postgres.bind_identity              | 1.0         | 1.296        | 0.065          | 0.166          | 1.065   |
| 1       | write | wamn.postgres.check_transaction_identity | 4.0         | 0.69         | 0.019          | 0.007          | 0.664   |
| 1       | write | wamn.postgres.clear_statement_cache      | 1.0         | 0.602        | NULL           | NULL           | 0.602   |
| 1       | write | wamn.postgres.commit                     | 1.0         | 3.176        | 0.21           | 0.282          | 2.685   |
| 1       | write | wamn.postgres.ping                       | 1.0         | 0.901        | NULL           | NULL           | 0.901   |
| 1       | write | wamn.postgres.prepare_statement          | 4.0         | 0.97         | NULL           | NULL           | 0.97    |
| 1       | write | wamn.postgres.write_log.claim            | 1.0         | 1.586        | 0.05           | 0.143          | 1.394   |
| 16      | read  | wamn.auth.env.query                      | 0.0         | 4.136        | NULL           | NULL           | 4.136   |
| 16      | read  | wamn.auth.permissions                    | 1.0         | 0.018        | NULL           | NULL           | 0.018   |
| 16      | read  | wamn.auth.subject.query                  | 0.0         | 3.536        | NULL           | NULL           | 3.536   |
| 16      | read  | wamn.postgres                            | 1.0         | 68.216       | NULL           | NULL           | 68.216  |
| 16      | read  | wamn.postgres.acquire                    | 1.0         | 0.403        | NULL           | NULL           | 0.403   |
| 16      | read  | wamn.postgres.bind_identity              | 1.0         | 3.127        | 0.096          | 0.263          | 2.768   |
| 16      | read  | wamn.postgres.check_transaction_identity | 1.0         | 3.108        | 0.043          | 0.017          | 3.048   |
| 16      | read  | wamn.postgres.clear_statement_cache      | 1.0         | 2.257        | NULL           | NULL           | 2.257   |
| 16      | read  | wamn.postgres.commit                     | 1.0         | 3.11         | 0.148          | 0.397          | 2.564   |
| 16      | read  | wamn.postgres.ping                       | 0.0         | 0.602        | NULL           | NULL           | 0.602   |
| 16      | read  | wamn.postgres.prepare_statement          | 1.0         | 4.559        | NULL           | NULL           | 4.559   |
| 16      | read  | wamn.postgres.wal_position               | 1.0         | 4.086        | 0.038          | 0.013          | 4.035   |
| 16      | write | wamn.auth.env.query                      | 0.0         | 8.535        | NULL           | NULL           | 8.535   |
| 16      | write | wamn.auth.perm.query                     | 0.0         | 1.798        | NULL           | NULL           | 1.798   |
| 16      | write | wamn.auth.permissions                    | 1.0         | 0.022        | NULL           | NULL           | 0.022   |
| 16      | write | wamn.auth.subject.query                  | 0.0         | 2.292        | NULL           | NULL           | 2.292   |
| 16      | write | wamn.postgres                            | 4.0         | 15.314       | NULL           | NULL           | 15.314  |
| 16      | write | wamn.postgres.acquire                    | 1.0         | 0.414        | NULL           | NULL           | 0.414   |
| 16      | write | wamn.postgres.bind_identity              | 1.0         | 3.351        | 0.128          | 0.275          | 2.948   |
| 16      | write | wamn.postgres.check_transaction_identity | 4.0         | 2.961        | 0.043          | 0.017          | 2.9     |
| 16      | write | wamn.postgres.clear_statement_cache      | 1.0         | 2.319        | NULL           | NULL           | 2.319   |
| 16      | write | wamn.postgres.commit                     | 1.0         | 9.598        | 0.535          | 0.773          | 8.29    |
| 16      | write | wamn.postgres.ping                       | 0.0         | 1.425        | NULL           | NULL           | 1.425   |
| 16      | write | wamn.postgres.prepare_statement          | 4.0         | 3.271        | NULL           | NULL           | 3.271   |
| 16      | write | wamn.postgres.write_log.claim            | 1.0         | 5.343        | 0.085          | 0.295          | 4.964   |
| 64      | read  | wamn.auth.env.query                      | 0.01        | 5.144        | NULL           | NULL           | 5.144   |
| 64      | read  | wamn.auth.permissions                    | 1.0         | 0.288        | NULL           | NULL           | 0.288   |
| 64      | read  | wamn.postgres                            | 1.0         | 121.741      | NULL           | NULL           | 121.741 |
| 64      | read  | wamn.postgres.acquire                    | 1.01        | 411.748      | NULL           | NULL           | 411.748 |
| 64      | read  | wamn.postgres.bind_identity              | 1.0         | 3.71         | 0.128          | 0.415          | 3.167   |
| 64      | read  | wamn.postgres.check_transaction_identity | 1.0         | 6.18         | 0.062          | 0.025          | 6.093   |
| 64      | read  | wamn.postgres.clear_statement_cache      | 1.0         | 3.853        | NULL           | NULL           | 3.853   |
| 64      | read  | wamn.postgres.commit                     | 1.0         | 5.092        | 0.196          | 0.579          | 4.318   |
| 64      | read  | wamn.postgres.prepare_statement          | 1.0         | 7.333        | NULL           | NULL           | 7.333   |
| 64      | read  | wamn.postgres.wal_position               | 1.0         | 7.153        | 0.063          | 0.017          | 7.074   |
| 64      | write | wamn.auth.env.query                      | 0.01        | 6.788        | NULL           | NULL           | 6.788   |
| 64      | write | wamn.auth.perm.query                     | 0.0         | 3.867        | NULL           | NULL           | 3.867   |
| 64      | write | wamn.auth.permissions                    | 1.0         | 0.163        | NULL           | NULL           | 0.163   |
| 64      | write | wamn.auth.subject.query                  | 0.0         | 0.966        | NULL           | NULL           | 0.966   |
| 64      | write | wamn.postgres                            | 4.0         | 25.789       | NULL           | NULL           | 25.789  |
| 64      | write | wamn.postgres.acquire                    | 1.01        | 406.306      | NULL           | NULL           | 406.306 |
| 64      | write | wamn.postgres.bind_identity              | 1.0         | 3.908        | 0.177          | 0.45           | 3.282   |
| 64      | write | wamn.postgres.check_transaction_identity | 4.0         | 5.153        | 0.062          | 0.025          | 5.067   |
| 64      | write | wamn.postgres.clear_statement_cache      | 1.0         | 4.214        | NULL           | NULL           | 4.214   |
| 64      | write | wamn.postgres.commit                     | 1.0         | 17.129       | 0.819          | 1.205          | 15.106  |
| 64      | write | wamn.postgres.configure_connection       | 0.0         | 22.523       | NULL           | NULL           | 22.523  |
| 64      | write | wamn.postgres.ping                       | 0.0         | 0.629        | NULL           | NULL           | 0.629   |
| 64      | write | wamn.postgres.prepare_statement          | 4.0         | 4.906        | NULL           | NULL           | 4.906   |
| 64      | write | wamn.postgres.write_log.claim            | 1.0         | 8.731        | 0.123          | 0.408          | 8.2     |

Each guest statement, by operation and position: host prepare and execute beside the server planning and execution.
`trips_ms` is the host total minus the server time. It covers two round trips, the prepare and the execute (I).
PostgreSQL plans a statement with parameters at the bind step, and the host prepare step does no planning. So the server planning time sits inside `host_execute_ms` (I, from the custom plans in section 2).

| workers |   op   | position |  n   |         label          | host_prepare_ms | host_execute_ms | host_total_ms | server_plan_ms | server_exec_ms | trips_ms |
|--------:|--------|---------:|-----:|------------------------|----------------:|----------------:|--------------:|---------------:|---------------:|---------:|
| 1       | adjust | 1        | 17   | adjust plan.sql        | 1.416           | 2.764           | 4.18          | 0.821          | 0.417          | 2.942    |
| 1       | adjust | 2        | 17   | number sequence lookup | 0.658           | 1.128           | 1.787         | 0.117          | 0.25           | 1.42     |
| 1       | adjust | 3        | 17   | platform.bump_counter  | 0.605           | 1.084           | 1.689         | 0.042          | 0.283          | 1.365    |
| 1       | adjust | 4        | 17   | adjust post.sql        | 1.125           | 4.919           | 6.044         | 0.701          | 2.313          | 3.029    |
| 1       | move   | 1        | 12   | move plan.sql          | 1.595           | 3.383           | 4.978         | 1.205          | 0.468          | 3.306    |
| 1       | move   | 2        | 12   | number sequence lookup | 0.69            | 1.199           | 1.89          | 0.117          | 0.25           | 1.523    |
| 1       | move   | 3        | 12   | platform.bump_counter  | 0.602           | 1.117           | 1.719         | 0.042          | 0.283          | 1.394    |
| 1       | move   | 4        | 12   | move post.sql          | 1.219           | 4.565           | 5.784         | 0.678          | 2.107          | 2.999    |
| 1       | read   | 1        | 23   | current.sql            | 1.619           | 9.562           | 11.182        | 8.164          | 0.185          | 2.832    |
| 1       | status | 1        | 4    | status_change plan.sql | 1.164           | 2.818           | 3.982         | 0.815          | 0.441          | 2.726    |
| 1       | status | 2        | 4    | number sequence lookup | 0.701           | 1.217           | 1.919         | 0.117          | 0.25           | 1.552    |
| 1       | status | 3        | 4    | platform.bump_counter  | 0.605           | 1.037           | 1.641         | 0.042          | 0.283          | 1.317    |
| 1       | status | 4        | 4    | status_change post.sql | 1.066           | 3.932           | 4.998         | 0.702          | 2.199          | 2.098    |
| 16      | adjust | 1        | 1990 | adjust plan.sql        | 4.655           | 12.998          | 17.653        | 4.246          | 3.106          | 10.301   |
| 16      | adjust | 2        | 1990 | number sequence lookup | 2.37            | 3.265           | 5.634         | 0.246          | 0.464          | 4.924    |
| 16      | adjust | 3        | 1990 | platform.bump_counter  | 2.109           | 3.184           | 5.293         | 0.075          | 0.787          | 4.43     |
| 16      | adjust | 4        | 1990 | adjust post.sql        | 3.774           | 26.258          | 30.032        | 3.5            | 17.504         | 9.028    |
| 16      | move   | 1        | 1964 | move plan.sql          | 5.172           | 18.48           | 23.652        | 8.165          | 3.805          | 11.682   |
| 16      | move   | 2        | 1964 | number sequence lookup | 2.44            | 3.301           | 5.74          | 0.246          | 0.464          | 5.03     |
| 16      | move   | 3        | 1964 | platform.bump_counter  | 2.149           | 3.246           | 5.396         | 0.075          | 0.787          | 4.533    |
| 16      | move   | 4        | 1964 | move post.sql          | 3.702           | 26.231          | 29.933        | 3.39           | 17.001         | 9.542    |
| 16      | read   | 1        | 1889 | current.sql            | 4.559           | 63.657          | 68.216        | 57.75          | 0.693          | 9.773    |
| 16      | status | 1        | 661  | status_change plan.sql | 4.401           | 13.221          | 17.622        | 4.432          | 3.141          | 10.05    |
| 16      | status | 2        | 661  | number sequence lookup | 2.436           | 3.287           | 5.724         | 0.246          | 0.464          | 5.014    |
| 16      | status | 3        | 661  | platform.bump_counter  | 2.051           | 3.142           | 5.193         | 0.075          | 0.787          | 4.331    |
| 16      | status | 4        | 661  | status_change post.sql | 3.608           | 26.779          | 30.388        | 3.564          | 17.836         | 8.988    |
| 64      | adjust | 1        | 654  | adjust plan.sql        | 6.771           | 21.446          | 28.217        | 7.22           | 5.515          | 15.481   |
| 64      | adjust | 2        | 654  | number sequence lookup | 3.712           | 5.085           | 8.796         | 0.299          | 0.644          | 7.853    |
| 64      | adjust | 3        | 654  | platform.bump_counter  | 3.303           | 4.672           | 7.975         | 0.094          | 1.088          | 6.793    |
| 64      | adjust | 4        | 654  | adjust post.sql        | 5.495           | 49.365          | 54.86         | 5.745          | 32.943         | 16.172   |
| 64      | move   | 1        | 717  | move plan.sql          | 7.945           | 30.569          | 38.514        | 13.946         | 7.253          | 17.315   |
| 64      | move   | 2        | 717  | number sequence lookup | 3.472           | 5.009           | 8.482         | 0.299          | 0.644          | 7.538    |
| 64      | move   | 3        | 717  | platform.bump_counter  | 3.281           | 4.814           | 8.095         | 0.094          | 1.088          | 6.913    |
| 64      | move   | 4        | 717  | move post.sql          | 5.495           | 47.117          | 52.612        | 5.581          | 32.433         | 14.598   |
| 64      | read   | 1        | 699  | current.sql            | 7.333           | 114.409         | 121.741       | 103.709        | 1.437          | 16.596   |
| 64      | status | 1        | 232  | status_change plan.sql | 7.009           | 21.203          | 28.212        | 7.362          | 5.621          | 15.229   |
| 64      | status | 2        | 232  | number sequence lookup | 3.495           | 4.958           | 8.453         | 0.299          | 0.644          | 7.509    |
| 64      | status | 3        | 232  | platform.bump_counter  | 3.088           | 4.485           | 7.573         | 0.094          | 1.088          | 6.392    |
| 64      | status | 4        | 232  | status_change post.sql | 5.235           | 48.949          | 54.184        | 5.441          | 33.21          | 15.533   |

What the 8-client tables show:

- At 1 worker, 68 ms of the bench p50 is outside the edge (F). A `HEAD` on a reused connection in section 6c took 45 to 53 ms (F). So most of the 68 ms is the network from the bench machine to the cluster (I).
- At 16 workers, the guest statements are most of the operation. A read spends 57.8 ms of its 68.2 ms `current.sql` span in server planning (F).
- At 64 workers, the connection wait is 410 to 415 ms of a 567 to 573 ms operation (F). A request holds its guest-sql connection for about 152 to 162 ms (I, operation minus wait).
- The guest-sql pool has 16 connections for each project (F, `crates/postgres/src/pool.rs:13`). 16 connections, each held for 0.157 s, allow about 102 requests per second (I). The measured rate is 100 to 105 (F).
- So the pool is where requests queue, and the hold time per request sets the rate. The hold time grows with load because the database node is at full CPU (I).
- The time that no span explains is small (F). It is 0.9 to 2.9 ms in `operation_unexplained`, 0.4 to 2.6 ms in `guest_code_unexplained` and 0.1 to 0.3 ms in `edge_other`.

### Run 3: 1 worker and the held counts 16 and 128

The traces are from run 3. Run 3 has no server time window of its own. So the server times beside them come from the 8-client snapshots at the same worker count (decision 15).
At 128 workers the bench was client capped. So `outside_edge_p50` at 128 workers also holds the queue in the bench client (F, `cap_reason`).
Requests in the traces per column: 1 worker 10 reads and 25 writes, 16 workers 1063 and 2428, 128 workers 1493 and 3586 (F).

|         stage          | 0001 read | 0001 write | 0016 read | 0016 write | 0128 read | 0128 write |
|------------------------|----------:|-----------:|----------:|-----------:|----------:|-----------:|
| bench_p50              | 91.93     | 101.56     | 150.47    | 154.53     | 1351.98   | 1261.9     |
| edge_p50               | 23.06     | 30.76      | 92.71     | 98.92      | 899.02    | 924.4      |
| outside_edge_p50       | 68.87     | 70.8       | 57.76     | 55.6       | 452.96    | 337.5      |
| edge_mean              | 25.44     | 32.4       | 100.42    | 108.86     | 914.14    | 940.25     |
| edge_session           | 0.04      | 0.02       | 0.03      | 0.04       | 0.03      | 0.03       |
| edge_connect           | 2.47      | 2.18       | 5.07      | 4.76       | 6.1       | 5.18       |
| edge_to_host_and_back  | 1.17      | 1.17       | 2.29      | 2.63       | 3.98      | 3.1        |
| edge_body              | 0.38      | 0.66       | 1.18      | 1.21       | 1.24      | 1.44       |
| edge_other             | 0.14      | 0.13       | 0.32      | 0.26       | 0.24      | 0.25       |
| host_request           | 21.23     | 28.25      | 91.55     | 99.97      | 902.55    | 930.25     |
| host_outside_operation | 1.38      | 3.19       | 2.22      | 3.49       | 2.49      | 4.42       |
| operation              | 19.85     | 25.06      | 89.33     | 96.48      | 900.05    | 925.83     |
| connection_wait        | 0.32      | 0.26       | 0.43      | 0.51       | 751.99    | 766.35     |
| ping                   | 0.75      | 0.37       | 0.0       | 0.0        | 0.0       | 0.0        |
| permissions            | 0.28      | 0.01       | 0.02      | 0.02       | 0.07      | 0.04       |
| auth_queries           | 0.28      | 0.0        | 0.0       | 0.0        | 0.02      | 0.04       |
| bind_identity          | 1.16      | 1.42       | 3.2       | 3.41       | 3.48      | 3.94       |
| write_log_claim        | 0.0       | 1.96       | 0.0       | 5.29       | 0.0       | 8.58       |
| component_start        | 0.25      | 0.28       | 0.34      | 0.34       | 0.38      | 0.35       |
| component_invoke       | 11.6      | 16.32      | 74.04     | 73.51      | 126.47    | 123.9      |
| guest_execute_and_rows | 9.07      | 9.06       | 65.8      | 46.73      | 112.43    | 81.29      |
| guest_prepare          | 1.36      | 3.7        | 4.4       | 12.97      | 6.95      | 19.67      |
| check_identity         | 0.8       | 2.62       | 3.04      | 11.98      | 6.16      | 20.47      |
| guest_code_unexplained | 0.37      | 0.93       | 0.79      | 1.83       | 0.94      | 2.46       |
| wal_position           | 1.31      | 0.0        | 4.25      | 0.0        | 6.7       | 0.0        |
| commit                 | 1.2       | 3.02       | 3.19      | 9.9        | 4.43      | 17.23      |
| clear_statement_cache  | 0.55      | 0.57       | 2.32      | 2.34       | 3.79      | 4.12       |
| operation_unexplained  | 2.15      | 0.85       | 1.54      | 1.16       | 2.72      | 1.28       |

| workers | class |                   span                   | per_request | host_mean_ms | server_plan_ms | server_exec_ms | trip_ms |
|--------:|-------|------------------------------------------|------------:|-------------:|---------------:|---------------:|--------:|
| 1       | read  | wamn.auth.env.query                      | 0.1         | 1.916        | NULL           | NULL           | 1.916   |
| 1       | read  | wamn.auth.perm.query                     | 0.1         | 1.53         | NULL           | NULL           | 1.53    |
| 1       | read  | wamn.auth.permissions                    | 1.0         | 0.276        | NULL           | NULL           | 0.276   |
| 1       | read  | wamn.auth.subject.query                  | 0.1         | 0.842        | NULL           | NULL           | 0.842   |
| 1       | read  | wamn.postgres                            | 1.0         | 10.434       | NULL           | NULL           | 10.434  |
| 1       | read  | wamn.postgres.acquire                    | 1.3         | 0.825        | NULL           | NULL           | 0.825   |
| 1       | read  | wamn.postgres.bind_identity              | 1.0         | 1.162        | 0.056          | 0.161          | 0.945   |
| 1       | read  | wamn.postgres.check_transaction_identity | 1.0         | 0.797        | 0.019          | 0.007          | 0.77    |
| 1       | read  | wamn.postgres.clear_statement_cache      | 1.0         | 0.55         | NULL           | NULL           | 0.55    |
| 1       | read  | wamn.postgres.commit                     | 1.0         | 1.205        | 0.071          | 0.176          | 0.958   |
| 1       | read  | wamn.postgres.ping                       | 1.0         | 0.749        | NULL           | NULL           | 0.749   |
| 1       | read  | wamn.postgres.prepare_statement          | 1.0         | 1.362        | NULL           | NULL           | 1.362   |
| 1       | read  | wamn.postgres.wal_position               | 1.0         | 1.311        | 0.03           | 0.01           | 1.271   |
| 1       | write | wamn.auth.permissions                    | 1.0         | 0.011        | NULL           | NULL           | 0.011   |
| 1       | write | wamn.postgres                            | 4.0         | 3.19         | NULL           | NULL           | 3.19    |
| 1       | write | wamn.postgres.acquire                    | 1.0         | 0.627        | NULL           | NULL           | 0.627   |
| 1       | write | wamn.postgres.bind_identity              | 1.0         | 1.422        | 0.065          | 0.166          | 1.191   |
| 1       | write | wamn.postgres.check_transaction_identity | 4.0         | 0.656        | 0.019          | 0.007          | 0.63    |
| 1       | write | wamn.postgres.clear_statement_cache      | 1.0         | 0.566        | NULL           | NULL           | 0.566   |
| 1       | write | wamn.postgres.commit                     | 1.0         | 3.022        | 0.21           | 0.282          | 2.531   |
| 1       | write | wamn.postgres.ping                       | 0.48        | 0.772        | NULL           | NULL           | 0.772   |
| 1       | write | wamn.postgres.prepare_statement          | 4.0         | 0.926        | NULL           | NULL           | 0.926   |
| 1       | write | wamn.postgres.write_log.claim            | 1.0         | 1.956        | 0.05           | 0.143          | 1.764   |
| 16      | read  | wamn.auth.permissions                    | 1.0         | 0.022        | NULL           | NULL           | 0.022   |
| 16      | read  | wamn.postgres                            | 1.0         | 70.198       | NULL           | NULL           | 70.198  |
| 16      | read  | wamn.postgres.acquire                    | 1.0         | 0.432        | NULL           | NULL           | 0.432   |
| 16      | read  | wamn.postgres.bind_identity              | 1.0         | 3.196        | 0.096          | 0.263          | 2.837   |
| 16      | read  | wamn.postgres.check_transaction_identity | 1.0         | 3.044        | 0.043          | 0.017          | 2.984   |
| 16      | read  | wamn.postgres.clear_statement_cache      | 1.0         | 2.324        | NULL           | NULL           | 2.324   |
| 16      | read  | wamn.postgres.commit                     | 1.0         | 3.187        | 0.148          | 0.397          | 2.641   |
| 16      | read  | wamn.postgres.prepare_statement          | 1.0         | 4.402        | NULL           | NULL           | 4.402   |
| 16      | read  | wamn.postgres.wal_position               | 1.0         | 4.245        | 0.038          | 0.013          | 4.194   |
| 16      | write | wamn.auth.permissions                    | 1.0         | 0.018        | NULL           | NULL           | 0.018   |
| 16      | write | wamn.postgres                            | 4.0         | 14.924       | NULL           | NULL           | 14.924  |
| 16      | write | wamn.postgres.acquire                    | 1.0         | 0.507        | NULL           | NULL           | 0.507   |
| 16      | write | wamn.postgres.bind_identity              | 1.0         | 3.405        | 0.128          | 0.275          | 3.002   |
| 16      | write | wamn.postgres.check_transaction_identity | 4.0         | 2.996        | 0.043          | 0.017          | 2.935   |
| 16      | write | wamn.postgres.clear_statement_cache      | 1.0         | 2.342        | NULL           | NULL           | 2.342   |
| 16      | write | wamn.postgres.commit                     | 1.0         | 9.899        | 0.535          | 0.773          | 8.591   |
| 16      | write | wamn.postgres.configure_connection       | 0.0         | 9.784        | NULL           | NULL           | 9.784   |
| 16      | write | wamn.postgres.prepare_statement          | 4.0         | 3.242        | NULL           | NULL           | 3.242   |
| 16      | write | wamn.postgres.write_log.claim            | 1.0         | 5.291        | 0.085          | 0.295          | 4.911   |
| 128     | read  | wamn.auth.env.query                      | 0.01        | 1.785        | NULL           | NULL           | 1.785   |
| 128     | read  | wamn.auth.permissions                    | 1.0         | 0.073        | NULL           | NULL           | 0.073   |
| 128     | read  | wamn.auth.subject.query                  | 0.0         | 1.065        | NULL           | NULL           | 1.065   |
| 128     | read  | wamn.postgres                            | 1.0         | 119.379      | NULL           | NULL           | 119.379 |
| 128     | read  | wamn.postgres.acquire                    | 1.01        | 743.034      | NULL           | NULL           | 743.034 |
| 128     | read  | wamn.postgres.bind_identity              | 1.0         | 3.476        | 0.1            | 0.273          | 3.103   |
| 128     | read  | wamn.postgres.check_transaction_identity | 1.0         | 6.159        | 0.044          | 0.021          | 6.094   |
| 128     | read  | wamn.postgres.clear_statement_cache      | 1.0         | 3.789        | NULL           | NULL           | 3.789   |
| 128     | read  | wamn.postgres.commit                     | 1.0         | 4.425        | 0.172          | 0.527          | 3.726   |
| 128     | read  | wamn.postgres.ping                       | 0.0         | 2.278        | NULL           | NULL           | 2.278   |
| 128     | read  | wamn.postgres.prepare_statement          | 1.0         | 6.948        | NULL           | NULL           | 6.948   |
| 128     | read  | wamn.postgres.wal_position               | 1.0         | 6.704        | 0.025          | 0.007          | 6.672   |
| 128     | write | wamn.auth.env.query                      | 0.01        | 3.986        | NULL           | NULL           | 3.986   |
| 128     | write | wamn.auth.permissions                    | 1.0         | 0.037        | NULL           | NULL           | 0.037   |
| 128     | write | wamn.auth.subject.query                  | 0.0         | 6.074        | NULL           | NULL           | 6.074   |
| 128     | write | wamn.postgres                            | 4.0         | 25.24        | NULL           | NULL           | 25.24   |
| 128     | write | wamn.postgres.acquire                    | 1.01        | 759.787      | NULL           | NULL           | 759.787 |
| 128     | write | wamn.postgres.bind_identity              | 1.0         | 3.945        | 0.135          | 0.304          | 3.506   |
| 128     | write | wamn.postgres.check_transaction_identity | 4.0         | 5.119        | 0.044          | 0.021          | 5.054   |
| 128     | write | wamn.postgres.clear_statement_cache      | 1.0         | 4.121        | NULL           | NULL           | 4.121   |
| 128     | write | wamn.postgres.commit                     | 1.0         | 17.23        | 0.705          | 1.095          | 15.429  |
| 128     | write | wamn.postgres.ping                       | 0.0         | 4.579        | NULL           | NULL           | 4.579   |
| 128     | write | wamn.postgres.prepare_statement          | 4.0         | 4.917        | NULL           | NULL           | 4.917   |
| 128     | write | wamn.postgres.write_log.claim            | 1.0         | 8.582        | 0.106          | 0.364          | 8.112   |

| workers |   op   | position |  n   |         label          | host_prepare_ms | host_execute_ms | host_total_ms | server_plan_ms | server_exec_ms | trips_ms |
|--------:|--------|---------:|-----:|------------------------|----------------:|----------------:|--------------:|---------------:|---------------:|---------:|
| 1       | adjust | 1        | 13   | adjust plan.sql        | 1.292           | 2.265           | 3.556         | 0.821          | 0.417          | 2.318    |
| 1       | adjust | 2        | 13   | number sequence lookup | 0.678           | 1.14            | 1.819         | 0.117          | 0.25           | 1.452    |
| 1       | adjust | 3        | 13   | platform.bump_counter  | 0.621           | 1.039           | 1.66          | 0.042          | 0.283          | 1.335    |
| 1       | adjust | 4        | 13   | adjust post.sql        | 1.112           | 4.728           | 5.84          | 0.701          | 2.313          | 2.825    |
| 1       | move   | 1        | 11   | move plan.sql          | 1.3             | 2.951           | 4.251         | 1.205          | 0.468          | 2.579    |
| 1       | move   | 2        | 11   | number sequence lookup | 0.671           | 1.033           | 1.703         | 0.117          | 0.25           | 1.337    |
| 1       | move   | 3        | 11   | platform.bump_counter  | 0.602           | 1.041           | 1.644         | 0.042          | 0.283          | 1.319    |
| 1       | move   | 4        | 11   | move post.sql          | 1.123           | 4.014           | 5.138         | 0.678          | 2.107          | 2.353    |
| 1       | read   | 1        | 10   | current.sql            | 1.362           | 9.072           | 10.434        | 8.164          | 0.185          | 2.084    |
| 1       | status | 1        | 1    | status_change plan.sql | 1.416           | 2.06            | 3.475         | 0.815          | 0.441          | 2.219    |
| 1       | status | 2        | 1    | number sequence lookup | 0.549           | 0.937           | 1.486         | 0.117          | 0.25           | 1.119    |
| 1       | status | 3        | 1    | platform.bump_counter  | 0.637           | 0.942           | 1.579         | 0.042          | 0.283          | 1.254    |
| 1       | status | 4        | 1    | status_change post.sql | 1.184           | 3.807           | 4.991         | 0.702          | 2.199          | 2.091    |
| 16      | adjust | 1        | 1076 | adjust plan.sql        | 4.871           | 13.332          | 18.204        | 4.246          | 3.106          | 10.852   |
| 16      | adjust | 2        | 1076 | number sequence lookup | 2.414           | 3.376           | 5.79          | 0.246          | 0.464          | 5.08     |
| 16      | adjust | 3        | 1076 | platform.bump_counter  | 2.213           | 3.035           | 5.248         | 0.075          | 0.787          | 4.386    |
| 16      | adjust | 4        | 1076 | adjust post.sql        | 3.727           | 26.288          | 30.015        | 3.5            | 17.504         | 9.011    |
| 16      | move   | 1        | 1017 | move plan.sql          | 4.912           | 17.207          | 22.12         | 8.165          | 3.805          | 10.149   |
| 16      | move   | 2        | 1017 | number sequence lookup | 2.402           | 3.111           | 5.513         | 0.246          | 0.464          | 4.803    |
| 16      | move   | 3        | 1017 | platform.bump_counter  | 2.037           | 3.014           | 5.05          | 0.075          | 0.787          | 4.188    |
| 16      | move   | 4        | 1017 | move post.sql          | 3.627           | 25.065          | 28.692        | 3.39           | 17.001         | 8.301    |
| 16      | read   | 1        | 1063 | current.sql            | 4.402           | 65.796          | 70.198        | 57.75          | 0.693          | 11.755   |
| 16      | status | 1        | 335  | status_change plan.sql | 4.124           | 12.211          | 16.335        | 4.432          | 3.141          | 8.762    |
| 16      | status | 2        | 335  | number sequence lookup | 2.199           | 3.036           | 5.235         | 0.246          | 0.464          | 4.525    |
| 16      | status | 3        | 335  | platform.bump_counter  | 2.224           | 3.214           | 5.438         | 0.075          | 0.787          | 4.576    |
| 16      | status | 4        | 335  | status_change post.sql | 3.553           | 25.46           | 29.013        | 3.564          | 17.836         | 7.614    |
| 128     | adjust | 1        | 1498 | adjust plan.sql        | 7.198           | 21.313          | 28.51         | 6.542          | 4.745          | 17.223   |
| 128     | adjust | 2        | 1498 | number sequence lookup | 3.562           | 4.842           | 8.404         | 0.303          | 0.534          | 7.567    |
| 128     | adjust | 3        | 1498 | platform.bump_counter  | 3.271           | 4.433           | 7.705         | 0.058          | 0.827          | 6.819    |
| 128     | adjust | 4        | 1498 | adjust post.sql        | 5.416           | 46.382          | 51.797        | 4.731          | 29.552         | 17.514   |
| 128     | move   | 1        | 1570 | move plan.sql          | 8.078           | 30.791          | 38.868        | 12.733         | 6.933          | 19.203   |
| 128     | move   | 2        | 1570 | number sequence lookup | 3.743           | 5.018           | 8.761         | 0.303          | 0.534          | 7.924    |
| 128     | move   | 3        | 1570 | platform.bump_counter  | 3.082           | 4.246           | 7.327         | 0.058          | 0.827          | 6.442    |
| 128     | move   | 4        | 1570 | move post.sql          | 5.18            | 46.12           | 51.3          | 4.769          | 29.49          | 17.041   |
| 128     | read   | 1        | 1493 | current.sql            | 6.948           | 112.431         | 119.379       | 95.077         | 1.272          | 23.03    |
| 128     | status | 1        | 518  | status_change plan.sql | 7.289           | 21.983          | 29.272        | 7.53           | 5.308          | 16.433   |
| 128     | status | 2        | 518  | number sequence lookup | 3.312           | 4.965           | 8.277         | 0.303          | 0.534          | 7.44     |
| 128     | status | 3        | 518  | platform.bump_counter  | 3.229           | 4.662           | 7.891         | 0.058          | 0.827          | 7.006    |
| 128     | status | 4        | 518  | status_change post.sql | 5.233           | 47.377          | 52.61         | 4.621          | 31.859         | 16.13    |

What the run 3 tables add:

- At 128 workers, the connection wait is 752 to 766 ms of a 900 to 926 ms operation (F). The hold time per request is about 148 to 160 ms, the same as at 64 workers in the 8-client run (I).
- The light trips at 1 worker take 0.5 to 1.3 ms on the host with less than 0.3 ms on the server (F). Inside the cluster, one round trip costs about 0.5 to 1 ms (I).

## Session wait events by step

A psql session read `pg_stat_activity` every 5 s during both runs (F, `run3/activity.tsv`, `run3-clients8/activity.tsv`).
The tables count client sessions of the inventory database, as a mean per sample.
A step of 10 s holds two samples, so one step is a small sample. The held steps of a burst are one row, "held".
The sampler's own session is subtracted from `on_cpu` (decision 10).

Columns:

- `on_cpu`: state `active` with no wait event. The session runs or waits for CPU.
- `active_client_read`: state `active`, waiting for the next message of the host.
- `wal_waits`: `WalSync`, `WalWrite`, `WALWrite` or `WALInsert` in any state.
- `lock_waits`: any `Lock`, other `LWLock` or `Timeout` wait.
- `idle_in_transaction`: inside a transaction, waiting for the host.
- `idle`: open pool connection with no transaction.

Run 3 (F, `otel/r3/waits3.out`):

| burst | step | workers | samples | on_cpu | active_client_read | wal_waits | lock_waits | idle_in_transaction | idle  |
|------:|------|--------:|--------:|-------:|-------------------:|----------:|-----------:|--------------------:|------:|
| 1     | 1    | 1       | 2       | 0.0    | 0.0                | 0.0       | 0.0        | 0.0                 | 3.0   |
| 1     | 2    | 2       | 2       | 0.0    | 0.0                | 0.0       | 0.0        | 0.0                 | 4.0   |
| 1     | 3    | 4       | 2       | 1.5    | 0.0                | 0.5       | 0.0        | 0.0                 | 4.0   |
| 1     | 4    | 8       | 2       | 1.5    | 0.0                | 0.0       | 0.0        | 0.0                 | 8.5   |
| 1     | 5    | 16      | 2       | 7.5    | 0.0                | 0.0       | 0.0        | 2.5                 | 8.0   |
| 1     | 6    | 32      | 2       | 8.5    | 1.0                | 0.5       | 0.0        | 5.0                 | 3.0   |
| 2     | 1    | 1       | 2       | 0.0    | 0.0                | 0.0       | 0.0        | 0.0                 | 19.0  |
| 2     | 2    | 2       | 2       | 0.0    | 0.0                | 0.0       | 0.0        | 0.0                 | 19.0  |
| 2     | 3    | 4       | 2       | 0.5    | 0.0                | 0.0       | 0.0        | 0.0                 | 18.5  |
| 2     | 4    | 8       | 2       | 0.0    | 0.0                | 0.0       | 0.0        | 1.0                 | 18.0  |
| 2     | 5    | 16      | 2       | 0.5    | 0.0                | 0.0       | 0.0        | 3.0                 | 15.5  |
| 2     | 6    | 32      | 2       | 3.5    | 0.0                | 1.0       | 0.0        | 3.5                 | 11.0  |
| 2     | 7    | 64      | 2       | 9.0    | 0.0                | 0.5       | 0.0        | 6.0                 | 3.5   |
| 2     | held | 16      | 22      | 2.86   | 0.18               | 0.36      | 0.0        | 2.68                | 12.91 |
| 3     | 1    | 1       | 2       | 0.0    | 0.0                | 0.0       | 0.0        | 0.0                 | 19.0  |
| 3     | 2    | 2       | 2       | 0.0    | 0.0                | 0.0       | 0.0        | 0.0                 | 19.0  |
| 3     | 3    | 4       | 2       | 0.5    | 0.0                | 0.0       | 0.0        | 0.0                 | 18.5  |
| 3     | 4    | 8       | 2       | 1.0    | 0.0                | 0.0       | 0.0        | 2.0                 | 16.0  |
| 3     | 5    | 16      | 2       | 2.5    | 0.0                | 0.5       | 0.0        | 2.0                 | 14.0  |
| 3     | 6    | 32      | 2       | 10.5   | 0.5                | 1.0       | 0.0        | 3.0                 | 4.0   |
| 3     | 7    | 64      | 2       | 10.5   | 0.0                | 2.0       | 0.0        | 3.0                 | 4.5   |
| 3     | held | 16      | 46      | 4.02   | 0.17               | 0.26      | 0.0        | 3.24                | 12.3  |
| 4     | 1    | 1       | 2       | 0.0    | 0.0                | 0.0       | 0.0        | 0.0                 | 20.0  |
| 4     | 2    | 2       | 2       | 0.5    | 0.0                | 0.0       | 0.0        | 0.0                 | 19.5  |
| 4     | 3    | 4       | 2       | 0.0    | 0.0                | 0.0       | 0.0        | 0.5                 | 19.5  |
| 4     | 4    | 8       | 2       | 1.0    | 0.0                | 0.0       | 0.0        | 1.5                 | 17.5  |
| 4     | 5    | 16      | 2       | 6.5    | 0.0                | 0.5       | 0.0        | 4.0                 | 9.0   |
| 4     | 6    | 32      | 2       | 8.0    | 2.5                | 1.0       | 0.0        | 4.5                 | 4.0   |
| 4     | 7    | 64      | 2       | 9.0    | 0.0                | 0.5       | 0.0        | 4.0                 | 10.5  |
| 4     | 8    | 128     | 2       | 4.5    | 1.5                | 1.5       | 0.0        | 7.5                 | 9.0   |
| 4     | 9    | 256     | 2       | 8.5    | 0.0                | 1.0       | 0.0        | 5.5                 | 9.0   |
| 4     | 10   | 501     | 2       | 7.5    | 0.0                | 2.5       | 0.0        | 5.0                 | 9.0   |
| 4     | held | 128     | 100     | 8.17   | 0.46               | 0.67      | 0.1        | 5.69                | 8.18  |

Run 3 with 8 clients (F, `otel/r3/waits8.out`):

| burst | step | workers | samples | on_cpu | active_client_read | wal_waits | lock_waits | idle_in_transaction | idle  |
|------:|------|--------:|--------:|-------:|-------------------:|----------:|-----------:|--------------------:|------:|
| 1     | 1    | 1       | 2       | 0.0    | 0.0                | 0.0       | 0.0        | 0.0                 | 22.0  |
| 1     | 2    | 2       | 2       | 0.0    | 0.0                | 0.0       | 0.0        | 0.0                 | 22.0  |
| 1     | 3    | 4       | 2       | 0.5    | 0.0                | 0.0       | 0.0        | 0.5                 | 21.0  |
| 1     | 4    | 8       | 2       | 2.0    | 0.0                | 0.0       | 0.0        | 2.0                 | 18.0  |
| 1     | 5    | 16      | 2       | 7.0    | 0.0                | 0.5       | 0.0        | 5.0                 | 9.5   |
| 1     | 6    | 32      | 2       | 10.0   | 0.0                | 1.0       | 0.0        | 4.0                 | 7.5   |
| 2     | 1    | 1       | 2       | 0.0    | 0.5                | 0.0       | 0.0        | 0.0                 | 21.5  |
| 2     | 2    | 2       | 2       | 0.0    | 0.0                | 0.0       | 0.0        | 0.5                 | 21.5  |
| 2     | 3    | 4       | 2       | 0.0    | 0.0                | 0.0       | 0.0        | 0.0                 | 22.0  |
| 2     | 4    | 8       | 2       | 1.0    | 0.0                | 0.0       | 0.0        | 1.5                 | 19.5  |
| 2     | 5    | 16      | 2       | 3.5    | 0.0                | 0.0       | 0.0        | 2.5                 | 16.0  |
| 2     | 6    | 32      | 2       | 7.5    | 0.0                | 2.0       | 0.0        | 5.5                 | 7.0   |
| 2     | 7    | 64      | 2       | 10.0   | 0.5                | 0.0       | 0.0        | 4.5                 | 7.0   |
| 2     | held | 16      | 22      | 4.82   | 0.59               | 0.14      | 0.0        | 3.27                | 13.41 |
| 3     | 1    | 1       | 2       | 0.0    | 0.5                | 0.0       | 0.0        | 0.0                 | 22.5  |
| 3     | 2    | 2       | 2       | 0.5    | 0.0                | 0.0       | 0.0        | 0.5                 | 22.0  |
| 3     | 3    | 4       | 2       | 0.0    | 0.0                | 0.0       | 0.0        | 0.5                 | 22.5  |
| 3     | 4    | 8       | 2       | 1.5    | 0.0                | 0.0       | 0.0        | 1.5                 | 20.0  |
| 3     | 5    | 16      | 2       | 2.5    | 0.0                | 0.0       | 0.0        | 3.0                 | 17.5  |
| 3     | 6    | 32      | 2       | 8.0    | 2.0                | 1.5       | 0.0        | 4.5                 | 7.5   |
| 3     | 7    | 64      | 2       | 11.0   | 0.0                | 0.0       | 0.0        | 5.0                 | 7.0   |
| 3     | 8    | 128     | 2       | 9.0    | 0.0                | 0.5       | 0.0        | 5.0                 | 8.5   |
| 3     | 9    | 256     | 2       | 11.0   | 0.0                | 1.0       | 0.0        | 4.0                 | 7.0   |
| 3     | held | 64      | 42      | 8.48   | 0.62               | 0.74      | 0.02       | 5.33                | 7.83  |
| 4     | 1    | 1       | 2       | 0.0    | 0.0                | 0.0       | 0.0        | 0.0                 | 22.0  |
| 4     | 2    | 2       | 2       | 0.5    | 0.0                | 0.0       | 0.0        | 0.0                 | 21.5  |
| 4     | 3    | 4       | 2       | 1.0    | 0.0                | 0.0       | 0.0        | 0.0                 | 21.0  |
| 4     | 4    | 8       | 2       | 0.5    | 0.0                | 0.5       | 0.0        | 0.5                 | 20.5  |
| 4     | 5    | 16      | 2       | 5.0    | 0.5                | 1.0       | 0.0        | 3.5                 | 12.0  |
| 4     | 6    | 32      | 2       | 8.5    | 0.0                | 1.5       | 0.0        | 5.5                 | 6.5   |
| 4     | 7    | 64      | 2       | 9.0    | 0.0                | 1.0       | 0.0        | 5.5                 | 7.5   |
| 4     | held | 16      | 106     | 4.28   | 0.38               | 0.25      | 0.03       | 3.36                | 14.0  |

- No sample shows a session in a `Lock` wait. `LWLock` waits other than WAL are at most 0.1 sessions (F). Run 2 had no wait event sampling, and its traces showed the queue on the counter row (F, run 2 report). With a sequence, no session waits for a lock (F for run 3).
- From 32 workers up, 8 to 11 sessions are on CPU in every sample (F). The database node has 2 CPUs and is at 100 percent (F). So most of those sessions wait for CPU (I).
- WAL waits are at most 2.5 sessions, and 0.74 in the mean of a hold (F). The disk is not the limit (I).
- 3 to 6 sessions are idle in a transaction at the hold (F). These are the host's turns between two statements of one transaction (I).

## What still has no timing

- The bench client. The bench measures from the send to the response headers. It does not split its own queue time from the network (F, `xtask/src/inventory_bench`).
- The network and the Google load balancer. No span covers them. The tables give them as the bench time minus `wamn.edge.forward`, and section 6c gives the parts of a new connection (I).
- The edge before its root span. TLS ends at the Google load balancer, and the edge span starts when the edge has the request (I, `services/web/src/lib.rs::proxy_upstream`).
- The trip from the edge to the host. It is `wamn.edge.first_byte` minus the host `GET` or `POST` span (I).
- Guest code. `wamn.component.invoke` minus its database spans is the time in the WebAssembly guest and its host imports. No span is inside the guest (F, `crates/engine/src/operation.rs::call_operation`).
- The network trip of one statement. The tables give it as the host span minus the server's mean planning and execution time. That difference also holds the SQLx client time and the time to send the parameters and read the rows (I).
- Lock waits inside a statement. `pg_stat_statements` counts them in the execution time. The 5 s session samples show which wait events occur, but not their time per statement (F).
- Statements that PostgreSQL runs inside another statement, such as foreign key checks and trigger bodies. `pg_stat_statements.track` is `all`, so they have server times, but no host span (F).
- `wamn.postgres` holds both the execution and the row stream of a guest statement. Only `wamn.postgres.prepare_statement` is a separate child (F, `crates/plugin/src/operation_sql/query.rs::open_stream`).

## Section 2: plans and times without the host

Source: `s2-run.sh` in the inventory database pod of dkk/prod on 2026-12-08 at 14:40Z, before run 3 (F, `s2/times.tsv`, `s2/plans-*.txt`, `s2/base-trip.tsv`).
The statements are `packages/apps/wamn_inventory/query/inventory/current/current.sql` and `packages/apps/wamn_inventory/command/inventory/move/plan.sql`. Each ran 10 times with `force_custom_plan`. Then each ran 10 times as a plain prepared statement under the default `plan_cache_mode` of `auto`. Every move ran in a transaction that was rolled back.
The read by id used the first inventory id. The move used one line from the first open row to another active place in the same facility. The values went into psql variables, and the plans show them as `<value>`.

Settings: PostgreSQL 18.7, `shared_buffers` 128MB, `work_mem` 4MB, `jit` on, `plan_cache_mode` auto, both collapse limits 8, `synchronous_commit` on, `random_page_cost` 4 (F).

Summary in ms (F):

| Series | Runs | Plan type | Planning mean | Planning range | Execution mean | Execution range |
|---|---|---|---|---|---|---|
| current by id, custom | 10 | custom | 8.449 | 7.025 to 13.776 | 0.335 | 0.183 to 1.244 |
| current by id, prepared 1 to 5 | 5 | custom | 7.526 | 7.133 to 8.261 | 0.248 | 0.220 to 0.315 |
| current by id, prepared 6 to 10 | 5 | generic | 1.344 | 0.038 to 6.502 | 0.896 | 0.475 to 1.734 |
| current first page, custom | 10 | custom | 23.314 | 21.565 to 29.754 | 1.225 | 0.980 to 2.002 |
| current first page, prepared 1 to 5 | 5 | custom | 25.648 | 22.323 to 29.147 | 1.239 | 1.085 to 1.361 |
| current first page, prepared 6 to 10 | 5 | generic | 1.472 | 0.041 to 7.175 | 7.490 | 6.340 to 8.268 |
| move plan.sql, custom | 10 | custom | 2.917 | 2.146 to 3.772 | 1.211 | 0.972 to 1.608 |
| move plan.sql, prepared 1 to 5 | 5 | custom | 2.178 | 1.971 to 2.290 | 1.260 | 0.744 to 1.920 |
| move plan.sql, prepared 6 to 10 | 5 | generic | 0.631 | 0.046 to 2.709 | 1.520 | 0.930 to 2.630 |

- From the sixth run on, PostgreSQL chose a generic plan. The sixth run builds it, so its planning time is high. From the seventh run, planning takes 0.04 to 0.30 ms (F).
- The generic plan of the first page reads with a sequential scan of `inventory`. It has 6138 to 6144 buffer hits against 460 for the custom plan (F). It takes 6.3 to 8.3 ms of execution against 1.0 to 2.0 ms (F).
- The host never reaches the sixth run. `crates/plugin/src/operation_sql/identity.rs::finish_guest_transaction` runs `DEALLOCATE ALL` and clears the SQLx statement cache after each guest transaction (F). So every guest statement in the host pays custom planning (I). That is about 8 ms for a read by id, 23 ms for a first page and 3 ms for a move plan (I).
- The base trip time: `SELECT 1` took 0.117 to 0.572 ms, mean 0.222 ms, over 20 trips. `pg_current_xact_id()` in a transaction took 0.102 to 0.589 ms, mean 0.233 ms (F). These are psql `\timing` values inside the pod, so they hold no network time between pods (I).

Every run, in ms: marker, planning, execution, plan type, buffers, planning buffers (F, `s2/times.tsv`):

```text
current-id-custom-1	13.776	1.244	custom	hit=20 read=0	plan_hit=801 plan_read=0
current-id-custom-2	7.948	0.254	custom	hit=17 read=0	plan_hit=0 plan_read=0
current-id-custom-3	7.488	0.224	custom	hit=17 read=0	plan_hit=0 plan_read=0
current-id-custom-4	7.715	0.194	custom	hit=17 read=0	plan_hit=0 plan_read=0
current-id-custom-5	8.148	0.297	custom	hit=17 read=0	plan_hit=0 plan_read=0
current-id-custom-6	8.658	0.337	custom	hit=17 read=0	plan_hit=0 plan_read=0
current-id-custom-7	8.329	0.237	custom	hit=17 read=0	plan_hit=0 plan_read=0
current-id-custom-8	7.763	0.195	custom	hit=17 read=0	plan_hit=0 plan_read=0
current-id-custom-9	7.635	0.187	custom	hit=17 read=0	plan_hit=0 plan_read=0
current-id-custom-10	7.025	0.183	custom	hit=17 read=0	plan_hit=0 plan_read=0
current-id-prepared-1	8.261	0.315	custom	hit=17 read=0	plan_hit=0 plan_read=0
current-id-prepared-2	7.206	0.226	custom	hit=17 read=0	plan_hit=0 plan_read=0
current-id-prepared-3	7.740	0.230	custom	hit=17 read=0	plan_hit=0 plan_read=0
current-id-prepared-4	7.133	0.249	custom	hit=17 read=0	plan_hit=0 plan_read=0
current-id-prepared-5	7.291	0.220	custom	hit=17 read=0	plan_hit=0 plan_read=0
current-id-prepared-6	6.502	1.734	generic	hit=41 read=0	plan_hit=0 plan_read=0
current-id-prepared-7	0.041	0.741	generic	hit=38 read=0	plan_hit=0 plan_read=0
current-id-prepared-8	0.041	0.888	generic	hit=38 read=0	plan_hit=0 plan_read=0
current-id-prepared-9	0.038	0.475	generic	hit=38 read=0	plan_hit=0 plan_read=0
current-id-prepared-10	0.096	0.641	generic	hit=38 read=0	plan_hit=0 plan_read=0
current-page-custom-1	29.754	1.616	custom	hit=460 read=0	plan_hit=797 plan_read=0
current-page-custom-2	23.391	1.051	custom	hit=460 read=0	plan_hit=0 plan_read=0
current-page-custom-3	22.758	2.002	custom	hit=460 read=0	plan_hit=0 plan_read=0
current-page-custom-4	21.565	1.009	custom	hit=460 read=0	plan_hit=0 plan_read=0
current-page-custom-5	23.043	1.063	custom	hit=460 read=0	plan_hit=0 plan_read=0
current-page-custom-6	22.365	0.980	custom	hit=460 read=0	plan_hit=0 plan_read=0
current-page-custom-7	21.583	1.077	custom	hit=460 read=0	plan_hit=0 plan_read=0
current-page-custom-8	22.867	0.984	custom	hit=460 read=0	plan_hit=0 plan_read=0
current-page-custom-9	23.369	1.089	custom	hit=460 read=0	plan_hit=0 plan_read=0
current-page-custom-10	22.449	1.376	custom	hit=460 read=0	plan_hit=0 plan_read=0
current-page-prepared-1	26.046	1.185	custom	hit=460 read=0	plan_hit=0 plan_read=0
current-page-prepared-2	22.323	1.085	custom	hit=460 read=0	plan_hit=0 plan_read=0
current-page-prepared-3	29.147	1.361	custom	hit=460 read=0	plan_hit=0 plan_read=0
current-page-prepared-4	26.632	1.322	custom	hit=460 read=0	plan_hit=0 plan_read=0
current-page-prepared-5	24.092	1.242	custom	hit=460 read=0	plan_hit=0 plan_read=0
current-page-prepared-6	7.175	6.340	generic	hit=6144 read=0	plan_hit=0 plan_read=0
current-page-prepared-7	0.046	8.268	generic	hit=6138 read=0	plan_hit=0 plan_read=0
current-page-prepared-8	0.041	7.230	generic	hit=6138 read=0	plan_hit=0 plan_read=0
current-page-prepared-9	0.048	7.427	generic	hit=6138 read=0	plan_hit=0 plan_read=0
current-page-prepared-10	0.048	8.184	generic	hit=6138 read=0	plan_hit=0 plan_read=0
move-custom-1	3.045	1.323	custom	hit=32 read=0	plan_hit=31 plan_read=0
move-custom-2	2.146	1.109	custom	hit=32 read=0	plan_hit=0 plan_read=0
move-custom-3	2.953	1.019	custom	hit=32 read=0	plan_hit=0 plan_read=0
move-custom-4	3.499	1.608	custom	hit=32 read=0	plan_hit=0 plan_read=0
move-custom-5	2.359	0.972	custom	hit=32 read=0	plan_hit=0 plan_read=0
move-custom-6	3.772	1.229	custom	hit=32 read=0	plan_hit=0 plan_read=0
move-custom-7	3.140	1.168	custom	hit=32 read=0	plan_hit=0 plan_read=0
move-custom-8	2.924	1.251	custom	hit=32 read=0	plan_hit=0 plan_read=0
move-custom-9	2.515	1.188	custom	hit=32 read=0	plan_hit=0 plan_read=0
move-custom-10	2.616	1.236	custom	hit=32 read=0	plan_hit=0 plan_read=0
move-prepared-1	1.971	1.098	custom	hit=32 read=0	plan_hit=0 plan_read=0
move-prepared-2	2.246	0.744	custom	hit=32 read=0	plan_hit=0 plan_read=0
move-prepared-3	2.173	1.053	custom	hit=32 read=0	plan_hit=0 plan_read=0
move-prepared-4	2.290	1.920	custom	hit=32 read=0	plan_hit=0 plan_read=0
move-prepared-5	2.211	1.483	custom	hit=32 read=0	plan_hit=0 plan_read=0
move-prepared-6	2.709	1.011	generic	hit=32 read=0	plan_hit=51 plan_read=0
move-prepared-7	0.046	2.630	generic	hit=32 read=0	plan_hit=0 plan_read=0
move-prepared-8	0.297	1.399	generic	hit=32 read=0	plan_hit=0 plan_read=0
move-prepared-9	0.054	1.628	generic	hit=32 read=0	plan_hit=0 plan_read=0
move-prepared-10	0.051	0.930	generic	hit=32 read=0	plan_hit=0 plan_read=0
```

Base trip time, in ms (F, `s2/base-trip.tsv`). The second `select1-20` line is the `BEGIN`, and the second `xact-20` line is the `ROLLBACK` (I, from the script order):

```text
select1-1 0.572
select1-2 0.489
select1-3 0.199
select1-4 0.166
select1-5 0.175
select1-6 0.183
select1-7 0.262
select1-8 0.141
select1-9 0.181
select1-10 0.177
select1-11 0.211
select1-12 0.117
select1-13 0.178
select1-14 0.266
select1-15 0.220
select1-16 0.161
select1-17 0.250
select1-18 0.169
select1-19 0.238
select1-20 0.167
select1-20 0.073
xact-1 0.589
xact-2 0.227
xact-3 0.291
xact-4 0.169
xact-5 0.204
xact-6 0.145
xact-7 0.188
xact-8 0.102
xact-9 0.320
xact-10 0.153
xact-11 0.192
xact-12 0.205
xact-13 0.194
xact-14 0.227
xact-15 0.172
xact-16 0.292
xact-17 0.191
xact-18 0.191
xact-19 0.265
xact-20 0.341
xact-20 0.356
```

Plans of `current-id` (F, `s2/plans-current-id.txt`):

```text
== current-id-custom-1 planning 13.776 ms, execution 1.244 ms, settings {"max_parallel_workers":"32","search_path":"inv","plan_cache_mode":"force_custom_plan"}
  Limit rows=1.00 loops=1 time=0.949ms hit=20
    Sort [Outer] rows=1.00 loops=1 time=0.946ms hit=20
      Nested Loop [Outer] rows=1.00 loops=1 time=0.856ms hit=17
        Nested Loop [Outer] rows=1.00 loops=1 time=0.765ms hit=15
          Nested Loop [Outer] rows=1.00 loops=1 time=0.629ms hit=13
            Nested Loop [Outer] rows=1.00 loops=1 time=0.542ms hit=11
              Nested Loop [Outer] rows=1.00 loops=1 time=0.454ms hit=9
                Nested Loop [Outer] rows=1.00 loops=1 time=0.362ms hit=7
                  Nested Loop [Outer] rows=1.00 loops=1 time=0.254ms hit=5
                    Index Scan [Outer] on inventory using inventory_id_pkey rows=1.00 loops=1 time=0.097ms hit=3
                        cond ((id)::text = '<value>'::text)
                    Index Scan [Inner] on item using item_id_pkey rows=1.00 loops=1 time=0.149ms hit=2
                        cond (id = stock.item_id)
                  Index Scan [Inner] on item_revision using item_revision_id_pkey rows=1.00 loops=1 time=0.104ms hit=2
                      cond (id = stock.item_revision_id)
                Index Scan [Inner] on location using location_id_pkey rows=1.00 loops=1 time=0.088ms hit=2
                    cond (id = stock.location_id)
              Index Scan [Inner] on facility using facility_id_pkey rows=1.00 loops=1 time=0.085ms hit=2
                  cond (id = location.facility_id)
            Index Scan [Inner] on unit_of_measure using unit_of_measure_id_uom_type_id_key rows=1.00 loops=1 time=0.084ms hit=2
                cond (id = stock.uom_id)
          Index Scan [Inner] on inventory_type using inventory_type_id_composite_key rows=1.00 loops=1 time=0.133ms hit=2
              cond (id = stock.type_id)
        Index Scan [Inner] on inventory_status using inventory_status_id_pkey rows=1.00 loops=1 time=0.085ms hit=2
            cond (id = stock.status_id)
== current-id-custom-10 planning 7.025 ms, execution 0.183 ms, settings {"max_parallel_workers":"32","search_path":"inv","plan_cache_mode":"force_custom_plan"}
  Limit rows=1.00 loops=1 time=0.079ms hit=17
    Sort [Outer] rows=1.00 loops=1 time=0.077ms hit=17
      Nested Loop [Outer] rows=1.00 loops=1 time=0.069ms hit=17
        Nested Loop [Outer] rows=1.00 loops=1 time=0.062ms hit=15
          Nested Loop [Outer] rows=1.00 loops=1 time=0.057ms hit=13
            Nested Loop [Outer] rows=1.00 loops=1 time=0.053ms hit=11
              Nested Loop [Outer] rows=1.00 loops=1 time=0.047ms hit=9
                Nested Loop [Outer] rows=1.00 loops=1 time=0.042ms hit=7
                  Nested Loop [Outer] rows=1.00 loops=1 time=0.036ms hit=5
                    Index Scan [Outer] on inventory using inventory_id_pkey rows=1.00 loops=1 time=0.024ms hit=3
                        cond ((id)::text = '<value>'::text)
                    Index Scan [Inner] on item using item_id_pkey rows=1.00 loops=1 time=0.008ms hit=2
                        cond (id = stock.item_id)
                  Index Scan [Inner] on item_revision using item_revision_id_pkey rows=1.00 loops=1 time=0.004ms hit=2
                      cond (id = stock.item_revision_id)
                Index Scan [Inner] on location using location_id_pkey rows=1.00 loops=1 time=0.004ms hit=2
                    cond (id = stock.location_id)
              Index Scan [Inner] on facility using facility_id_pkey rows=1.00 loops=1 time=0.004ms hit=2
                  cond (id = location.facility_id)
            Index Scan [Inner] on unit_of_measure using unit_of_measure_id_uom_type_id_key rows=1.00 loops=1 time=0.003ms hit=2
                cond (id = stock.uom_id)
          Index Scan [Inner] on inventory_type using inventory_type_id_composite_key rows=1.00 loops=1 time=0.004ms hit=2
              cond (id = stock.type_id)
        Index Scan [Inner] on inventory_status using inventory_status_id_pkey rows=1.00 loops=1 time=0.004ms hit=2
            cond (id = stock.status_id)
== current-id-prepared-1 planning 8.261 ms, execution 0.315 ms, settings {"max_parallel_workers":"32","search_path":"inv"}
  Limit rows=1.00 loops=1 time=0.145ms hit=17
    Sort [Outer] rows=1.00 loops=1 time=0.143ms hit=17
      Nested Loop [Outer] rows=1.00 loops=1 time=0.132ms hit=17
        Nested Loop [Outer] rows=1.00 loops=1 time=0.119ms hit=15
          Nested Loop [Outer] rows=1.00 loops=1 time=0.094ms hit=13
            Nested Loop [Outer] rows=1.00 loops=1 time=0.079ms hit=11
              Nested Loop [Outer] rows=1.00 loops=1 time=0.051ms hit=9
                Nested Loop [Outer] rows=1.00 loops=1 time=0.044ms hit=7
                  Nested Loop [Outer] rows=1.00 loops=1 time=0.039ms hit=5
                    Index Scan [Outer] on inventory using inventory_id_pkey rows=1.00 loops=1 time=0.026ms hit=3
                        cond ((id)::text = '<value>'::text)
                    Index Scan [Inner] on item using item_id_pkey rows=1.00 loops=1 time=0.008ms hit=2
                        cond (id = stock.item_id)
                  Index Scan [Inner] on item_revision using item_revision_id_pkey rows=1.00 loops=1 time=0.005ms hit=2
                      cond (id = stock.item_revision_id)
                Index Scan [Inner] on location using location_id_pkey rows=1.00 loops=1 time=0.005ms hit=2
                    cond (id = stock.location_id)
              Index Scan [Inner] on facility using facility_id_pkey rows=1.00 loops=1 time=0.026ms hit=2
                  cond (id = location.facility_id)
            Index Scan [Inner] on unit_of_measure using unit_of_measure_id_uom_type_id_key rows=1.00 loops=1 time=0.013ms hit=2
                cond (id = stock.uom_id)
          Index Scan [Inner] on inventory_type using inventory_type_id_composite_key rows=1.00 loops=1 time=0.023ms hit=2
              cond (id = stock.type_id)
        Index Scan [Inner] on inventory_status using inventory_status_id_pkey rows=1.00 loops=1 time=0.010ms hit=2
            cond (id = stock.status_id)
== current-id-prepared-10 planning 0.096 ms, execution 0.641 ms, settings {"max_parallel_workers":"32","search_path":"inv"}
  Limit rows=1.00 loops=1 time=0.488ms hit=38
    Index Scan [InitPlan InitPlan 1] on inventory using inventory_id_pkey rows=0 loops=0 time=0.000ms hit=0
        cond ((id)::text = $6)
    Sort [Outer] rows=1.00 loops=1 time=0.486ms hit=38
      Nested Loop [Outer] rows=1.00 loops=1 time=0.473ms hit=38
        Nested Loop [Outer] rows=1.00 loops=1 time=0.464ms hit=36
          Nested Loop [Outer] rows=1.00 loops=1 time=0.456ms hit=34
            Nested Loop [Outer] rows=1.00 loops=1 time=0.449ms hit=32
              Nested Loop [Outer] rows=1.00 loops=1 time=0.440ms hit=30
                Nested Loop [Outer] rows=1.00 loops=1 time=0.431ms hit=28
                  Nested Loop [Outer] rows=1.00 loops=1 time=0.424ms hit=26
                    Seq Scan [Outer] on inventory rows=1.00 loops=1 time=0.401ms hit=24
                        filter ((($1 IS NULL) OR ((id)::text = $1)) AND (($2 IS NULL) OR (item_id = $2)) AND (($4 IS NULL) OR (location_id = $4)) AND (($5 IS NULL) OR (status_id = $5)) AND (($6 IS NULL) OR (ROW(created_at, (id)::text) > ROW((InitPlan 1).col1, ((InitPlan 1).col2)::text)))) removed=500
                    Index Scan [Inner] on item using item_id_pkey rows=1.00 loops=1 time=0.016ms hit=2
                        cond (id = stock.item_id)
                  Index Scan [Inner] on item_revision using item_revision_id_pkey rows=1.00 loops=1 time=0.005ms hit=2
                      cond (id = stock.item_revision_id)
                Index Scan [Inner] on location using location_id_pkey rows=1.00 loops=1 time=0.006ms hit=2
                    cond (id = stock.location_id)
              Index Scan [Inner] on facility using facility_id_pkey rows=1.00 loops=1 time=0.006ms hit=2
                  cond (id = location.facility_id)
                  filter (($3 IS NULL) OR (id = $3)) removed=0
            Index Scan [Inner] on unit_of_measure using unit_of_measure_id_uom_type_id_key rows=1.00 loops=1 time=0.005ms hit=2
                cond (id = stock.uom_id)
          Index Scan [Inner] on inventory_type using inventory_type_id_composite_key rows=1.00 loops=1 time=0.005ms hit=2
              cond (id = stock.type_id)
        Index Scan [Inner] on inventory_status using inventory_status_id_pkey rows=1.00 loops=1 time=0.005ms hit=2
            cond (id = stock.status_id)
```

Plans of `current-page` (F, `s2/plans-current-page.txt`):

```text
== current-page-custom-1 planning 29.754 ms, execution 1.616 ms, settings {"max_parallel_workers":"32","search_path":"inv","plan_cache_mode":"force_custom_plan"}
  Limit rows=100.00 loops=1 time=1.227ms hit=460
    Nested Loop [Outer] rows=100.00 loops=1 time=1.213ms hit=460
      Nested Loop [Outer] rows=100.00 loops=1 time=1.107ms hit=456
        Nested Loop [Outer] rows=100.00 loops=1 time=1.025ms hit=454
          Nested Loop [Outer] rows=100.00 loops=1 time=0.948ms hit=452
            Nested Loop [Outer] rows=100.00 loops=1 time=0.786ms hit=252
              Nested Loop [Outer] rows=100.00 loops=1 time=0.630ms hit=172
                Nested Loop [Outer] rows=100.00 loops=1 time=0.552ms hit=162
                  Index Scan [Outer] on inventory using inventory_id_created_at_idx rows=100.00 loops=1 time=0.261ms hit=62
                  Memoize [Inner] rows=1.00 loops=100 time=0.002ms hit=100
                    Index Scan [Outer] on item using item_id_pkey rows=1.00 loops=50 time=0.003ms hit=100
                        cond (id = stock.item_id)
                Memoize [Inner] rows=0.10 loops=100 time=0.000ms hit=10
                  Index Scan [Outer] on item_revision using item_revision_id_pkey rows=0.83 loops=6 time=0.003ms hit=10
                      cond (id = stock.item_revision_id)
              Memoize [Inner] rows=1.00 loops=100 time=0.001ms hit=80
                Index Scan [Outer] on location using location_id_pkey rows=1.00 loops=40 time=0.001ms hit=80
                    cond (id = stock.location_id)
            Index Scan [Inner] on facility using facility_id_pkey rows=1.00 loops=100 time=0.001ms hit=200
                cond (id = location.facility_id)
          Memoize [Inner] rows=1.00 loops=100 time=0.000ms hit=2
            Index Scan [Outer] on unit_of_measure using unit_of_measure_id_uom_type_id_key rows=1.00 loops=1 time=0.014ms hit=2
                cond (id = stock.uom_id)
        Memoize [Inner] rows=1.00 loops=100 time=0.000ms hit=2
          Index Scan [Outer] on inventory_type using inventory_type_id_composite_key rows=1.00 loops=1 time=0.021ms hit=2
              cond (id = stock.type_id)
      Memoize [Inner] rows=1.00 loops=100 time=0.001ms hit=4
        Index Scan [Outer] on inventory_status using inventory_status_id_pkey rows=1.00 loops=2 time=0.006ms hit=4
            cond (id = stock.status_id)
== current-page-custom-10 planning 22.449 ms, execution 1.376 ms, settings {"max_parallel_workers":"32","search_path":"inv","plan_cache_mode":"force_custom_plan"}
  Limit rows=100.00 loops=1 time=1.192ms hit=460
    Nested Loop [Outer] rows=100.00 loops=1 time=1.176ms hit=460
      Nested Loop [Outer] rows=100.00 loops=1 time=1.048ms hit=456
        Nested Loop [Outer] rows=100.00 loops=1 time=0.971ms hit=454
          Nested Loop [Outer] rows=100.00 loops=1 time=0.891ms hit=452
            Nested Loop [Outer] rows=100.00 loops=1 time=0.692ms hit=252
              Nested Loop [Outer] rows=100.00 loops=1 time=0.502ms hit=172
                Nested Loop [Outer] rows=100.00 loops=1 time=0.417ms hit=162
                  Index Scan [Outer] on inventory using inventory_id_created_at_idx rows=100.00 loops=1 time=0.109ms hit=62
                  Memoize [Inner] rows=1.00 loops=100 time=0.002ms hit=100
                    Index Scan [Outer] on item using item_id_pkey rows=1.00 loops=50 time=0.002ms hit=100
                        cond (id = stock.item_id)
                Memoize [Inner] rows=0.10 loops=100 time=0.000ms hit=10
                  Index Scan [Outer] on item_revision using item_revision_id_pkey rows=0.83 loops=6 time=0.002ms hit=10
                      cond (id = stock.item_revision_id)
              Memoize [Inner] rows=1.00 loops=100 time=0.001ms hit=80
                Index Scan [Outer] on location using location_id_pkey rows=1.00 loops=40 time=0.002ms hit=80
                    cond (id = stock.location_id)
            Index Scan [Inner] on facility using facility_id_pkey rows=1.00 loops=100 time=0.001ms hit=200
                cond (id = location.facility_id)
          Memoize [Inner] rows=1.00 loops=100 time=0.000ms hit=2
            Index Scan [Outer] on unit_of_measure using unit_of_measure_id_uom_type_id_key rows=1.00 loops=1 time=0.004ms hit=2
                cond (id = stock.uom_id)
        Memoize [Inner] rows=1.00 loops=100 time=0.000ms hit=2
          Index Scan [Outer] on inventory_type using inventory_type_id_composite_key rows=1.00 loops=1 time=0.005ms hit=2
              cond (id = stock.type_id)
      Memoize [Inner] rows=1.00 loops=100 time=0.001ms hit=4
        Index Scan [Outer] on inventory_status using inventory_status_id_pkey rows=1.00 loops=2 time=0.020ms hit=4
            cond (id = stock.status_id)
== current-page-prepared-1 planning 26.046 ms, execution 1.185 ms, settings {"max_parallel_workers":"32","search_path":"inv"}
  Limit rows=100.00 loops=1 time=0.960ms hit=460
    Nested Loop [Outer] rows=100.00 loops=1 time=0.946ms hit=460
      Nested Loop [Outer] rows=100.00 loops=1 time=0.853ms hit=456
        Nested Loop [Outer] rows=100.00 loops=1 time=0.778ms hit=454
          Nested Loop [Outer] rows=100.00 loops=1 time=0.699ms hit=452
            Nested Loop [Outer] rows=100.00 loops=1 time=0.529ms hit=252
              Nested Loop [Outer] rows=100.00 loops=1 time=0.380ms hit=172
                Nested Loop [Outer] rows=100.00 loops=1 time=0.276ms hit=162
                  Index Scan [Outer] on inventory using inventory_id_created_at_idx rows=100.00 loops=1 time=0.090ms hit=62
                  Memoize [Inner] rows=1.00 loops=100 time=0.001ms hit=100
                    Index Scan [Outer] on item using item_id_pkey rows=1.00 loops=50 time=0.002ms hit=100
                        cond (id = stock.item_id)
                Memoize [Inner] rows=0.10 loops=100 time=0.001ms hit=10
                  Index Scan [Outer] on item_revision using item_revision_id_pkey rows=0.83 loops=6 time=0.008ms hit=10
                      cond (id = stock.item_revision_id)
              Memoize [Inner] rows=1.00 loops=100 time=0.001ms hit=80
                Index Scan [Outer] on location using location_id_pkey rows=1.00 loops=40 time=0.002ms hit=80
                    cond (id = stock.location_id)
            Index Scan [Inner] on facility using facility_id_pkey rows=1.00 loops=100 time=0.001ms hit=200
                cond (id = location.facility_id)
          Memoize [Inner] rows=1.00 loops=100 time=0.000ms hit=2
            Index Scan [Outer] on unit_of_measure using unit_of_measure_id_uom_type_id_key rows=1.00 loops=1 time=0.014ms hit=2
                cond (id = stock.uom_id)
        Memoize [Inner] rows=1.00 loops=100 time=0.000ms hit=2
          Index Scan [Outer] on inventory_type using inventory_type_id_composite_key rows=1.00 loops=1 time=0.014ms hit=2
              cond (id = stock.type_id)
      Memoize [Inner] rows=1.00 loops=100 time=0.000ms hit=4
        Index Scan [Outer] on inventory_status using inventory_status_id_pkey rows=1.00 loops=2 time=0.010ms hit=4
            cond (id = stock.status_id)
== current-page-prepared-10 planning 0.048 ms, execution 8.184 ms, settings {"max_parallel_workers":"32","search_path":"inv"}
  Limit rows=100.00 loops=1 time=7.689ms hit=6138
    Index Scan [InitPlan InitPlan 1] on inventory using inventory_id_pkey rows=0 loops=0 time=0.000ms hit=0
        cond ((id)::text = $6)
    Sort [Outer] rows=100.00 loops=1 time=7.676ms hit=6138
      Nested Loop [Outer] rows=501.00 loops=1 time=6.976ms hit=6138
        Nested Loop [Outer] rows=501.00 loops=1 time=5.922ms hit=5136
          Nested Loop [Outer] rows=501.00 loops=1 time=4.910ms hit=4134
            Nested Loop [Outer] rows=501.00 loops=1 time=4.027ms hit=3132
              Nested Loop [Outer] rows=501.00 loops=1 time=3.114ms hit=2130
                Nested Loop [Outer] rows=501.00 loops=1 time=2.021ms hit=1128
                  Nested Loop [Outer] rows=501.00 loops=1 time=1.603ms hit=1026
                    Seq Scan [Outer] on inventory rows=501.00 loops=1 time=0.275ms hit=24
                        filter ((($1 IS NULL) OR ((id)::text = $1)) AND (($2 IS NULL) OR (item_id = $2)) AND (($4 IS NULL) OR (location_id = $4)) AND (($5 IS NULL) OR (status_id = $5)) AND (($6 IS NULL) OR (ROW(created_at, (id)::text) > ROW((InitPlan 1).col1, ((InitPlan 1).col2)::text)))) removed=0
                    Index Scan [Inner] on item using item_id_pkey rows=1.00 loops=501 time=0.002ms hit=1002
                        cond (id = stock.item_id)
                  Index Scan [Inner] on item_revision using item_revision_id_pkey rows=0.10 loops=501 time=0.000ms hit=102
                      cond (id = stock.item_revision_id)
                Index Scan [Inner] on location using location_id_pkey rows=1.00 loops=501 time=0.002ms hit=1002
                    cond (id = stock.location_id)
              Index Scan [Inner] on facility using facility_id_pkey rows=1.00 loops=501 time=0.001ms hit=1002
                  cond (id = location.facility_id)
                  filter (($3 IS NULL) OR (id = $3)) removed=0
            Index Scan [Inner] on unit_of_measure using unit_of_measure_id_uom_type_id_key rows=1.00 loops=501 time=0.001ms hit=1002
                cond (id = stock.uom_id)
          Index Scan [Inner] on inventory_type using inventory_type_id_composite_key rows=1.00 loops=501 time=0.001ms hit=1002
              cond (id = stock.type_id)
        Index Scan [Inner] on inventory_status using inventory_status_id_pkey rows=1.00 loops=501 time=0.001ms hit=1002
            cond (id = stock.status_id)
```

Plans of `move` (F, `s2/plans-move.txt`):

```text
== move-custom-1 planning 3.045 ms, execution 1.323 ms, settings {"max_parallel_workers":"32","search_path":"inv","plan_cache_mode":"force_custom_plan"}
  Nested Loop rows=1.00 loops=1 time=0.795ms hit=32
    Function Scan [InitPlan CTE requested] rows=1.00 loops=1 time=0.120ms hit=0
    Result [InitPlan CTE request_check] rows=1.00 loops=1 time=0.135ms hit=0
      Aggregate [InitPlan InitPlan 2] rows=0.00 loops=1 time=0.131ms hit=0
          filter (count(*) > 1) removed=1
        CTE Scan [Outer] cte=requested rows=1.00 loops=1 time=0.122ms hit=0
    LockRows [InitPlan CTE locked] rows=1.00 loops=1 time=0.339ms hit=26
      CTE Scan [InitPlan InitPlan 4] cte=request_check rows=1.00 loops=1 time=0.001ms hit=0
      Sort [Outer] rows=1.00 loops=1 time=0.272ms hit=24
        Result [Outer] rows=1.00 loops=1 time=0.237ms hit=24
          Hash Join [Outer] rows=1.00 loops=1 time=0.234ms hit=24
            Seq Scan [Outer] on inventory rows=501.00 loops=1 time=0.119ms hit=24
            Hash [Inner] rows=1.00 loops=1 time=0.040ms hit=0
              CTE Scan [Outer] cte=requested rows=1.00 loops=1 time=0.032ms hit=0
    LockRows [InitPlan CTE locked_destination] rows=1.00 loops=1 time=0.436ms hit=28
      Aggregate [InitPlan InitPlan 6] rows=1.00 loops=1 time=0.342ms hit=26
        CTE Scan [Outer] cte=locked rows=1.00 loops=1 time=0.339ms hit=26
      Sort [Outer] rows=1.00 loops=1 time=0.418ms hit=27
        Result [Outer] rows=1.00 loops=1 time=0.399ms hit=27
          Hash Join [Outer] rows=1.00 loops=1 time=0.054ms hit=1
            Seq Scan [Outer] on location rows=40.00 loops=1 time=0.016ms hit=1
            Hash [Inner] rows=1.00 loops=1 time=0.010ms hit=0
              CTE Scan [Outer] cte=requested rows=1.00 loops=1 time=0.006ms hit=0
    Nested Loop [InitPlan CTE checked] rows=1.00 loops=1 time=0.606ms hit=32
      Hash Join [Outer] rows=1.00 loops=1 time=0.580ms hit=30
        Hash Join [Outer] rows=1.00 loops=1 time=0.505ms hit=29
          Hash Join [Outer] rows=1.00 loops=1 time=0.474ms hit=29
            Seq Scan [Outer] on location_status rows=2.00 loops=1 time=0.009ms hit=1
            Hash [Inner] rows=1.00 loops=1 time=0.441ms hit=28
              CTE Scan [Outer] cte=locked_destination rows=1.00 loops=1 time=0.437ms hit=28
          Hash [Inner] rows=1.00 loops=1 time=0.005ms hit=0
            CTE Scan [Outer] cte=requested rows=1.00 loops=1 time=0.000ms hit=0
        Hash [Inner] rows=1.00 loops=1 time=0.048ms hit=1
          Hash Join [Outer] rows=1.00 loops=1 time=0.044ms hit=1
            Seq Scan [Outer] on location rows=40.00 loops=1 time=0.008ms hit=1
            Hash [Inner] rows=1.00 loops=1 time=0.004ms hit=0
              CTE Scan [Outer] cte=locked rows=1.00 loops=1 time=0.001ms hit=0
      Memoize [Inner] rows=1.00 loops=1 time=0.020ms hit=2
        Index Scan [Outer] on inventory_status using inventory_status_id_pkey rows=1.00 loops=1 time=0.016ms hit=2
            cond (id = stock_1.status_id)
    Nested Loop [Outer] rows=1.00 loops=1 time=0.778ms hit=32
      CTE Scan [Outer] cte=request_check rows=1.00 loops=1 time=0.135ms hit=0
      Aggregate [Inner] rows=1.00 loops=1 time=0.640ms hit=32
        CTE Scan [Outer] cte=checked rows=1.00 loops=1 time=0.606ms hit=32
    Limit [Inner] rows=0.00 loops=1 time=0.006ms hit=0
      Sort [Outer] rows=0.00 loops=1 time=0.005ms hit=0
        CTE Scan [Outer] cte=checked rows=0.00 loops=1 time=0.004ms hit=0
            filter (expected_row_version <> observed_row_version) removed=1
== move-custom-10 planning 2.616 ms, execution 1.236 ms, settings {"max_parallel_workers":"32","search_path":"inv","plan_cache_mode":"force_custom_plan"}
  Nested Loop rows=1.00 loops=1 time=0.666ms hit=32
    Function Scan [InitPlan CTE requested] rows=1.00 loops=1 time=0.024ms hit=0
    Result [InitPlan CTE request_check] rows=1.00 loops=1 time=0.040ms hit=0
      Aggregate [InitPlan InitPlan 2] rows=0.00 loops=1 time=0.037ms hit=0
          filter (count(*) > 1) removed=1
        CTE Scan [Outer] cte=requested rows=1.00 loops=1 time=0.026ms hit=0
    LockRows [InitPlan CTE locked] rows=1.00 loops=1 time=0.401ms hit=26
      CTE Scan [InitPlan InitPlan 4] cte=request_check rows=1.00 loops=1 time=0.002ms hit=0
      Sort [Outer] rows=1.00 loops=1 time=0.298ms hit=24
        Result [Outer] rows=1.00 loops=1 time=0.289ms hit=24
          Hash Join [Outer] rows=1.00 loops=1 time=0.284ms hit=24
            Seq Scan [Outer] on inventory rows=501.00 loops=1 time=0.193ms hit=24
            Hash [Inner] rows=1.00 loops=1 time=0.010ms hit=0
              CTE Scan [Outer] cte=requested rows=1.00 loops=1 time=0.007ms hit=0
    LockRows [InitPlan CTE locked_destination] rows=1.00 loops=1 time=0.471ms hit=28
      Aggregate [InitPlan InitPlan 6] rows=1.00 loops=1 time=0.408ms hit=26
        CTE Scan [Outer] cte=locked rows=1.00 loops=1 time=0.402ms hit=26
      Sort [Outer] rows=1.00 loops=1 time=0.464ms hit=27
        Result [Outer] rows=1.00 loops=1 time=0.456ms hit=27
          Hash Join [Outer] rows=1.00 loops=1 time=0.044ms hit=1
            Seq Scan [Outer] on location rows=40.00 loops=1 time=0.021ms hit=1
            Hash [Inner] rows=1.00 loops=1 time=0.009ms hit=0
              CTE Scan [Outer] cte=requested rows=1.00 loops=1 time=0.006ms hit=0
    Nested Loop [InitPlan CTE checked] rows=1.00 loops=1 time=0.571ms hit=32
      Hash Join [Outer] rows=1.00 loops=1 time=0.543ms hit=30
        Hash Join [Outer] rows=1.00 loops=1 time=0.506ms hit=29
          Hash Join [Outer] rows=1.00 loops=1 time=0.493ms hit=29
            Seq Scan [Outer] on location_status rows=2.00 loops=1 time=0.007ms hit=1
            Hash [Inner] rows=1.00 loops=1 time=0.475ms hit=28
              CTE Scan [Outer] cte=locked_destination rows=1.00 loops=1 time=0.471ms hit=28
          Hash [Inner] rows=1.00 loops=1 time=0.004ms hit=0
            CTE Scan [Outer] cte=requested rows=1.00 loops=1 time=0.001ms hit=0
        Hash [Inner] rows=1.00 loops=1 time=0.029ms hit=1
          Hash Join [Outer] rows=1.00 loops=1 time=0.026ms hit=1
            Seq Scan [Outer] on location rows=40.00 loops=1 time=0.008ms hit=1
            Hash [Inner] rows=1.00 loops=1 time=0.003ms hit=0
              CTE Scan [Outer] cte=locked rows=1.00 loops=1 time=0.002ms hit=0
      Memoize [Inner] rows=1.00 loops=1 time=0.020ms hit=2
        Index Scan [Outer] on inventory_status using inventory_status_id_pkey rows=1.00 loops=1 time=0.015ms hit=2
            cond (id = stock_1.status_id)
    Nested Loop [Outer] rows=1.00 loops=1 time=0.643ms hit=32
      CTE Scan [Outer] cte=request_check rows=1.00 loops=1 time=0.041ms hit=0
      Aggregate [Inner] rows=1.00 loops=1 time=0.598ms hit=32
        CTE Scan [Outer] cte=checked rows=1.00 loops=1 time=0.569ms hit=32
    Limit [Inner] rows=0.00 loops=1 time=0.005ms hit=0
      Sort [Outer] rows=0.00 loops=1 time=0.004ms hit=0
        CTE Scan [Outer] cte=checked rows=0.00 loops=1 time=0.002ms hit=0
            filter (expected_row_version <> observed_row_version) removed=1
== move-prepared-1 planning 1.971 ms, execution 1.098 ms, settings {"max_parallel_workers":"32","search_path":"inv"}
  Nested Loop rows=1.00 loops=1 time=0.818ms hit=32
    Function Scan [InitPlan CTE requested] rows=1.00 loops=1 time=0.040ms hit=0
    Result [InitPlan CTE request_check] rows=1.00 loops=1 time=0.055ms hit=0
      Aggregate [InitPlan InitPlan 2] rows=0.00 loops=1 time=0.052ms hit=0
          filter (count(*) > 1) removed=1
        CTE Scan [Outer] cte=requested rows=1.00 loops=1 time=0.042ms hit=0
    LockRows [InitPlan CTE locked] rows=1.00 loops=1 time=0.471ms hit=26
      CTE Scan [InitPlan InitPlan 4] cte=request_check rows=1.00 loops=1 time=0.002ms hit=0
      Sort [Outer] rows=1.00 loops=1 time=0.426ms hit=24
        Result [Outer] rows=1.00 loops=1 time=0.416ms hit=24
          Hash Join [Outer] rows=1.00 loops=1 time=0.410ms hit=24
            Seq Scan [Outer] on inventory rows=501.00 loops=1 time=0.304ms hit=24
            Hash [Inner] rows=1.00 loops=1 time=0.010ms hit=0
              CTE Scan [Outer] cte=requested rows=1.00 loops=1 time=0.006ms hit=0
    LockRows [InitPlan CTE locked_destination] rows=1.00 loops=1 time=0.569ms hit=28
      Aggregate [InitPlan InitPlan 6] rows=1.00 loops=1 time=0.478ms hit=26
        CTE Scan [Outer] cte=locked rows=1.00 loops=1 time=0.471ms hit=26
      Sort [Outer] rows=1.00 loops=1 time=0.563ms hit=27
        Result [Outer] rows=1.00 loops=1 time=0.553ms hit=27
          Hash Join [Outer] rows=1.00 loops=1 time=0.071ms hit=1
            Seq Scan [Outer] on location rows=40.00 loops=1 time=0.029ms hit=1
            Hash [Inner] rows=1.00 loops=1 time=0.009ms hit=0
              CTE Scan [Outer] cte=requested rows=1.00 loops=1 time=0.006ms hit=0
    Nested Loop [InitPlan CTE checked] rows=1.00 loops=1 time=0.701ms hit=32
      Hash Join [Outer] rows=1.00 loops=1 time=0.664ms hit=30
        Hash Join [Outer] rows=1.00 loops=1 time=0.623ms hit=29
          Hash Join [Outer] rows=1.00 loops=1 time=0.594ms hit=29
            Seq Scan [Outer] on location_status rows=2.00 loops=1 time=0.007ms hit=1
            Hash [Inner] rows=1.00 loops=1 time=0.572ms hit=28
              CTE Scan [Outer] cte=locked_destination rows=1.00 loops=1 time=0.569ms hit=28
          Hash [Inner] rows=1.00 loops=1 time=0.017ms hit=0
            CTE Scan [Outer] cte=requested rows=1.00 loops=1 time=0.001ms hit=0
        Hash [Inner] rows=1.00 loops=1 time=0.034ms hit=1
          Hash Join [Outer] rows=1.00 loops=1 time=0.027ms hit=1
            Seq Scan [Outer] on location rows=40.00 loops=1 time=0.008ms hit=1
            Hash [Inner] rows=1.00 loops=1 time=0.003ms hit=0
              CTE Scan [Outer] cte=locked rows=1.00 loops=1 time=0.001ms hit=0
      Memoize [Inner] rows=1.00 loops=1 time=0.028ms hit=2
        Index Scan [Outer] on inventory_status using inventory_status_id_pkey rows=1.00 loops=1 time=0.021ms hit=2
            cond (id = stock_1.status_id)
    Nested Loop [Outer] rows=1.00 loops=1 time=0.794ms hit=32
      CTE Scan [Outer] cte=request_check rows=1.00 loops=1 time=0.057ms hit=0
      Aggregate [Inner] rows=1.00 loops=1 time=0.733ms hit=32
        CTE Scan [Outer] cte=checked rows=1.00 loops=1 time=0.699ms hit=32
    Limit [Inner] rows=0.00 loops=1 time=0.005ms hit=0
      Sort [Outer] rows=0.00 loops=1 time=0.005ms hit=0
        CTE Scan [Outer] cte=checked rows=0.00 loops=1 time=0.002ms hit=0
            filter (expected_row_version <> observed_row_version) removed=1
== move-prepared-10 planning 0.051 ms, execution 0.930 ms, settings {"max_parallel_workers":"32","search_path":"inv"}
  Nested Loop rows=1.00 loops=1 time=0.593ms hit=32
    Function Scan [InitPlan CTE requested] rows=1.00 loops=1 time=0.016ms hit=0
    Result [InitPlan CTE request_check] rows=1.00 loops=1 time=0.027ms hit=0
      Index Scan [InitPlan InitPlan 2] on inv_trx_reason using inv_trx_reason_id_pkey rows=0 loops=0 time=0.000ms hit=0
          cond (id = $2)
          filter active removed=0
      Aggregate [InitPlan InitPlan 3] rows=0.00 loops=1 time=0.024ms hit=0
          filter (count(*) > 1) removed=1
        CTE Scan [Outer] cte=requested rows=1.00 loops=1 time=0.017ms hit=0
    LockRows [InitPlan CTE locked] rows=1.00 loops=1 time=0.330ms hit=26
      CTE Scan [InitPlan InitPlan 5] cte=request_check rows=1.00 loops=1 time=0.001ms hit=0
      Sort [Outer] rows=1.00 loops=1 time=0.311ms hit=24
        Result [Outer] rows=1.00 loops=1 time=0.304ms hit=24
          Hash Join [Outer] rows=1.00 loops=1 time=0.300ms hit=24
            Seq Scan [Outer] on inventory rows=501.00 loops=1 time=0.146ms hit=24
            Hash [Inner] rows=1.00 loops=1 time=0.011ms hit=0
              CTE Scan [Outer] cte=requested rows=1.00 loops=1 time=0.004ms hit=0
    LockRows [InitPlan CTE locked_destination] rows=1.00 loops=1 time=0.391ms hit=28
      Aggregate [InitPlan InitPlan 7] rows=1.00 loops=1 time=0.329ms hit=26
        CTE Scan [Outer] cte=locked rows=1.00 loops=1 time=0.325ms hit=26
      Sort [Outer] rows=1.00 loops=1 time=0.387ms hit=27
        Result [Outer] rows=1.00 loops=1 time=0.380ms hit=27
          Hash Join [Outer] rows=1.00 loops=1 time=0.049ms hit=1
            Seq Scan [Outer] on location rows=40.00 loops=1 time=0.027ms hit=1
            Hash [Inner] rows=1.00 loops=1 time=0.008ms hit=0
              CTE Scan [Outer] cte=requested rows=1.00 loops=1 time=0.005ms hit=0
    Nested Loop [InitPlan CTE checked] rows=1.00 loops=1 time=0.510ms hit=32
      Hash Join [Outer] rows=1.00 loops=1 time=0.461ms hit=30
        Hash Join [Outer] rows=1.00 loops=1 time=0.425ms hit=29
          Hash Join [Outer] rows=1.00 loops=1 time=0.414ms hit=29
            Seq Scan [Outer] on location_status rows=2.00 loops=1 time=0.007ms hit=1
            Hash [Inner] rows=1.00 loops=1 time=0.394ms hit=28
              CTE Scan [Outer] cte=locked_destination rows=1.00 loops=1 time=0.391ms hit=28
          Hash [Inner] rows=1.00 loops=1 time=0.002ms hit=0
            CTE Scan [Outer] cte=requested rows=1.00 loops=1 time=0.001ms hit=0
        Hash [Inner] rows=1.00 loops=1 time=0.030ms hit=1
          Hash Join [Outer] rows=1.00 loops=1 time=0.027ms hit=1
            Seq Scan [Outer] on location rows=40.00 loops=1 time=0.008ms hit=1
            Hash [Inner] rows=1.00 loops=1 time=0.003ms hit=0
              CTE Scan [Outer] cte=locked rows=1.00 loops=1 time=0.001ms hit=0
      Memoize [Inner] rows=1.00 loops=1 time=0.020ms hit=2
        Index Scan [Outer] on inventory_status using inventory_status_id_pkey rows=1.00 loops=1 time=0.015ms hit=2
            cond (id = stock_1.status_id)
    Nested Loop [Outer] rows=1.00 loops=1 time=0.566ms hit=32
      CTE Scan [Outer] cte=request_check rows=1.00 loops=1 time=0.027ms hit=0
      Aggregate [Inner] rows=1.00 loops=1 time=0.536ms hit=32
        CTE Scan [Outer] cte=checked rows=1.00 loops=1 time=0.508ms hit=32
    Limit [Inner] rows=0.00 loops=1 time=0.005ms hit=0
      Sort [Outer] rows=0.00 loops=1 time=0.004ms hit=0
        CTE Scan [Outer] cte=checked rows=0.00 loops=1 time=0.002ms hit=0
            filter (expected_row_version <> observed_row_version) removed=1
```

## Lane B: numbering without the row lock

### Storage design

- Each unkeyed counter takes its numbers from its own PostgreSQL sequence in the `platform` schema. The name is `number_counter_` plus the hyphenless UUIDv7 of the counter (F, `deploy/sql/project-numbering.sql::ensure_number_counter_sequences`, `gke/counters-after.tsv`).
- A companion sequence `<name>_previous` keeps the last value issued before a restart (F, same function).
- The counter row in `platform.number_counter_state` keeps the sequence name and the last number before a restart. `platform.number_counter` is now a view over `number_counter_state` and `number_counter_progress` (F, `deploy/sql/project-numbering.sql`).
- `platform.bump_counter` keeps its name for builds that still call it. It checks the bound application and calls `nextval` with `CACHE 1` (F, `project-numbering.sql::bump_counter`).
- Allocators take no row lock. PostgreSQL sequence calls do not wait for other transactions (F, [sequence.c](https://github.com/postgres/postgres/blob/REL_18_STABLE/src/backend/commands/sequence.c)).
- `platform.set_counter` restarts the sequence inside the write-log transaction (F, `project-numbering.sql::set_counter`).
- `platform.reset_number_counters` takes `ACCESS EXCLUSIVE` on the counter state before the delete and the sequence restarts. A reset keeps the counter set claims for the 30-day write-log retention (F, `crates/env/src/env_sql_effects.rs::reset_database`).
- `platform.assign_counter` refuses a null key with SQLSTATE `22004` before any write (F).

### How no number is issued twice

- `nextval` never returns the same value twice for one sequence, also when the transaction rolls back (F, PostgreSQL documentation for sequence functions).
- The move runs once, in one `READ COMMITTED` owner transaction at env apply. It drains the old pattern readers and counter writers, seeds each sequence at the committed next value, and installs the new allocator. A constraint stops a stale write to the old row. Later applies skip the move (F, `crates/env/src/project_setup.rs::apply_project_grants`, `crates/env/src/tests/numbering.rs::numbering_move_waits_for_legacy_writer_and_preserves_guest_sql`).
- A counter set restarts the sequence in the same transaction as its write-log claim. A replay of the same request returns the stored result and does not restart again (F, `services/host/src/host/app_route.rs`, test `sequence_set_replays_committed_result_and_refuses_changed_intent`).
- A counter with `gapless` keeps the row lock until the transaction ends, and returns its number on rollback. Without `gapless`, a rollback leaves a gap (F, `docs/architecture/data-access.md:507`, `:590`). The inventory counters do not use `gapless` (I, they have sequence objects).
- Values before and after the move on GKE: see [Checks after the apply](#checks-after-the-apply). The next value was 64052 for `inv_trx` and 502 for `inventory` before and after (F).

## Lanes: branch, commits and file::symbol

| Lane | Branch | Commits | Bead |
|---|---|---|---|
| A, round trip timings | `trace-round-trips` | `ddd18bec5`, merge `80b0554f9` | `wamn-3sm0g.1` |
| B, numbering | `number-gaps` | `ad7629050`, merge `acd02f7a8`, `640c9fcb6`, `4dc1183f1`, `a0b912c58`, `6dd99ec33` | `wamn-3sm0g.2`, `wamn-te3qs`, `wamn-ulf7p` |
| C, bench adjust | `inv-bench` | `284987a6f` (not merged, by rule) | `wamn-3sm0g.3`, `wamn-nj53w` |
| Grant cache | `grant-cache` | `62e843112`, merge `ef141dbbd` | `wamn-zrscn` |
| Pool ping | `pool-ping` | `4aecb28d2` | `wamn-yqly5` |
| Section 6 | `main` | `6a5e13ca3` (0.1.147), `c0c3134fa` (beads), `ef82bac12` (inventory 0.3.0) | `wamn-3sm0g.4` |

Main moved by fast-forward through `4aecb28d2`, `80b0554f9`, `ef141dbbd`, `6dd99ec33` and `c0c3134fa` (F).

Lane A, file::symbol (F, commit `ddd18bec5`):

- `services/web/src/lib.rs::proxy_upstream`: the edge request span and the session time.
- `services/web/src/proxy_trace.rs::Proxy::send`: trace context to the host and the upstream time. `ResponseBody`: the body time.
- `services/web/src/main.rs::main`: the host exporter setup. `services/web/src/lib.rs::serve`: flush on SIGTERM.
- `crates/engine/src/invocation_trace.rs::request_trace`: keeps the wash-runtime parent.
- `crates/engine/src/operation.rs::dispatch_guest_call` and `call_operation`: dispatch and guest execution.
- `crates/plugin/src/operation_sql/write_log.rs::claim_with`, `complete_with`, `WriteLog::release_open_claim`, `commit_transaction`.
- `crates/plugin/src/operation_sql/query.rs::open_stream`: preparation and the transaction identity read.
- `crates/plugin/src/operation_sql/identity.rs::finish_transaction` and `finish_guest_transaction`.
- `crates/plugin/src/operation_sql/transaction.rs::Transaction`: number and WAL statements.
- `crates/authentication/src/authorization/project_reads.rs::env_inactive`, `project_pat`, `resolve_subject`.
- `crates/postgres/src/checkout.rs::WamnPostgres::build_pool`: the statement timeout query.
- `crates/postgres/src/executor.rs::run_executor_transaction`.
- `deploy/charts/project/templates/cluster.yaml`: the statement statistics settings.
- `deploy/charts/platform/templates/edge-deployment.yaml`, `edge-egress-policy.yaml`, `network-policies.yaml`: edge export to the collector.

Lane B, file::symbol (F, commits `ad7629050`, `640c9fcb6`):

- `deploy/sql/project-numbering.sql::ensure_number_counter_sequences`, `bump_counter`, `assign_counter`, `set_counter`, `number_counter_progress`, `reset_number_counters`.
- `crates/env/src/env_sql_effects.rs::create_number_sequences`, `reset_database`.
- `crates/env/src/project_setup.rs::apply_project_grants`.
- `crates/plugin/src/number_counter.rs::validate_pattern`, `write_number`.
- `crates/plugin/src/operation_sql/transaction.rs::previous_counter_patterns` and the new spans `wamn.postgres.prepare_number_patterns`, `read_number_patterns`, `prepare_set_number_pattern`, `set_number_pattern`.
- `crates/number-pattern/src/lib.rs::parse`.
- `services/host/src/host/app_route.rs`: the counter set route.
- `crates/postgres/src/connection_options.rs::connect_options`: `.disable_statement_logging()`, so SQLx logs no statement text (`wamn-ulf7p`).
- Tests: `crates/env/src/tests/numbering.rs`, `crates/env/src/tests/migrations_live.rs::project_setup_runs_twice_and_applies_a_new_migration_after_reset`, `test-support/grant-tests/tests/project.rs::numbering_sets_require_the_bound_application_and_operation`.

Lane C, file::symbol (F, commit `284987a6f`):

- `xtask/src/inventory_bench/config.rs::parse`: two distinct positive decimals in `adjust.targets`.
- `xtask/src/inventory_bench/stock.rs::next_action`, `apply_value`: the bench adjusts between the two targets.
- `xtask/src/inventory_bench/mod.rs::run`, `packages/apps/wamn_inventory/bench/default.yaml`, `long.yaml`, `packages/apps/wamn_inventory/README.md`.

Grant cache, file::symbol (F, commit `62e843112`):

- `crates/authentication/src/authorization/store.rs::Authorization::principal_grants`, `principal_grants_from`, `cached_principal_grants`, `Expiry::expire_after_create`, `PendingGrantRead::drop`.
- `crates/authentication/src/authorization/project_reads.rs::PlatformGrantReadError`.
- `crates/plugin/src/operation.rs`, `crates/postgres/src/checkout.rs::CheckoutError`.
- The cache holds at most 1024 entries for `revocation_seconds`, 60 s for dkk/prod (F, `resize/env-document-after.json`).

Pool ping, file::symbol (F, commit `4aecb28d2`):

- `crates/postgres/src/checkout.rs::build_pool`: ping only after more than one second idle.
- `crates/postgres/src/pool.rs::POOL_PING_IDLE_TIME`.
- `crates/postgres/tests/internal/checkout_live.rs`, `crates/postgres/tests/common/pool_checkout.rs::terminate_idle_backend`.
- Bead `wamn-pxm5j` holds the ping that SQLx runs when a connection goes back to the pool. SQLx is not changed.

## Decisions that the blocks did not state

1. After stop 1, I took no step until the owner answered. The owner then authorized the env apply and a second rollout.
2. The env apply used the `value` of the `env.document` reply as the environment file, unchanged (F, `gke/env-prod.yaml`).
3. During the apply and the rollouts, the read poller sent one health `HEAD` and one `inventory.current` read each second. Each request had a 5 s limit.
4. I did not read the platform database to confirm the stored digest, because no block authorizes that read. The evidence is the rollout exit code and the code path (see [Recovery](#timeline-stops-and-recovery)).
5. The trace objects of run 3 come from hours 01 and, if the run passed 02:00, 02 of 2026-12-09. They stay on the agent machine and are not committed.
6. For the 6b trace check, the edge did not use my `traceparent`. I chose the trace whose root `wamn.edge.forward` span started within 2 s of the request.
7. The first 6c set used `GET`, which the health route answers with 404. I kept it in `net/get404` and measured again with `HEAD`, which answers 204, as the health checks of this report do.
8. Run 3 used HTTP/2 and a stream limit of 100, as run 2 did.
9. The statement statistics reset ran 6 s before the bench start, after the state read and before the sign-in.
10. The wait event sampler is one psql session that stays open. It shows in every sample as one `active` client backend with no wait event. The tables subtract it.
11. Stage tables use mean ms, so that the stages of one request add up. The p50 values are beside them where the table names them.
12. `pg_stat_statements` has no time window. Run means gave a negative trip time for small worker counts, because the planning time grows with load. So during the 8-client run, a psql session read the statement totals every 5 s (F, `run3-clients8/snap.tsv`). The stage tables take the server time of each worker count from those snapshots. This reads a statistics view only.
13. Bead `wamn-in5yf` (priority 2) holds the 96 s of 502 replies. Bead `wamn-q0bwz` (priority 1) holds stop 1. Both are beads only, with no code in this run.
14. Run 3 was client capped from 128 workers in burst 4, before its break. I ran it once more with `clients: 8` and no other change. I did not reset the statistics again, because the block allows one reset. The second run's totals are the cumulative read minus the run 3 read.
15. The stage tables at the held worker count use the 8-client run, because its steps were not client capped. They show 1, 16 and 64 workers. The run 3 tables show 1, 16 and 128 workers. Their server times come from the 8-client snapshots at the same worker count, because run 3 has no time window of its own.
16. Rollout 3 ran after three API answers in a row, 5 s apart, as the third block required. Each retry under the last block waited for the API, three NATS members and the database.
17. Beads found in this run, no code: `wamn-kx5cb` (priority 2, guest statements plan again on every call).
18. I filed no separate bead for the guest-sql pool. At the hold, the pool queue follows from the hold time per request, and the hold time follows from the full database CPU. Bead `wamn-kx5cb` holds the planning cost, the largest part of that CPU.

## Items not verified

- The cause of stop 2 at the GKE control plane (NV).
- The stored digest of dkk/prod after the third rollout. The rollout exit code and the code path show it (I), but no block authorized a read of the platform database (NV).
- The cause of the one transport error of the 8-client run. The bench does not record it (NV).
- The split of the 68 ms outside the edge at 1 worker between the network, the load balancer and the bench client. No span covers it (NV).
- The share of the server execution time that is a wait for CPU. `pg_stat_statements` does not split it, and the 5 s samples show only states (NV).

