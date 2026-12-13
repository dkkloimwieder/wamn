# Inventory plan check on GKE: planning of current.sql

Date: 2026-12-09 (UTC). Cluster `wamn` in project `wamn-dev`, org `dkk`, environment `prod`, app `inventory`.
This check follows [the run 4 report](inventory-bench-report-2026-12-09-run4.md), which found that `current.sql` plans on every call.

Marks: F is a fact from the cited file or output. I is an inference from facts. NV is not verified.
Evidence paths are on the agent machine under `/var/tmp/wamn-rt/plan-check/`. They are not committed.

## Result in brief

- With the default plan cache mode, PostgreSQL plans `current.sql` on every call (F). The reason is that its generic plan reads all of `inventory` (I).
- The generic plan of `current.sql` reads 6154 buffers and takes 7.6 ms for the first page. The custom plan reads 488 buffers and takes 1.2 ms (F).
- A by-id statement with one filter switches to a generic plan at the sixth run. That plan has the same shape as the custom plan, and planning falls from 6.3 to 9.7 ms to under 0.1 ms (F).
- A first-page statement with no parameter uses a generic plan from the first run. The plan is the same as the custom plan, and planning falls from 33 ms on the first run to under 0.01 ms (F).
- With `join_collapse_limit` and `from_collapse_limit` at 1, PostgreSQL makes the same plans (F). Planning falls from 7.2 to 2.0 ms by id and from 24.9 to 2.4 ms for the first page (F).
- The app login with the caller bound and the owner of the tables plan in the same time with the same plans (F). The eight tables have no row level security and no policies, so row policies add nothing (F).

## Steps

| Step | Time (UTC) | Result |
|---|---|---|
| `gcloud auth list` | 12:17Z | Only `wamn-agent@wamn-dev.iam.gserviceaccount.com` (F, `wake.txt`) |
| Resize `default-pool` to 3 nodes | 12:17:10Z to 12:18:29Z | Exit 0, first try (F, `wake.txt`) |
| Three nodes Ready | 12:18:30Z | F, `wake.txt` |
| Database pod of `dkk/prod` Ready | 12:19:51Z | F, `wake.txt` |
| Measurement, all cases | 12:22:32Z to 12:22:39Z | Every session exit 0 (F). Decision 5 |

The NATS member `platform/wamn-nats-2` stayed Pending (0/2) after the resize (F, `wake.txt`). The note is on bead `wamn-jmxbl`.
The node pool stays at 3 nodes. The nightly guard scales it down.

## Method

- Each case is one `psql` session in the `postgres` container of the database primary. Each session runs in one transaction that ends with `ROLLBACK` (F).
- Each session prepares the statement and runs `EXPLAIN (ANALYZE, BUFFERS, SETTINGS, FORMAT JSON) EXECUTE` ten times (F).
- Settings change only through `SET LOCAL` inside the transaction (F).
- Inputs are those of section 2 of the run 3 report. By id is `$1` set to the first inventory id, with `$2` to `$6` NULL. First page is all six parameters NULL (F).
- The plan type comes from `pg_prepared_statements.generic_plans` and `custom_plans` after the ten runs (F). For a single run, a planning time under 0.1 ms marks a reused generic plan (I).
- The app login is `wamn_app`. The session runs `SET LOCAL ROLE wamn_app` and inserts the caller into `platform.tx_identity`, as `crates/postgres/src/transaction_identity.rs` does (F). Decisions 1 to 3.
- The owner is `wamn_migration`, the owner of schema `inv`, the eight tables and the view (F). Decision 4.

## Results

Times are in milliseconds over ten runs. Buffer hits are the shared hits of the plan in runs 2 to 10. The first run of each session read 3 to 6 more buffers, and its planning read 795 to 812 catalog buffers (F).

