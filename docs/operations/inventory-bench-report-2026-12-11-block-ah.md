# Inventory bench, block AH change reader test (2026-12-11)

Result: pass. The change reader published for the whole 20-minute mixed run at 256 workers. The replication slot stayed active and reserved, the lag stayed flat, and nothing restarted during the run. The open issue was `wamn-el7mb` (P0). Parts 1 and 2 closed as `wamn-el7mb.1` and `wamn-el7mb.2`. This run is `wamn-el7mb.3`.

## What changed

Platform 0.1.159 came from main at `26ed2df95`. The change reader no longer stops reading the replication stream to wait for PostgreSQL to confirm two batches (`8049b09e3`). At restart, the reader compares the replay with the existing scan limits. If it cannot prove the order, it reports a capture gap. The fix adds no publish state field and no stored item. Readiness and liveness now fail after 90 s of WAL waiting with no confirmation that moves, and the standby status line is off INFO (`929d7f538`).

## Setup

Root deleted cluster `wamn` after run 14 and created it again from the saved settings, with system logging only. The node pools matched run 14: three `e2-standard-4` platform nodes, two `e2-standard-8` host nodes and one `e2-standard-16` database node. The default pool still had three nodes, so the first database pool create failed on the regional CPU quota of 48. The default pool then went to zero, and the second try succeeded.

The install was fresh: platform 0.1.159, org `dkk`, environment `dkk/prod` from the run 14 environment file, and the run 14 inventory release `sha256:39c809eb…`. The database had an 8 GiB request and limit, 100 GiB on `premium-rwo`, and four host pods. Root applied the owner-approved run 14 database parameters by hand. Root then read them back. That change restarted PostgreSQL in place at about 23:31Z, before the run. The database went away during that restart, and the reader exited once with an error at 23:31:15Z. That is the reader restart count of 1 in every sample. Root loaded 500 inventory rows with `inventory-example-data --rows 500`, the same data set as run 14.

The bench config is `packages/apps/wamn_inventory/bench/held-256.yaml`. It uses the `mixed.yaml` mix and break rules, with one 1,200 s burst, 30 s steps and 256 workers from the start. The guard polled every 60 s. A sampler read the slot, the stream and the restart counts every 30 s. (`/var/tmp/wamn-bench/run15/`)

## Results

| Measure | Value |
| --- | --- |
| Bench window | 23:31:56Z to 23:52:40Z, 40 steps of 30 s, 256 workers in every step |
| Writes per second, mean (min to max) | 1,601 (1,459 to 1,658) |
| Reads per second, mean | 1,601 |
| p95 latency, median step (highest step) | 113 ms (128 ms) |
| Transport errors, unknown results | 6, 0 |
| Changes per second, stream | 1,796 (sequence 3,987 at 23:32:12Z to 2,171,978 at 23:52:19Z) |
| Changes per completed write | 1.12 |
| Highest confirmed lag | 755,032 bytes |
| Highest restart lag | 324,070,656 bytes |
| Lowest safe WAL size | 760,464,672 bytes |
| Lag after the run | 0 bytes at 23:52:19Z |

Confirmed lag is the distance from the current WAL position to the confirmed position. Restart lag is the distance to the earliest position the slot can still need. Both moved up and down in every sample and showed no upward trend. The stream gained between 40,000 and 60,000 changes in every full 30 s sample. It kept 247,000 messages because the stream discards old messages at its 256 MiB limit. (`run15/lag.tsv` and `held-256/report.json`)

In the reader log from 23:31:50Z, all 43 lines were INFO slot health lines with status `reserved`. The log had no standby status line, no warning, no error, no NATS error `10158` and no capture gap. The reader readiness probe failed once at about 23:31Z, during the database restart before the run. No probe failed during the run. The guard did not stop the run. Database memory, anonymous plus shared, was 41% of the limit after the run. The volume was at 12% and each NATS store at 1%. (`run15/reader.log`, `held-256/guard.tsv` and `held-256.driver.txt`)

## Reader states and stored items, before and after the fix

| Item | Run 14, platform 0.1.158 | This run, platform 0.1.159 |
| --- | --- | --- |
| Publishing | Stopped at 19:34:40Z, after 39 min of mixed | Published in every sample for 20 min |
| Slot status | Active. Unreserved from 19:13:37Z | Active and reserved in every sample |
| Confirmed lag | 4.56 GB at the stall, 16.76 GB at 20:38Z | 755,032 bytes at most, 0 after the run |
| Slot positions | Stopped moving after the stall | Moved in every sample |
| Stream sequence | Stayed at 24,121,655 after the stall | Rose from 3,987 to 2,171,978 |
| Readiness | HTTP 200 while stalled | Follows progress. No failure during the run |
| Liveness probe | None | `/livez`. No failure during the run |
| Standby status line at INFO | About every 0.5 s | None |
| Reader restarts during the run | None | None |
| Capture gap reports | None, while capture was off | None |
| Publish state fields and stored items | Expected sequence and writer revision | The same. No new field or stored item |

The run 14 column comes from the [run 14 report](inventory-bench-report-2026-12-11-run14.md) and the [reader stall evidence](inventory-bench-run14-reader-stall/README.md).

## Limits

This run lasted 20 minutes. Run 14 stalled after 39 minutes, and its lag grew for about 30 minutes before the stall. The database started empty with 500 rows, while run 14 started with a 32 GB database. Cloud Monitoring was not used, so CPU and memory figures come from the samplers in `held-256/`. The six transport errors were not examined.
