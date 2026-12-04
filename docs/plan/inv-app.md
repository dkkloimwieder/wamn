# WAMN — Inventory Operations MVP

**Status:** DRAFT v0.13 · 2026-12-02 (revision of v0.12)\
**Basis:** *WAMN Operational Base Schema Catalog* v0.95, inventory subset and amendments in §2 and §9.2; selective seed alignment with *Operational Base Seed Data Catalog* proposed v0.5. No full schema rebase.  
**Platform baseline:** wamn `main` at `47c4d5bf6`, read 2026-12-01  
**Schedule:** next, after the audit (merged)\
**Intent:** The smallest usable inventory application that proves multiline inventory posting, identity creation and redistribution, reconcilable transaction history, bidirectional inventory tracing, and permission-scoped reads. It becomes the repository's example application. Follow-ups extend it with an overlay, a declared connection, and a separately built UI.

## 1. Scope

One WAMN application package, six transactional commands and four authored reads over two authored PostgreSQL views. It operates directly on individual inventory without originating business documents.

**Cut 1:** Schema, package, reference seed data, commands, read operations, generated create and update on the master models, and tests. No UI.

**In:** Opening, multiline movement, absolute quantity adjustment, status change, split, merge, closing on depletion, transaction reasons, transaction history and bounded forward/backward/between trace reads. Item, item revision, location, facility, unit and classification lookups. Create and update of facility, location, item and item revision through generated operations (routes only).

**Out:** Container/composite inventory, containment and reparenting; PO, SO, WO, TO, receipts, fulfillments, builds, business-line attribution and bridges, warehouse/production orders and executions, flows, lots, serial tracking, counting workflows, costing, valuation, interfacility transfers, import tools, and master-data administration UI.

Use the inventory-only subset of the base catalog, not the full operational catalog and not a separate incompatible schema. The schema is not reduced further: it is designed to stay aligned with the larger application schema. No generalized inventory workflow engine, reason-policy DSL, status-transition engine or configurable UI framework.

## 2. Data and invariants

### 2.1 Inventory-only schema (19 application tables)

Three operational tables, six master-data tables and ten lookups (including the new reason lookup). All retained catalog columns and constraints follow v0.95 unless explicitly amended here. Platform-owned relations remain platform-owned and are not counted.

| Model | Purpose and principal fields |
|---|---|
| `inventory` | Current identity: `id`, `composite`, `parent_inventory_id`, `item_id`, `item_revision_id`, `quantity`, `uom_id`, `location_id`, `type_id`, `status_id`, `row_version` |
| `inv_trx` | Transaction header: `id`, `number`, `occurred_at`, `reason_id`, `memo`, common audit fields |
| `inv_trx_line` | Effect: `id`, `inv_trx_id`, `line_number`, `ref`, `inventory_id`, `type_id`, source/destination quantity, location, parent, status, inventory type and item revision |
| `item` | `id`, `number`, `name`, description/reference/weight fields, `uom_type_id`, stock/purchase/sales/consumption UOM defaults, `type_id`, `status_id`, `row_version` |
| `item_revision` | `id`, `item_id`, `revision`, `status_id`, description and optional effective/expiration times, `row_version` |
| `facility` | `id`, `number`, `name`, `status_id`, `row_version` |
| `location` | `id`, `facility_id`, `number`, `name`, `type_id`, `status_id`, `row_version` |
| `unit_of_measure_type` | UUID `id`, unique `code`, `name` |
| `unit_of_measure` | UUID `id`, `uom_type_id`, unique `code`, `name`, `symbol`, `base`, `conversion_rate`, `active` |

**Common audit (stamp columns).** Business and master records carry `created_at`, `created_by`, `updated_at` and `updated_by` as the catalog states; pure lookup records carry none.

- The application's migration declares the four columns as `NOT NULL`, with no default.
- `created_by` and `updated_by` each carry `REFERENCES platform."user" (id) ON DELETE RESTRICT`, named `<table>_<column>_fkey`. This is the catalog's requirement. main enforces it (`crates/codegen/src/generate/validation.rs::validate_audit_log_columns`). The generator requires `RESTRICT` (`crates/codegen/src/generate.rs`, `ForeignKeyAction::Restrict`).
- Each model declares `audit_log` in `wamn.k`: the stamped models select the four columns, the lookups select `columns = []`.
- The platform fills the stamps with a generated trigger. Command SQL and generated SQL write no stamp value.
- The audit tables (`<relation>_history`) hold no foreign keys. Their primary key is `(row_key, position)` (`deploy/sql/record-history.sql`, `wamn_history.create_history_table`).

**History per model.** `inventory`, `facility`, `location`, `item` and `item_revision` declare `audit_log.retention = "unlimited"` to synchronize clients. `crates/package/src/record_history.rs::is_log_retention` accepts `unlimited`.

The lookups `item_type`, `item_status`, `item_revision_status`, `facility_status`, `location_type`, `location_status`, `inventory_type`, `inventory_status`, `inv_trx_line_type` and `inv_trx_reason` keep retention `"none"`. So do `unit_of_measure_type` and `unit_of_measure`. Changes are off for all twelve models. In Cut 1, `inv_trx` and `inv_trx_line` also keep retention `"none"` with changes off.

P0 turns changes off by default for models without history (§9.1). Generated queries on models with history return changes when requested without a separate declaration.

**Constraint names.** Name every constraint in the application migration. Where the convention applies, use `<table>_<columns>_<suffix>` with distinct column names in table order. If the constraint uses no columns, use `<table>_<suffix>`.

Use `pkey` for primary keys, `key` for unique constraints, `fkey` for foreign keys, `check` for checks and `excl` for exclusion constraints. If the name reaches 64 bytes, give the constraint a shorter name. `crates/codegen/src/catalog.rs::validate_authored_name` checks the convention when it can reconstruct a name that fits.

The catalog skips `validate_authored_name` for `NOT NULL` constraints and exclusion constraints with expression keys. Choose any valid PostgreSQL name for those constraints.

**Identifiers.** The database generates UUIDv7 IDs for master data, transaction headers and lines.

- Every UUID key uses `id uuid CONSTRAINT <table>_id_pkey PRIMARY KEY DEFAULT uuidv7()` (PostgreSQL 18). The build preserves the default expression text from PostgreSQL.
- Command SQL and seed rows leave `id` out and take the default.
- A generated create accepts any valid UUID from the caller (`crates/codegen/src/sql.rs::create` binds it as `id`).

**Excluded columns (not nullable dangling references):**

| Model | Omit until the referenced domain is introduced |
|---|---|
| `facility` | `default_address_id` |
| `inventory` | `bom_revision_id`, `work_order_operation_id` |
| `inv_trx` | `production_execution_id`, `warehouse_execution_id` |
| `inv_trx_line` | `src_bom_revision_id`, `dst_bom_revision_id`, `src_work_order_operation_id`, `dst_work_order_operation_id`, `production_execution_line_id`, `warehouse_execution_line_id`, `receipt_line_id`, `fulfillment_line_id`, `build_line_id` |