| Case | Input | Plan type | Planning mean (range) | Execution mean (range) | Buffer hits |
|---|---|---|---|---|---|
| a, `force_custom_plan` | by id | custom 10 | 7.2 (6.3 to 9.3) | 0.25 (0.18 to 0.44) | 17 |
| a, `force_custom_plan` | first page | custom 10 | 24.9 (22.0 to 34.3) | 1.23 (0.91 to 2.69) | 488 |
| b, `force_generic_plan` | by id | generic 10 | 1.5 (0.02 to 15.0) | 0.56 (0.42 to 0.97) | 54 |
| b, `force_generic_plan` | first page | generic 10 | 0.9 (0.03 to 8.9) | 7.60 (6.33 to 9.22) | 6154 |
| c, custom, collapse limits 1 | by id | custom 10 | 2.0 (1.3 to 3.6) | 0.27 (0.17 to 0.45) | 17 |
| c, custom, collapse limits 1 | first page | custom 10 | 2.4 (1.3 to 5.5) | 1.16 (0.98 to 1.40) | 488 |
| d, by-id statement, `auto` | by id | custom 5, then generic 5 | 4.4 (0.01 to 9.7) | 0.25 (0.16 to 0.41) | 17 |
| e, first-page statement, `auto` | first page | generic 10 | 3.3 (0.007 to 33.2) | 1.76 (1.04 to 2.44) | 488 |
| f, app login, caller bound | by id | custom 10 | 6.8 (6.3 to 9.0) | 0.24 (0.17 to 0.44) | 17 |
| f, app login, caller bound | first page | custom 10 | 25.5 (21.7 to 34.2) | 1.25 (0.93 to 1.72) | 488 |
| f, table owner | by id | custom 10 | 7.9 (6.4 to 15.4) | 0.27 (0.17 to 0.81) | 17 |
| f, table owner | first page | custom 10 | 25.3 (21.7 to 40.3) | 1.22 (0.93 to 1.71) | 488 |

Cases a to e ran as the app login with the caller bound (F).
In case b, the first run planned for 15.0 ms by id and 8.9 ms for the first page. Runs 2 to 10 planned for 0.02 to 0.11 ms (F).
In case d, runs 1 to 5 planned for 6.3 to 9.7 ms. Runs 6 to 10 planned for 0.014 to 0.064 ms (F). So PostgreSQL chooses the generic plan from the sixth run (F).
In case e, run 1 planned for 33.2 ms. Runs 2 to 10 planned for 0.007 to 0.010 ms (F). A statement with no parameter gets the generic plan from the first run (F, counters). So the sixth-run rule does not apply to it (I).

The plans of cases a, c and f have the same shape for each input (F, plan trees compared).
The plan of case d at run 1 differs from its plan at run 6 only in the literal id against `$1` (F).
The plan of case e is the same as the custom plan of case a for the first page (F).

## Reading the plans

The generic plan of `current.sql` filters `inventory` with `($n IS NULL) OR (column = $n)` for each parameter (F, appendix). No index serves that filter, so the plan reads the table in full and joins every row before the sort and the limit (F). PostgreSQL compares the generic cost with the custom cost after five runs and keeps the custom plan (I). That matches the run 4 result that plans equal calls (I).

A statement written for one input has a generic plan that uses the index of that input (F, cases d and e). Then the host plans each such statement once per connection (I).

The collapse limits keep the join order of the view text. For this view that order is the order PostgreSQL chose anyway, so the plans are equal and the planner skips the join search (I).

## Context

| Table | Rows |
|---|---|
| `inv.inventory` | 501 |
| `inv.item` | 50 |
| `inv.item_revision` | 5 |
| `inv.location` | 40 |
| `inv.facility` | 2 |
| `inv.unit_of_measure` | 1 |
| `inv.inventory_type` | 1 |
| `inv.inventory_status` | 3 |

All counts are F, `context.json`.

The indexes on `inv.inventory` (F, `context.json`):

- `inventory_id_pkey`: `CREATE UNIQUE INDEX inventory_id_pkey ON inv.inventory USING btree (id)`
- `inventory_id_created_at_idx`: `CREATE INDEX inventory_id_created_at_idx ON inv.inventory USING btree (created_at, id)`

The server is PostgreSQL 18.7 with `shared_buffers` 128MB, `work_mem` 4MB and `jit` on (F, `context.json`). `plan_cache_mode` is `auto`, both collapse limits are 8, `random_page_cost` is 4, and `geqo_threshold` is 12 (F).
The view `inv.inventory_current` belongs to `wamn_migration` and has no options (F).
None of the eight tables has row level security enabled or forced, and the schema has no policies on them (F, `context.json`).

Section 2 of run 3 ran `psql` through `kubectl exec` with no user, so it ran as `postgres` (I). The same command in this check reports `current_user` `postgres`, a superuser (F, `context.json`). A superuser skips row level security, but these tables have none, so the role does not change the plans (I).

## Decisions

