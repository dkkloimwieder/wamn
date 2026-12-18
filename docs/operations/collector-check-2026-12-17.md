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

## Collector test

The kept ignored test `collector_preserves_events` in `crates/log-event/tests/collector.rs` checks the archive settings.
Its settings files are in `crates/log-event/tests/collector/`, so that the later logs chart can ship the same files.
The chart supplies `BUCKET`, `ENDPOINT`, `CLUSTER`, `LOG_PATH`, `UPLOAD_TIMEOUT` and `STORE_DIR_LIMIT_SIZE` as environment variables.

### Settings

| File | Content |
| --- | --- |
| `fluent-bit.conf` | Tail with `multiline.parser cri`, the JSON parser on `log`, the Lua filter, `rewrite_tag`, removal of the routing field, and the S3 output. |
| `parsers.conf` | The JSON parser. |
| `route.lua` | Checks the wamn envelope and computes the archive tag. |
| `retention` | The one mapping from severity to retention days. |

The SERVICE section sets `multiline_buffer_limit 20971520`.
Tail uses a 32 KiB chunk and a 64 KiB maximum buffer for the physical CRI lines.
The S3 output uses `format json_lines`, `compression gzip`, `json_date_key false`, `use_put_object On`, `total_file_size 5242880`, a `store_dir` and a finite `store_dir_limit_size`.
The test uses an upload timeout of 2 seconds and a store limit of 64M.
The S3 output has no `unify_tag` setting. That setting belongs to the GCS output, and it stays off there.

Routing uses only fields that the event already has: `schema_version`, `event_id`, `time`, `severity`, `audience`, `org`, `env`, `project` and `app`.
No encoder change was necessary.
The stock filters cannot check the envelope, look up the retention days and cut the hour from `time` in one rule, so a Lua filter of the stock image does it.
The Lua filter reads the `retention` file, and the test derives the four lifecycle rules from the same file.
The filter writes the tag into a field, `rewrite_tag` moves it into the record tag, and `modify` removes the field before upload.
The S3 key comes from the tag parts:

```text
logs/retention=<days>d/apps/org=<org>/hour=<YYYY-MM-DDTHH>/<uuid>.jsonl.gz
logs/retention=<days>d/platform/cluster=<cluster>/hour=<YYYY-MM-DDTHH>/<uuid>.jsonl.gz
```

The hour is the first 13 characters of the event's own `time`.
An event goes to the application prefix only when its audience is `application` and it has `org`, `env`, `project` and `app`.
The filter also checks only the fields that routing or the typed reader needs: `fields_json` and both bodies are text when present, `truncated` is a list of text with keys 1 to n when present, and `time` is a real UTC time.
A line that fails a check stays platform text.
A line that is not a wamn event becomes a platform record with four fields: `time` from the CRI line, `message` with the original text, `severity` `info` and `audience` `platform`.

### Results

Run `final` at commit `72c2e9d74` passed in 15 seconds. Its records are in `/var/tmp/wamn-records/collector-check/72c2e9d74/final/`.
The test wrote all input as CRI lines with 16 KiB partial lines, and it read only finished objects.
Every check passed:

- Exact text after the round trip: dates, UTC times, fractional seconds, `+02:00` and `-05:30` offsets, `007`, `00012.50`, the text `null`, `true` and `false`, empty text, an omitted field, a JSON null and nested JSON in `fields_json`, and two escape-heavy bodies of 1 MiB each.
- The 12 MiB event is whole after CRI reassembly, with `total_file_size` at 5 MiB.
- Each event is under the prefix of its retention, audience, org and event hour.
- Two applications of one org share one prefix and keep their own `env`, `project` and `app`. Their events have one stated time, so the hour does not depend on the clock.
- A platform event with valid application fields stays in the platform prefix.
- A late event, with an event time two hours before its CRI line and its upload, is under the hour of its event time.
- A plain text line and a JSON line that is not a wamn event stay platform text under the hour of their CRI time.
- Five lines that look like application events also stay platform text, and the typed read of their prefix succeeds: `fields_json` as an object, `truncated` as text, `truncated` as an object, the time `2026-02-30T10:00:00.000000Z`, and a time with a valid hour and the minute 61.
- A body with `log_payload` off and a body whose real text is `__wamn_nope` both read back as `__wamn_nope`. Their `request_body_disposition` values are `disabled` and `present`.
- Envelope names inside `fields_json` do not move an event.
- The writer key has only `s3:PutObject` on `logs/*`. The S3 plugin needs no read or list right. RustFS refuses the writer's read, list, delete and write outside `logs/`.
- The org reader key can list and read the org's application prefixes under all four retention prefixes. RustFS refuses its list of the bucket root, its list and read of the other org and of the platform prefixes, and its write and delete.
- RustFS accepts the four lifecycle rules, and the read-back rules have the same prefixes and days.