Do not install the three inventory/business-line bridges or their dependencies. The deferred relations and columns can be introduced later by additive migrations. Item revisions stay in the MVP, but their use is optional. Containment-related columns remain in the schema for catalog compatibility; the MVP does not populate them or create composite identities. The table definitions must not require a container sequence or any other operational domain.

### 2.2 Lookups and initial data

All ten lookup models use `id integer GENERATED BY DEFAULT AS IDENTITY` as the PK, `code text UNIQUE NOT NULL` and `name text NOT NULL`. They carry no stamp columns. The UOM family is a separate UUID master-data model, not an integer classification lookup.

| Lookup | Additional fields | Initial codes |
|---|---|---|
| `item_type` | `inventory boolean NOT NULL` | `inventory` (Inventory; true), `assembly` (Assembly; true) |
| `item_status` | — | `active`, `inactive` |
| `item_revision_status` | — | `active`, `inactive` |
| `facility_status` | — | `active`, `inactive` |
| `location_type` | — | `storage` |
| `location_status` | — | `active`, `inactive` |
| `inventory_type` | `composite boolean NOT NULL` | `stock` (composite = false) |
| `inventory_status` | `active boolean NOT NULL DEFAULT true`; `usable`, `move`, `adjust`, `status_change`, `split` and `merge`, each `boolean NOT NULL DEFAULT false` | `active`, `defective`, `closed` |
| `inv_trx_line_type` | — | `create`, `adjust`, `move`, `status`, `split`, `merge` |
| `inv_trx_reason` | `active boolean NOT NULL DEFAULT true` | See §2.3 |

**Item types:** Both `inventory` and `assembly` are inventory-tracked item classifications (`inventory = true` on both) and require a compatible stock UOM. No BOM, assembly posting, or type-dependent command behavior is introduced in Cut 1. All six commands apply equally to both item types.

**Inventory statuses:**

| Code | `active` | `usable` | `move` | `adjust` | `status_change` | `split` | `merge` | Meaning |
|---|---|---|---|---|---|---|---|---|
| `active` | true | true | true | true | true | true | true | Positive-balance accountable stock eligible for ordinary stock selection |
| `defective` | true | true | true | true | true | true | true | Positive-balance accountable stock restricted from ordinary stock selection |
| `closed` | false | false | false | false | false | false | false | Fully depleted identity (quantity = 0) |

- `active` denotes financial stock membership, not action eligibility (base seed catalog v0.5). The column keeps its name, as the larger schema has it. Ordinary stock selection filters on the status code `active`, not on the column.
- `usable` means that a user can use the status. `inventory.open` accepts only a usable initial status. `inventory.status_change` accepts only a usable destination status. A status that is not usable is set only by a command.
- `move`, `adjust`, `status_change`, `split` and `merge` each allow that command on stock whose current status has the attribute. A command refuses stock whose current status lacks its attribute.
- Each of the six attributes defaults to false, so a status row that states none allows nothing. The seed rows state every value.

`closed` is not usable and has none of the five command attributes. An adjustment or merge that depletes stock sets the status to `closed`. `closed` is terminal in Cut 1: no command may mutate a closed identity. Use `inventory.open` with an appropriate reason for newly discovered stock. Closed rows retain their IDs, item, UOM, location and all history. The quantity/status rule is enforced by the posting commands in the same transaction.

### 2.3 Transaction reasons

`inv_trx_reason` replaces the catalog's free-text reason with a lookup. `inv_trx.reason_id` is a nullable integer FK to `inv_trx_reason.id`. The reason explains **why** a posting occurred; `inv_trx_line.type_id` describes **what** occurred. One reason per transaction header, shared by all lines. `memo` remains available for additional explanation.

| Typical use | Example reason codes |
|---|---|
| Opening | `opening_balance`, `found_inventory` |
| Adjustment | `count_discrepancy`, `damage`, `loss`, `correction` |
| Move | `relocation`, `replenishment`, `consolidation` |
| Status change | `damage`, `inspection`, `correction` |
| Split | `partial_quantity`, `repack` |
| Merge | `consolidation`, `repack` |

Reasons are required for open, adjust and status change, optional for move, split and merge. A supplied reason must exist and be active. Seed each distinct code once. Codes are shared across operations. Deactivate obsolete codes rather than deleting historical references. Reason administration is not part of Cut 1.

### 2.4 Identity, quantities and history

- Every MVP record has a single PK named `id`. `inventory.id` is the sole permanent inventory number, `varchar(64) COLLATE "C"`, allocated through the platform `inventory` sequence. All inventory FKs use the same `varchar(64)` type. Put the collation on the column, never on an index: the catalog reader refuses a key or index whose collation differs from its column's. No redundant inventory `number` column and no generated create on `inventory`. UI label: **Inventory Number**.
- Only two formatted platform sequences: `inventory` with default `INV{seq:n,width=6}`, and `inv_trx` with default `IT{seq:n,width=6}`. The administrator may change patterns for future numbers. No resets, per-type counters, or container sequence. Number allocation is explicit in the posting commands (`sequences::<name>::next`); neither column has generated `number` field metadata. PK/UQ and length checks refuse collisions or invalid rendered values atomically. Gaps are acceptable; numbers do not determine transaction order.
- `inventory.row_version int4 NOT NULL DEFAULT 1` starts at 1 and increments once for every changed existing identity. It is used solely for optimistic concurrency on current inventory. No no-op effects or revision bumps.
- `facility`, `location`, `item` and `item_revision` each carry `row_version int4 NOT NULL DEFAULT 1`. A generated update requires a revision field (`crates/codegen/src/generate/validation.rs::require_mutation_shape`).
- Only `composite = false`, `parent_inventory_id IS NULL` and nonnegative, non-null quantities in the MVP. Keep the catalog's composite FK to `inventory_type(id, composite)`. Item, revision, UOM and inventory type are fixed for the identity; the revision, if supplied, must belong to its item. An inventory item must be tracked and its UOM must belong to its quantity family. Use the item's stock UOM and a single seeded UOM (EA).
- `inventory.quantity`, `inv_trx_line.src_quantity` and `inv_trx_line.dst_quantity` are PostgreSQL `numeric NOT NULL` with no fixed precision or scale, carried as the WIT `numeric` string alias.
  - PostgreSQL `numeric` accepts `NaN` and `Infinity`, and `quantity >= 0` passes both. The check is `quantity >= 0 AND quantity < 'Infinity'`.
  - All quantity arithmetic and comparison is done in SQL. The guest carries no decimal library; it only canonicalizes the input string (`wamn_scalar::canonical_numeric`), which refuses exponents.
  - Fractional quantities are valid even with the seeded EA unit. No implicit rounding.
