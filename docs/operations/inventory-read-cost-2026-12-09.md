# Where a read and an insert spend their time: inventory on GKE

Date: 2026-12-09 (UTC). Cluster `wamn` in project `wamn-dev`, org `dkk`, environment `prod`, app `inventory`.
The platform is as runs 6 and 7 left it: 0.1.150, inventory 0.5.0, `guest_pool_size` 32 ([runs 6 and 7](inventory-bench-report-2026-12-09-run6.md)).

Marks: F is a fact from the cited file or output. I is an inference from facts. NV is not verified.
Evidence paths are on the agent machine under `/var/tmp/wamn-rt/measure/`. They are not committed, and no trace data is committed. Source citations are at main `69015d99a`.

## Result in brief

- A read by id takes 15.4 ms inside the edge (F, mean of 23 traces). PostgreSQL works 1.4 ms of it (F, statement statistics of 200 reads).
- The three database trips of a read by id take 6.9 ms in their spans (F). So 5.5 ms are trip overhead outside the server (I). That is about 1.8 ms per trip.
- A move takes 20.7 ms inside the edge (F, 20 traces). PostgreSQL works 5.4 ms, and the four trips carry 7.0 ms of overhead (I).
- A trivial statement over the local socket of the database pod takes 0.20 ms (F). The trip overhead is about 9 times that (I). The cross-node part and the TLS part have no separate timing (NV).
- The move header insert (`post.sql`) executes in 3.3 ms per call (F). EXPLAIN puts 2.4 ms of its 5.4 ms in triggers, and 1.1 ms of that in foreign key checks (F).
- The edge opens a new TCP connection to the host for every request: 2.2 to 2.9 ms per request (F).
- No NATS message is on the request path of a read or a move (F, source and traces). After a move commits, the CDC reader publishes 3 events (F, source).
- At 2.6 requests per second, the `anetd` pods show no CPU above the idle minute (I).

## The run

| Step | Time | Result |
|---|---|---|
| `gcloud auth list` | 21:49:12Z | Only `wamn-agent@wamn-dev.iam.gserviceaccount.com` (F) |
| Checks | 21:49:12Z | 3 nodes Ready, NATS 3 of 3, database ready instances 1, health 204 (F) |
| Idle minute | 21:49:15Z to 21:50:15Z | No requests from the agent (F) |
| The one statement statistics reset | 21:50:16Z | `pg_stat_statements_reset()` (F) |
| 200 reads by id, one at a time | 21:50:17Z to 21:51:33Z | 200 of 200 HTTP 200 (F) |
| 200 first pages, one at a time | 21:51:33Z to 21:53:02Z | 200 of 200 HTTP 200 (F) |
| 200 moves of one row between two locations, one at a time | 21:59:38Z to 22:00:56Z | 200 of 200 HTTP 200 (F) |
| Trip test in the database pod | 22:07:10Z to 22:07:13Z | Socket only (F) |
| EXPLAIN of move, adjust and status change, 5 rolled-back transactions each | 22:07:44Z | psql exit 0 (F) |

A pause of 0.2 s separates the requests. A `pg_stat_statements` snapshot follows each phase, and the tables use the differences between snapshots (F).
The client is `curl` on the agent machine, with a new process and connection per request (F). The client measured 172 ms for a read by id (F). About 157 ms of that is outside the edge, in the internet path, TLS setup and process start (I).

## Part A: server time of one read

Mean per request over 200 requests, from the statement statistics (F, `parta.sql`). Times are server milliseconds: planning plus execution.

| Group | Statements | Read by id, ms | First page, ms |
|---|---|---|---|
| Begin batch | `BEGIN READ ONLY`, WAL position, `COMMIT`, `BEGIN … REPEATABLE READ`, caller insert, `SET TRANSACTION READ ONLY`, `set_config`, statement cache owner | 0.617 | 0.442 |
| Guest statement | `by_id.sql` or `current.sql` | 0.409 | 7.503 |
| Commit batch | caller check, `SET LOCAL statement_timeout`, `COMMIT` | 0.208 | 0.231 |
| Session reset | 9 statements from `RESET SESSION AUTHORIZATION` to the prepared statement count | 0.151 | 0.148 |
| Total | | 1.385 | 8.324 |

