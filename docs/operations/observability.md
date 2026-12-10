# Observability

Hosts and services send telemetry only to `platform/otel-collector`, the single collector in each cluster.
OTLP is the OpenTelemetry protocol.
The collector receives spans from the edge, hosts, control, control operation Jobs, and identity. It also receives host logs.
The collector removes span URL user names and passwords and strips queries from span, span event, and log attributes.
A host at debug level still writes the full URI to its own pod log. [Collector URL and trace context group rules](deployment.md#collector-url-queries)
The records of the `tokio_postgres` crate hold SQL text and parameter values. The `log` bridge drops them. Other targets keep their levels.
On GCP, it writes the spans and logs to the bucket `gs://wamn-dev-otel`.
Each gzip file contains one OTLP JSON batch. Object paths use UTC hours.

```text
gs://wamn-dev-otel/traces/year=YYYY/month=MM/day=DD/hour=HH/traces_<uuid>.gz
gs://wamn-dev-otel/logs/year=YYYY/month=MM/day=DD/hour=HH/logs_<uuid>.gz
```

The hour in the path is UTC. The collector writes no metrics.

Services use the `parentbased_traceidratio` sampler. By default, they sample 10% of new traces and follow the sampling decision for a parent span.
The collector keeps the traces it receives.
The edge and host skip child spans on unsampled requests. See [execution observability](../architecture/execution.md).

The `wamn.postgres.ping` span records the time spent on a checkout ping under `wamn.postgres.acquire`.

On kind, `traceSamplingRatio` in `deploy/charts/platform/values-kind.yaml` sets the ratio to 1.
The platform chart uses the ratio for the edge and identity. It publishes the ratio in `wamn-org-inputs` for org provisioning.
The org chart sets the ratio in the control environment. Control passes it to operation Jobs and to the environment host chart.
The operator reads the same org inputs for the worker Jobs it creates.
On kind, the collector uses a 200 ms batch timeout and writes traces to a local file. [Capture a run](running-tests.md#capture-a-run)

The services use `OTEL_EXPORTER_OTLP_ENDPOINT`, `OTEL_SERVICE_NAME`, `OTEL_TRACES_SAMPLER`, and `OTEL_TRACES_SAMPLER_ARG`.
The `env` chart sets `OTEL_SERVICE_NAME` on every host it renders.

The GCP backend uses object storage. It uses no telemetry service that charges per event.
The GCP collector sends a batch when it reaches 50,000 items or after 60 seconds. A batch holds at most 100,000 items.
The GCP collector uses a persistent sending queue and a memory limiter.
The bucket lifecycle deletes objects after 30 days. Operators leave deletion to that lifecycle.

## Application HTTP spans

The platform edge runs `wamn-web` as service `wamn-edge`. It starts a trace for each request selected for forwarding.
It sends its own `traceparent` and optional `tracestate` headers through the W3C Trace Context propagator.
The propagator encodes the trace ID, parent span ID, and sampling flag.
wash-runtime reads the headers before it starts the host HTTP span. Direct requests can start a trace at the host.

| Span | Parent | What it times | Attributes set by the request path |
| --- | --- | --- | --- |
| `wamn.edge.forward` | None | Proxy processing through completion of the upstream response body | None |
| `wamn.edge.session` | `wamn.edge.forward` | Browser session and origin rules, plus body preparation for password renewal or logout | None |
| `wamn.edge.outbound` | `wamn.edge.forward` | One upstream HTTP exchange | `upstream` is `host`, `control`, or `identity` |
| `wamn.edge.connect` | `wamn.edge.outbound` | Time to open a connection, including DNS, TCP, and TLS. The edge emits this span only when it dials. | None |
| `wamn.edge.first_byte` | `wamn.edge.outbound` | Time from dispatch on a ready connection until Hyper returns the response headers | None |
| `wamn.edge.body` | `wamn.edge.outbound` | Time from response headers until the edge consumes or drops a nonempty body | None |
| HTTP method, such as `GET` or `POST` | `wamn.edge.forward` for forwarded requests | Host ingress through response headers. wash-runtime records the final body size separately. | `http.method`, `http.uri`, `http.host`, `http.request.method`, `url.path`, `server.address`, `server.port`, `http.response.status_code`, `http.response.body.size` |
| `invoke_component_handler` | Host HTTP method | Dispatch to the ingress component through its response headers | `workload.name`, `workload.namespace`, `workload.id`, `faas.name`, `faas.trigger` |
| `wamn.operation.http` | `invoke_component_handler` | Host work from the authentication import through the HTTP invocation scope | None |
| `wamn.component.start` | `wamn.operation.http` | Dispatch until the application instance starts serving the call, including instance setup on a cold start | None |
| `wamn.component.invoke` | `wamn.operation.http` | Guest export execution, including waits for host imports | None |

The host HTTP span uses OpenTelemetry server span status and marks HTTP 5xx responses as errors.
The first-byte span uses the response-header boundary. Its duration includes request upload and time to read the headers.

### Authorization and database spans

Each query span times one host-issued SQL call. A prepare span can finish without network I/O when SQLx reuses a prepared statement.
If the connection has not prepared a guest statement, the statement has a prepare span.
PostgreSQL executes some transaction steps in a single protocol message. The commit span covers the result record when it shares that message.
If a guest statement comes first in a transaction that `authorize` opens or in a logged write, the setup batch goes with that statement. In a logged write, the batch includes the write-log claim.
Then the transaction has no `wamn.postgres.bind_identity` span, and the setup wait is part of the `wamn.postgres` span.
So each wait of a guest read or write on the database has one span. A read by id with a cached statement closes one database span, and then it replies.
A write with two cached statements closes three: one for each statement and one for its commit.

| Span | Parent | What it times | Attributes set by the request path |
| --- | --- | --- | --- |
| `wamn.route.authenticate` | `wamn.operation.http` | Personal access token authentication | `wamn.attachment_id` |
| `wamn.auth.identity` | `wamn.route.authenticate` | Personal access token admission | None |
| `wamn.auth.permissions` | `wamn.operation.http` or `wamn.route.authenticate` | Resolve the caller's grants, including cache hits that skip the database | None |
| `wamn.auth.perm.query` | `wamn.auth.permissions` | Time the PostgreSQL read that loads the user, roles, and permissions | None |
| `wamn.auth.env.query` | `wamn.operation.http` | Read the environment admission state | None |
| `wamn.auth.subject.query` | `wamn.operation.http` | Resolve a session subject to a project principal | None |
| `wamn.auth.pat.query` | `wamn.auth.identity` | Read the project record for a personal access token | None |
| `wamn.postgres.acquire` | `wamn.operation.http` or the enclosing authorization span | Connection lookup and wait for a pool connection | `wamn.authority_class` |
| `wamn.postgres.configure_connection` | `wamn.postgres.acquire` | Set the statement timeout on a new connection | None |
| `wamn.postgres.ping` | `wamn.postgres.acquire` | Ping a reused connection that was idle for more than one second | None |
| `wamn.postgres.bind_identity` | `wamn.operation.http` | Send the transaction setup batch alone and wait for it. The batch holds the caller identity and session values. For a number set, and for a logged write that claims its key again, it also holds the write-log claim and any key wait. If a host step, such as `wal-position`, comes before the first guest statement, or a logged write sends no statement, a transaction that `authorize` opens or a logged write also sends the batch alone. The batch includes the WAL lookup for guest reads. | `wamn.authority_class` |
| `wamn.postgres.write_log.claim` | `wamn.operation.http` | Insert an autocommit claim or retry the insert if a conflicting claim disappeared | None |
| `wamn.postgres.write_log.read` | `wamn.operation.http` | Read one existing claim or result, including on each retry | None |
| `wamn.postgres.write_log.record_result` | `wamn.operation.http` | Store a result when its update uses its own round trip | None |
| `wamn.postgres.write_log.release` | `wamn.operation.http` | Delete a refused claim | None |
| `wamn.postgres.prepare_commit` | `wamn.operation.http` | Prepare an administration commit | None |
| `wamn.postgres.commit` | `wamn.operation.http` | Commit, including identity validation and session reset in a guest transaction. For a guest read, `finish-read` sends the batch and replies. The span ends at the answer. | Guest batch only, `write_log.result` says whether it includes the write-log update |
| `wamn.postgres.rollback` | `wamn.operation.http` | Roll back, including the transaction identity test and session reset in a guest transaction. A transaction that its write-log claim aborted rolls back without the identity test. | None |
| `wamn.postgres` | `wamn.operation.http` | One guest statement through result streaming. The first statement of a transaction that `authorize` opens or of a logged write also sends the setup batch and waits for its answer, including any write-log claim and key wait. | `db.system`, `db.operation`, and the effect fields below |
| `wamn.postgres.prepare_statement` | `wamn.postgres` | Prepare a guest statement that the connection has not prepared, and read its column types | None |
| `wamn.postgres.wal_position` | `wamn.operation.http` | Read the current write-ahead log position on demand in a write transaction | None |
| `wamn.postgres.prepare_number_sequence` | `wamn.operation.http` | Prepare the number sequence lookup | None |
| `wamn.postgres.read_number_sequence` | `wamn.operation.http` | Read the number sequence and its pattern | None |
| `wamn.postgres.prepare_number_patterns` | `wamn.operation.http` | Prepare the lookup of earlier patterns | None |
| `wamn.postgres.read_number_patterns` | `wamn.operation.http` | Read earlier patterns for a number sequence | None |
| `wamn.postgres.lock_number_sequence` | `wamn.operation.http` | Take the transaction lock for a number sequence | None |
| `wamn.postgres.prepare_set_number_pattern` | `wamn.operation.http` | Prepare the number sequence pattern update | None |
| `wamn.postgres.set_number_pattern` | `wamn.operation.http` | Update a number sequence pattern | None |
| `wamn.postgres.prepare_set_counter` | `wamn.operation.http` | Prepare the counter update | None |
| `wamn.postgres.set_counter` | `wamn.operation.http` | Set a counter value | None |
| `wamn.connection_http` | `wamn.operation.http` | A guest's configured HTTP effect | `effect.operation`, `effect.outcome`, and the effect fields below |
| `wamn.blobstore` | `wamn.operation.http` | A guest's object storage effect | `effect.operation`, `effect.outcome`, and the effect fields below |

An authored or generated insert that calls `platform.next_number` uses its existing `wamn.postgres` span.
A call through a guest numbering accessor uses one `wamn.postgres` span for `next_number` or `peek_number`.
PostgreSQL reads the sequence, reads or advances counters, and formats the date inside that statement.

The effect fields describe the project, component, and workflow context.
They are `wamn.project_env_key`, `wamn.project`, `wamn.component`, `wamn.package_id`, `wamn.graph_id`, `wamn.graph_version`, `wamn.node_id`, `wamn.occurrence`, `wamn.component_digest`, `wamn.component_name`, `wamn.operation`, `wamn.run_id`, and `wamn.requirement`.
The tracing layer also adds source location, thread, and timing attributes. The new spans carry no request payloads, credentials, SQL parameters, or row values.

## Query one hour

Reading the objects needs `storage.objectViewer` on the bucket. Copy the hour to a local directory, and load its spans into DuckDB:

```bash
mkdir -p otel/h01
gcloud storage cp "gs://wamn-dev-otel/traces/year=2026/month=10/day=16/hour=01/*" otel/h01/
cd otel && duckdb spans.db
```

```sql
CREATE OR REPLACE TABLE spans AS
WITH f AS (SELECT resourceSpans FROM read_json('h01/*.gz', format='newline_delimited',
             maximum_object_size=1000000000, columns={resourceSpans:'JSON[]'})),
r AS (SELECT unnest(resourceSpans) rs FROM f),
s AS (
  SELECT (SELECT value->'value'->>'stringValue' FROM json_each(rs, '$.resource.attributes')
          WHERE value->>'key' = 'service.name') AS service,
         unnest(CAST(rs->'scopeSpans' AS JSON[])) ss
  FROM r
),
p AS (SELECT service, unnest(CAST(ss->'spans' AS JSON[])) sp FROM s)
SELECT sp->>'traceId' AS trace_id, sp->>'spanId' AS span_id, sp->>'parentSpanId' AS parent_span_id,
  service, sp->>'name' AS "name", sp->>'kind' AS span_type,
  CAST(sp->>'startTimeUnixNano' AS HUGEINT) AS start_ns,
  CAST(sp->>'endTimeUnixNano' AS HUGEINT) - CAST(sp->>'startTimeUnixNano' AS HUGEINT) AS duration_ns
FROM p;
```

The p50 and p99 by span name:

```sql
SELECT "name", count(*) AS n, quantile_cont(duration_ns, 0.5)/1e6 AS p50_ms,
  quantile_cont(duration_ns, 0.99)/1e6 AS p99_ms
FROM spans GROUP BY "name" ORDER BY n DESC;
```

To limit the queries to one run, add a condition on `start_ns`.

## Measure time outside the child spans

Use spans from the one-worker run. This query clips child spans to their parent and counts overlapping intervals once.
Read `p50_other_ms` for the host HTTP span, the ingress component, and the operation.

```sql
WITH parents AS (
  SELECT * FROM spans
  WHERE service = 'wamn-host'
    AND ("name" IN ('invoke_component_handler', 'wamn.operation.http')
         OR span_type IN ('2', 'SPAN_KIND_SERVER'))
), child_ranges AS (
  SELECT p.trace_id, p.span_id,
         greatest(p.start_ns, c.start_ns) AS child_start,
         least(p.start_ns + p.duration_ns, c.start_ns + c.duration_ns) AS child_end
  FROM parents p JOIN spans c
    ON c.trace_id = p.trace_id AND c.parent_span_id = p.span_id
), ordered AS (
  SELECT *, max(child_end) OVER (
    PARTITION BY trace_id, span_id ORDER BY child_start, child_end
    ROWS BETWEEN UNBOUNDED PRECEDING AND 1 PRECEDING
  ) AS prior_end
  FROM child_ranges
  WHERE child_end > child_start
), covered AS (
  SELECT trace_id, span_id,
         sum(greatest(0, child_end - greatest(child_start, coalesce(prior_end, child_start)))) AS ns
  FROM ordered GROUP BY trace_id, span_id
)
SELECT p."name", count(*) AS requests,
       quantile_cont(p.duration_ns - coalesce(c.ns, 0), 0.50) / 1e6 AS p50_other_ms
FROM parents p LEFT JOIN covered c USING (trace_id, span_id)
GROUP BY p."name";
```

## Read project database statistics

The project chart keeps up to 10,000 statement entries and tracks statements inside functions.
It enables planning time and disk I/O time. CloudNativePG adds the library to `shared_preload_libraries` and creates the extension in each database that accepts connections. [CloudNativePG configuration](https://cloudnative-pg.io/documentation/current/postgresql_conf/)

Connect to the project database with a read-only statistics login. Use a login with `pg_read_all_stats` to see query IDs for other roles.
Collect one snapshot before the run and one after it on the same database instance.
Subtract totals for each `userid`, `dbid`, `queryid`, and `toplevel` group. Keep `toplevel` in the comparison to see work inside functions separately.
If `stats_reset` changes or `dealloc` increases, some totals can be missing. Divide the change in execution time by the change in calls to get milliseconds per call. [PostgreSQL 18 statement statistics](https://www.postgresql.org/docs/18/pgstatstatements.html)
Without planning tracking, `plans` and `total_plan_time` read zero. Divide the change in planning time by the change in plans to get milliseconds per plan.

```sql
SELECT stats_reset, dealloc FROM pg_stat_statements_info;

SELECT userid, dbid, queryid, toplevel, plans, calls,
       total_plan_time, total_exec_time,
       shared_blk_read_time, shared_blk_write_time,
       temp_blk_read_time, temp_blk_write_time, stats_since
FROM pg_stat_statements(false)
WHERE dbid = (SELECT oid FROM pg_database WHERE datname = current_database())
ORDER BY total_exec_time DESC;
```

The `false` argument omits SQL text from the snapshot. The server times can differ from host spans because host spans also cover transport and streaming.
