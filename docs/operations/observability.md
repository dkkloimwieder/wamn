# Observability

Hosts and services send telemetry only to `platform/otel-collector`, the single collector in each cluster.
OTLP is the OpenTelemetry protocol.
The collector receives spans from hosts, control, control operation Jobs, and identity. It also receives host logs.
The collector removes span URL user names and passwords and strips queries from span, span event, and log attributes.
A host at debug level still writes the full URI to its own pod log. [Collector URL and trace context group rules](deployment.md#collector-url-queries)
On GCP, it writes the spans and logs to the bucket `gs://wamn-dev-otel`.
Each gzip file contains one OTLP JSON batch. Object paths use UTC hours.

```text
gs://wamn-dev-otel/traces/year=YYYY/month=MM/day=DD/hour=HH/traces_<uuid>.gz
gs://wamn-dev-otel/logs/year=YYYY/month=MM/day=DD/hour=HH/logs_<uuid>.gz
```

The hour in the path is UTC. The collector writes no metrics.

Services use the `parentbased_traceidratio` sampler. By default, they sample 10% of new traces and follow the sampling decision for a parent span.
The collector keeps the traces it receives.
The host uses the sampling decision to skip child spans on unsampled requests. See [execution observability](../architecture/execution.md).

The `wamn.postgres.ping` span records the time spent on a checkout ping under `wamn.postgres.acquire`.

On kind, `traceSamplingRatio` in `deploy/charts/platform/values-kind.yaml` sets the ratio to 1.
The platform chart uses the ratio for identity and publishes it in `wamn-org-inputs` for org provisioning.
The org chart sets the ratio in the control environment. Control passes it to operation Jobs and to the environment host chart.
The operator reads the same org inputs for the worker Jobs it creates.
On kind, the collector uses a 200 ms batch timeout and writes traces to a local file. [Capture a run](running-tests.md#capture-a-run)

The services use `OTEL_EXPORTER_OTLP_ENDPOINT`, `OTEL_SERVICE_NAME`, `OTEL_TRACES_SAMPLER`, and `OTEL_TRACES_SAMPLER_ARG`.
The `env` chart sets `OTEL_SERVICE_NAME` on every host it renders.

The GCP backend uses object storage. It uses no telemetry service that charges per event.
The GCP collector sends a batch when it reaches 50,000 items or after 60 seconds. A batch holds at most 100,000 items.
The GCP collector uses a persistent sending queue and a memory limiter.
The bucket lifecycle deletes objects after 30 days. Operators leave deletion to that lifecycle.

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
s AS (SELECT unnest(CAST(rs->'scopeSpans' AS JSON[])) ss FROM r),
p AS (SELECT unnest(CAST(ss->'spans' AS JSON[])) sp FROM s)
SELECT sp->>'traceId' AS trace_id, sp->>'spanId' AS span_id, sp->>'parentSpanId' AS parent_span_id,
  sp->>'name' AS "name", CAST(sp->>'startTimeUnixNano' AS HUGEINT) AS start_ns,
  CAST(sp->>'endTimeUnixNano' AS HUGEINT) - CAST(sp->>'startTimeUnixNano' AS HUGEINT) AS duration_ns
FROM p;
```

The p50 and p99 by span name:

```sql
SELECT "name", count(*) AS n, quantile_cont(duration_ns, 0.5)/1e6 AS p50_ms,
  quantile_cont(duration_ns, 0.99)/1e6 AS p99_ms
FROM spans GROUP BY "name" ORDER BY n DESC;
```

The time share of each child span under one parent:

```sql
SELECT c."name", sum(c.duration_ns)/sum(p.duration_ns) AS share
FROM spans p JOIN spans c ON c.trace_id = p.trace_id AND c.parent_span_id = p.span_id
WHERE p."name" = 'wamn.component.invoke'
GROUP BY c."name" ORDER BY share DESC;
```

To limit the queries to one run, add a condition on `start_ns`.
