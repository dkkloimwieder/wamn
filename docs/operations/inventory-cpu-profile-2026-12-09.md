# CPU profile and trip cost of the inventory app on a local kind platform

Date: 2026-12-09 (UTC), run from 03:22Z to 04:49Z on 2026-12-10 UTC. Item 5 of block T and its addition about the trip cost.
The platform is main at `e043ac28f`, platform 0.1.151, built by `cargo xtask build-platform` and installed on one local kind cluster.

Marks: F is a fact from the cited file or output. I is an inference from facts. NV is not verified.
Evidence paths are on the agent machine under `/var/tmp/wamn-rt/cpu-profile/`. They are not committed. Raw profiles (`perf.data`) and flame graphs (`*.svg`) stay there.
No parameter values, row values, row ids or credentials are in this report or in the kept files.

## Result in brief

- Both loads ran 70 s at 8 workers with no refusal, no unknown result and no transport error (F, `load-*/bench.txt`).
- Reads by id: 11,883 requests in 67.9 s, about 175 per second (F, `load-reads/requests.txt`). The host uses 2.15 ms of CPU per request, the app database sessions 1.49 ms, the edge 0.29 ms (F, `load-reads/*.areas.tsv`).
- Moves: 9,827 requests in 67.3 s, about 146 per second (F). The host uses 3.18 ms per request, the app database sessions 3.88 ms, the WAL sender 0.33 ms, the edge 0.41 ms (F).
- In the host, the Wasm runtime and component calls take 24 percent of CPU. Tracing takes 11 to 12 percent, the guest code 9 to 11 percent, memory allocation 8 to 10 percent (F).
- In the database sessions of reads by id, SQL-language functions take 29 percent of CPU, parse and plan 21 percent, execution 17 percent (F). TLS takes 5 percent (F).
- In moves, statement execution takes 27 percent of database CPU, and triggers, foreign key checks and PL/pgSQL functions take 19 percent (F).
- The host parses a PostgreSQL connection URL on every guest connection checkout. That costs 3.6 percent of host CPU in reads (F, stacks).
- A database trip of a read by id costs 0.42 ms above server time locally (I). On GKE it costs 1.82 ms (I, read cost report).
- About 1.4 ms of each GKE trip is gone on one fast machine with TLS still on (I). CPU speed and the node hop share that 1.4 ms (I). The split is NV.

## The run

| Step | Time (UTC) | Result |
|---|---|---|
| `cargo xtask build-platform --registry localhost:5001` | 03:22:52Z to 04:02:09Z | exit 0, 2357 s (F, `summary.txt`) |
| `cargo xtask preflight` (fresh cluster `wamn-local`) | 04:02:22Z | exit 0 (F) |
| `cargo xtask journey-cluster` | 04:04:19Z | exit 0 (F) |
| Org, environment and `wamn deploy` of inventory | 04:07:29Z to 04:17:12Z | exit 0 (F, `deploy.log`) |
| `cargo xtask inventory-example-data --rows 500` | 04:17:12Z to 04:19:29Z | 500 rows opened (F, `example-data.log`) |
| Trip phase: reset, 200 reads by id, 200 moves, `SELECT 1` | 04:21:42Z to 04:23:37Z | 200 of 200 HTTP 200 each (F, `trip/run.txt`) |
| Read warm-up, 20 s, no profile | 04:24:17Z | exit 0 (F, `warm.txt`) |
| Loads, try 1 and try 2 | 04:24:47Z to 04:34:47Z | Stacks not usable (F). See the decisions |
| Load 1, reads by id, try 3 | 04:45:40Z to 04:46:50Z | exit 0 (F, `load-reads/run.txt`) |
| Load 2, moves, try 3 | 04:47:07Z to 04:48:17Z | exit 0 (F, `load-moves/run.txt`) |

Before each measured load, the script waited until no `rustc`, `cargo` or linker ran (F, `profile.sh`). The reads load of try 3 waited 510 s for this (F).

| Load | Load average at start | Load average at end | Compile at end |
|---|---|---|---|
| Trip phase | 7.95 | 3.64 | none (F, `trip/run.txt`) |
| Reads by id, try 3 | 5.59 | 2.64 | none (F) |
| Moves, try 3 | 3.57 | 5.30 | none (F) |

The machine was not idle. Another session compiled before the reads load, and the load average stayed above 2 (F). This adds noise to the latencies, not to the CPU of the profiled processes (I).