- The largest begin statement is the statement cache owner read, 0.33 ms per read by id (F). The caller insert into `platform.tx_identity` takes 0.13 ms (F).
- `by_id.sql` executes in 0.11 ms (F). It planned 21 times in 200 calls, for 2.9 ms per plan (F). Planning is 0.30 of its 0.41 ms on average (F).
- `current.sql` executes in 7.4 ms for a page of 100 rows and planned 6 times (F).
- A `COMMIT` shows 0.001 ms (F). `pg_stat_statements` does not count the work after the `COMMIT` statement returns (I).
- The platform login ran 0.4 statements per read in the background, 0.12 ms (F). These are not in the table.

## Part B: server time of one move

Mean per move over 200 moves (F, `parta.sql`).

| Group | Statements | Move, ms |
|---|---|---|
| Begin batch | `BEGIN … READ COMMITTED`, caller insert, `set_config`, causation message, statement cache owner, write-log claim | 0.803 |
| Guest statements | `plan.sql` 0.59 ms, `post.sql` 3.33 ms | 3.932 |
| Commit batch | caller check, `SET LOCAL statement_timeout`, write-log result, `COMMIT` | 0.400 |
| Session reset | 9 statements | 0.222 |
| Total | | 5.357 |

The write-log claim is the largest begin statement, 0.36 ms (F). The write-log result update takes 0.23 ms (F). The `COMMIT` flush to disk is not in these numbers (I). `synchronous_commit` is `on` with no standby (F).

EXPLAIN (ANALYZE, BUFFERS) of each statement, as `wamn_app_login` with a caller bound, each in a transaction that was rolled back (F, `explain/explain.tsv`). Means of runs 2 to 5. The prepared statements plan on each run, so planning is higher than in the host, which mostly runs cached plans (I).

| Operation, statement | Planning, ms | Execution, ms | In triggers, ms | Outside triggers, ms |
|---|---|---|---|---|
| Move, `plan.sql` | 2.35 | 1.31 | 0 | 1.31 |
| Move, `post.sql` | 2.05 | 5.38 | 2.42 | 2.96 |
| Adjust, `plan.sql` | 1.34 | 0.80 | 0 | 0.80 |
| Adjust, `post.sql` | 1.46 | 3.65 | 1.49 | 2.16 |
| Status change, `plan.sql` | 1.32 | 0.69 | 0 | 0.69 |
| Status change, `post.sql` | 1.53 | 4.07 | 1.86 | 2.21 |

Time of every trigger of `post.sql` by name, ms per statement (F):

| Trigger | Table | Calls | Move | Adjust | Status change |
|---|---|---|---|---|---|
| `wamn_record_history_log` | `inv.inventory` | 1 | 0.756 | 0.579 | 0.602 |
| `wamn_record_history_stamp` | `inv.inventory` | 1 | 0.248 | 0.166 | 0.200 |
| `wamn_record_history_stamp` | `inv.inv_trx` | 1 | 0.132 | 0.089 | 0.129 |
| `wamn_record_history_stamp` | `inv.inv_trx_line` | 1 | 0.215 | 0.114 | 0.103 |
| Foreign key checks | `inv.inv_trx_line` | 15 | 0.757 | 0.402 | 0.531 |
| Foreign key checks | `inv.inv_trx` | 3 | 0.124 | 0.135 | 0.189 |
| Foreign key checks | `inv.inventory` | 1 | 0.185 | 0 | 0.107 |