- All moves stay within the current facility. `inventory.quantity` is the materialized current balance. For each affected identity, `src_quantity` and `dst_quantity` are its balances before and after the change. Their difference is the signed quantity delta. Record the status, location, and other retained fields before and after each change. Include any automatic change to `closed`. For a change in state alone, both quantities are equal. For an opening, source quantity is 0 and absent source state fields are NULL.
- Ledger history is append-only through normal application behavior. No update or delete operation on `inv_trx` or `inv_trx_line`; no command modifies existing postings. The application login has `SELECT`, `INSERT`, `UPDATE` and `DELETE` on application tables by default (`crates/env/src/project_migration.rs`). `wamn_history.create_history_table` revokes `INSERT`, `UPDATE` and `DELETE` on history tables from `wamn_app` (`deploy/sql/record-history.sql`).
- **Business chronology:** `inv_trx` has no scheduled date. `occurred_at` (`NOT NULL`) is its only business time (owner ruling 2026-12-01). `occurred_at` is required caller-supplied business time (`timestamptz`). Backdated and future-dated business times are allowed; posting changes current inventory immediately. `created_at` is system-filled recording time. History and trace presentation default to `occurred_at`, then `created_at`, then transaction ID and line number for deterministic ties. Post against actual current locked state, not a reconstructed past balance. Do not replay stock or change existing effects when a backdated transaction is entered. Trace connectivity follows explicit split/merge effects, not business-time adjacency (§4). Reconcile quantities using the recorded signed deltas; do not promise exact reconstruction of successive historical states.

### 2.5 Default sort

Master and seed data sort by their label field (`code`, `name`, `number` or `revision`), then `id`; transactional models sort by `created_at`, then `id`. Every model declares `default_sort` in `wamn.k` (it is required). The migration adds an index on `(field, id)`, in the same direction, for each sort field that is not `id`.

| Model | Default sort |
|---|---|
| `item_type` | `code`, `id` |
| `item_status` | `code`, `id` |
| `item_revision_status` | `code`, `id` |
| `facility_status` | `code`, `id` |
| `location_type` | `code`, `id` |
| `location_status` | `code`, `id` |
| `inventory_type` | `code`, `id` |
| `inventory_status` | `code`, `id` |
| `inv_trx_line_type` | `code`, `id` |
| `inv_trx_reason` | `code`, `id` |
| `unit_of_measure_type` | `code`, `id` |
| `unit_of_measure` | `code`, `id` |
| `facility` | `number`, `id` |
| `location` | `number`, `id` |
| `item` | `number`, `id` |
| `item_revision` | `revision`, `id` |
| `inventory` | `created_at`, `id` |
| `inv_trx` | `created_at`, `id` |
| `inv_trx_line` | `created_at`, `id` |

## 3. Write operations

All operations on inventory share the package-local namespace `inventory.*`. See §6 for deployed permission references.

| Commands | Reads |
|---|---|
| `inventory.open` | `inventory.get`, `inventory.query` (generated) |
| `inventory.adjust` | `inventory.current` |
| `inventory.move` | `inventory.history` |
| `inventory.status_change` | `inventory.transaction` |
| `inventory.split` | `inventory.trace` |
| `inventory.merge` | |

There is no `inventory.create` command. `<model>.create` names a generated create operation.

All commands use the claim-idempotent path with `transaction = "explicit_per_input"`. One outer envelope item contains the entire business posting and its lines; configure `envelope = {minimum = 1, maximum = 1}` so one request produces one transaction header. A successful posting commits one `inv_trx`, all its effects and all inventory changes in one PostgreSQL transaction. No partial success.

| Command | Input (business fields) | Effect and rules |
|---|---|---|
| `inventory.open` | Per line: item ID, optional item revision ID, location ID, type ID, initial status ID, positive initial quantity; header reason required | Allocate one new inventory number per line, derive stock UOM, insert revision 1, write `0 → quantity` effect. The initial status must be `usable`. Opening balances are one use case. |
| `inventory.adjust` | Per line: inventory ID, expected revision, absolute target quantity; header reason required | Reject negative targets; write current → target. The current status must have `adjust`. Target zero closes the identity. Positive quantity preserves status. |
| `inventory.move` | Per line: inventory ID, expected revision, destination location ID | Move the entire positive-balance identity; conserve quantity. The current status must have `move`. Destination must belong to the same facility. |
| `inventory.status_change` | Per line: inventory ID, expected revision, destination status ID; header reason required | The current status must have `status_change` and the destination status must be `usable`. With the seeded statuses that is active ↔ defective. Positive-balance stock only. Quantity unchanged. |
| `inventory.split` | One source ID, expected revision, positive split quantity | The source's current status must have `split`. Require `0 < split_quantity < source.quantity`. Reduce the source and create one new identity inheriting item, revision, UOM, location, status and type. Conserve total quantity. |
| `inventory.merge` | `dst_inventory_id` and `line[]` containing two or more distinct inventory IDs, each with its expected revision, including the destination | The participants' status must have `merge`. All participants have positive balances and the same item, revision, UOM, location, facility, status and type. The destination receives all source balances; sources become zero and closed. Conserve total quantity. |

All commands require `occurred_at` and accept optional `memo`. Reason rules are in §2.3. `closed` has none of the five command attributes, so any command targeting an existing closed identity refuses. Defective stock remains visible and may be explicitly selected for authorized operations on positive balances.

**Master-data eligibility:** Open requires an active item of a tracked type, an active item revision if supplied, an active facility and location, and an active stock UOM. Move requires an active destination location within the existing facility (the source may be inactive). Adjust and status change are not blocked by inactive master data; split inherits the existing classifications, and merge checks existing compatibility. Revision ownership, UOM compatibility and all other structural invariants still apply.

**Merge input:** The destination is a selector into the same participant array, not a second independently guarded input.

```json
{
  "dst_inventory_id": "INV001",
  "line": [
    {"inventory_id": "INV001", "expected_row_version": 3},
    {"inventory_id": "INV003", "expected_row_version": 2}
  ]
}
```

The destination must occur exactly once in `line[]`. Lock and revision-check it alongside every source.

**Examples** (EA; simplified numbers):

| Command | Before → after | Ledger effects |
|---|---|---|
| Open | New `INV001` = 10; new `INV002` = 5 | Two effects, `0→10` and `0→5`, one header, e.g. `opening_balance` |
| Multiline move | `INV001` A01→B01 (10); `INV002` A02→B01 (5) | Two location changes, `10→10` and `5→5` |
| Multiline adjust | `INV001` 10→8; `INV002` 5→0 | Two effects, second also `active→closed`, e.g. `count_discrepancy` |
| Status change | `INV001` active→defective (8) | One effect, `8→8`, e.g. `damage` |
| Split | `INV001` 8→6; new `INV003` 0→2 | Two effects with shared `ref`, net zero |
| Merge | `INV001` 6→8; `INV003` 2→0 | Two effects with shared `ref`, net zero; `INV003` becomes closed |

**Posting contract:** Validate permission, input and reason; refuse duplicate participant IDs within the posting. For existing identities, lock in ascending `id` order (the column is `COLLATE "C"`), re-read authoritative state, compare all supplied expected revisions (including unchanged lines), and validate eligibility and conservation before omitting no-ops. Refuse an ineligible line even when unchanged. Omit eligible no-op move/adjust/status lines; refuse an all-no-op posting (`invalid_input`). Allocate the header and any new inventory numbers only for a nonempty posting. No empty header is written. On a stale revision nothing commits. Return the transaction ID/number and only changed or newly created inventory identities with their updated state and revisions. Same claim key and same intent return the original result; changed intent under the same key is refused. Use the platform's claim path, not an application idempotency table. No network call while the database transaction is open.

