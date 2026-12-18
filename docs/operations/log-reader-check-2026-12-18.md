# Log reader check, 2026-12-18

This report gives the first measurements of the log reader query part in [audit 8.5](../plan/audit.md#85-one-authorized-reader) for bead `wamn-7fo2u.1`.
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

Each row gives the range of three runs at `ed3c89cf0`, before the validity check of the next section.
Each query asked for one row, so the result is small. Memory with the largest result is not measured yet.
The wall time includes the move of the files, the child start and the read of the result.
DuckDB alone read the 36 files in 0.26 s with 47,756 KiB peak memory, with only three columns.
No run used spill space.

## Differences from audit 8.5

- After `SET enable_external_access = false`, DuckDB refuses a change of `temp_directory`. The script sets `temp_directory = './spill'` before it disables external access.
- If the environment has `AI_AGENT`, the DuckDB CLI turns on an agent mode and writes extra hint text. The child has a cleared environment, and the command line adds `-no-agent`.

## Script details

- Before any filter, the script makes sure that every row is a valid event. A valid event has `schema_version` 1, one of the six severities, the audience `application` or `platform`, and `event_id`, `time`, `service`, `origin` and `message`. An application event also has `org`, `env`, `project` and `app`. If one row is not valid, the reader refuses the query as an unreadable object and drops no row.
- The script sets `errors_as_json = true`. The reader reads the typed `exception_type` from the bounded error output. `Invalid Input`, `Conversion`, `IO` and `Permission` give an unreadable object.
- `Out of Memory` gives the refusal `ResourceLimit`. DuckDB gives this type when a query goes over its memory limit or its spill limit. Any other failure gives a child failure.
- `SET memory_limit`, `threads` and `max_temp_directory_size` accept `getvariable(...)`. The values come from `params.json` and are not SQL text.
- A symbolic link in `data/` that points outside the request directory gives a `Permission` error. The reader refuses the query.