- `wamn_record_history_log` writes one row to `inv.inventory_history` (F, `packages/apps/wamn_inventory/history/0004_record_history.sql:275`). Its insert takes 0.16 ms in the statement statistics (F).
- A line insert checks 15 foreign keys (F). PostgreSQL names these triggers `RI_ConstraintTrigger_…` (F).
- `platform.next_number` uses a PostgreSQL sequence for `inv_trx` and fires no trigger (F, source).
- The `plan.sql` statements have no trigger (F).

## Part C: what one trip costs

Pod placement during the measurement (F, `placement.txt`):

| Pod | Node |
|---|---|
| Edge `wamn-edge` | `79gv` |
| Host `hostgroup-h-prod-…` | `k77b` |
| Inventory database | `fpjm` |
| `wamn-nats-0`, `-1`, `-2` | `fpjm`, `79gv`, `k77b` |
| CDC reader | `79gv` |

So every request crosses from node `79gv` to `k77b`, and every database trip crosses from `k77b` to `fpjm` (F).

Trip time from the traces against server time from part A (F for the span and server columns, I for the overhead).

| Request | Trip | Span, ms | Server, ms | Overhead, ms |
|---|---|---|---|---|
| Read by id | Begin batch (`bind_identity`) | 2.829 | 0.617 | 2.212 |
| Read by id | Guest statement (`wamn.postgres`) | 2.302 | 0.409 | 1.893 |
| Read by id | Commit batch with session reset (`commit`) | 1.720 | 0.359 | 1.361 |
| Read by id | Connection checkout, with a ping after 1 s idle | 0.711 | | |
| Move | Begin batch | 2.441 | 0.803 | 1.638 |
| Move | Two guest statements | 6.552 | 3.932 | 2.620 |
| Move | Commit batch with session reset | 3.397 | 0.622 | 2.775 |

The move commit overhead includes the WAL flush of the commit (I). A read only transaction has no flush (I).

Trivial statement from the database pod itself (F, `trip/`):

| Path | Mean, ms | p50, ms | p95, ms |
|---|---|---|---|
| `SELECT 1` over the local socket, one session, 200 statements | 0.200 | 0.175 | 0.355 |
| New connection over the local socket, `SELECT 1`, close, 25 times, psql start included | 57.9 | 57.9 | 60.2 |
| `SELECT 1` over the database Service with TLS | NV | NV | NV |
| `SELECT 1` from the host's node to the database node | NV | NV | NV |

The guest connections use TLS (F, `pg_stat_ssl`). The TLS test needs a client credential, and the session refused my use of the pod's replication certificate. I did not work around it.
The cross-node part needs a pod on node `k77b`. To measure the network and TLS part of a trip, run psql in a pod there with the TLS settings of the app login. Send `SELECT 1` to the `-rw` Service. To separate the node crossing, run the same pod on node `fpjm`. This block creates no pod, so both are NV.

## Part D: host and app component

Every span of a read by id from the edge receiving the request to the edge sending the reply. Means over 23 traces (F, `cd-reads.out`). A span's own time is its time without its child spans.

| Span | Service | Parent | Duration, ms | Own time, ms |
|---|---|---|---|---|
| `wamn.edge.forward` | edge | none | 15.405 | 0.122 |
| `wamn.edge.outbound` | edge | `forward` | 15.263 | 0.093 |
| `wamn.edge.session` | edge | `forward` | 0.021 | 0.021 |
| `wamn.edge.connect` | edge | `outbound` | 2.421 | 2.421 |
| `wamn.edge.first_byte` | edge | `outbound` | 12.356 | 12.356 |
| `wamn.edge.body` | edge | `outbound` | 0.394 | 0.394 |
| `GET` | host | `forward` | 11.164 | 0.063 |
| `invoke_component_handler` | host | `GET` | 11.746 | 1.976 |
| `wamn.operation.http` | host | `invoke_component_handler` | 9.770 | 1.087 |
| `wamn.postgres.acquire` (and `ping` in 1 of 4) | host | `operation.http` | 0.711 | 0.358 |
| `wamn.postgres.bind_identity` | host | `operation.http` | 2.829 | 2.829 |
| `wamn.component.start` | host | `operation.http` | 0.338 | 0.338 |
| `wamn.component.invoke` | host | `operation.http` | 2.681 | 0.379 without the statement |
| `wamn.postgres` (the guest statement) | host | `operation.http` | 2.302 | 2.292 |
| `wamn.postgres.prepare_statement` | host | `wamn.postgres` | 0.009 | 0.009 |
| `wamn.postgres.commit` | host | `operation.http` | 1.720 | 1.720 |
| `wamn.auth.permissions` and its queries, on a cache miss | host | `operation.http` | 0.386 per read | |