**Authoring:** Author input, result and typed business errors in WIT. `wamn.k` holds command metadata, labels, references, limits, revision guards, the statement list and idempotence.

```kcl
input: {
    envelope = {minimum = 1, maximum = 1}
    line = {minimum = 1, maximum = 100}
    revision_guards = {"line[].expected_row_version" = "line[].inventory_id"}
    labels = {"line[].inventory_id" = {references = {model = "inventory"}}}
}
```

- `line` bounds the line count; `inventory.merge` uses `minimum = 2`. `raw_body_maximum` bounds the body.
- A list of records in WIT flattens to `line[].<field>` paths, and a guard is matched by path (`crates/codegen/src/authored_wit.rs::read_input`), so the array-element guard compiles. No package on main uses one yet; the first multiline command is its first user.
- The stale-revision error is an authored WIT error case. An error payload may hold string fields plus `expected-row-version` and `observed-row-version` (`authored_wit.rs::read_errors`), so the case carries the inventory `id` of the stale line.
- Declare the merge destination selector as a text-key inventory reference.

**Effect representation:** One effect per affected identity, not per changed field. `inv_trx_line.type_id` classifies the operation (the opening effect keeps the line type code `create`). `line_number` is unique within the transaction, not temporal order. `ref` is the fixed transaction-local text value `"1"` on every split/merge effect and NULL on other effects. Positive and negative deltas determine cross-identity direction in the split/merge group. Retain zero-balance identities and their history.

### 3.1 Master-data operations

`facility`, `location`, `item` and `item_revision` each have generated `get`, `query`, `create` and `update`. No delete. `unit_of_measure_type`, `unit_of_measure` and the ten lookups have generated `get` and `query` only.

- Create takes the caller's UUID `id` and the model's business fields.
- Update uses `revision_field = "row_version"`. Its writable fields are names, descriptions and status. Not writable, because existing stock depends on them: `item` type and unit fields, `location.facility_id`, `item_revision.item_id`.
- A tenant grants the eight permissions to the roles it chooses. For example, `wamn-inventory:facility/create` permits facility creation.

The tenant admin holds all operation permissions. Tests that call these routes grant the permissions in their setup.

The item foreign key requires the stock unit to belong to the item's unit type when a stock unit is present.

Single-word seed codes use the same word with an uppercase first letter as the display name. Reason display names replace underscores with spaces and use an uppercase first letter. The `quantity` unit type is named Quantity. Unit `EA` is named Each and has no symbol.

## 4. Read model: two authored views

Use ordinary read-only PostgreSQL views in the application migration; do not create materialized copies of the ledger. Views are not permissions or isolation boundaries: the route authorizes the operation, and the read login can select every table of the schema.

| View | Grain / content |
|---|---|
| `inventory_current` | One row per inventory identity, item number/name/revision, facility/location, quantity/UOM, type, status, available flag, revision and underlying IDs |
| `inventory_ledger` | One row per transaction effect, joined to the header and lookup labels: IDs, transaction number/time/reason/memo, action, line number, `ref`, source/destination quantities and state, business and recording timestamps |

| Authored read | Purpose |
|---|---|
| `inventory.current` | Current joined inventory list or exact inventory-number lookup; filter by item/facility/location/status, page deterministically |
| `inventory.history` | One identity's paginated ledger, default business-time order |
| `inventory.transaction` | All effects for one transaction ID, ordered by `line_number`, with header metadata |
| `inventory.trace` | Bounded forward, backward or between-identity traversal over the ledger |

Expose generated `inventory.get` and `inventory.query` as deliberate primitive reads (also the live text-key consumer). Keep the ledger models without generated operations so raw history reads do not bypass the history, transaction and trace permissions. No optional balance-summary view in Cut 1.

`inventory.get` returns `row_version`. `inventory.current` sorts by `(created_at, id)` in ascending order and returns up to 100 rows per page. The last row's inventory ID is the cursor for the next page. An unknown cursor returns `invalid_input` with field `cursor`. The read combines supplied filters with `AND`. It sets `available` to true when the status code is `active`.

**Result shapes** (`authored_wit.rs::read_result`):

- A list read has a `row` type, and its result record holds exactly one field: `rows`. In this application, an authored list read carries its keyset cursor on each row, with an `after-cursor` input, because an authored list result holds only rows (`crates/codegen/src/authored_wit.rs::read_result`). Generated queries and fixture changes use the page's `next-cursor`.
- `inventory.trace` returns one record with no `row` type: its identities, effects and edges as nested lists, and the `truncated` flag. Three nested lists in one result are not used on main yet; verify in A6.
- Transaction detail bounds follow the write command's line limit.

Current and history reads include closed and defective records when requested.

**Trace:** A normalized result contains inventory identities, their recorded transaction effects and directed lineage edges. Only effects classified as split or merge and sharing a non-NULL `(inv_trx_id, ref)` establish cross-identity edges, directed from negative-delta sources to the positive-delta destination. Identify each edge by its contributing effects and transaction. Never infer an identity-to-identity edge because lines share an `inv_trx_id` or appear adjacent in a business-time sort. Include open, adjust, move, status change, split and merge effects, including depletion and zero-balance identities. The trace reports identity-level lineage and recorded changes, not an exactly ordered chain of historical states.

A bounded authored handler may use SQL or bounded single-step queries over `inventory_ledger`. Do not add a graph database, persistent lineage table or general-purpose traversal framework. Return results in table-renderable form, sorted by business time, with both timestamps. Bound depth, work and result size; set the default and maximum bounds in A6. Deduplicate identities for traversal and effects by effect ID. Return `truncated`: false when the requested traversal completed, true when a bound prevented completion. An empty between-query result with `truncated = false` establishes no connecting path; with `truncated = true` it does not.

## 5. UI (deferred)

Cut 1 has no UI. When built, use the independently built web artifact path (`crates/release/src/web_artifact.rs`, `apps/<app>/web`), generated typed clients, and existing table/form components. A single workbench provides a searchable/scannable inventory table, item/facility/location/status filters, quantities, UOM, status and multi-selection. Actions: **Open · Adjust · Move · Status · Split · Merge**.

- Open: select item, optional revision, location, type, initial status and quantity per line; select reason and post once.
- Multiline actions: common destination location/status with per-line override, absolute target quantities, reason selection as required, before/after preview and expected revisions. Show when a zero balance closes the stock record.
- Split: one identity, split quantity, resulting identities. Merge: compatible selected identities, explicit destination inventory, preview closed sources.
- Detail: authoritative current state, history, transaction details and Trace tab. Closed records remain searchable. The trace first renders a chronological table; a later graph uses the same result.

Use permission-aware action visibility, but revalidate all rules in the backend. Keyboard-wedge scanning into the inventory-number search is sufficient.

## 6. Permissions and seed data

Grant each operation by its deployed reference, `wamn-inventory:<model>/<action>`. Use hyphens for underscores in the model and action names. For example, `inventory.status_change` uses `wamn-inventory:inventory/status-change`.

