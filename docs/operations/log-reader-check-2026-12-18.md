# Log reader check, 2026-12-18

This report gives the measurements of the log reader in [audit 8.5](../plan/audit.md#85-one-authorized-reader): the query part (bead `wamn-7fo2u.1`) and the archive selection and store access (bead `wamn-7fo2u.2`).
The reader runs the pinned DuckDB CLI 2.0.1 as one child process for each query.

## Binary

The control image copies `/duckdb` from the image pinned in `deploy/duckdb-image` to `/usr/local/bin/duckdb`.
The binary has the SHA-256 digest `47d96c334a04beb3b6b9d6571eb49b97af9f6ab2d4f96d4d8eb9a3f406962117`.
With `--network none`, the image reports `v2.0.1 (Cyanoptera) 8d78114e90`.
The JSON reader reads a gzip JSON lines file with stated columns, and `duckdb_extensions()` shows `json` as loaded and installed.

## Method

The example `services/control/examples/log_read_measure.rs` runs the reader with its default limits: 512 MiB memory, 2 threads and 1 GiB spill.
It wraps the binary in `/usr/bin/time -f %M` to get the peak resident memory of the child.
It reads the size of the `spill` directory every 2 ms.
The computer has an Intel Core i7-1185G7 with 8 CPUs and 60 GiB of memory.

Run it with the commands that follow:

```bash
cargo build -p wamn-control --example log_read_measure
"$CARGO_TARGET_DIR/debug/examples/log_read_measure"
```

## Results

| Input | Compressed bytes | Wall time | Peak child memory | Spill bytes |
| --- | --- | --- | --- | --- |
| One full-size connection event, 1 MiB request and response bodies | 18,750 | 341 to 362 ms | 83,696 to 84,228 KiB | 0 |
| 36 files, each with one event of two 1 MiB random base64 bodies | 53,974,268 to 53,974,621 | 351 to 353 ms | 171,624 to 174,896 KiB | 0 |

Each row gives the range of three runs at `ed3c89cf0`, before the validity check in part "Script details".
Each query asked for one row, so the result is small. Memory with the largest result is not measured yet.
The wall time includes the move of the files, the child start and the read of the result.
DuckDB alone read the 36 files in 0.26 s with 47,756 KiB peak memory, with only three columns.
No run used spill space.

### Largest result

The second measurement used head `55061bb01`, with the validity check.
The full-response case writes 200 files that give 1000 rows, and the encoded result is exactly the 16 MiB response limit (16,777,216 bytes).
A shell loop read the `VmHWM` value of the measuring process from `/proc` every 20 ms. This peak covers all three cases of one run.

| Case | Files | Rows | Compressed bytes | Wall time | Peak child memory | Spill bytes |
| --- | --- | --- | --- | --- | --- | --- |
| One full-size connection event | 1 | 1 | 18,749 | 390 to 394 ms | 84,596 to 87,544 KiB | 0 |
| 50 MiB of compressed events | 34 | 1 | 53,974,384 to 53,974,532 | 459 to 513 ms | 208,136 to 240,396 KiB | 0 |
| 1000 rows, 16 MiB result | 200 | 1000 | 142,367 to 142,398 | 580 to 621 ms | 149,132 to 150,504 KiB | 0 |

The measuring process had a peak of 74,852 to 87,812 KiB.
Each row gives the range of three runs. The example runs the reader on files that are already on disk, so the times do not include the store.

## Differences from audit 8.5

- After `SET enable_external_access = false`, DuckDB refuses a change of `temp_directory`. The script sets `temp_directory = './spill'` before it disables external access.
- If the environment has `AI_AGENT`, the DuckDB CLI turns on an agent mode and writes extra hint text. The child has a cleared environment, and the command line adds `-no-agent`.

## Script details

- Before any filter, the script makes sure that every row is a valid event. A valid event has `schema_version` 1, one of the six severities, the audience `application` or `platform`, and `event_id`, `time`, `service`, `origin` and `message`. An application event also has `org`, `env`, `project` and `app`. If one row is not valid, the reader refuses the query as an unreadable object and drops no row.
- The script sets `errors_as_json = true`. The reader reads the typed `exception_type` from the bounded error output. `Invalid Input`, `Conversion`, `IO` and `Permission` give an unreadable object.
- `Out of Memory` gives the refusal `ResourceLimit`. DuckDB gives this type when a query goes over its memory limit or its spill limit. Any other failure gives a child failure.
- `SET memory_limit`, `threads` and `max_temp_directory_size` accept `getvariable(...)`. The values come from `params.json` and are not SQL text.
- A symbolic link in `data/` that points outside the request directory gives a `Permission` error. The reader refuses the query.

## Validity of events

The reader makes sure that the required fields of an event are present and have the stated types and values.
The collector alone makes sure that `event_id` has the UUIDv7 form and that the scope fields are not empty.
The reader does not do the collector's check again.

## Reader key on an S3 store

The operator makes the reader key of an org outside control, and control reads it from a file for each query.
The key has two rights only. It can get objects under the four application prefixes of the org, and it can list the bucket with these prefixes.
Make the key with the RustFS client `rc`, as the tests do:

1. Write a policy file with the four prefixes of the org. Take the days from `deploy/charts/logs/files/retention`.

   ```json
   {"Version":"2012-10-17","Statement":[
     {"Effect":"Allow","Action":["s3:GetObject"],"Resource":[
       "arn:aws:s3:::<bucket>/logs/retention=7d/apps/org=<org>/*",
       "arn:aws:s3:::<bucket>/logs/retention=14d/apps/org=<org>/*",
       "arn:aws:s3:::<bucket>/logs/retention=30d/apps/org=<org>/*",
       "arn:aws:s3:::<bucket>/logs/retention=90d/apps/org=<org>/*"]},
     {"Effect":"Allow","Action":["s3:ListBucket"],"Resource":["arn:aws:s3:::<bucket>"],
      "Condition":{"StringLike":{"s3:prefix":[
       "logs/retention=7d/apps/org=<org>/*",
       "logs/retention=14d/apps/org=<org>/*",
       "logs/retention=30d/apps/org=<org>/*",
       "logs/retention=90d/apps/org=<org>/*"]}}}]}
   ```

2. Add a user, create the policy from the file and attach it to the user:

   ```bash
   rc admin user add <alias>/ "$ACCOUNT" "$SECRET"
   rc admin policy create <alias>/ logs-reader-<org> policy.json
   rc admin policy attach <alias>/ logs-reader-<org> --user "$ACCOUNT"
   ```

3. Put the key in the file that `log_store.credential_file` names, as JSON with the fields `ACCESS_KEY_ID` and `ACCESS_SECRET_KEY`. The org chart does not mount this file yet.

If the key changes, write the new file. The next query uses it, and control needs no restart.
On GCS, control uses its pod credentials and reads no key file.

## Store behavior

- The stored keys on RustFS start with `logs/`, with no leading slash, as the collector check recorded.
- A list that the store refuses gives the error type `Other`, and a refused get gives `AccessDenied` (`wamn-81dt0`). So the reader refuses a refused list with the reason "other".
- RustFS honors the S3 `start-after` position. A list of a prefix with a start position returned only the keys after it.

## Archive selection

The reader makes one list request for each needed retention class, plus one for each further page.
Each listing covers the org prefix `logs/retention=<days>d/apps/org=<org>/`.
It starts at the later of the range start and the retention boundary of the class, rounded down to the hour.
It stops at the first key past the last hour of the range.
The reader keeps only the keys in that span, so the result is correct also on a store that ignores the start position.
The file and byte budgets count only the kept keys, so expired objects do not cause a refusal.
A test with a 7-day range and all severities counted one list request for each class.

## Request files

All log reads use the directory `log-read` under the work root.
When a query takes the permit, the reader empties that directory before it makes the request directory.
So files that a killed process left behind go away at the next query.
If the caller goes away or the deadline passes during a download, the reader removes the partly written file with its request directory.

## Test scope

The archive tests do not check the permissions of the reader key at the store directly.
The collector test covers those permissions.
The archive tests check which prefixes the reader lists and which objects it gets, at a test proxy.