### Method

- The bench is `cargo xtask inventory-bench` from the inv-bench branch. Configurations `reads.yaml` and `moves.yaml` set one burst of 70 s, a fixed 8 workers and 8 clients (F).
- `reads.yaml` has only `current_read`, which reads one row by id. `moves.yaml` has only `move` (F).
- The profiler is `perf` 7.0.14, system wide, at 499 Hz, for 60 s inside each load (F, `profile.sh`).
- Try 3 uses `--call-graph lbr`, the Intel last branch record, for user stacks. Kernel stacks come from frame pointers (F, `perf-record.txt`).
- LBR keeps 32 user frames, so deep stacks lose their outer frames (F, perf). Rules that look for outer frames miss some samples (I).
- Area shares are shares of sampled CPU cycles of the process (F, `classify.py`). CPU seconds come from `/proc/<pid>/stat` before the bench and after the profile (F, `ticks.txt`).
- Requests are the host request spans that end in the same window (F, `requests.txt`). ms per request is CPU seconds times the area share, divided by requests (I).
- Flame graphs: `load-reads/{host,edge,postgres,walsender}.svg` and the same in `load-moves/` (F). `inferno` made them from the folded stacks (F).

### How samples go to areas

- A sample whose leaf is in the kernel goes to a kernel area by its kernel frames: network, file and disk I/O, scheduling and waiting, memory, or other (F, `classify.py`).
- A sample whose leaf is an allocator function goes to memory allocation. This covers `mimalloc` in the host, `malloc` in the edge and `palloc` in PostgreSQL (F).
- Host and edge: the script walks from the leaf to the root. The first frame whose type or function path matches a rule decides (F).
- The rules come in this order (F, `classify.py`):

| Order | Area | Crates and paths |
|---|---|---|
| 1 | Guest JIT code | `[perf-<pid>.map]` |
| 2 | TLS | `rustls`, `aws_lc` |
| 3 | Tracing and export | `tracing_subscriber`, `tracing_opentelemetry`, `opentelemetry` |
| 4 | SQL client | `sqlx`, `wamn_postgres` |
| 5 | Authentication | `wamn_authentication`, signature crates |
| 6 | JSON | `serde_json`, `wamn_engine::operation::json` |
| 7 | Component start | instantiation and store creation |
| 8 | Wasm runtime | `wasmtime`, `wash_runtime::engine`, `wamn_engine` |
| 9 | HTTP | `hyper`, `wamn_web`, `wash_runtime::host::http` |
| 10 | Async runtime | `tokio` |

- Wrappers such as `tracing::instrument` and `core` glue match no rule. So the nearest specific frame decides (F).
- PostgreSQL: the first area in a fixed order whose pattern matches any frame decides. The order: TLS, logical decoding, WAL flush, WAL insert, triggers and PL/pgSQL, SQL-language functions, parse and plan, session reset, commit, execution, protocol (F).
- The guest code is JIT code with no symbols. Its frames show as `[perf-<pid>.map]` (F). The guest components have no per-function names here (NV).
- The PostgreSQL image is stripped. About 20 percent of database samples have a `[postgres]` leaf with no name (F). Their callers still place them in an area (F).

## Profile of reads by id

Load 1: 11,883 requests, 67.9 s (F, `load-reads/requests.txt`). Bench p50 45.0 ms, p95 47.2 ms, about 175 replies per second (F, `load-reads/bench.txt`).

### Host, 25.55 s of CPU, 0.38 cores, 2.15 ms per request (F)

