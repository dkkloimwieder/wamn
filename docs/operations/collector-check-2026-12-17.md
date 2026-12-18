# Collector check, 2026-12-17

This report gives the results of the collector check in [audit 8.3 and 8.4](../plan/audit.md#83-collection-deployment-and-local-debugging) for bead `wamn-537z7.1`.
The stock collector image cannot keep the event text in Parquet, so the archive uses gzip JSON lines.

## Images

| Image | Pin | Reported version |
| --- | --- | --- |
| AWS for Fluent Bit 3.5.13 | `sha256:c88c37c025bbb1a4aaffe31f79a3c5480ce6eb751907e5edb6907263a3912739` (index of `linux/amd64` and `linux/arm64/v8`) | Fluent Bit v5.1.5, commit `0039c4f0` |
| DuckDB CLI 2.0.1 | `sha256:bea79f93bb3af272364f74739bf14348d12cc7f998e743258c9bbbd0915b2f95` (index of `linux/amd64` and `linux/arm64`) | v2.0.1 `8d78114e90` |

The S3 output offers `format parquet`. When the format is Parquet, `compression` sets the page codec.
The output has no schema option. Its options are the ones that `fluent-bit -o s3 -h` lists in the pinned image.

## Parquet result

Fluent Bit infers a column type from the values of each upload, and it stores some text as a timestamp.
The S3 output has no setting that fixes the schema.
The ignored test `crates/log-event/tests/collector.rs` at commit `3db0ec39e` reproduces the change.
Commit `3750850af` splits the timestamp-like values into one object each, and the table below comes from that version.
It writes events from the `wamn-log-event` encoder to a file that Fluent Bit reads with Tail and the JSON parser.
The S3 output writes each batch to RustFS as one Parquet object under `logs/`.
The test waits for each object before it writes the next batch.
The test downloads each object with `wamn-storage` into a private folder.
DuckDB reads the folder read-only, without network and without a store credential.
The test reads the schema of each file alone with `parquet_schema()`.
It then reads all files with `read_parquet` and `union_by_name`, without folder columns or casts.
It compares each decoded field with the original event.

Run it at that commit with this command:

```sh
cargo test -p wamn-log-event --test collector -- --ignored --nocapture
```

Run `step2-r2` of the `3750850af` version failed as expected.
Its records are in `/var/tmp/wamn-records/collector-check/3db0ec39e/step2-r2/`.

Text turned into another type. Each `C` object holds one value in `message` and `2026-12-17T10:00:00Z` in `request_body`.

| Text in one file | Parquet type | Decoded text |
| --- | --- | --- |
| `2026-12-17` | `INT64 TIMESTAMP_MILLIS` | `2026-12-17 00:00:00` |
| `2026-12-17T10:00:00Z` | `INT64 TIMESTAMP_MILLIS` | `2026-12-17 10:00:00` |
| `2026-12-17 10:00:00` | `INT64 TIMESTAMP_MILLIS` | `2026-12-17 10:00:00` |
| `2026-12-17T10:00:00.123456Z` | `BYTE_ARRAY UTF8` | unchanged |
| `10:00:00`, `1765965600`, `12.5`, `true` | `BYTE_ARRAY UTF8` | unchanged |

The timestamps have `isAdjustedToUTC=0`, so the `Z` offset is lost too.
The value `2026-12-17 10:00:00` decodes to the same text by chance, but its column type still differs from the other files.
The Fluent Bit `stdout` output in the same run shows the original strings, so the Parquet writer makes the change.
The multi-file read succeeds, because DuckDB combines the timestamp and text columns.
Only the per-file schemas show the change.

Optional columns missing in some files read back as null with `union_by_name`.
The missing columns are `connection_id`, `request_body`, `response_body`, `trace_id`, `span_id` and `truncated`.
The encoder leaves an absent value out of the line, so no file has a column that is null in every row.

Every other value kept its text.
This includes the event id, `time`, the 1 MiB `fields_json`, the `truncated` list and two escape-heavy bodies of 1 MiB each.

Any application message, field or body can hold date-like text, so the archive cannot depend on the value of a field.
The owner chose gzip JSON lines from the same stock collector.

## Gzip JSON lines check

Commit `0a1e522c2` holds this check, and run `jsonl-r1` passed in 78 seconds.
Its records are in `/var/tmp/wamn-records/collector-check/e8fb2101f/jsonl-r1/`.
The S3 output used `format json_lines`, `compression gzip` and `json_date_key false`.
The test wrote the same objects as the Parquet check, one batch per object.
It made sure that each downloaded object starts with the gzip magic bytes, so the client got the stored bytes.
DuckDB read all objects with `read_json` with these settings:

```sql
read_json('/data/*.jsonl.gz', format='newline_delimited', compression='gzip',
    auto_detect=false, ignore_errors=false, maximum_object_size=20971520, columns={...})
```

The stated columns are `schema_version` as `INTEGER`, `truncated` as `VARCHAR[]`, and every other envelope field as `VARCHAR`.
The test makes sure that every field of every original event is a stated column.
The query parses `time` as `TIMESTAMPTZ` for the filter and the order, and it returns the original `time` text.
Every decoded field value matched the original, and every absent field read as null.

| Object | Content | Stored bytes | Uncompressed bytes |
| --- | --- | --- | --- |
| A | two application messages, one with a 1 MiB `fields_json` and `truncated` | 1448 | 1049155 |
| B | connection event with body, connection and trace fields | 325 | 574 |
| C-date | `2026-12-17` | 304 | 511 |
| C-utc | `2026-12-17T10:00:00Z` | 303 | 521 |
| C-micros | `2026-12-17T10:00:00.123456Z` | 310 | 528 |
| C-local | `2026-12-17 10:00:00` | 308 | 520 |
| C-time | `10:00:00` | 305 | 509 |
| C-integer | `1765965600` | 312 | 511 |
| C-decimal | `12.5` | 307 | 505 |
| C-boolean | `true` | 308 | 505 |
| D | ordinary text | 303 | 503 |
| E | two escape-heavy bodies of 1 MiB each | 18712 | 12583411 |

Each `C` object also holds `2026-12-17T10:00:00Z` in `request_body` and `10:00:00` in `response_body`.
The E event is 12 MiB as JSON, because each body byte is a control character that JSON escapes as six bytes.