1. The caller principal is the principal that wrote most rows of `inv.inventory`. The table has two writers (F). The value is not in this report.
2. The caller role is `admin`, because `admin` holds every operation that the release serves (F, `crates/app/src/ingress.rs`).
3. The caller row goes into `platform.tx_identity` inside the transaction of the session, which is rolled back (F).
4. Case f first ran as the database owner from the CNPG cluster, `wamn-db-dkk--prod--inventory--jeh5byeb`. That role has no `USAGE` on schema `inv`, so the statement failed with `relation "inventory_current" does not exist` (F). The case ran again as `wamn_migration`, the owner of the schema, the tables and the view. It is neither a superuser nor `BYPASSRLS` (F).
5. The first measurement had no plan cache counters. I ran all cases again with the counters, and this report uses only the second measurement (F).
6. The test statements of cases d and e use the select list of `current.sql` and the view `inventory_current AS stock`. Both end with `ORDER BY stock.created_at, stock.id LIMIT 100`. Case d adds `WHERE stock.id = $1::text`. They exist only in the agent script and are not in the app (F).

## Stops and retries

- The first resize of `default-pool`, at about 10:19Z, was refused by the agent permission check. The owner then authorized the resize for this run, and it passed on the first try (F).
- Case f as the database owner failed once, as decision 4 says (F).
- One clean-up step failed on `psql` command tags in the output. I removed the tags and ran the step again (F).

## Appendix: plans

Values are replaced by `<value>`. Each line shows the node, its rows, its loops and its shared buffer hits.

### Case b, by id, run 10 (generic)

```
-> Limit  (rows=1.00 loops=1 hit=54)
  -> Index Scan using inventory_id_pkey on inventory previous  (rows=0 loops=0 hit=0)
       Index Cond: ((id)::text = $6)
  -> Sort  (rows=1.00 loops=1 hit=54)
       Sort Key: stock.created_at, stock.id COLLATE "C"
    -> Nested Loop Inner  (rows=1.00 loops=1 hit=54)
      -> Nested Loop Inner  (rows=1.00 loops=1 hit=52)
        -> Nested Loop Inner  (rows=1.00 loops=1 hit=50)
          -> Nested Loop Inner  (rows=1.00 loops=1 hit=48)
            -> Nested Loop Inner  (rows=1.00 loops=1 hit=46)
              -> Nested Loop Left  (rows=1.00 loops=1 hit=44)
                -> Nested Loop Inner  (rows=1.00 loops=1 hit=42)
                  -> Seq Scan on inventory stock  (rows=1.00 loops=1 hit=40)
                       Filter: ((($1 IS NULL) OR ((id)::text = $1)) AND (($2 IS NULL) OR (item_id = $2)) AND (($4 IS NULL) OR (location_id = $4)) AND (($5 IS NULL) OR (status_id = $5)) AND (($6 IS NULL) OR (ROW(created_at, (id)::text) > ROW((InitPlan 1).col1, ((InitPlan 1).col2)::text))))
                  -> Index Scan using item_id_pkey on item item  (rows=1.00 loops=1 hit=2)
                       Index Cond: (id = stock.item_id)
                -> Index Scan using item_revision_id_pkey on item_revision revision  (rows=1.00 loops=1 hit=2)
                     Index Cond: (id = stock.item_revision_id)
              -> Index Scan using location_id_pkey on location location  (rows=1.00 loops=1 hit=2)
                   Index Cond: (id = stock.location_id)
            -> Index Scan using facility_id_pkey on facility facility  (rows=1.00 loops=1 hit=2)
                 Index Cond: (id = location.facility_id)
                 Filter: (($3 IS NULL) OR (id = $3))
          -> Index Scan using unit_of_measure_id_uom_type_id_key on unit_of_measure unit  (rows=1.00 loops=1 hit=2)
               Index Cond: (id = stock.uom_id)
        -> Index Scan using inventory_type_id_composite_key on inventory_type stock_type  (rows=1.00 loops=1 hit=2)
             Index Cond: (id = stock.type_id)
      -> Index Scan using inventory_status_id_pkey on inventory_status status  (rows=1.00 loops=1 hit=2)
           Index Cond: (id = stock.status_id)
```

### Case b, first page, run 10 (generic)