- `edge.first_byte` contains the host `GET` span, but the trace does not nest them (F). The host span is a child of `forward` (F).
- `invoke_component_handler` ends after `GET`, because it streams the body after the headers (I).
- The guest statement span lies inside `wamn.component.invoke` in every trace (F). The component's own work is 0.38 ms (I).
- Authentication queries ran in a few traces only, on cache misses (F). Their mean over all traces is 0.39 ms (F).

Time that no span covers, over 0.5 ms (F for the time, F for the code from source):

| Where | ms | Code that runs there |
|---|---|---|
| Inside `GET`, outside `wamn.operation.http` | 1.39 | `handle_http_request` and `invoke_component_handler` (pinned `wash-runtime/src/host/http.rs:4386` and `:4811`), `ExpectedHostRouter::route_incoming_request` (`crates/engine/src/expected_router.rs:88`), the ingress guest `Component::handle`, `request_head`, `try_handle`, `lookup`, `read_bounded` (`packages/guests/ingress/src/guest.rs:23`, `:43`, `:125`, `lib.rs:234`, `:364`), the route scan `WorkloadRoutes::lookup` (`crates/engine/src/app.rs:103`), and `send_response` (`packages/guests/ingress/src/guest.rs:165`) |
| Inside `wamn.operation.http`, outside its child spans | 1.09 | `authenticate_session` with token verification and cache reads (`crates/authentication/src/route_authentication.rs:109`, `access_token.rs:181`), `read_query_request_element` and `decode_read_query` (`packages/guests/ingress/src/lib.rs:341`, `crates/routes/src/read_query.rs:37`), `entry::execute` and `read_call` (`packages/guests/ingress/src/entry.rs:46`, `:175`), the JSON conversion before and after the call (`crates/engine/src/operation/json.rs:9` `input`, `:453` `emission`), `sign_result` and `finish_read` (`crates/plugin/src/operation.rs:320`, `:363`) |
| Inside `edge.first_byte`, outside the host `GET` | 1.19 | The network hop edge to host and back, and the host accept, connection limit and HTTP parse before the `GET` span (`run_http_server`, pinned `wash-runtime/src/host/http.rs:4082`) |

None of these steps does network I/O except the socket reads and writes and a signing key fetch on a cache miss (F, source).

Host and edge CPU beside the idle minute, from the kubelet summary of each node (I, `cpu.tsv`). The sample windows are 50 to 100 s, so small values carry about 0.005 cores of error (I).

| Pod | Idle, cores | 200 reads by id, cores | ms per read | 200 first pages, cores | ms per page |
|---|---|---|---|---|---|
| Host | 0.007 | 0.023 | 6.1 | 0.039 | 14.2 |
| Edge | 0.001 | 0.006 | 1.9 | 0.006 | 2.2 |
| Database | 0.022 | 0.031 | 3.4 | 0.038 | 7.1 |

"ms per read" is the CPU above idle in the phase, divided by 200 (I).

## Network agent and NATS

CPU of the 3 `anetd` pods and the 3 `wamn-nats` pods, summed, beside the idle minute (I, `cpu.tsv` and `cpu2.tsv`).

