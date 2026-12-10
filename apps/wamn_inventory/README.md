# Inventory

This app tracks stock by item, location, and status. It records each posting and traces stock through splits and merges.

## Build and deploy

Run `wamn build apps/wamn_inventory`. Follow the [build instructions](../../docs/operations/building.md#wamn-build).
Deploy it as `wamn-inventory` in your project and environment. Follow the [deployment instructions](../../docs/operations/deployment.md#application-and-schema-operations).

## Operations and permissions

Use `wamn-inventory:<model>/<action>` when granting a permission. Use hyphens for underscores in model and action names.
For example, `inventory.open` requires `wamn-inventory:inventory/open`.

| Access | Permission suffixes after `wamn-inventory:` |
|---|---|
| Stock commands | `inventory/open`, `inventory/adjust`, `inventory/move`, `inventory/status-change`, `inventory/split`, `inventory/merge` |
| Stock reads | `inventory/current`, `inventory/history`, `inventory/transaction`, `inventory/trace`, `inventory/get`, `inventory/query` |
| Master data | `get`, `query`, `create`, and `update` for `facility`, `location`, `item`, and `item-revision`. For example, `location/update`. |
| Reference data | `get` and `query` for each lookup and unit model. For example, `unit-of-measure/query`. [Lookup models and units](../../docs/plan/inv-app.md#22-lookups-and-initial-data) |

## Read inventory history

`inventory.history` requires `inventory_id` and returns up to 100 effects for that inventory record. The default starts with the oldest page. To read newer effects, set `after_cursor` to the newest row’s cursor on the current page.

For the newest page, send `newest_first: true` without a cursor. To read older effects, set `before_cursor` to the oldest row’s cursor on the current page. The read rejects `newest_first: true` with `after_cursor`. It also rejects requests that send both cursors.

The read returns the rows on each page in ascending business time. An empty page means that there are no more effects in the requested direction.

## Load example data

Use a new installation and an org user with the following permissions. Add `wamn-inventory:` before each suffix.

| Access | Permission suffixes |
|---|---|
| Read lookups | `facility-status/query`, `location-status/query`, `location-type/query`, `item-status/query`, `item-type/query`, `item-revision-status/query`, `unit-of-measure/query`, `inventory-type/query`, `inventory-status/query`, `inv-trx-reason/query` |
| Create master data | `facility/create`, `location/create`, `item/create`, `item-revision/create` |
| Open stock | `inventory/open` |
| Read current stock with `--rows` | `inventory/current` |

For kind, follow the [local TLS instructions](../../docs/operations/deployment.md#local-access-and-owner-invitation) to trust the local CA. Sign in once at the org URL.

```bash
wamn login --url 'https://<org host>'
```

Enter your password at the prompt. To read it from standard input, pass `--password-stdin` and `--email`.
Unset `WAMN_TOKEN` before you use the saved login.
Set `WAMN_CONTROL_URL` to the same org URL when the app uses an environment host.
Set `WAMN_APP_URL` to the HTTPS app URL ending in `/<project>/wamn-inventory/api`.

```bash
cargo xtask inventory-example-data --app-url "$WAMN_APP_URL"
```

`WAMN_TOKEN` still works for automation.

The command creates WH01, three locations, two items, and revision A for ITEM001.
It opens 10 EA of ITEM001 in A01 and 5 EA of ITEM002 in B01. A02 starts empty.
It prints the transaction number and both inventory numbers.
The opening posting uses December 3, 2026 at 00:00 UTC as its business time.
If a run stops, use the same app URL to retry within the [write log retention period](../../docs/architecture/data-access.md#the-write-log).
The app returns any results it still has and runs the remaining requests.
After the platform deletes a result, an existing record such as WH01 can cause a duplicate error.

Use `--rows <N>` to open 2 to 2000 rows in total. For example, open 500 rows with this command.

```bash
cargo xtask inventory-example-data --app-url "$WAMN_APP_URL" --rows 500
```

The command first runs the default load. It then creates WH02 and adds locations so each facility has 20.
The full set runs from ITEM001 to ITEM050. Odd item numbers use the inventory type.
Even item numbers use the assembly type. Every fifth inventory item has revision A, starting with ITEM001.

The command spreads the extra rows across items and locations in a fixed order. Quantities range from 1 to 500 EA.
One in ten extra rows has defective status. Each posting has at most 100 lines.
The first posting uses December 3, 2026 at 00:00 UTC. Each later posting takes its date from its first place in the fixed order.
The first 100 extra places give December 4, 2026 at 00:00 UTC. Each subsequent group of 100 gives the next day at the same time.

The command prints `Posted transaction {transaction_number} with {line count} lines` for each posting.
It ends with `Opened {total} inventory rows`.

The command reads the rows that the app holds. It opens stock only at planned places that have no row yet.
A retry or a larger `--rows` value adds only the missing rows. A smaller value adds nothing.
A planned place counts as held if the app holds a row for that item at that facility and location.
The quantity and status do not affect this count.

## Benchmark inventory requests

The benchmark changes inventory quantities, locations, and statuses. Use an inventory app with test data that you can change.
Sign in with `wamn login` as described above. Give the user permission to read current stock, locations, location statuses, inventory statuses, and transaction reasons. Grant permission to move stock, adjust quantities, and change stock status.

```bash
cargo xtask inventory-bench --app-url "$WAMN_APP_URL" \
  --config apps/wamn_inventory/bench/default.yaml --out /tmp/inventory-bench --protocol h2 --stream-limit 100
```

The [default configuration](bench/default.yaml) uses YAML. Omitted fields use the defaults below. A weight of zero disables an operation in the regular mix. If the file gives `mix`, each operation that it omits has weight zero.
The [long configuration](bench/long.yaml) adds a fourth burst of 600 s to the defaults.
The [mixed](bench/mixed.yaml), [writes](bench/writes.yaml) and [reads](bench/reads.yaml) configurations use 30 s steps, bursts of 180 s, 540 s, 900 s and 1800 s, and 8 clients. Their mixes are half current reads, postings only, and current reads only. The [short mixed configuration](bench/mixed-short.yaml) runs the mixed configuration with the first two bursts only.

| Field | Default | Meaning |
|---|---|---|
| `bursts` | `[60s, 180s, 300s]` | Active time for each burst. |
| `cooldown` | `30s` | Wait after all replies at the end of each burst. Use `0s` to skip the wait. |
| `step` | `10s` | Time at each worker count. A burst can end with a shorter step. All bursts together can use at most 10,000 steps. |
| `workers.start` | `1` | Worker count at the start of each burst. |
| `workers.multiply` | `2` | Multiply the count by this integer after each step until the maximum. |
| `workers.maximum` | `512` | Worker limit. The command lowers it to the number of rows if necessary. |
| `clients` | `1` | Number of application clients. Each HTTP/2 client has its own connection. Workers cycle through these clients in order. |
| `mix.move` | `3` | Weight for moving a row to the next active location in its facility. |
| `mix.adjust` | `3` | Weight for adjusting one row. |
| `mix.status` | `1` | Weight for changing to another active, usable status. |
| `mix.current_read` | `3` | Weight for reading one current inventory row. |
| `break.error_share` | `0.01` | A step can trigger a hold above this share of refusals, unknown results, and transport errors. |
| `break.throughput_gain` | `0.05` | A step can trigger a hold below this gain in successful replies per second since the previous step. Use a decimal with up to 19 fractional digits. |
| `break.p95` | `2s` | A step can trigger a hold above this 95th-percentile latency. |
| `break.consecutive_steps` | `2` | Number of consecutive steps that must trigger a hold. |
| `break.minimum_replies` | `20` | Steps with fewer HTTP replies reset the consecutive count. Every HTTP status counts. Transport errors still count toward the error share. |
| `adjust.targets` | `["1000", "1001"]` | Two distinct positive decimals as text. An adjustment uses the second target if the row holds the first. Otherwise, it uses the first. |

The mix weights must sum to 1,000 or less. Each worker owns its rows and waits for a reply before it sends another request. The worker runs the mix in a fixed order and skips commands the row cannot accept. After a stale or unknown result, the next request of the worker for that row is a current read, also in a mix without current reads. This read does not move the worker's place in the mix, and the report counts it as a current read. A successful read lets the worker post to that row again.

When the benchmark triggers a hold, it returns to the worker count from before the consecutive steps. It keeps that count until the burst ends. Pending calls still finish when a worker stops sending. Each burst uses the latest row versions.

The command prints a table and writes `report.json` to the output folder. The report includes the configuration, app URL, UTC times, worker reduction, and hold details. Each step records peak concurrent calls, request counts, refusal codes, unknown results, transport errors, HTTP 401 replies, and successful replies per second. `reads_per_second` gives the successful current reads per second, and `writes_per_second` gives the successful moves, adjustments and status changes per second. It shows p50, p95, p99, and maximum latency in milliseconds. It also gives counts and p50, p95, and p99 for each operation.

Each step also records the load on the bench. `connections` is the count of connections that carried requests in the step. `highest_in_flight_per_connection` is the highest count of requests in flight on one connection. This count includes requests that an HTTP/2 client holds until the connection can carry them. For HTTP/1.1, this count is at most 1. `bench_cpu` gives the cores that the bench process and its busiest thread used. It also gives the busy cores and the total cores of the bench machine. `bench_near_limit` is true in three cases, and then the bench can be the limit of the step:

- The bench process used 80 percent of the machine's cores.
- One bench thread used 80 percent of a core.
- The machine used 80 percent of its cores.

The last line and `bench` in `report.json` give the configured clients and the highest value of each field in all steps. They also count the steps near the limit.

The CPU figures assume that the bench host has no CPU quota. Run the bench on a workstation, not in a container with a CPU limit.

The step that receives a reply counts it. The final step also counts replies that arrive after the burst stops sending. Throughput uses the elapsed time of the step, including any wait for final replies. The report shows the send window and time spent waiting for final replies separately.

Latency statistics use calls that received a complete reply and non-2xx status replies. For non-2xx statuses, the client returns after it reads the headers. The report counts these samples in `header_only_status_replies` for each step. A body read failure counts as an HTTP reply and as a transport error.

`--protocol h2` or `--protocol http/1.1` is required. It sets the protocol of every client. Use the protocol that the app offers. Each client has its own connection pool. An HTTP/2 client opens one connection and sends all its requests on it. An HTTP/1.1 client opens a connection for each request in flight. With `--protocol h2`, `--stream-limit N` is required. Give the HTTP/2 stream limit that you observed.

The benchmark counts calls to each client and cannot see the queue inside its HTTP/2 connection. A step is client capped if its peak call count falls below the worker count. With `--protocol h2`, a step also counts as capped if one connection had more requests in flight than the stream limit. Capped steps skip the throughput rule.

The application client handles session renewal and any resend internally. The report shows `session_resends` as `null`. It counts HTTP 401 replies that reach the benchmark separately.

## Web client

- Stock shows current inventory. Find a record by its exact inventory number, or filter by facility, location, item, and status. The commands are Open, Move, Status, Merge, Adjust, and Split.
- An inventory record shows its current state and offers Move, Status, Adjust, and Split. History starts with the newest page and shows each page newest first. Next reads older effects. An empty read leaves the last page visible and disables Next. Previous shows a page that the client already read. Trace shows effects in a table for a backward, forward, or between-records search.
- A transaction page shows the transaction and its inventory effects.
- Any other path shows a link back to Stock.

## Build and test the web client

```bash
wamn build apps/wamn_inventory
cargo xtask platform-ui-openapi
pnpm install
pnpm --filter wamn-inventory run lint
pnpm --filter wamn-inventory run test
pnpm --filter wamn-inventory run build
```