| Area | Share | ms per request | Top functions (share of the host) |
|---|---|---|---|
| Wasm runtime and component calls | 23.6 % | 0.508 | host call wrappers of `func_wrap_concurrent` 1.3 %, `func_loc` 0.8 %, fiber resume and `hand_off` 0.9 % |
| Kernel network | 12.0 % | 0.258 | scheduler updates in socket calls 0.8 %, `nft_do_chain` 0.3 % |
| Tracing and export | 11.4 % | 0.246 | `OpenTelemetryLayer` 1.8 %, `span_data` 1.2 %, `sharded_slab` release 0.8 % |
| Wasm guest code (JIT) | 10.8 % | 0.232 | guest code with no symbols 10.4 % |
| Memory allocation | 9.7 % | 0.209 | `_mi_page_malloc_zero` 4.7 %, `mi_free` 1.5 %, `_mi_page_free_collect` 1.2 % |
| Async runtime | 7.8 % | 0.167 | tokio worker `run`, `FuturesUnordered` polls |
| SQL client and PostgreSQL protocol | 5.3 % | 0.114 | `sqlx` stream `yield`, socket reads, URL parsing (below) |
| Kernel memory, other, scheduling | 10.0 % | 0.214 | page faults, `vdso` clock reads, `futex` waits |
| HTTP server and client | 2.8 % | 0.060 | `handle_http_request`, `hyper` dispatcher |
| Kernel file and disk I/O | 1.8 % | 0.038 | `statx` and reads of `/etc/passwd` (below) |
| Authentication and signature checks | 1.4 % | 0.030 | `authenticate`, hashing |
| TLS | 1.3 % | 0.027 | `rustls` `process_new_packets`, `decrypt` |
| JSON conversion | 1.0 % | 0.021 | `format_escaped_str`, `request_value` |
| Component start | 0.5 % | 0.010 | store access |
| Other | 0.7 % | 0.016 | drop glue |

- Every guest connection checkout calls `PgConnectOptions::from_str` through `HostCredentials::resolve` and `WamnPostgres::ensure_pool` (F, stacks in `load-reads/host.folded`).
- That parse reads the user name from `/etc/passwd` and calls `statx` for a password file. It takes 3.6 percent of host CPU (F).
- The source is `crates/postgres/src/host_project.rs` and `crates/postgres/src/pool.rs`, from the stack names (F). The fix is outside this block (I).
- Tracing runs at full sampling on kind. GKE samples 10 percent of traces, so its tracing share is smaller (I).

### Edge, 3.39 s of CPU, 0.05 cores, 0.29 ms per request (F)

| Area | Share | ms per request | Top functions (share of the edge) |
|---|---|---|---|
| Kernel network | 25.4 % | 0.073 | `nft_do_chain` 0.7 %, `fib_table_lookup` 0.5 %, `__inet_lookup_established` 0.4 % |
| Tracing and export | 24.4 % | 0.070 | memory copies 4.1 %, `OpenTelemetryLayer` 3.6 %, `span_data` 1.3 % |
| HTTP server and client | 23.8 % | 0.068 | memory copies 3.1 %, `from_bytes` 1.3 %, `hyper` dispatcher 0.9 % |
| Async runtime | 13.6 % | 0.039 | tokio `run`, `send` polls |
| Memory allocation | 4.2 % | 0.012 | `malloc` 2.4 %, `free` 1.3 % |
| Kernel other, scheduling, file, memory | 8.5 % | 0.024 | `vdso`, timers, `writev` |

The edge opened 117 upstream connections for 12,326 requests (F, `load-reads/spans.db`, `wamn.edge.connect`). So the edge keeps and reuses its host connections (I).

### App database sessions, 8 backends, 17.75 s of CPU, 0.26 cores, 1.49 ms per request (F)

| Area | Share | ms per request | Top functions (share of the sessions) |
|---|---|---|---|
| SQL-language functions (`fmgr_sql`) | 28.7 % | 0.429 | heap scans `heap_getnextslot` 12.4 %, `heap_prepare_pagescan` 5.1 %, visibility checks 3.0 % |
| Parse and plan | 21.0 % | 0.313 | `base_yyparse` 3.3 %, parse analysis 8.2 %, planner 7.0 % |
| Statement execution | 16.8 % | 0.250 | executor start 10.5 % (whole stacks), `CheckExprStillValid` 0.4 % |
| Kernel network | 8.1 % | 0.121 | socket sends and receives |
| Memory allocation | 6.3 % | 0.093 | `palloc0` 1.8 %, `AllocSetAlloc` 1.3 %, memory context creation 0.7 % |
| TLS | 5.3 % | 0.079 | `libssl` 1.5 %, `libcrypto` 1.3 % |
| Protocol and messages | 3.5 % | 0.052 | `PostgresMain` |
| Session reset statements | 3.2 % | 0.048 | `ResetAllOptions` 0.4 %, `pg_prepared_statement` 0.2 % |
| Commit, start and end of transactions | 1.8 % | 0.027 | `LockReleaseAll`, `AtEOXact_GUC` |
| Triggers and PL/pgSQL | 1.4 % | 0.021 | `plpgsql.so` |
| Kernel other and scheduling, other | 3.9 % | 0.056 | |
| WAL insert, WAL flush, locks | 0.1 % | 0.002 | |