The late event comes from the encoder, and the test then sets only its `time` value two hours earlier.
The encoder always stamps the current time, and the collector, not the encoder, is under test.

| Object | Stored bytes | Uncompressed bytes |
| --- | --- | --- |
| `retention=14d/apps/org=alpha`, late event hour | 209 | 263 |
| `retention=14d/apps/org=alpha`, two applications and the two body cases | 435 | 1576 |
| `retention=14d/platform/cluster=local`, platform text hour | 450 | 2837 |
| `retention=30d/apps/org=alpha`, 1 MiB `fields_json` | 1305 | 1048888 |
| `retention=7d/apps/org=alpha`, exact text events | 1081 | 10831 |
| `retention=90d/apps/org=alpha`, two 1 MiB bodies | 18726 | 12583485 |
| `retention=90d/apps/org=beta` | 206 | 261 |
| `retention=90d/platform/cluster=local` | 209 | 265 |

The wamn-storage client reports a refused read, write or delete with `AccessDenied`, and the test requires that type.
A refused delete is `AccessDenied` because the client sends a single-object DELETE. The bulk DeleteObjects reply carries the refusal only as text.
A refused list is `Other`, because object_store keeps the HTTP status of a list in a private type. `AccessDenied` for a list needs an object_store change (bead `wamn-81dt0`).
For a list, the test accepts `AccessDenied` or `Other`. No result, a timeout or another type fails the test. The test also compares the result with the administrator's listing.
The ignored test `refused_delete_reports_access_denied` in `crates/storage/tests/delete.rs` checks the delete type on RustFS. Run `storage-r2` passed.

### Store outage

The test `collector_store_outage` at commit `4e0c71fce` ran once and is not part of the routine test.
Its records are in `/var/tmp/wamn-records/collector-check/4e0c71fce/outage/`.
The test stopped the RustFS container, wrote 50 known events, waited, and started RustFS again.
A loopback relay kept the collector's endpoint fixed, because Docker can assign a new port at restart.
The collector used the settings of commit `4e0c71fce`: `use_put_object On`, `compression gzip`, an upload timeout of 2 seconds, and a store limit of 64M or 1M.
That commit did not set `total_file_size`, so the plugin default applied. Both input batches were under 5 MiB, and the store limits were 64M and 1M. A file size of 5242880 bytes does not split either batch, so the run was not repeated.

| Case | Sent | Delivered | Lost | Duplicated | Peak store bytes |
| --- | --- | --- | --- | --- | --- |
| Below the limit: 64M, events of about 0.5 KiB | 50 | 50 | 0 | 0 | 36864 |
| Above the limit: 1M, events of about 96 KiB | 50 | 7 | 43 | 0 | 692224 |
| After the second restart, the next 50 events | 50 | 50 | 0 | 0 | not measured |

Above the limit, the plugin discards data that does not fit in its store, and it delivers new events after the store comes back.
The peak store size is a sampled peak. The test read the size of the store directory every 50 ms, from the first write until 10 seconds after the last write, while RustFS was down.
The sampled peak stayed below the limit. A short peak between two samples is not measured.
The test did not record the store size at the end of that window, so it does not show how much data was still buffered while RustFS was down.
When the observation ended, after the restart, the store directory held 0 bytes in both cases, and the object list had not changed for more than 2 seconds.