**Seeded by the migration** (in every environment): the ten lookups, `unit_of_measure_type` and `unit_of_measure`.

- There is no package seed mechanism on main. Seed rows are `INSERT` statements in the application migration.
- Lookup rows are plain `(code, name)` plus their own extra fields. Omit the integer `id`; everything resolves a lookup by its stable `code`. Unit rows omit their uuid `id` and take the `uuidv7()` default.
- The stamp trigger is installed by the generated history migration, which is numbered after the application's own. A seed row in a stamped table is therefore inserted before the trigger exists and must write its own stamp values:
  ```sql
  created_at = transaction_timestamp(), created_by = wamn_authority.current_principal_id(),
  updated_at = transaction_timestamp(), updated_by = wamn_authority.current_principal_id()
  ```
  The migration uses `wamn:apply-package`. `deploy/sql/project/0001_initial.sql` seeds its `platform."user"` row.

| Seeded table | Records |
|---|---|
| `unit_of_measure_type` | `quantity` |
| `unit_of_measure` | EA — Each; base = true, conversion_rate = 1 |

The tests and the example data command create facility, location, item, and item revision records through the generated routes.

| Example data for tests and the command | Records |
|---|---|
| `facility` | WH01 — Main Warehouse |
| `location` | A01, A02, B01 in WH01 |
| `item` | ITEM001 — inventory item (`item_type.inventory`); ITEM002 — assembly item (`item_type.assembly`); both tracked, active, stock UOM EA |
| `item_revision` | Revision A for ITEM001 |