| Phase | `anetd`, cores | NATS, cores | NATS above idle, ms per request |
|---|---|---|---|
| Idle minute | 0.193 | 0.051 | |
| 200 reads by id | 0.188 | 0.050 | about 0 |
| 200 first pages | 0.186 | 0.051 | about 0 |
| 200 moves | 0.176 | 0.067 | 6.3 |

At this rate the `anetd` CPU stays at its idle level (I). NATS rises only during the moves (I). The CDC reader publishes the events of each committed move (F, source).

NATS on the request path (F, source research at `69015d99a`, and no NATS span in the traces):

| Request | NATS messages while the request runs | After the commit |
|---|---|---|
| Read by id | None. `read` calls `by_id` once and `finish_read` commits in PostgreSQL (`packages/apps/wamn_inventory/component/src/current.rs:35`, `crates/plugin/src/operation.rs:363`) | None |
| Move | None. The host writes a `wamn.causation` message to the WAL (`crates/plugin/src/operation_sql/identity.rs:11` `causation_sql`) | The CDC reader publishes 3 events on `evt.<org>.<env>.<project>.<entity>.<operation>`: the header insert, the inventory update and the line insert (`crates/event/src/reader.rs:719` `publish_rows`). JetStream acknowledges each on an inbox subject (`crates/broker/src/publisher.rs:56` `send`) |
| Authentication | None. Caches and PostgreSQL (`crates/authentication/src/route_authentication.rs:109`) | None |

Background NATS traffic of the host: a heartbeat on `runtime.operator.heartbeat.<host-id>` every 15 s and the control subscription `runtime.host.<host-id>.>` (F, pinned `wash-runtime/src/washlet/mod.rs:20`, `:814`).

Connections (F, source, except where marked):

| Hop | Connection use | Code |
|---|---|---|
| Bench client to edge | One process-wide HTTP client for all `clients`, HTTP/1.1 and HTTP/2, 2 idle connections per host, 30 s idle timeout | `crates/http-client/src/lib.rs:227` `shared`, `services/cli/src/session/app.rs:36` `call`. So `clients: 8` opens no more connections than `clients: 1` (I). Bead `wamn-u2511` |
| This measurement's client to edge | `curl`, a new TCP and TLS connection per request (F) | `/tmp/…/m-run.sh` |
| Edge to host | A new plain HTTP/1.1 TCP connection per request, with `Connection: close` | `services/web/src/lib.rs:449` `proxy_upstream`, `:544` `proxy`. The traces show `wamn.edge.connect` of 2.2 to 2.9 ms on every request (F) |
| Host to NATS | One scheduler connection per host process, and plugin connections per binding | `services/host/src/host.rs:453` `run`, pinned `wash-runtime/src/plugin/wasmcloud_nats/conn.rs:441` |
| Host to PostgreSQL | Pool per project and login, minimum 0, maximum `guest_pool_size`, idle timeout 10 min, lifetime 30 min, acquire timeout 2 s, ping after more than 1 s idle | `crates/postgres/src/checkout.rs:81` `build_pool`, `crates/postgres/src/pool.rs:15` |

Connections opened per second: the host counts accepted TCP connections in the metric `http.ingress.connections` (F, pinned `wash-runtime/src/host/http.rs:3912`). Whether the collector exports it, and its values for the bench, are NV. For the edge to host hop, the count equals the request count, because each request opens one (I). For the other hops, no series exists (NV).

Network policies that select the measured pods (F, `kubectl get networkpolicy`). The cluster has 44 in all.