## Left for kind

- Real container log files written by the container runtime, and kubelet rotation during a large event.
- The Kubernetes metadata filter, and cluster, namespace and source metadata on each record.
- DaemonSet placement on the nodes of the selected WAMN containers, tolerations and the logging namespace.
- Read-only log mounts, node-local offset and buffer directories, and the hostPath policy.
- The writer and reader keys from the existing storage provisioning, and the lifecycle rules on the kind RustFS.

## Kind results

The kind run used branch `logs-chart` at head `7dafb4ce2` on 2026-12-18. The journey `collector_preserves_container_events` ran on a fresh cluster, failed, and failed again on a second fresh cluster. Both tries stopped with `full event missing, duplicated or changed`. The collector check stays open under `wamn-537z7.5`.

The results below come from the second try. The second try wrote its `collector.json` over the file of the first try, so the first try has only its error line.

| Case | Result |
| --- | --- |
| Event from a real host pod | Archived under the right retention, audience, org and hour prefix |
| Event from a real control pod | Archived under the right prefix |
| Plain text from a selected container | Archived as platform text with its source identity |
| Event with conflicting source fields | Archived with the identity from Kubernetes |
| Pod in a namespace outside the list, container outside the list | Not seen in the archive |
| Full-size event through a real container stream | Missing: 0 copies in the archive |

The kubelet on node `wamn-local-control-plane` used `containerLogMaxSize` 10Mi, `containerLogMaxFiles` 5 and `containerLogMonitorInterval` 10s. The full-size event was 14778526 bytes as one JSON line. The container runtime split it into partial CRI lines of 16 KiB. The node's CRI files held these partial stdout lines of the event:

| File | Partial lines |
| --- | --- |
| `0.log.20261218-065641.gz` | 40 |
| `0.log.20261218-065701` | 785 |
| `0.log` | 78 |

Two kubelet rotations overlapped the event, and the kubelet compressed the oldest of the three files. The archive held no record with the event id `01a287f0-4635-761c-8aeb-fa74fae0c401`. The journey did not record whether parts of the event arrived as platform text, and the run kept no collector pod log. So the exact lost content is not known: at least the whole event as one record is lost. The body limits were not lowered and no chunking was added.

The peak memory of the collector container was 66396160 bytes, read from the cgroup `memory.peak` file after the exercise. The writer key got `AccessDenied` for a read and for a delete, and `Other` for a list.

The same run passed `smoke` with 5 tests, which inspects the `wamn-logs` release that `wamn platform deploy` now installs. It also passed `app_routes_kind` with 6 tests. The ingress upgrade order from `deployment.md` was not tried, because no old release was at hand.

### Second kind run

The second kind run used head `2ed5b6630`, after the owner decision in part "Rotation". The journey wrote the full-size event of 14778526 bytes without forced rotation. It passed on the first try. The archive held the whole event exactly once, with no differences and no platform text pieces. The host, control, plain text and conflicting source cases were right, and the excluded cases were not seen. Plain text from the environment namespace arrived as the replacement record. The kubelet settings were the same as in the first run. The peak memory of the collector container was 157708288 bytes, from `memory.peak`. The writer key got `AccessDenied` for a read and for a delete, and `Other` for a list. The results are in `/var/tmp/wamn-records/logs-chart/2ed5b6630/kind/`.

## Rotation

The Docker test `collector_preserves_rotated_event` in `crates/log-event/tests/collector/rotation.rs` reproduced the kind result without a cluster. It used the pinned collector image and the chart settings files without change. It wrote the full-size event of 14778526 bytes as partial CRI lines of 16 KiB and one final line. It rotated the way the kubelet does: the test renamed `0.log`, the writer went on in a new `0.log`, and the test compressed the older rotated file at the next rotation. Each rotation happened inside the one event. The test required the whole event exactly once, so it failed for one and two rotations. The test `collector_keeps_platform_text_and_omits_application_fragments_on_rotation` replaced it after the decision below. The decision closed `wamn-537z7.6`.