```
-> Limit  (rows=100.00 loops=1 hit=6154)
  -> Index Scan using inventory_id_pkey on inventory previous  (rows=0 loops=0 hit=0)
       Index Cond: ((id)::text = $6)
  -> Sort  (rows=100.00 loops=1 hit=6154)
       Sort Key: stock.created_at, stock.id COLLATE "C"
    -> Nested Loop Inner  (rows=501.00 loops=1 hit=6154)
      -> Nested Loop Inner  (rows=501.00 loops=1 hit=5152)
        -> Nested Loop Inner  (rows=501.00 loops=1 hit=4150)
          -> Nested Loop Inner  (rows=501.00 loops=1 hit=3148)
            -> Nested Loop Inner  (rows=501.00 loops=1 hit=2146)
              -> Nested Loop Left  (rows=501.00 loops=1 hit=1144)
                -> Nested Loop Inner  (rows=501.00 loops=1 hit=1042)
                  -> Seq Scan on inventory stock  (rows=501.00 loops=1 hit=40)
                       Filter: ((($1 IS NULL) OR ((id)::text = $1)) AND (($2 IS NULL) OR (item_id = $2)) AND (($4 IS NULL) OR (location_id = $4)) AND (($5 IS NULL) OR (status_id = $5)) AND (($6 IS NULL) OR (ROW(created_at, (id)::text) > ROW((InitPlan 1).col1, ((InitPlan 1).col2)::text))))
                  -> Index Scan using item_id_pkey on item item  (rows=1.00 loops=501 hit=1002)
                       Index Cond: (id = stock.item_id)
                -> Index Scan using item_revision_id_pkey on item_revision revision  (rows=0.10 loops=501 hit=102)
                     Index Cond: (id = stock.item_revision_id)
              -> Index Scan using location_id_pkey on location location  (rows=1.00 loops=501 hit=1002)
                   Index Cond: (id = stock.location_id)
            -> Index Scan using facility_id_pkey on facility facility  (rows=1.00 loops=501 hit=1002)
                 Index Cond: (id = location.facility_id)
                 Filter: (($3 IS NULL) OR (id = $3))
          -> Index Scan using unit_of_measure_id_uom_type_id_key on unit_of_measure unit  (rows=1.00 loops=501 hit=1002)
               Index Cond: (id = stock.uom_id)
        -> Index Scan using inventory_type_id_composite_key on inventory_type stock_type  (rows=1.00 loops=501 hit=1002)
             Index Cond: (id = stock.type_id)
      -> Index Scan using inventory_status_id_pkey on inventory_status status  (rows=1.00 loops=501 hit=1002)
           Index Cond: (id = stock.status_id)
```

### Case d, by id, run 1 (custom)

```
-> Limit  (rows=1.00 loops=1 hit=20)
  -> Sort  (rows=1.00 loops=1 hit=20)
       Sort Key: stock.created_at
    -> Nested Loop Inner  (rows=1.00 loops=1 hit=17)
      -> Nested Loop Inner  (rows=1.00 loops=1 hit=15)
        -> Nested Loop Inner  (rows=1.00 loops=1 hit=13)
          -> Nested Loop Inner  (rows=1.00 loops=1 hit=11)
            -> Nested Loop Inner  (rows=1.00 loops=1 hit=9)
              -> Nested Loop Left  (rows=1.00 loops=1 hit=7)
                -> Nested Loop Inner  (rows=1.00 loops=1 hit=5)
                  -> Index Scan using inventory_id_pkey on inventory stock  (rows=1.00 loops=1 hit=3)
                       Index Cond: ((id)::text = '<value>'::text)
                  -> Index Scan using item_id_pkey on item item  (rows=1.00 loops=1 hit=2)
                       Index Cond: (id = stock.item_id)
                -> Index Scan using item_revision_id_pkey on item_revision revision  (rows=1.00 loops=1 hit=2)
                     Index Cond: (id = stock.item_revision_id)
              -> Index Scan using location_id_pkey on location location  (rows=1.00 loops=1 hit=2)
                   Index Cond: (id = stock.location_id)
            -> Index Scan using facility_id_pkey on facility facility  (rows=1.00 loops=1 hit=2)
                 Index Cond: (id = location.facility_id)
          -> Index Scan using unit_of_measure_id_uom_type_id_key on unit_of_measure unit  (rows=1.00 loops=1 hit=2)
               Index Cond: (id = stock.uom_id)
        -> Index Scan using inventory_type_id_composite_key on inventory_type stock_type  (rows=1.00 loops=1 hit=2)
             Index Cond: (id = stock.type_id)
      -> Index Scan using inventory_status_id_pkey on inventory_status status  (rows=1.00 loops=1 hit=2)
           Index Cond: (id = stock.status_id)
```