- The SQL functions run as `SECURITY DEFINER` from `ExecSetParamPlan`, so a statement calls them in an init plan (F, stacks).
- `wamn_authority.current_identity()` is a SQL function that reads `platform.tx_identity` (F, `deploy/sql/record-history.sql:87`). `current_app()` and `current_principal_id()` call it (F, `:108`, `:116`).
- After the loads, `platform.tx_identity` held 5 live and 24 dead rows in 958,464 bytes. It had 45,650 sequential scans and 291,078 index scans (F, `pg_stat_all_tables`).
- So a part of these calls scans about 117 pages of a nearly empty table (I). Which function and which statement start the scans is NV.
- Planning is 0.14 ms per request in `pg_stat_statements` (F, `trip/parta.out`). Parse and analysis are outside that count (I).

### WAL sender of the CDC reader, 0.07 s of CPU, 0.006 ms per request (F)

Reads write no WAL that the CDC reader publishes (I). The WAL sender spends its little CPU on kernel network 28 percent, decoding 26 percent and TLS 19 percent (F).

## Profile of moves

Load 2: 9,827 requests, 67.3 s (F, `load-moves/requests.txt`). Bench p50 51.8 ms, p95 55 to 93 ms, about 146 replies per second (F, `load-moves/bench.txt`).

### Host, 31.20 s of CPU, 0.46 cores, 3.18 ms per request (F)

| Area | Share | ms per request | Top functions (share of the host) |
|---|---|---|---|
| Wasm runtime and component calls | 24.6 % | 0.782 | host call wrappers, `func_loc` 0.8 %, fiber resume |
| Kernel network | 12.2 % | 0.387 | scheduler updates in socket calls 0.9 % |
| Tracing and export | 12.1 % | 0.384 | `OpenTelemetryLayer` 1.9 %, `span_data` 1.3 %, `sharded_slab` 0.7 % |
| Wasm guest code (JIT) | 9.0 % | 0.285 | guest code with no symbols 8.6 % |
| Async runtime | 9.0 % | 0.284 | tokio worker `run`, `FuturesUnordered` polls |
| Memory allocation | 8.3 % | 0.262 | `_mi_page_malloc_zero` 3.7 %, `mi_free` 1.5 % |
| SQL client and PostgreSQL protocol | 5.6 % | 0.178 | `sqlx` receive and stream `yield` |
| Kernel other, memory, scheduling | 9.7 % | 0.309 | `vdso`, page faults, `futex` |
| HTTP server and client | 2.9 % | 0.092 | `hyper` dispatcher, `handle_http_request` |
| Kernel file and disk I/O | 1.7 % | 0.054 | `statx`, `/etc/passwd` reads |
| JSON conversion | 1.3 % | 0.043 | `format_escaped_str`, `deserialize` |
| TLS | 1.3 % | 0.041 | `rustls` `process_new_packets`, `complete_io` |
| Authentication and signature checks | 1.2 % | 0.037 | `authenticate` |
| Component start, other | 1.1 % | 0.036 | store access, drop glue |

### Edge, 4.00 s of CPU, 0.06 cores, 0.41 ms per request (F)

| Area | Share | ms per request | Top functions (share of the edge) |
|---|---|---|---|
| HTTP server and client | 27.1 % | 0.110 | memory copies 3.0 %, `from_bytes` 1.5 %, `wamn_web::respond` 1.2 % |
| Kernel network | 26.4 % | 0.107 | `__inet_lookup_established` 0.5 %, memory cgroup accounting 0.5 % |
| Tracing and export | 21.9 % | 0.089 | `OpenTelemetryLayer` 3.1 %, memory copies 2.9 % |
| Async runtime | 12.2 % | 0.050 | tokio `run` and `turn` |
| Memory allocation | 4.5 % | 0.018 | `malloc` 2.6 %, `free` 1.3 % |
| Kernel other, scheduling, file, memory | 8.0 % | 0.033 | timers, `vdso`, `writev` |

### App database sessions, 38.16 s of CPU, 0.57 cores, 3.88 ms per request (F)

