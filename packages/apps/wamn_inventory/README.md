# Inventory

This app tracks stock by item, location, and status. It records each posting and traces stock through splits and merges.

## Build and deploy

Run `wamn build packages/apps/wamn_inventory`. Follow the [build instructions](../../../docs/operations/building.md#wamn-build).
Deploy it as `wamn-inventory` in your project and environment. Follow the [deployment instructions](../../../docs/operations/deployment.md#application-and-schema-operations).

## Operations and permissions

Use `wamn-inventory:<model>/<action>` when granting a permission. Use hyphens for underscores in model and action names.
For example, `inventory.open` requires `wamn-inventory:inventory/open`.

| Access | Permission suffixes after `wamn-inventory:` |
|---|---|
| Stock commands | `inventory/open`, `inventory/adjust`, `inventory/move`, `inventory/status-change`, `inventory/split`, `inventory/merge` |
| Stock reads | `inventory/current`, `inventory/history`, `inventory/transaction`, `inventory/trace`, `inventory/get`, `inventory/query` |
| Master data | `get`, `query`, `create`, and `update` for `facility`, `location`, `item`, and `item-revision`. For example, `location/update`. |
| Reference data | `get` and `query` for each lookup and unit model. For example, `unit-of-measure/query`. [Lookup models and units](../../../docs/plan/inv-app.md#22-lookups-and-initial-data) |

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

For kind, follow the [local TLS instructions](../../../docs/operations/deployment.md#local-access-and-owner-invitation) to trust the local CA. Sign in at the management URL.

```bash
export WAMN_CONTROL_URL='https://mgmt.<org>.<domain>'
wamn login --url "$WAMN_CONTROL_URL"
```

Enter your password at the prompt. To read it from standard input, pass `--password-stdin` and `--email`.
Unset `WAMN_TOKEN` before you use the saved login.
Use the same HTTPS port for management and application calls.
Set `WAMN_APP_URL` to the HTTPS app URL ending in `/<project>/wamn-inventory/api`.

```bash
cargo xtask inventory-example-data --app-url "$WAMN_APP_URL"
```

`WAMN_TOKEN` still works for automation.

The command creates WH01, three locations, two items, and revision A for ITEM001.
It opens 10 EA of ITEM001 in A01 and 5 EA of ITEM002 in B01. A02 starts empty.
It prints the transaction number and both inventory numbers.
The opening posting uses December 3, 2026 at 00:00 UTC as its business time.
If a run stops, use the same app URL to retry within the [write log retention period](../../../docs/architecture/data-access.md#the-write-log).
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

## Web client

- Stock shows current inventory. Find a record by its exact inventory number, or filter by facility, location, item, and status. The commands are Open, Move, Status, Merge, Adjust, and Split.
- An inventory record shows its current state and offers Move, Status, Adjust, and Split. History starts with the newest page and shows each page newest first. Next reads older effects. An empty read leaves the last page visible and disables Next. Previous shows a page that the client already read. Trace shows effects in a table for a backward, forward, or between-records search.
- A transaction page shows the transaction and its inventory effects.
- Any other path shows a link back to Stock.

## Build and test the web client

```bash
wamn build packages/apps/wamn_inventory
cargo xtask platform-ui-openapi
pnpm install
pnpm --filter wamn-inventory run lint
pnpm --filter wamn-inventory run test
pnpm --filter wamn-inventory run build
```