### Case d, by id, run 6 (generic)

```
-> Limit  (rows=1.00 loops=1 hit=17)
  -> Sort  (rows=1.00 loops=1 hit=17)
       Sort Key: stock.created_at
    -> Nested Loop Inner  (rows=1.00 loops=1 hit=17)
      -> Nested Loop Inner  (rows=1.00 loops=1 hit=15)
        -> Nested Loop Inner  (rows=1.00 loops=1 hit=13)
          -> Nested Loop Inner  (rows=1.00 loops=1 hit=11)
            -> Nested Loop Inner  (rows=1.00 loops=1 hit=9)
              -> Nested Loop Left  (rows=1.00 loops=1 hit=7)
                -> Nested Loop Inner  (rows=1.00 loops=1 hit=5)
                  -> Index Scan using inventory_id_pkey on inventory stock  (rows=1.00 loops=1 hit=3)
                       Index Cond: ((id)::text = $1)
                  -> Index Scan using item_id_pkey on item item  (rows=1.00 loops=1 hit=2)
                       Index Cond: (id = stock.item_id)
                -> Index Scan using item_revision_id_pkey on item_revision revision  (rows=1.00 loops=1 hit=2)
                     Index Cond: (id = stock.item_revision_id)
              -> Index Scan using location_id_pkey on location location  (rows=1.00 loops=1 hit=2)
                   Index Cond: (id = stock.location_id)
            -> Index Scan using facility_id_pkey on facility facility  (rows=1.00 loops=1 hit=2)
                 Index Cond: (id = location.facility_id)
          -> Index Scan using unit_of_measure_id_uom_type_id_key on unit_of_measure unit  (rows=1.00 loops=1 hit=2)
               Index Cond: (id = stock.uom_id)
        -> Index Scan using inventory_type_id_composite_key on inventory_type stock_type  (rows=1.00 loops=1 hit=2)
             Index Cond: (id = stock.type_id)
      -> Index Scan using inventory_status_id_pkey on inventory_status status  (rows=1.00 loops=1 hit=2)
           Index Cond: (id = stock.status_id)
```

### Case e, first page, run 10 (generic)

```
-> Limit  (rows=100.00 loops=1 hit=488)
  -> Nested Loop Inner  (rows=100.00 loops=1 hit=488)
    -> Nested Loop Inner  (rows=100.00 loops=1 hit=484)
      -> Nested Loop Inner  (rows=100.00 loops=1 hit=482)
        -> Nested Loop Inner  (rows=100.00 loops=1 hit=480)
          -> Nested Loop Inner  (rows=100.00 loops=1 hit=280)
            -> Nested Loop Left  (rows=100.00 loops=1 hit=210)
              -> Nested Loop Inner  (rows=100.00 loops=1 hit=200)
                -> Index Scan using inventory_id_created_at_idx on inventory stock  (rows=100.00 loops=1 hit=100)
                -> Memoize  (rows=1.00 loops=100 hit=100)
                  -> Index Scan using item_id_pkey on item item  (rows=1.00 loops=50 hit=100)
                       Index Cond: (id = stock.item_id)
              -> Memoize  (rows=0.10 loops=100 hit=10)
                -> Index Scan using item_revision_id_pkey on item_revision revision  (rows=0.83 loops=6 hit=10)
                     Index Cond: (id = stock.item_revision_id)
            -> Memoize  (rows=1.00 loops=100 hit=70)
              -> Index Scan using location_id_pkey on location location  (rows=1.00 loops=35 hit=70)
                   Index Cond: (id = stock.location_id)
          -> Index Scan using facility_id_pkey on facility facility  (rows=1.00 loops=100 hit=200)
               Index Cond: (id = location.facility_id)
        -> Memoize  (rows=1.00 loops=100 hit=2)
          -> Index Scan using unit_of_measure_id_uom_type_id_key on unit_of_measure unit  (rows=1.00 loops=1 hit=2)
               Index Cond: (id = stock.uom_id)
      -> Memoize  (rows=1.00 loops=100 hit=2)
        -> Index Scan using inventory_type_id_composite_key on inventory_type stock_type  (rows=1.00 loops=1 hit=2)
             Index Cond: (id = stock.type_id)
    -> Memoize  (rows=1.00 loops=100 hit=4)
      -> Index Scan using inventory_status_id_pkey on inventory_status status  (rows=1.00 loops=2 hit=4)
           Index Cond: (id = stock.status_id)
```