| Pod | Count | Names |
|---|---|---|
| Host | 9 | `default-deny`, `allow-dns`, `allow-host-to-gcp-encryption`, `allow-host-to-registry`, and `h-prod-fe6cbab544873b2ec96a-` `allow-edge-to-host`, `allow-host-to-identity`, `allow-host-to-nats`, `allow-host-to-project-databases`, `allow-host-to-trace-collector` |
| Edge (namespace `hosts`) | 0 | none |
| Inventory database | 6 | `default-deny`, `allow-dns`, `allow-postgres-to-api-server`, `e-prod-6b1c82152a5fa8e45d0d-allow-project-database-clients`, `e-prod-6b1c82152a5fa8e45d0d-allow-project-database-replication`, `wamn-pg-8980fc3ca70ae258448ee563b29465f1-allow-cnpg-operator` |

## A request edge to edge

Every millisecond inside the edge root span, assigned. Span times are means over the traces: 23 reads by id, 26 first pages and 20 moves. Server times are means over 200 requests (I, the two means come from different samples).

| Part | Read by id, ms | First page, ms | Move, ms |
|---|---|---|---|
| Server work in PostgreSQL (part A and B) | 1.39 | 8.32 | 5.36 |
| Trip overhead outside the server (part C) | 5.46 | 5.92 | 7.04 |
| Connection checkout and ping | 0.71 | 0.30 | 0.66 |
| Authentication queries on a cache miss | 0.39 | 0 | 0 |
| Host outside the operation (HTTP server, routing, ingress component, reply) | 1.39 | 4.35 | 1.67 |
| Host inside the operation, outside any span | 1.09 | 4.24 | 1.04 |
| Component start | 0.34 | 0.37 | 0.32 |
| App component without its statements | 0.38 | 1.74 | 0.58 |
| Edge connect to the host | 2.42 | 2.87 | 2.22 |
| Edge body | 0.39 | 0.91 | 0.56 |
| Not covered: edge to host hop and the host before its span | 1.43 | 1.54 | 1.25 |
| Edge root span | 15.40 | 30.58 | 20.70 |

For a read by id, the database trips and their overhead are 7.6 of 15.4 ms (I). The server's own work is 1.4 ms of that (I). The next largest parts are the new edge connection, 2.4 ms, and host code outside spans, 2.5 ms (I).

## Decisions

1. The block allows one statement statistics reset. I made it at 21:50:16Z, and every phase uses snapshot differences.
2. The moves send the bench's request shape: a one-element array of `request_id` and `value`, with `idempotency_key`, `occurred_at` and one line (F, `xtask/src/inventory_bench/stock.rs:385` and `services/cli/src/session/app.rs:40`). They move one row back and forth between two active locations of its facility. After 200 moves the row is at its first location again (I).
3. EXPLAIN binds the caller with the same `INSERT INTO platform.tx_identity` as the host. The caller is the principal of the last stamped inventory row, which is the agent's own user after the moves (I). Each transaction ended with `ROLLBACK` (F, `explain.sql`).
4. The TLS trip test was refused by the session's permission check. I removed it and kept the socket test. Its rows are NV.
5. The bench `clients` finding does not block this block. I filed bead `wamn-u2511` and changed no code.
6. CPU comes from the kubelet summary API, a read command, because `kubectl top` lags too much for 80 s phases.

## Stops and retries

- No stop. Only one gcloud account, 3 nodes, no data deleted, and no setting changed outside the psql sessions except the one reset (F).
- Driver try 1 at 21:48:27Z stopped before the reset. My script read the reply without its `[{"value": …}]` wrapper (F).
- Driver try 2 from 21:49:12Z ran the idle minute, the reset and the 400 reads. Its moves sent the body without the array, so 3 moves answered 400 `invalid_input`, and the script stopped the move phase at 21:53:06Z (F).
- Moves try 2 from 21:59:38Z to 22:00:56Z: 200 of 200 HTTP 200 (F).
- EXPLAIN try 1 at 22:07:20Z found no `tx_identity` row to take the caller from, because the platform prunes that table (F). Try 2 at 22:07:34Z used the operation name `status_change`, and the history check refused it, so psql stopped and the transaction rolled back (F). Try 3 at 22:07:44Z passed.