The example data command calls the create routes over HTTP with an access token. It posts opening stock with `inventory.open` and reason `opening_balance`. The command and tests resolve lookup IDs and inventory numbers from route results. [Load example data](../../apps/wamn_inventory/README.md#load-example-data)

## 7. Acceptance tests

In A1, the package build applies the migration to fresh PostgreSQL and reads the catalog, including constraint names.

A1 adds one service test marked `#[ignore = "requires: docker"]`. The test uses its own PostgreSQL container. It applies the migration through the product build library. It asserts the exact set of 19 application tables and the absence of dependencies on excluded domains. It exercises each foreign key, including the stamp keys to `platform."user"`, and each `CHECK` predicate.

One journey on kind covers only the rules that need the deployed application ([CLAUDE.md test rule 1](../../CLAUDE.md#test-rules)). `tests/journey-tests/tests/inventory.rs` deploys the application with `wamn deploy --app`. This plan runs the application host only in that journey.

Each slice from A3 through A6 adds its part to the journey. Run that one target on kind before each slice lands. A7 adds the remaining cases and the example data command.

1. Multiline open records distinct generated identities, revision 1, one header and all effects; invalidity on any line rolls back the posting. Exercise both `inventory` and `assembly` item types.
2. Multiline adjust, move and status change post exactly one header per outer item, correct before/after states and effects, and reject invalid lines atomically. A mixed changed/no-op request returns only changed identities. All-no-op requests refuse without a header. An ineligible or stale no-op line refuses the entire request. Reject requests with more than one outer item.
3. Adjustment to zero and merge depletion set `closed` in the same effect. Defective positive stock is not closed. Closed stock stays queryable, and every command targeting it refuses.
4. Split and merge conserve balances exactly, including fractional quantities, and preserve group membership and direction. Refuse invalid, negative, `NaN` and `Infinity` quantities and incompatible participants. The merge destination is in the array exactly once and stays open; all sources close. `ref = "1"` on split/merge effects and NULL otherwise.
5. Concurrent overlapping writes cannot lose updates; a stale revision on any line refuses the entire posting and names the stale identity. Same-key replay returns the original result with no duplicate header or identity; changed intent refuses.
6. Reasons are required for open, adjust and status change; missing, unknown and inactive supplied reasons refuse. Optional reasons on other commands work.
7. Current quantities reconcile with the sum of recorded signed deltas per identity. Each change records its actual before/after quantity, status and location and updates the current row and its revision atomically. Do not assert that the application login lacks update/delete grants.
8. The four authored reads resolve labels and IDs, filter and page stably, and authorize callers independently. Generated text-ID get and query work. Direct denied write calls make no changes.
9. Trace includes every posting type, supports forward/backward/between paths, never links unrelated multiline effects, and handles repeated split/merge cycles and closed identities. An incomplete search sets `truncated = true`; a complete disconnected between-query returns an empty result with `truncated = false`.
10. A backdated effect posted after a later business-time posting displays by `occurred_at` with deterministic ties, keeps `created_at`, and applies to the actual current state. Missing `occurred_at` refuses; a future-dated posting changes current stock immediately.
11. Both sequences render from their current patterns and produce unique identifiers; a collision or invalid inventory number refuses the posting.
12. Inactive master-data rows prove the open and destination-move eligibility rules; adjust, status change, split and merge are not refused solely because reference data is inactive.
13. Master-data create and update work through their routes; update refuses a stale `row_version` and a non-writable field.
14. A command refuses stock whose current status lacks that command's attribute. `inventory.open` and `inventory.status_change` refuse a status that is not `usable`.

### Acceptance map

| Item | Clause | Test | Level |
|---|---|---|---|
| 1 | Multiline open for inventory and assembly items, with distinct generated IDs, revision 1, one header and all effects | `tests/journey-tests/tests/inventory.rs::inventory_open_posts_atomically_and_reads_text_ids` → `create_stock_inputs`, `assert_opened`, `assert_ledger`, `assert_headers` | journey |
| 1 | Invalid line rolls back the whole open | `tests/journey-tests/tests/inventory.rs::inventory_open_posts_atomically_and_reads_text_ids` → `exercise_inventory`, `assert_ledger`, `assert_headers` | journey |
| 2 | Multiline adjust, move and status change each record one header and the expected effects and return only changed identities | `tests/journey-tests/tests/inventory.rs::inventory_open_posts_atomically_and_reads_text_ids` → `exercise_postings`, `assert_posting`, `assert_headers` | journey |
| 2 | Invalid lines, ineligible or stale no-op lines, and one- or two-line all-no-op requests leave no changes or header | `tests/journey-tests/tests/inventory.rs::inventory_open_posts_atomically_and_reads_text_ids` → `exercise_postings`, `assert_headers`, `assert_reconciled` | journey |
| 2 | Adjust, move and status change refuse multiple outer items | `tests/journey-tests/tests/inventory.rs::inventory_open_posts_atomically_and_reads_text_ids` → `exercise_postings` | journey |
| 3 | Adjustment to zero and merge depletion close stock in the depletion effect. Positive defective stock stays open. Closed stock stays queryable. | `tests/journey-tests/tests/inventory.rs::inventory_open_posts_atomically_and_reads_text_ids` → `exercise_postings`, `exercise_split_merge`, `assert_posting` | journey |
| 3 | All five commands that target existing stock refuse closed stock | `tests/journey-tests/tests/inventory.rs::inventory_open_posts_atomically_and_reads_text_ids` → `exercise_postings`, `exercise_split_merge` | journey |
| 4 | Split and merge conserve exact fractional balances and record grouping, direction and `ref`. Other effects have a NULL `ref`. | `tests/journey-tests/tests/inventory.rs::inventory_open_posts_atomically_and_reads_text_ids` → `assert_ledger`, `assert_split`, `assert_effects` | journey |
| 4 | Split refuses invalid, negative, `NaN` and `Infinity` quantities. Merge refuses incompatible location and status. | `tests/journey-tests/tests/inventory.rs::inventory_open_posts_atomically_and_reads_text_ids` → `exercise_split_merge`, `exercise_merge_mismatches` | journey |
| 4 | Merge refuses a different item, revision, unit, or inventory type. It also refuses when only one participant has a revision. | `crates/codegen/tests/internal/inventory_live.rs::inventory_merge_refuses_different_item_revision_unit_or_type` | service |
| 4 | Merge requires its destination once in the participant list | `apps/wamn_inventory/component/src/posting.rs::posting::tests::merge_destination_must_be_a_participant`, `apps/wamn_inventory/component/src/posting.rs::posting::tests::merge_participants_must_be_distinct` | unit |
| 4 | Merge preserves the destination as open and closes every source | `tests/journey-tests/tests/inventory.rs::inventory_open_posts_atomically_and_reads_text_ids` → `exercise_split_merge`, `assert_posting` | journey |
| 5 | Overlapping writes retain only the winning changes. A stale line refuses the posting and identifies the stale stock. | `tests/journey-tests/tests/inventory.rs::inventory_open_posts_atomically_and_reads_text_ids` → `exercise_postings`, `exercise_split_merge`, `assert_stale`, `assert_headers`, `assert_reconciled` | journey |
| 5 | Concurrent split and merge plans re-read revisions after the stock lock | `crates/codegen/tests/internal/inventory_live.rs::inventory_split_reads_source_revision_after_waiting_for_update`, `crates/codegen/tests/internal/inventory_live.rs::inventory_merge_reads_participant_revision_after_waiting_for_update` | service |
| 5 | Replay with a retained result returns the original posting without adding a header or identity. Open replays with a fresh request ID. Changed intent under the same key refuses. | `tests/journey-tests/tests/inventory.rs::inventory_open_posts_atomically_and_reads_text_ids` → `exercise_inventory`, `exercise_postings`, `exercise_split_merge`, `assert_ledger`, `assert_headers`, `assert_posting_replay` | journey |
| 6 | Open, adjust and status change refuse a missing reason. All six commands refuse an unknown reason. | `tests/journey-tests/tests/inventory.rs::inventory_open_posts_atomically_and_reads_text_ids` → `exercise_inventory`, `exercise_postings`, `exercise_split_merge` | journey |
| 6 | Every posting command declared by the package refuses an inactive supplied reason | `crates/codegen/tests/internal/inventory_live.rs::inventory_postings_refuse_inactive_reasons` | service |
| 6 | Move, split and merge write an optional reason when supplied and accept a request without one | `tests/journey-tests/tests/inventory.rs::inventory_open_posts_atomically_and_reads_text_ids` → `exercise_postings`, `exercise_split_merge`, `assert_headers`, `assert_move_with_reason` | journey |
| 7 | Current balances reconcile to signed deltas. Effects and current rows retain the expected quantity, status, location and revision. | `tests/journey-tests/tests/inventory.rs::inventory_open_posts_atomically_and_reads_text_ids` → `assert_ledger`, `assert_effects`, `assert_reconciled`, `assert_stored_inventory` | journey |
| 8 | Current returns fixture IDs and labels for item, revision, facility, location, unit, type, and status. It excludes rows that match only some filters and pages in stable order. | `crates/codegen/tests/internal/inventory_live.rs::inventory_package_builds_and_reads_current_stock` | service |
| 8 | History filters by ID and pages in order. Transaction filters by header ID and returns all its effects in line order. Both return the reason and action IDs, codes, and names. | `tests/journey-tests/tests/inventory.rs::inventory_open_posts_atomically_and_reads_text_ids` → `exercise_history`, `exercise_postings`, `assert_transaction_posting`, `assert_ledger_fields` | journey |
| 8 | Trace returns linked identities and resolves their labels and IDs. Effects include the reason and action IDs, codes, and names. Effects and edges stay in stable order. | `tests/journey-tests/tests/inventory.rs::inventory_open_posts_atomically_and_reads_text_ids` → `exercise_trace`, `assert_trace_rows`, `assert_ledger_fields` | journey |
| 8 | Each authored read has independent permission | `tests/journey-tests/tests/inventory.rs::inventory_open_posts_atomically_and_reads_text_ids` → `exercise_read_permissions` | journey |
| 8 | Generated get returns the same text ID at revision 1 and after a posting advances it. Generated query pages text IDs in both directions. | `tests/journey-tests/tests/inventory.rs::inventory_open_posts_atomically_and_reads_text_ids` → `exercise_inventory`, `assert_move_with_reason`, `walk_inventory` | journey |
| 8 | Each posting command refuses a caller who lacks only that command's permission. Inventory, headers, and effects stay unchanged. | `tests/journey-tests/tests/inventory.rs::inventory_open_posts_atomically_and_reads_text_ids` → `exercise_postings`, `assert_denied_writes` | journey |
| 8 | Each generated master create and update refuses a caller who lacks only that operation's permission. Master rows stay unchanged. | `tests/journey-tests/tests/inventory.rs::inventory_open_posts_atomically_and_reads_text_ids` → `exercise_postings`, `assert_denied_writes` | journey |
| 8 | Denied posting and master writes leave their write log keys unused and preserve the number counters | `tests/journey-tests/tests/inventory.rs::inventory_open_posts_atomically_and_reads_text_ids` → `exercise_postings`, `assert_denied_writes` | journey |
| 9 | Trace includes all posting types, follows forward, backward and between paths, keeps closed identities through repeated split and merge cycles, and omits unrelated multiline effects | `tests/journey-tests/tests/inventory.rs::inventory_open_posts_atomically_and_reads_text_ids` → `exercise_trace`, `assert_trace_rows` | journey |
| 9 | Trace keeps separate split groups within a transaction | `crates/codegen/tests/internal/inventory_live.rs::inventory_between_step_reads_all_split_and_merge_edges_across_pages` | service |
| 9 | Incomplete trace sets `truncated = true`. A complete disconnected between query returns empty lists and `truncated = false`. | `tests/journey-tests/tests/inventory.rs::inventory_open_posts_atomically_and_reads_text_ids` → `exercise_trace`, `exercise_merge_trace_limits`, `assert_backward_merge_trace` | journey |
| 10 | Backdated effects sort by `occurred_at` with deterministic ties, keep their recording time and apply to the actual current state | `tests/journey-tests/tests/inventory.rs::inventory_open_posts_atomically_and_reads_text_ids` → `exercise_history`, `assert_business_order` | journey |
| 10 | History pages deterministically across equal business and recording timestamps | `crates/codegen/tests/internal/inventory_live.rs::inventory_history_pages_across_transactions_with_equal_timestamps` | service |
| 10 | The compiled input contract for each posting command requires `occurred_at` | `crates/codegen/tests/internal/inventory_live.rs::inventory_posting_contracts_require_occurred_at` | unit |
| 10 | A future-dated open updates current stock immediately | `tests/journey-tests/tests/inventory.rs::inventory_open_posts_atomically_and_reads_text_ids` → `exercise_inventory` | journey |
| 11 | Both sequences match their installed patterns and issue unique numbers | `tests/journey-tests/tests/inventory.rs::inventory_open_posts_atomically_and_reads_text_ids` → `assert_sequence_numbers`, `assert_split` | journey |
| 11 | A reused inventory counter value refuses open and split without adding a posting | `tests/journey-tests/tests/inventory.rs::inventory_open_posts_atomically_and_reads_text_ids` → `exercise_inventory`, `assert_ledger`, `assert_headers`, `assert_split_collision` | journey |
| 11 | Open and adjust return `unique_violation` for a reused transaction number. Both preserve stock, headers, and effects. | `tests/journey-tests/tests/inventory.rs::inventory_open_posts_atomically_and_reads_text_ids` → `assert_transaction_number_collision` | journey |
| 11 | A pattern change produces IDs with punctuation and digits. A pattern that repeats an ID refuses open and split. A blank inventory ID refuses open and split. A blank transaction number refuses adjust. These refusals preserve postings. Generated query pages through every ID in both directions. Generated get returns `not_found` with the missing ID. | `tests/journey-tests/tests/inventory.rs::inventory_open_posts_atomically_and_reads_text_ids` → `exercise_pattern_changes`, `walk_inventory` | journey |
| 12 | Open refuses an inactive item, revision, location, facility, or stock unit. Adjust, status change, split, and merge still post the expected stock changes and effects when those references are inactive. | `crates/codegen/tests/internal/inventory_live.rs::inventory_inactive_references_block_open_but_allow_existing_stock_changes` | service |
| 12 | Open refuses an active item of an untracked type | `crates/codegen/tests/internal/inventory_live.rs::inventory_open_refuses_an_active_item_of_an_untracked_type` | service |
| 12 | Move refuses an inactive destination and accepts an active destination when the source location is inactive | `tests/journey-tests/tests/inventory.rs::inventory_open_posts_atomically_and_reads_text_ids` → `exercise_postings`, `assert_move_with_reason` | journey |
| 12 | The move plan reports the destination field for an active location in a different facility | `crates/codegen/tests/internal/inventory_live.rs::inventory_move_refuses_an_active_destination_in_another_facility` | service |
| 13 | Facility, location, item and item revision create and update work through their routes | `tests/journey-tests/tests/inventory.rs::inventory_open_posts_atomically_and_reads_text_ids` → `create_stock_inputs`, `create`, `exercise_location_update`, `exercise_other_master_updates` | journey |
| 13 | Each master model with a create route has an update route. Update refuses a stale revision and a non-writable field without changing the row. | `tests/journey-tests/tests/inventory.rs::inventory_open_posts_atomically_and_reads_text_ids` → `exercise_location_update`, `exercise_other_master_updates` | journey |
| 14 | Adjust, move, status change, split and merge each require their own current-status attribute | `crates/codegen/tests/internal/inventory_live.rs::inventory_posting_requires_its_own_status_attribute` | service |
| 14 | Open and status change refuse the closed status as a destination | `tests/journey-tests/tests/inventory.rs::inventory_open_posts_atomically_and_reads_text_ids` → `exercise_inventory`, `exercise_postings` | journey |
| 14 | Open and status change report the destination field when a non-closed status lacks `usable` | `crates/codegen/tests/internal/inventory_live.rs::inventory_open_and_status_change_refuse_an_unusable_nonclosed_status` | service |

## 8. Deliberately deferred

- Containment, container numbering, business document/execution attribution and other excluded domains.
- Final inventory storage UOM choice, conversion workflows, optional indexing beyond named access paths, bulk imports and master-data administration UI.
- Strong database immutability, reopening closed inventory, generalized correction, status-transition and reason-to-operation policies, revision effective-date enforcement and deactivation cascades.
- Exact mutation/commit ordering, historical state reconstruction and allocation of individual units across mixed ancestry.
- UI and the interactive trace graph.

## 9. Implementation plan

### 9.1 Platform prerequisite: text primary keys

Do P0 first. P1 through P5 and A1 through A7 depend on P0. The same agent finishes the text key work before building the application.

`crates/codegen/src/key.rs::key_type` admits UUID, `int4` and `int8` keys only. Generated `inventory.get` and `inventory.query` need text key support. The guest cursor and changes code use the `Id` trait (`apps/crates/guest/src/data_access/cursor/id.rs` and `apps/crates/guest/src/data_access/changes.rs`). The trait has no `String` implementation today.

| Work | Requirement |
|---|---|
| P0. Changes rename and default | Use `changes` on query requests. Enable changes by default only for models with history. |
| P1. Key mapping | Admit a `text` or `varchar` single-column `id` as a text key. Refuse generated create on a text-key model. Require `min_lengths.id` of at least 1 in `wamn.k` for a text-key model. Keep the numbered-key refusal. |
| P2. Generated data access and contracts | Carry text keys through get, query, update, delete, SQL parameter binding and not-found paths. Preserve the key as text throughout. Use the column's collation for keyset comparison in PostgreSQL. Test string types in WIT, Rust and the API schema. The TypeScript type follows from the OpenAPI schema, which @hey-api/openapi-ts reads. Test references, selectors and revision guards with text keys. |
| P4. Cursor and changes | Add `impl Id for String` for both the cursor and changes. Encode and decode text keys without loss. Regular query pages return every row once in either direction, including text keys with punctuation and digits and rows with tied sort values. Changes pages move forward in transaction ID order, with row ID as the tie breaker. |
| P5. Tests and docs | Test text-key get, query, update, delete and the create refusal in the generator. Test the cursor round trip and changes on a text-key model. This package exercises generated get and query in the journey. Document text key support. State that commands create the rows of a text-key model and clients never generate their IDs. |

P0 changes the request codec in `wamn-engine`, which the host uses (`crates/engine/src/operation/json.rs`). The text key work changes the generator and guest crate. Changes to `wamn-codegen` rebuild the `wamn` CLI. Changes to the guest crate rebuild every application component.

### 9.1a Stamp keys (Done on main)

The catalog requires `created_by` and `updated_by` to reference `platform."user" (id)`. `crates/codegen/src/catalog.rs::PLATFORM_REFERENCE_TABLES` admits application keys to `platform."user"`, and `crates/codegen/src/generate/validation.rs::validate_audit_log_columns` enforces the stamp references. The owner ruled on 2026-11-27 that the keys are added (project database to `platform."user"`, system database to `identity.principal`, `deleted_by` included, audit tables excluded).

### 9.1b `uuidv7()` defaults (Done on main)

The build stores default expressions as text from `pg_get_expr`. The owner ruled on 2026-11-27 that `uuidv7()` is admitted and that the platform's own tables and the existing applications switch from `gen_random_uuid()` to `uuidv7()`. See the defaults in `deploy/sql/project/0001_initial.sql`, `deploy/sql/system/0001_initial.sql`, `apps/platform_fixture/migrations/0001_initial.sql` and `apps/rest_consumer_fixture/migrations/0001_initial.sql`. The `wamn` CLI binary rebuilds because it links `wamn-schema` through `wamn-codegen`.

### 9.2 Catalog amendments and subset

- Apply the 19-table subset and omission list in §2.1.
- All integer type/status lookup PK columns become `id` (referencing FK field names unchanged). Preserve `UQ (id, composite)` and the matching composite FK on inventory.
- Add `inventory.row_version int4 NOT NULL DEFAULT 1`. Add `row_version int4 NOT NULL DEFAULT 1` to `facility`, `location`, `item` and `item_revision` for their generated update. Keep `UQ (inv_trx_id, line_number)` and the access path `inv_trx_line(inventory_id)`.
- Keep `inventory.id varchar(64) COLLATE "C"` and all corresponding FKs as `varchar(64)`. Quantities are `numeric NOT NULL` with the check in §2.4.
- Add `inv_trx_reason` and replace `inv_trx.reason_code` with `reason_id`. Add terminal `closed` status and the depletion behavior. Use the two item types (`inventory`, `assembly`). `inventory_status.active` means financial stock membership.
- Add `usable`, `move`, `adjust`, `status_change`, `split` and `merge` to `inventory_status`, each `boolean NOT NULL DEFAULT false` (§2.2).

### 9.3 Application package and sequence of work

Finish the prerequisites in §9.1 before A1.

| Slice | Deliverable |
|---|---|
| A1. Schema and build | Use `apps/wamn_inventory`, package `wamn_inventory` and schema `inv`. The fixture uses schema `inventory`. Add `wamn.k`, the migration, authored WIT, operation code and SQL. Use [the database setup for `wamn build`](../operations/building.md#wamn-build). Run `wamn build --refresh-describe apps/wamn_inventory` against fresh PostgreSQL to apply the migration, read the catalog and generate the package. Add the service test in §7. |
| A2 — Seed and reads | Migration seed rows, two sequence declarations, lookup and unit reads, master-data get/query/create/update, generated inventory get/query and `inventory.current`. |
| A3. Open | Run the first end-to-end posting through the §7 journey. Cover numbered text inventory keys, an explicit transaction, reasons, stamps and claim replay. Reconcile balances against the recorded effects. |
| A4 — Adjust, move, status change | Revision guards on multiline inputs, atomic refusal, permanent closed status, eligibility-before-no-op, changed-only results and overlapping writes. |
| A5 — Split and merge | Exact decimal balances, identity and history preserved, depleted sources closed; destination selection, grouping and fractional quantities. |
| A6 — History, transaction, trace | Shared ledger view, separately permissioned reads, split/merge lineage, backdated display and bounded traversal with the truncation contract. |
| A7. Acceptance | See §7. |

Keep each slice working end to end before the next. Do not add infrastructure for later features.

### 9.4 Facts on main that this spec relies on

| Concern | Fact |
|---|---|
| Authoring | Custom input, result and errors are written in WIT; `wamn.k` holds metadata (`crates/codegen/kcl/manifest/manifest.k`, `apps/platform_fixture/wamn.k`). |
| Operation names | A generated operation is `<model>.<action>` for `get`, `query`, `create`, `update`, `delete`. A custom operation may share a model's namespace (`widget.archive` in `apps/platform_fixture`). A repeated name refuses (`crates/package/src/manifest.rs::validate_operation_vocabulary`). |
| Numbering | A numbered field is filled only by a generated insert; a command calls the sequence itself (`crates/codegen/src/generate/numbering.rs`). |
| Record history | The application declares the stamp columns; the platform generates the stamp and log triggers into `apps/<app>/history/`, numbered after the application's migrations (`crates/codegen/src/history.rs::migrations`). |
| Grants | Omitting an operation leaves the database grants in place. See §2.4 for the application and history table grants. |
| Column defaults | The catalog stores the default expression text that PostgreSQL returns from `pg_get_expr`. `uuidv7()` is admitted. |
| Seed | No package seed mechanism. Migrations are plain SQL with no statement policy. |
| Tests | `crates/codegen/tests/statement_admission_live.rs` runs the fixture's generated get, update and delete SQL against PostgreSQL. Journeys on kind exercise deployed routes, claims and permissions (`tests/journey-tests`). |
| Deployment | `wamn deploy --app` selects the application (`services/cli/src/app_verbs.rs::DeployArgs`). It takes a source package or `--release`. `wamn dev` takes the source package (`services/cli/src/dev/command.rs`). |
| Build cost | The Dockerfile copies `apps/` into the native build stage, so any change under `apps/` re-runs that stage. |

## 10. Follow-ups after Cut 1

| Follow-up | Content |
|---|---|
| Overlay | The containment overlay. It is a separate application with its own spec: [inv-app-containment](inv-app-containment.md). |
| Connection | Declare one typed connection requirement and bind it in the environment, e.g. a label print after a successful posting or a scale read before posting. No network call inside the database transaction. |
| UI | Independently built application UI consuming generated contracts; graph visualization only when suitable components exist. |
| Deployment | Install this application through the current deployment commands. |
| Additional domains | Add the omitted catalog models and columns only as an actual application needs them. |

**Review notes:** v0.10 applies the owner rulings of 2026-11-27 and corrects v0.8 against main `03996f014`. Rulings: no schema cuts; uuid keys default to `uuidv7()`, on the platform's tables and existing applications as well; `row_version` on the four master models; one operation namespace with `inventory.open` and `inventory.status_change`; stamp columns keyed to `platform."user"`, audit tables not keyed; lookups and units seeded by the migration, facility, location, item and item revision created by tests or a post-install script; generated create and update on those four models; the `inventory_status.active` column keeps its name; the application starts after Epic 6; the test level is deferred. Corrections: no package seed mechanism exists; no manifest declaration of platform relations exists; `uuidv7()` is not an admitted column default on main; a generated update needs a revision field; `numeric` admits `NaN` and `Infinity`; list reads page by a cursor on each row; the former `tests/receiving-tests` did not run the component. Seed changes suggested elsewhere and not adopted (revision lifecycle vocabulary, additional location types, `on_hold`, effect-code renaming, KG) remain pending review. v0.11 adds the owner rulings of 2026-11-27 on the inventory status attributes (§2.2, §3, §7, §9.2) and names the containment overlay spec (§10).

v0.12 re-reads main `47c4d5bf6` after the audit: stamp keys and `uuidv7()` are done, default sort per model added, `inv_trx` has `occurred_at` only, paging wording, stale paths.

v0.13 sets history retention and changes by model. It corrects audit table keys and grants and records the constraint naming convention. It records `wamn deploy --app`, the fixture's generated SQL test and the existing `wamn:apply-package` seed. It sets the journey order through A7 and moves P3 contract tests into P2. P4 adds text IDs to cursors and changes, and P5 tests changes on a text-key model. Epic 8 records transaction log sync for insert-only models.

Review of v0.13 puts P0 first and assigns schema assertions to an A1 service test. It records separate ordering for query pages and changes pages and clarifies the naming exceptions.