| Rotations | Whole event | Pieces as platform text | Piece bytes | Pieces join to the event | Collector warnings and errors |
| --- | --- | --- | --- | --- | --- |
| 0 | 1 copy | 0 | none | not applicable | none |
| 1 | 0 copies | 2 | 655360, 14123166 | yes | none |
| 2 | 0 copies | 3 | 655360, 12861440, 1261726 | yes | none |

No content was lost in the local cases, but the event did not arrive as one record. Each piece arrived as a separate platform text record with the source identity. The pieces of an application event go to the platform prefix in the same way. The collector logged no warning or error for the split. The first piece was 40 partial lines of 16 KiB, the same count as in the compressed file on kind.

Fluent Bit 5.1.5 Tail keeps one multiline stream for each file inode. When Tail stops reading a rotated file, it flushes the pending group of that stream. The new `0.log` starts a new stream, so the rest of the event becomes a second group.

The options below keep the body limits and use stock parts only. The test tried each option against a copy of the settings, with simulated CRI files.

| Option | Tried | Result | Cost |
| --- | --- | --- | --- |
| Kubelet `containerLogMaxSize` 32Mi instead of 10Mi | yes | Passed when the file was empty at the start of the event. Split when the file was nearly full. | Up to 160 MiB of disk for each container with five files. GKE Standard allows 10 to 500 MiB. It only makes a split less likely. |
| Tail `Rotate_Wait 30` | yes | 3 pieces | Tail keeps rotated files open longer. |
| Tail `Refresh_Interval 1`, and the polling watcher | yes | 3 pieces. The polling watcher logged ENOENT. | More file system work. |
| Tail `Multiline_Flush 60` | yes | 3 pieces | None. This older setting does not control the CRI parser. |
| CRI parser flush timeout 60s | yes | A slow event without rotation passed. Rotation still split the event. | Incomplete groups stay in memory longer. |
| `multiline_buffer_limit` 32 MiB | yes | 3 pieces | More possible memory use. |
| One CRI line for each event: containerd `max_container_log_line_size` -1 | yes | With Tail `Buffer_Max_Size` 64K, Tail skipped the line. With 20M, the event arrived whole once. | Memory in containerd and Tail for each long line. GKE has no documented setting for the containerd line size. |
| Tail also reads rotated and compressed files | yes | 3 pieces that join exactly | Decompression, more reads, and a risk of duplicate records. |
| Multiline filter with buffering, CRI parser, flush 60s | yes | All three slow-write cases arrived whole once. With the default flush of 2s, two rotations gave 12 pieces. | More memory, and incomplete records wait up to the flush time. The filter flushes a group at the timeout, so a slower writer can still split an event. |

The multiline filter groups records by input and tag, not by file, so a rotation does not end a group. It is the strongest option inside the collector, but its flush timeout means that it does not guarantee a whole event. No option is built in this branch.

### Decision

The owner decided on 2026-12-18 to accept the limit. The collector does not promise a whole event when a log rotation happens inside it. An event split this way is lost to the archive, and diagnostics are best effort. The multiline filter is not used, and the body limits stay.

A record from an org or environment namespace that is not a valid event is never archived with its content. The collector archives a replacement record in its place, with the fixed message in `files/route.lua`, time, cluster, namespace, pod, container, the byte count of the original text and severity `info`. So the pieces of a split event from an org or environment namespace become replacement records, and no content of the event reaches any prefix. Sources in platform namespaces keep the plain text fallback, so their pieces stay platform text. Panic text and other raw text from org and environment namespaces is only in the container log files. The Tail offset database and its WAL have no byte bound.

## Left for GCS

- The native GCS output with the workload-identity service account, and the same key layout without the leading slash.
- The GCS output sets `contentEncoding=gzip`. The check must show that the downloaded bytes are the stored gzip bytes, that sizes count stored bytes, that DuckDB reads the objects the same way, and that the download budget holds.
- Collector write access and org reader access to their prefixes with IAM, and the four lifecycle rules on the bucket.