| Area | Share | ms per request | Top functions (share of the sessions) |
|---|---|---|---|
| Statement execution | 26.9 % | 1.046 | executor start 16.3 % (whole stacks), `CheckExprStillValid` 0.9 % |
| Triggers, foreign key checks and PL/pgSQL | 18.9 % | 0.734 | `RI_FKey_check_ins` 4.8 %, `AfterTriggerEndQuery` 1.8 %, `plpgsql.so` 1.2 % |
| Parse and plan | 15.6 % | 0.604 | `base_yyparse` 2.1 %, parse analysis 5.3 %, planner 6.0 % |
| Memory allocation | 8.2 % | 0.319 | `palloc0` 2.6 %, `AllocSetAlloc` 1.9 % |
| SQL-language functions (`fmgr_sql`) | 7.3 % | 0.284 | heap scans inside the functions |
| Kernel network | 5.8 % | 0.225 | socket sends and receives |
| TLS | 3.9 % | 0.152 | `libcrypto` 1.2 %, `libssl` 0.8 % |
| Protocol and messages | 2.7 % | 0.106 | `PostgresMain` |
| Kernel file and disk I/O | 2.2 % | 0.087 | `ext4` writes of WAL and data |
| Session reset statements | 1.4 % | 0.056 | `ResetAllOptions`, `set_config_with_handle` |
| Commit, start and end of transactions | 1.0 % | 0.040 | `LockReleaseAll`, `AtEOXact_GUC` |
| WAL insert | 0.4 % | 0.016 | `XLogInsertRecord`, `pg_comp_crc32c_avx512` |
| WAL write and flush | 0.2 % | 0.006 | `fdatasync` |
| Kernel other and scheduling, other | 5.3 % | 0.199 | |

- WAL takes 0.6 percent of database CPU in moves (F). The commit flush waits off CPU, so a sampling profile does not show it (I).
- The commit span of a move has p50 4.16 ms under load and 4.57 ms one at a time (F, `load-moves/spans.db`, `trip/cd.out`). Most of that is the wait for the WAL flush to the laptop disk (I).

### WAL sender of the CDC reader, 3.19 s of CPU, 0.05 cores, 0.33 ms per request (F)

| Area | Share | ms per request | Top functions (share of the WAL sender) |
|---|---|---|---|
| Kernel network | 36.9 % | 0.120 | `nft_do_chain` 1.1 %, `fib_table_lookup` 0.8 % |
| Logical decoding and send | 29.3 % | 0.095 | unnamed `[postgres]` 10.4 %, `hash_search_with_hash_value` 1.5 %, `pgoutput.so` 0.9 % |
| TLS | 17.0 % | 0.055 | `libssl` 5.2 %, `libcrypto` 3.5 % |
| Kernel other, file, scheduling | 10.9 % | 0.035 | |
| Memory allocation, other, protocol | 6.0 % | 0.020 | |

## Trip cost, local against GKE

The trip phase ran before the loads, as the addition asks (F, `trip/run.txt`).

- Trace sampling was already every request. The kind values set `traceSamplingRatio: 1`, and the host had `OTEL_TRACES_SAMPLER_ARG=1` (F, `deploy/charts/platform/values-kind.yaml`, `trip/run.txt`). I changed nothing.
- One `pg_stat_statements_reset()` at 04:21:43Z (F). Then 200 reads by id and 200 moves, one at a time, with a pause of 0.2 s (F).
- The client was `curl` over HTTP on port 80 with the API service token (F, `trip.sh`). 200 of 200 replies were HTTP 200 for each type (F).
- Every request has a trace: 200 reads by id and 200 moves (F, `trip/cd.out`).

### Trip table, local

Same layout as part C of [the read cost report](inventory-read-cost-2026-12-09.md#part-c-what-one-trip-costs). Span times are means of 200 traces. Server times are means of 200 requests from `pg_stat_statements` (F, `trip/cd.out`, `trip/parta.out`). The overhead is the difference (I).

| Request | Trip | Span, ms | Server, ms | Overhead, ms |
|---|---|---|---|---|
| Read by id | Begin batch (`bind_identity`) | 0.761 | 0.249 | 0.512 |
| Read by id | Guest statement (`wamn.postgres`) | 0.438 | 0.065 | 0.373 |
| Read by id | Commit batch with session reset (`commit`) | 0.556 | 0.194 | 0.362 |
| Read by id | Connection checkout, no ping in 200 reads | 0.143 | | |
| Move | Begin batch | 0.976 | 0.357 | 0.619 |
| Move | Two guest statements | 3.033 | 1.956 | 1.077 |
| Move | Commit batch with session reset | 7.394 | 0.408 | 6.986 |

- The server time of a read by id is 0.51 ms locally against 1.39 ms on GKE (F, both reports). That is a factor of 2.7 (I).
- The move commit has p50 4.57 ms and p95 13.7 ms (F, `trip/spans.db`). The mean includes the WAL flush to a laptop disk (I).
- The edge request span of a read by id is 3.72 ms locally against 15.41 ms on GKE (F).
- The edge opened a host connection for 32 of 404 requests (F, `trip/spans.db`). On GKE at 0.1.150 it opened one for every request (F, read cost report).

Trivial statement from the database pod itself (F, `trip/socket.txt`):

| Path | Mean, ms | p50, ms | p95, ms |
|---|---|---|---|
| `SELECT 1` over the local socket, one session, 200 statements, local | 0.056 | 0.050 | 0.090 |
| The same on GKE (read cost report) | 0.200 | 0.175 | 0.355 |

### Each trip beside GKE

| Request | Trip | Overhead on GKE, ms | Overhead locally, ms |
|---|---|---|---|
| Read by id | Begin batch | 2.212 | 0.512 |
| Read by id | Guest statement | 1.893 | 0.373 |
| Read by id | Commit batch with session reset | 1.361 | 0.362 |
| Read by id | Connection checkout (span) | 0.711 | 0.143 |
| Move | Begin batch | 1.638 | 0.619 |
| Move | Two guest statements | 2.620 | 1.077 |
| Move | Commit batch with session reset | 2.775 | 6.986 |

GKE values: [read cost report, part C](inventory-read-cost-2026-12-09.md#part-c-what-one-trip-costs) (F). Local values: the table above (I).

What differs between the two columns:

| Item | GKE | Local |
|---|---|---|
| Node hop, host to database | Yes, node `k77b` to node `fpjm` (F, read cost report) | No, one node (F, `trip/placement.txt`) |
| TLS to the database | On, `pg_stat_ssl` (F, read cost report) | On, TLSv1.3 for `wamn_app_login` and `wamn_cdc` (F, `trip/tls.txt`) |
| Network layer | GKE Dataplane V2 with the `anetd` agent (F, read cost report) | kindnet with nftables and veth pairs on one node (F, `nft_do_chain` and `veth` in stacks) |
| Machine | 3 nodes `e2-standard-2`, 2 vCPU each (F, `gcp.md`, run 6 report) | One laptop, Intel i7-1185G7, 8 threads, up to 4.8 GHz (F, `lscpu`) |
| Platform | 0.1.150, edge sends `Connection: close` (F, read cost report) | 0.1.151, edge keeps connections (F, `e043ac28f`, spans) |

TLS is on locally, as on GKE. The addition asks for a TLS-off table only for a local run with TLS off. So a TLS-off table is NV.

### Conclusion (I)

- Host and database share one fast machine with TLS on. There a read trip costs 0.42 ms above server time (I). On GKE it costs 1.82 ms (I, read cost report).
- So 1.40 ms of each GKE trip does not stay on one machine (I).
- Server work is 2.7 times slower on GKE, and a local-socket `SELECT 1` is 3.6 times slower (I). If the local overhead grows by the same factor, it is 1.1 to 1.5 ms on GKE (I).
- That assigns 1.1 to 1.5 ms per trip to the host and database CPUs, and 0.3 to 0.7 ms to the node hop (I). These two numbers are estimates, not measurements.
- TLS is on in both runs. The local profile puts TLS at about 0.035 ms of CPU per trip, host and database together (I, from TLS shares above). So TLS is a small part of the trip (I).
- In the host, the SQL client, TLS and kernel network take at most 0.40 ms of CPU per read by id (I). Part of the kernel network time is the edge to host hop (I).
- To split CPU from the node hop, send `SELECT 1` from a pod on the host node and from a pod on the database node. That stays NV.
- The move commit does not follow this rule. Locally it waits for a slower disk flush (I).

## Local run against GKE

| Item | GKE runs 6 to 8 | This local run |
|---|---|---|
| CPU | `e2-standard-2`, 2 vCPU per node (F) | i7-1185G7, 8 threads, shared with another session's compiles (F) |
| Nodes | 3, edge, host and database on different nodes (F) | 1 kind node (F) |
| Client path | Internet, Google load balancer, HTTPS, HTTP/2 (F, `gcp.md`) | `localhost` port 80, traefik, plain HTTP/1.1 (F, `profile.sh`, pods) |
| Edge to host and host to database | Cross-node through Dataplane V2 (F) | veth pairs on one node through kindnet (F) |
| Image build | `cargo xtask build-platform`, release (I) | The same command, release with thin LTO (F, `Dockerfile`, `Cargo.toml`) |
| Database | CloudNativePG, 500m and 1Gi from run 2 (F, `gcp.md`). The size in runs 6 to 8 is NV here | CloudNativePG, PostgreSQL 18.7, 500m request and 1Gi, no CPU limit, `synchronous_commit` on, `shared_buffers` 128MB (F, `pg-settings.txt`) |
| Guest pool | 32 (F, run 6 report) | 32 (F, `env.json`) |
| TLS to the database | On (F) | On (F) |
| Trace sampling | 10 percent (F, `gcp.md`) | 100 percent (F) |
| Data | 501 rows (F, `gcp.md`) | 500 rows (F, `example-data.log`) |
| Load | `long.yaml`, mixed operations, 1 to 512 workers (F) | One operation, 8 workers fixed, 70 s (F) |

- The bench p50 of a read is 45.0 ms, but the edge span p50 is 3.29 ms (F, `load-reads/bench.txt`, `load-reads/spans.db`). About 41 ms per request lies between the bench client and the edge (I).
- A wait of about 40 ms matches a TCP delayed acknowledgement on the client or traefik hop (I). The cause is NV.
- So the local loads run at the rate this wait allows, not at a CPU limit (I). Host, database and edge together use about 0.7 cores in reads (F).
- GKE runs 6 and 7 show 6.6 to 7.8 ms of database CPU per reply (F, run 6 report). The host shows 4.6 to 5.0 ms, the edge 1.2 to 1.3 ms (F). Their mix and machines differ, so the numbers do not compare one to one (I).

## Decisions

1. 03:22:46Z. Build from the cpu-profile worktree at `e043ac28f`. The platform images are release builds that `cargo xtask build-platform` makes.
2. 03:24:09Z. The kind cluster is `wamn-local`, because `xtask/src/kind.rs:12` fixes that name. No kind cluster existed before. Its kubeconfig was a private file of my own.
3. 03:24:09Z. An untracked scratch test target, `tests/journey-tests/tests/profile_setup.rs`, deployed the app with the journey helpers. It ran `wamn org create`, `wamn env create`, `wamn env apply`, `wamn deploy`, `create-role`, `grant-permission` and `create-api-service`. I removed it at the end.
4. 03:24:09Z. The bench and the example data used an API service token with a 6 h lifetime, in a private 0700 folder. I deleted it at the end.
5. 04:07:50Z. The bench exists only on inv-bench. I built its `xtask` from the inv-bench worktree into a separate target folder. No tracked file changed.
6. 04:24:46Z. TLS to the database is on locally. The trip table ran once, with TLS on. A TLS-off table is NV.
7. 04:24:46Z. Trace sampling was already every request on kind. I changed no setting.
8. 04:31:37Z. Try 1 ran `perf` as my user. It had no maps of the container processes, because their `/proc` maps need root. I deleted its `perf.data`.
9. 04:31:37Z. Try 2 ran the same `perf` binary inside my kind node container, with its libraries copied to `/opt` in the node. No sysctl and no host package changed.
10. 04:37:00Z. Try 2 DWARF stacks gave no user frames for the host. A 4 s test with LBR stacks gave full host stacks. Try 3 repeated both loads with LBR.
11. 04:52:35Z. The report uses only try 3 profiles. Raw trace files were deleted after loading. `spans.db` keeps span names, times, service and `url.path`.

## Stops and retries

- No stop. No step failed three times with the same error (F).
- Loads try 1 at 04:24:47Z and 04:26:20Z: bench exit 0, stacks without user frames (F, `load-reads-try1/`, `load-moves-try1/`).
- Loads try 2 at 04:31:57Z and 04:33:22Z: bench exit 0, host user stacks empty (F, `try2-analysis/`).
- Loads try 3 at 04:37:04Z and 04:47:02Z: bench exit 0, full stacks (F).

## Cleanup

At 04:55:46Z I deleted the kind cluster `wamn-local` and the target folder `/home/kaalin/.cache/wamn-target/cpu-profile` (F, `cleanup.txt`).
I also removed the scratch test target, the build output under `target/` and `packages/target/` of the cpu-profile worktree, and the private folders (F).
The private folders held the token, the kubeconfig files and the observer password (F). The run folder stays (F).
