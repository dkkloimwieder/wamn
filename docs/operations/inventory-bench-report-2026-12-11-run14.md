# Inventory bench on GKE, run 14

## The change reader stalled

The change reader stopped publishing during mixed at 19:34:40Z. It sends database changes to NATS. The last message arrived at 19:34:40.886Z, at stream sequence 24,121,655. The reader stayed Ready and issued no capture-gap report. Mixed ran without capture after the stall. The entire writes run had no capture. The owner ended run 14 at about 20:30Z and left the reader and its position in place for diagnosis. The reads run never started. (F, [root observations](/var/tmp/wamn-rt/brief-r14.md) and [reader stall evidence](inventory-bench-run14-reader-stall/README.md))

All five reader threads were asleep when root inspected them. The replication socket held 5,551,554 unread bytes, and PostgreSQL's WAL sender waited on `Client/ClientWrite`. The reader sent status updates about every 0.5 s with the same received position (`33/26187680`) and flushed position (`33/26180620`). After the stall it logged only those updates and a `CDC_SLOT_WAL_UNRESERVED` warning every 30 s. The reader's NATS connection last showed activity at 19:34:40.888Z. (F, [reader stall evidence](inventory-bench-run14-reader-stall/README.md))

The replication slot stayed active and showed 16,755,000,144 bytes of lag at 20:38Z. A replication slot records where a reader can resume. The readiness endpoint returns HTTP 200 while the replication session is open. The reader exposes no count of batches awaiting acknowledgment or transactions awaiting completion. The evidence shows where data backed up. The internal cause of the stall is NV. The open issue is `wamn-el7mb` (P0). (F and NV, [root observations](/var/tmp/wamn-rt/brief-r14.md) and [reader stall evidence](inventory-bench-run14-reader-stall/README.md))

F marks a fact, I marks an estimate, and NV means the evidence cannot establish the value. All times are UTC on December 11, 2026. Evidence paths start at `/var/tmp/wamn-bench/run14/` unless shown in full. Root observations come from the [run brief](/var/tmp/wamn-rt/brief-r14.md), [owner rulings](/var/tmp/wamn-rt/block-ag-answer.txt) and [block AG part 5](/var/tmp/wamn-rt/block-ag2.txt).

## Run windows and comparison with run 13

| Run 14 workload | Bench time | Capture | Why it ended |
| --- | --- | --- | --- |
| Mixed | 18:55:26–19:52:40 (57 min 14 s) | Publishing until 19:34:40, then off | The memory guard counted reclaimable page cache and reached 90%. |
| Writes | 20:01:38–20:22:02 (20 min 24 s) | Off throughout | One volume read failed. Later reads worked and showed 66% used. |
| Reads | NV | NV | The owner ended the run before reads started. |

The mixed chain started setup at 18:55:07Z. The writes chain started at 20:01:19Z, before the client started at 20:01:38Z. Both clients exited with status 130. The driver returned zero after collection, and each chain recorded a guard stop. (F, `chain.txt`, `chain2.txt`, `*/run.txt`, `r13b-*.driver.txt` and `*/guard-stop.txt`)

Run 14 replies/s, completed writes/s, CPU per reply, and the busiest client thread are NV for every bench step. Each `run.txt` contains only the start and exit times. Both temporary files are empty, and there is no `report.json`. The bench saves this report and prints the step results after all bursts finish. Actual step boundaries, worker counts, and the steps that reached 80% of one core are also NV. The machine-wide CPU samples cannot identify a thread. (NV, `r13b-mixed/`, `r13b-writes/` and [bench report code](../../xtask/src/inventory_bench/mod.rs))

| Workload and measure | Run 13 replies/s / writes/s | Run 13 rerun replies/s / writes/s | Run 14 replies/s / writes/s |
| --- | --- | --- | --- |
| Mixed peak | 3,329.13 / 1,660.43 at 501 workers, capture off | 2,403.28 / 1,202.11 at 256 workers, capture on | NV / NV |
| Mixed final hold | 2,644.26 / 1,319.01 at 501 workers, capture off | 2,251.60 / 1,125.80 at 256 workers, capture on | NV / NV |
| Writes peak | 1,864.57 / 1,864.57 at 256 workers, capture off | 1,577.30 / 1,577.30 at 501 workers, capture on | NV / NV, capture off |
| Writes final hold | 1,377.07 / 1,368.36 at 501 workers, capture off | 1,288.43 / 1,287.55 at 501 workers, capture stopped during the hold | NV / NV, capture off |

The run 13 and rerun reports give the step records for both workloads. The rerun's per-step reply rates also appear in `/var/tmp/wamn-bench/run13r/*/report.json`. The run 14 workload files match the rerun files byte for byte. Hardware, database configuration and capture changed together, so the effect of each change on performance is NV. (F and NV, `*/config.yaml`, [run 13](inventory-bench-report-2026-12-11-run13.md#per-step-rates-and-latency-f) and [rerun](inventory-bench-report-2026-12-11-run13r.md#per-step-results))

The run 14 sample tables use the time windows the samplers recorded. It shows database-side write activity even though the client lost its counters. A finish is one call to the database statement that records a write result just before commit. A finish can occur without a completed client reply, and the database counter can include work outside the bench. (I, `*/snap.tsv`, `*/statements.tsv` and [write result code](../../crates/plugin/src/operation_sql/write_log.rs))

## Change capture and WAL

WAL is the write-ahead log that PostgreSQL uses to record changes. A log sequence number, or LSN, gives a byte position in WAL. `restart_lsn` is the earliest position the slot can still need. `confirmed_flush_lsn` is the last position PostgreSQL received confirmation for.

| Time | Status | Evidence |
| --- | --- | --- |
| 18:55:07 | Active, reserved | Lag was zero. Restart and confirmation positions were `30/3A0000A0` and `30/3A0000D8`. |
| 19:04:42 | Still reserved | The reader first logged `CDC_SLOT_WAL_LOW`, a warning that little reserved WAL space remained. |
| 19:05:37 | Unreserved | First unreserved sample. Both positions continued to advance. |
| 19:09:37 | Reserved again | The status briefly returned to reserved while lag fell. |
| 19:13:37 | Unreserved | All later valid samples were unreserved. Capture still published changes. |
| 19:34:40 | Publishing stops | At 19:34:37, lag was already 4.56 GB. |
| 19:35:07 and later | Active, unreserved, capture off | Both database positions stopped moving, at `33/24D751F8` and `33/261753E8`. |

The position did not stay reserved. The writes sampler missed one database read at 20:21:49Z. The samples on both sides show the same positions and unreserved status. The last mixed sample showed 11.38 GB of lag at 19:52:37Z with capture off. At 20:22:19Z, just after writes stopped, lag was 16.73 GB with capture off. The reader's restart count stayed at the existing value of 1 in every valid sample. (F, `*/sampler/cdc.tsv` and [reader stall evidence](inventory-bench-run14-reader-stall/README.md))

The saved reader log contains zero occurrences of NATS error `10158` from 19:00:00Z to 20:48:18Z. That covers the stall and all of writes. The count from the mixed client start to 19:00Z is NV because the saved log starts at 19:00Z. The rerun saw zero in mixed and zero in the available writes logs. Its full writes count is NV because logs around the first failure are missing. (F and NV, [reader log and evidence](inventory-bench-run14-reader-stall/README.md) and [run 13 rerun](inventory-bench-report-2026-12-11-run13r.md#change-capture-lost-its-position))

| Run 14 sampled window (I) | Capture | DB finishes/s | Changes published | Changes/finish | WAL bytes/finish |
| --- | --- | ---: | ---: | ---: | ---: |
| Mixed 18:55:37–18:58:37 | On, almost no lag | 60.8 | 18,410 | 1.68 | 10,031 |
| Mixed 18:55:37–19:34:37 | On, fell behind | 983.4 | 1,951,688 | 0.85 | 7,431 |
| Mixed 19:35:07–19:52:37 | Off | 1,367.4 | 0 | 0.00 | 4,621 |
| Writes 20:01:49–20:21:19 | Off | 873.6 | 0 | 0.00 | 4,954 |

The early mixed sample window ends with zero lag. The same finish counter in the rerun's first mixed ramp gives about 3.06 changes per finish, against 1.68 in run 14, about 45% fewer. The publication excluded transaction headers, transaction lines and history tables in run 14. The longer pre-stall window gives 0.85 changes per finish while the backlog grew. The stream gained 2,352 more changes in the sampler interval that contains the stall, then stayed flat through writes. Run 13 lacks stream sequences, so its comparable changes per write are NV. Exact changes per completed client write are NV for run 14. (F, I and NV, `*/sampler/cdc.tsv`, `*/snap.tsv`, `/var/tmp/wamn-bench/run13r/r13b-mixed/` and [run 13](inventory-bench-report-2026-12-11-run13.md#change-capture-fell-behind-f))

| Workload | Capture | Timed checkpoints | Requested checkpoints | Full page images | WAL bytes | WAL bytes/finish (I) |
| --- | --- | ---: | ---: | ---: | ---: | ---: |
| Mixed, full collection | On until 19:34:40, then off | 1 | 2 | 1,231,258 | 23,676,432,569 | 6,264 |
| Writes, full collection | Off | 0 | 0 | 9,341 | 5,265,385,345 | 4,853 |

The checkpoint and full page image counts use before-and-after differences in `num_timed`, `num_requested`, and `wal_fpi`. A full page image is a copy of a database page in WAL. Both sets of counters kept the 18:40:57Z reset time across both workloads. Counts per bench step and the mixed split at the stall are NV because the files contain only one sample before and after each workload. The WAL totals in this table use the same PostgreSQL statistics snapshots. (F and NV, `*/pgstat-before.txt` and `*/pgstat-after.txt`)

The rerun recorded about 12,405 WAL bytes per completed mixed write and 13,661 per completed writes-run write. Applying the database finish counter to the rerun gives the same rounded values. Run 14's full-window values are about 50% and 64% lower, respectively. The mixed total includes the period without capture. The writes total covers only a period without capture. WAL also includes background work, and capture and database configuration both changed. Exact run 14 WAL bytes per completed client write are NV. (I and NV, `*/pgstat-*.txt`, `*/statements.tsv`, `/var/tmp/wamn-bench/run13r/` and [run 13 rerun](inventory-bench-report-2026-12-11-run13r.md#rates-and-lag))

## Host traffic, CPU and database disk

Requests served are NV for each of the four host pods. Neither the edge nor the host writes a request log. The table uses each pod's share of received bytes, received packets and host CPU. The network counters include database traffic and other traffic. The host logs show zero `pool_exhausted` and zero `unavailable` matches on every pod in both workloads. (F and NV, root observations, `netdev.tsv`, `*/placement.txt`, `*/top-pods.txt` and `*/host-log-counts.txt`)

Each traffic cell gives received bytes / received packets / CPU, as percentages of the four hosts. Pod and node names use their suffixes. (I, `netdev.tsv`, `*/placement.txt` and `*/top-pods.txt`)

| Host pod | Node | Requests served | Mixed 18:55:37–19:34:37, capture on | Mixed 19:35:07–19:52:37, capture off | Writes 20:01:49–20:22:02, capture off |
| --- | --- | --- | ---: | ---: | ---: |
| 4sjgn | lwvj | NV | 24.1 / 24.1 / 24.7 | 24.7 / 24.7 / 24.1 | 25.2 / 25.1 / 24.3 |
| qfd8s | lbcx | NV | 25.3 / 25.3 / 24.8 | 25.0 / 25.0 / 25.3 | 24.5 / 24.6 / 25.3 |
| wtxqw | lwvj | NV | 24.7 / 24.7 / 25.2 | 25.0 / 25.0 / 24.6 | 25.3 / 25.3 / 24.5 |
| wwm78 | lbcx | NV | 25.8 / 25.8 / 25.3 | 25.4 / 25.4 / 25.9 | 25.0 / 25.0 / 25.8 |

Each node cell gives the highest sampled CPU in millicores and percent for the bench interval. A millicore is one thousandth of a CPU core. CPU per reply is NV because the client reply totals are missing. The pod figures give mean CPU for the same windows. (F and NV, `*/top-nodes.txt` and `*/top-pods.txt`)

| Node or pod group | Mixed before the stall | Mixed after the stall, capture off | Writes, capture off |
| --- | ---: | ---: | ---: |
| Database node tgw6 | 11,549 / 72% | 13,312 / 83% | 13,838 / 87% |
| Host node lbcx | 6,261 / 79% | 5,751 / 72% | 5,376 / 67% |
| Host node lwvj | 6,445 / 81% | 5,656 / 71% | 4,833 / 61% |
| Platform node 6f8z | 1,697 / 43% | 1,519 / 38% | 1,051 / 26% |
| Platform node 8l8x | 1,753 / 44% | 1,536 / 39% | 1,333 / 34% |
| Platform node qvtj | 2,354 / 60% | 2,169 / 55% | 2,047 / 52% |
| Database pod mean, millicores | 5,708 | 8,205 | 4,342 |
| Four host pods combined mean, millicores | 6,857 | 9,525 | 3,295 |

The bench machine's sampled user plus system CPU peaked at 72% before the stall, 83% afterward, and 100% in writes. The last two values come from workloads without capture. Those figures cover the whole machine. For reference, the busiest thread in run 13 reached 96.5% in mixed and 73.1% in writes. In the rerun it reached 83.9% and 72.4%, respectively. The run 14 busiest thread and any near-core-limit steps remain NV. (F and NV, `*/bench-machine-vmstat.txt` and both baselines' `*/report.json`)

Cloud Monitoring returned HTTP 403 to the agent account, so the reader figures use the 30 s sampler. Sampled reader CPU peaked at 492m before the stall. Memory reached 13 MiB before the stall and 14 MiB in writes with capture off. After the brief CPU decline at the stall, the last mixed sample showed 61m and 13 MiB with capture off. (F, `*/sampler/cdc.tsv` and [root observations](/var/tmp/wamn-rt/brief-r14.md))

| Database disk window (I) | Capture | Busy seconds (% of interval) | Mean ms per disk write |
| --- | --- | ---: | ---: |
| Mixed 18:55:37–19:34:37 | On | 1,351.7 (57.8%) | 1.117 |
| Mixed 19:35:07–19:52:37 | Off | 776.9 (74.0%) | 1.253 |
| Writes 20:01:49–20:22:02 | Off | 512.5 (42.2%) | 1.601 |

Disk busy time counts seconds with I/O in progress. To estimate time per disk write, divide the increase in write time by the increase in disk writes. Concurrent disk writes contribute separately to write time. A disk write is one I/O operation, and one application write can produce several. The activity samples show 993 `LWLock/WALWrite` observations in the pre-stall mixed window, 1,123 in the post-stall window and 1,533 in writes. The last two were without capture. The sampled counts give no exact wait duration. (F, I and NV, `*/sampler/disk.tsv` and `*/activity.tsv`)

## Platform, rollout and decisions

Root resized the pools from 14:00Z to 14:52Z. The host pool became two `e2-standard-8` nodes, and the database became one `e2-standard-16` node. The platform pool stayed at three `e2-standard-4` nodes. The owner required zero nodes in each pool during its resize so the change used no spare nodes. The four host pods kept a core instance limit of 1,200 each. Root confirmed that two hosts can share a node without a product change. The Deployment had no affinity, topology spread rule or fixed host port, and two host pods already shared a node. (F, [root observations](/var/tmp/wamn-rt/brief-r14.md), [owner rulings](/var/tmp/wamn-rt/block-ag-answer.txt) and `*/placement.txt`)

Root hibernated the database and used tar to copy the volume to a 100 GiB `pd-ssd` volume (`premium-rwo`). Counts matched for all 71 tables. Root deleted the old 50 GiB `pd-balanced` volume only after comparing the counts. The SSD quota limit was 500 GB. Use fell from 423 GB to 323 GB when the host pool reached zero nodes. It reached 423 GB during the copy and 473 GB after root deleted the old disk and restored the host pool. The 100 GiB choice met the owner's ceiling of 490 GB during the copy. (F, [root observations](/var/tmp/wamn-rt/brief-r14.md), [owner rulings](/var/tmp/wamn-rt/block-ag-answer.txt) and `part4/`)

Platform 0.1.158 came from main at `af7839893`. One reader writes to JetStream in atomic batches, with up to two unconfirmed batches of 256 events each. The restart check reads up to 531 records in 30 s. It stops publishing and reports a capture gap if it cannot establish publish order. The release removed the stop ConfigMap and made the database storage class a chart value. It restored `RollingUpdate` for the NATS StatefulSet. A transaction with more than 512 captured changes now reports a capture gap. (F, [root observations](/var/tmp/wamn-rt/brief-r14.md) and [owner rulings](/var/tmp/wamn-rt/block-ag-answer.txt))

The inventory package `sha256:39c809eb5f2466cc4c8a77c8cef525990195586db2467968f8c4866237b458dc` deployed at 18:10:42Z. Its publication had 17 tables. The release excludes `inv_trx`, `inv_trx_line` and history tables to reduce the number of changes to publish per write. (F, [root observations](/var/tmp/wamn-rt/brief-r14.md) and `/var/tmp/wamn-rt/gke/p158-inv-deploy.txt`)

| UTC | Operation | Result and reason |
| --- | --- | --- |
| 17:12:16 | Platform rollout, environment refresh `op-4b7dabe5-3e80-40be-ab88-414d41dc4e34` | Helm server-side apply failed. The recorded environment still asked for 50 GiB, and the earlier manual patch owned `.spec.storage.size`. |
| 17:12:30 | Environment apply 1, ID NV | The apply waited 120 s for the Cluster. The change from two to four hosts raised `max_connections` to 182 and caused CloudNativePG to restart PostgreSQL in place. |
| 17:15:51 | Environment apply 2, ID NV | The apply waited for the reader and failed on the capture gap. |
| 17:17:17 | First 0.1.158 reader during apply 2 | It reported `CDC_CAPTURE_GAP` with “retained CDC records do not reach the confirmed position” on the old reader's stream. The slot was valid and reserved at confirmed position `2F/A10009A8`. |
| 17:46:10 | Recover `op-1d986adc-50a2-4394-b4c5-e4a0eb74c5cf` | The owner approved one recovery without resync for bench data. It succeeded with reason “publish order unconfirmed”. The recovery gave up `2F/A10009A8` through `2F/A9000110`. |
| 17:46:22 | Close `op-3965deed-7c64-4454-8195-a65f79f2557d` | The operation recorded `resync_at` and later failed while waiting for the reader. |
| 17:48:39 | Environment apply 3, ID NV | The 120 s Cluster wait expired again. The smart shutdown started at 17:48:47Z and timed out at 17:51:47Z. |
| 17:57:46 | Environment apply 4 `op-68a6a66a-a573-49e9-aa58-5f38529e4340` | The reader Deployment kept `serviceAccountName` after the release removed its ServiceAccount. No field manager owned the field. |
| 18:04:53 | Manual reader Deployment patch | The owner approved one patch to let the next apply start the reader. Root removed `serviceAccountName` and its deprecated alias `serviceAccount` from `deploy/wamn-cdc-dkk--prod--inventory`. The release fix remains open. |
| 18:05:42 | Environment apply 5 `op-8f9b691e-06cc-4ebb-aae9-b358a4d937d8` | Succeeded. |
| 18:06:04 | Close `op-548a94c8-9614-4fdc-9d76-791c87e1169d` | Succeeded. |
| 18:10:42 | Inventory deploy `op-34e44f9e-e1ab-4cf6-82ef-02b138c420b3` | Succeeded. |

The deploy log lists failed operations `op-4265b8f0-3243-4784-b97e-acfa3c200b5a`, `op-dd007e2d-9307-471e-9fd7-ac1d541894df` and `op-ead98817-7c81-46d5-a447-56d66a8f992f`. Their match to environment apply tries 1–3 is NV from the saved files. The owner requires upgrades to run without manual recovery (`wamn-zracf.12`, P1). Beads also track the 120 s wait (`wamn-zracf.13`), database connections tied to host count (`wamn-zracf.14`), and the removed ServiceAccount (`wamn-zracf.15`, P1). No test upgrades an existing environment from the prior release. That gap is `wamn-zracf.16`. (F and NV, [root observations](/var/tmp/wamn-rt/brief-r14.md), `apply/` and `/var/tmp/wamn-rt/gke/p158-*.txt`)

The owner limited each review to one fix round and directed the team to file later findings as `wamn-zracf.6` through `wamn-zracf.11`. The three implementation branches shared one live test run after merge under the owner's test ruling. It passed 953 root workspace tests and 98 application workspace tests. Root built 0.1.158 alongside that test run. The owner kept `SYSTEM,WORKLOAD` logging through run 14 and set the report push as the point to turn workload logging off. `wamn-aug53` tracks the missing right to exclude logs. (F, [root observations](/var/tmp/wamn-rt/brief-r14.md) and [owner rulings](/var/tmp/wamn-rt/block-ag-answer.txt))

## Memory failure, recovery and the guards

The first mixed try started at 18:12:33Z. PostgreSQL had a 1 GiB request and limit, with `max_connections` at 182. At about 18:19Z, it ran out of memory and Kubernetes killed it with exit 137. It restarted six times. The volume guard divided by zero when the database pod was down and failed to stop the run. Root stopped it at about 18:40Z. (F, [root observations](/var/tmp/wamn-rt/brief-r14.md), `chain-oom.txt` and `r13b-mixed-oom/`)

The owner raised the database request and limit to 8 GiB to address the memory failure. The resulting CPU request was 500m. The owner also made an unreadable guard value stop the run. The new guard polls every 60 s and stops at 90% of the memory limit or on any database restart. (F, [root observations](/var/tmp/wamn-rt/brief-r14.md), `apply6c/` and `*/guard.tsv`)

| UTC | Operation | Result and reason |
| --- | --- | --- |
| 18:43:58 | Memory apply 1 `op-58021147-d01e-4d44-9c55-b6f40aeb538d` | Failed in 11 s. PostgreSQL was still shutting down for the memory change. |
| 18:47:30 | Memory apply 2 `op-3b24d804-ef0c-4a61-b690-e8259c7e6e00` | Failed after 131 s waiting for the reader. PostgreSQL had passed the 1 GB WAL retention limit during the restart loop. The reader reported `CDC_SLOT_INVALIDATED` and slot status `lost`. |
| 18:50:41 | Recover `op-c4e04ff7-189b-4531-8b6d-284a21ed83d1` | The owner approved a second recovery without resync for bench data. It succeeded with reason `wal_removed` and gave up `2F/C00840F0` through `30/380A6E68`. |
| 18:50:49 | Close `op-fd49faae-b22b-4c2e-a09a-12958e5d3e20` | The operation recorded this `resync_at` time and succeeded at 18:50:58Z. |
| 18:51:19 | Memory apply 3 `op-27ec4ac6-34e6-4b03-b03e-d47531b9a5d3` | Succeeded. |
| 18:51:38 | Manual CloudNativePG Cluster patch | Root applied the owner's database configuration for this bench. Root read it back at 18:54:40Z. The volume was 37% used, and 8 GB of WAL fit below the 80% volume limit. |

Sources for the recovery and patch are [root observations](/var/tmp/wamn-rt/brief-r14.md), `apply6*/apply.txt`, `recover2/recover.txt`, [the patch record](/var/tmp/wamn-bench/run14/pgpatch/patch.txt) and `pgpatch/pgstat-readback.txt`.

Every run before run 14 used a 1 GiB database memory limit. The PostgreSQL defaults were 128 MB for `shared_buffers`, 1 GB for `max_wal_size` and 5 min for `checkpoint_timeout`. The settings below were in force for both measured run 14 workloads. The patch was manual. The product still does not derive memory and WAL configuration from database size, tracked as `wamn-ejmgg` (P1). The owner deferred that fix. (F, [root observations](/var/tmp/wamn-rt/brief-r14.md), `*/pgstat-before.txt` and `pgpatch/pgstat-readback.txt`)

| PostgreSQL setting | Run 14 value | PostgreSQL setting | Run 14 value |
| --- | --- | --- | --- |
| `shared_buffers` | 2 GB | `effective_cache_size` | 6 GB |
| `maintenance_work_mem` | 512 MB | `max_wal_size` | 8 GB |
| `min_wal_size` | 2 GB | `checkpoint_timeout` | 15 min |
| `random_page_cost` | 1.1 | `effective_io_concurrency` | 200 |
| `work_mem` | 4 MB | `synchronous_commit` | on |
| `max_slot_wal_keep_size` | 1 GB | `wal_compression` | off |
| `max_connections` | 182 | `checkpoint_completion_target` | 0.9 |
| `full_page_writes` | on | `huge_pages` | try |
| `wal_buffers` | 16 MB | | |

The mixed guard used the working set, which is total cgroup memory minus inactive file cache. At 19:52:40Z it measured 7,743,979,520 bytes (90% of 8 GiB). At 19:54Z, memory statistics showed 1.08 GB anonymous memory, 2.09 GB shared memory, 3.14 GB active file cache and 0.92 GB inactive file cache. The guard counted active page cache. No restart occurred. The owner kept the 57-minute mixed run and changed the guard to count only anonymous and shared memory. (F, [root observations](/var/tmp/wamn-rt/brief-r14.md), `r13b-mixed/guard.tsv` and `r13b-mixed/guard-stop.txt`)

The writes guard stopped at 20:22:02Z after one volume read failed. At that point anonymous plus shared memory was 40% of the limit, with no restart. Later reads showed the volume still readable. It grew from 59% at 19:53Z to 66% at 20:22Z while the stalled slot retained WAL. Those figures describe the period without capture. The owner stopped further benches to preserve the stalled state. (F, [root observations](/var/tmp/wamn-rt/brief-r14.md), `r13b-writes/guard-stop.txt`, `r13b-writes/guard.tsv` and `chain2.txt`)

## Sampled time windows

These rows use the roughly 30 s sampler windows, clipped to bench start and stop. The exact bench-step comparison is NV for the reasons above. `Off` means capture had already stalled. `Stops` marks the window that contains the stall. Disk and network estimates use differences between counter readings. The estimates interpolate counters between readings and can shift work between adjacent windows. Pod CPU shares use the mean of the samples inside each window. Each host cell gives percentages in the order received bytes / received packets / host CPU. (I, `netdev.tsv` and `*/{snap.tsv,top-pods.txt,sampler/cdc.tsv,sampler/disk.tsv}`)

NV in the first or last partial window marks a counter without readings on both sides or a CPU window without a sample. A missing database reading at 20:21:49Z leaves WAL bytes per finish NV for the two affected writes windows. Exact checkpoint and page image counts, exact host requests, CPU per reply, and client thread use are NV in all of these windows. (NV, `*/sampler/`, `*/pgstat-*.txt`, `*/top-pods.txt`, `*/run.txt` and `r13b-*.driver.txt`)

### Mixed

| Window UTC | Finishes/s | Changes/s | Changes/finish | WAL B/finish | Disk busy s | ms/device write | 4sjgn | qfd8s | wtxqw | wwm78 |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | --- | --- | --- | --- |
| 18:55:26–18:55:37 | NV | 3 | NV | NV | 0.4 | 0.86 | 26.8/23.4/25.0 | 16.9/21.1/25.0 | 19.7/25.5/25.0 | 36.5/30.0/25.0 |
| 18:55:37–18:56:07 | 7 | 15 | 2.05 | 11,942 | 1.2 | 0.69 | 21.4/22.1/25.5 | 16.3/17.3/23.6 | 26.3/25.9/23.6 | 36.0/34.8/27.4 |
| 18:56:07–18:56:37 | 14 | 29 | 2.00 | 10,319 | 1.8 | 0.63 | 25.8/26.0/24.7 | 30.6/30.4/21.5 | 19.2/19.3/21.5 | 24.5/24.4/32.3 |
| 18:56:37–18:57:07 | 29 | 56 | 1.94 | 10,272 | 3.0 | 0.61 | 23.5/23.6/31.3 | 30.8/30.6/22.7 | 29.3/29.1/21.5 | 16.4/16.7/24.5 |
| 18:57:07–18:57:37 | 58 | 108 | 1.85 | 10,371 | 5.2 | 0.60 | 20.5/20.6/22.4 | 37.5/37.3/31.7 | 18.4/18.5/23.1 | 23.6/23.6/22.8 |
| 18:57:37–18:58:07 | 122 | 209 | 1.71 | 10,281 | 8.8 | 0.59 | 20.8/20.8/20.0 | 25.7/25.7/41.3 | 25.4/25.4/22.0 | 28.1/28.0/16.8 |
| 18:58:07–18:58:37 | 135 | 198 | 1.47 | 9,476 | 6.7 | 0.57 | 21.9/21.9/14.1 | 30.1/30.1/35.2 | 21.8/21.8/23.5 | 26.3/26.2/27.2 |
| 18:58:37–18:59:07 | 1 | 3 | 2.19 | 10,195 | 0.1 | 1.04 | 23.0/23.1/22.3 | 36.7/36.0/28.0 | 18.3/19.1/22.4 | 21.9/21.8/27.2 |
| 18:59:07–18:59:37 | 6 | 12 | 2.05 | 10,117 | 0.6 | 0.78 | 29.2/28.6/21.5 | 20.6/20.9/46.6 | 41.1/40.0/25.2 | 9.1/10.5/6.7 |
| 18:59:37–19:00:07 | 12 | 24 | 1.96 | 9,729 | 1.1 | 0.69 | 21.4/21.4/24.1 | 25.4/25.8/19.3 | 35.7/34.8/37.3 | 17.4/18.0/19.3 |
| 19:00:07–19:00:37 | 25 | 51 | 2.01 | 9,873 | 2.2 | 0.65 | 19.6/19.6/25.4 | 25.8/25.9/33.1 | 33.5/33.0/35.4 | 21.0/21.4/6.2 |
| 19:00:37–19:01:07 | 56 | 103 | 1.86 | 9,642 | 4.1 | 0.60 | 20.1/20.2/16.7 | 24.1/24.0/30.1 | 29.0/28.9/33.7 | 26.9/26.9/19.6 |
| 19:01:07–19:01:37 | 118 | 200 | 1.69 | 9,720 | 7.6 | 0.57 | 20.6/20.7/21.6 | 24.7/24.7/29.6 | 26.2/26.2/31.4 | 28.5/28.5/17.4 |
| 19:01:37–19:02:07 | 257 | 376 | 1.46 | 9,786 | 12.9 | 0.53 | 23.5/23.5/20.8 | 26.3/26.3/21.1 | 23.6/23.6/28.5 | 26.5/26.5/29.6 |
| 19:02:07–19:02:37 | 562 | 672 | 1.20 | 9,604 | 20.0 | 0.51 | 25.2/25.2/27.0 | 25.7/25.7/24.6 | 22.1/22.1/25.2 | 27.0/27.1/23.1 |
| 19:02:37–19:03:07 | 1,095 | 884 | 0.81 | 9,169 | 25.5 | 0.69 | 25.4/25.4/28.8 | 24.2/24.1/23.3 | 24.8/24.8/23.9 | 25.7/25.7/24.1 |
| 19:03:07–19:03:37 | 1,618 | 1,018 | 0.63 | 8,466 | 26.9 | 0.79 | 25.6/25.6/27.6 | 24.3/24.3/22.1 | 26.3/26.2/25.0 | 23.8/23.9/25.3 |
| 19:03:37–19:04:07 | 1,676 | 1,085 | 0.65 | 7,603 | 26.6 | 0.83 | 24.8/24.8/26.2 | 26.4/26.4/24.9 | 24.6/24.6/25.0 | 24.1/24.1/23.9 |
| 19:04:07–19:04:37 | 1,680 | 1,157 | 0.69 | 6,813 | 25.8 | 0.77 | 25.1/25.1/24.5 | 22.3/22.3/26.0 | 25.9/25.8/24.3 | 26.8/26.8/25.3 |
| 19:04:37–19:05:07 | 1,639 | 1,115 | 0.68 | 8,498 | 24.9 | 0.88 | 24.5/24.5/26.0 | 24.9/24.9/23.9 | 25.1/25.0/23.6 | 25.6/25.6/26.4 |
| 19:05:07–19:05:37 | 1,675 | 1,123 | 0.67 | 6,153 | 24.5 | 1.06 | 25.4/25.4/23.0 | 25.7/25.7/24.7 | 23.8/23.8/26.0 | 25.1/25.1/26.2 |
| 19:05:37–19:06:07 | 1,670 | 1,127 | 0.68 | 5,910 | 24.3 | 1.23 | 25.4/25.4/26.0 | 24.4/24.4/24.9 | 24.7/24.7/23.1 | 25.4/25.4/26.0 |
| 19:06:07–19:06:37 | 1,673 | 1,130 | 0.68 | 5,428 | 24.5 | 1.15 | 26.7/26.7/25.7 | 22.8/22.8/25.3 | 24.4/24.4/24.9 | 26.1/26.1/24.1 |
| 19:06:37–19:07:07 | 1,649 | 1,082 | 0.66 | 8,317 | 24.7 | 1.28 | 27.3/27.3/25.1 | 22.9/22.9/24.4 | 24.9/24.9/24.9 | 24.9/24.9/25.5 |
| 19:07:07–19:07:37 | 1,665 | 1,108 | 0.67 | 6,016 | 24.3 | 1.30 | 26.0/26.0/26.5 | 23.3/23.3/22.9 | 26.1/26.1/23.7 | 24.7/24.7/26.9 |
| 19:07:37–19:08:07 | 1,163 | 1,195 | 1.03 | 4,839 | 17.3 | 1.58 | 25.1/25.1/27.2 | 24.6/24.6/23.8 | 26.3/26.2/24.3 | 24.0/24.0/24.7 |
| 19:08:07–19:08:37 | 2 | 1,323 | 880.33 | 5,270 | 0.6 | 1.81 | 25.0/25.0/20.6 | 30.8/30.7/27.3 | 24.6/24.6/29.1 | 19.6/19.7/23.0 |
| 19:08:37–19:09:07 | 7 | 1,281 | 187.59 | 4,824 | 0.6 | 1.43 | 27.1/26.8/19.0 | 20.8/21.2/26.2 | 27.5/27.4/23.8 | 24.6/24.5/31.0 |
| 19:09:07–19:09:37 | 14 | 1,296 | 92.11 | 4,531 | 0.7 | 0.75 | 28.3/28.2/31.1 | 19.6/20.1/21.1 | 24.6/24.7/25.6 | 27.5/27.1/22.2 |
| 19:09:37–19:10:07 | 27 | 1,169 | 43.06 | 13,584 | 2.0 | 1.06 | 29.4/29.1/24.7 | 18.2/18.5/25.3 | 23.9/24.1/27.9 | 28.5/28.3/22.1 |
| 19:10:07–19:10:37 | 57 | 965 | 16.88 | 11,971 | 3.1 | 0.93 | 28.9/28.8/32.0 | 21.6/21.6/15.2 | 24.2/24.3/21.1 | 25.3/25.3/31.6 |
| 19:10:37–19:11:07 | 127 | 935 | 7.35 | 10,708 | 6.1 | 0.81 | 25.2/25.2/31.8 | 24.5/24.5/22.1 | 24.0/24.0/23.0 | 26.3/26.3/23.2 |
| 19:11:07–19:11:37 | 269 | 782 | 2.91 | 10,373 | 10.3 | 0.85 | 26.0/25.9/27.5 | 23.8/23.8/21.4 | 21.3/21.4/25.2 | 28.9/28.9/25.9 |
| 19:11:37–19:12:07 | 566 | 911 | 1.61 | 9,877 | 16.8 | 0.91 | 26.1/26.1/26.4 | 22.9/22.9/20.2 | 22.2/22.2/16.8 | 28.8/28.8/36.6 |
| 19:12:07–19:12:37 | 1,099 | 767 | 0.70 | 9,523 | 22.3 | 0.90 | 23.6/23.6/27.4 | 23.4/23.4/20.7 | 24.2/24.2/24.1 | 28.9/28.8/27.7 |
| 19:12:37–19:13:07 | 1,626 | 869 | 0.53 | 12,564 | 24.7 | 1.29 | 23.6/23.6/23.3 | 25.8/25.8/24.4 | 25.9/25.9/25.5 | 24.7/24.7/26.9 |
| 19:13:07–19:13:37 | 1,673 | 914 | 0.55 | 8,057 | 24.7 | 1.38 | 24.5/24.5/24.2 | 26.2/26.2/23.7 | 24.0/24.0/27.3 | 25.3/25.3/24.9 |
| 19:13:37–19:14:07 | 1,638 | 865 | 0.53 | 9,714 | 24.9 | 1.49 | 22.7/22.8/24.7 | 27.2/27.2/24.9 | 22.8/22.9/25.7 | 27.2/27.2/24.7 |
| 19:14:07–19:14:37 | 1,544 | NV | NV | NV | NV | NV | 21.1/21.1/25.1 | 25.6/25.5/24.9 | 20.9/20.9/25.1 | 32.5/32.5/24.8 |
| 19:14:37–19:15:07 | 1,593 | NV | NV | NV | NV | NV | 24.5/24.5/24.9 | 27.2/27.2/24.3 | 22.6/22.6/25.3 | 25.6/25.6/25.5 |
| 19:15:07–19:15:37 | 1,519 | 943 | 0.62 | 6,008 | 24.4 | 1.09 | 24.5/24.5/26.2 | 28.3/28.3/24.4 | 22.9/22.9/24.0 | 24.2/24.2/25.4 |
| 19:15:37–19:16:07 | 1,612 | 941 | 0.58 | 5,767 | 25.7 | 1.11 | 22.0/22.0/26.0 | 28.2/28.2/25.0 | 22.0/22.0/24.1 | 27.8/27.8/24.9 |
| 19:16:07–19:16:37 | 1,553 | 900 | 0.58 | 11,193 | 27.4 | 1.78 | 21.6/21.7/24.7 | 27.0/27.0/25.5 | 22.5/22.5/24.6 | 28.9/28.8/25.1 |
| 19:16:37–19:17:07 | 1,591 | 939 | 0.59 | 5,434 | 23.9 | 1.91 | 21.3/21.4/24.1 | 26.9/26.9/25.0 | 23.5/23.5/24.7 | 28.3/28.2/26.3 |
| 19:17:07–19:17:37 | 1,551 | 930 | 0.60 | 5,437 | 23.4 | 0.72 | 20.8/20.8/23.6 | 29.2/29.2/23.9 | 23.1/23.2/26.6 | 26.9/26.9/25.9 |
| 19:17:37–19:18:07 | 1,579 | 941 | 0.60 | 6,049 | 24.5 | 1.05 | 23.0/23.1/22.6 | 26.7/26.7/27.0 | 21.9/21.9/26.2 | 28.4/28.4/24.2 |
| 19:18:07–19:18:37 | 1,573 | 962 | 0.61 | 10,002 | 24.8 | 1.09 | 22.2/22.3/26.6 | 26.5/26.5/23.6 | 23.1/23.2/24.5 | 28.1/28.1/25.3 |
| 19:18:37–19:19:07 | 1,629 | 931 | 0.57 | 8,809 | 25.2 | 1.10 | 19.6/19.7/26.0 | 26.2/26.2/24.7 | 25.5/25.5/24.5 | 28.6/28.7/24.7 |
| 19:19:07–19:19:37 | 1,633 | 846 | 0.52 | 7,870 | 24.5 | 1.00 | 25.2/25.2/23.6 | 26.1/26.1/23.9 | 24.2/24.2/27.0 | 24.5/24.5/25.6 |
| 19:19:37–19:20:07 | 1,628 | 758 | 0.47 | 7,841 | 25.1 | 1.02 | 25.6/25.6/22.7 | 24.9/24.9/25.8 | 24.6/24.6/25.4 | 24.9/24.9/26.1 |
| 19:20:07–19:20:37 | 1,539 | 937 | 0.61 | 8,698 | 25.7 | 1.04 | 24.1/24.1/25.8 | 25.7/25.7/24.5 | 25.5/25.5/25.1 | 24.7/24.7/24.6 |
| 19:20:37–19:21:07 | 1,574 | 869 | 0.55 | 6,150 | 22.7 | 1.01 | 24.4/24.5/23.6 | 24.6/24.6/25.0 | 25.0/25.0/25.7 | 25.9/25.9/25.7 |
| 19:21:07–19:21:37 | 1,623 | 949 | 0.58 | 10,384 | 25.5 | 1.25 | 25.4/25.5/23.9 | 22.9/23.0/24.9 | 25.5/25.5/25.3 | 26.1/26.1/25.9 |
| 19:21:37–19:22:07 | 1,637 | NV | NV | 6,217 | 32.9 | 1.01 | 25.9/25.9/25.0 | 23.3/23.3/24.0 | 26.5/26.5/25.0 | 24.3/24.3/26.0 |
| 19:22:07–19:22:37 | 1,610 | NV | NV | 5,794 | 16.3 | 1.02 | 24.2/24.2/24.5 | 25.1/25.1/24.8 | 27.2/27.2/25.3 | 23.5/23.5/25.4 |
| 19:22:37–19:23:07 | 1,629 | 918 | 0.56 | 5,238 | 24.2 | 0.68 | 22.2/22.2/25.3 | 25.3/25.3/24.1 | 27.7/27.7/26.6 | 24.8/24.8/24.0 |
| 19:23:07–19:23:37 | 1,148 | 982 | 0.86 | 4,934 | 15.1 | 1.16 | 23.1/23.1/22.3 | 23.5/23.5/26.4 | 27.9/27.9/27.2 | 25.5/25.5/24.1 |
| 19:23:37–19:24:07 | 2 | 1,028 | 651.83 | 5,593 | 3.0 | 2.11 | 28.5/27.6/25.9 | 21.3/22.0/22.8 | 24.0/24.2/23.4 | 26.3/26.2/27.9 |
| 19:24:07–19:24:37 | 7 | 1,033 | 145.10 | 4,854 | 3.2 | 1.38 | 30.3/30.1/57.2 | 17.5/18.0/2.1 | 27.1/27.1/1.1 | 25.1/24.8/39.6 |
| 19:24:37–19:25:07 | 14 | 1,096 | 76.01 | 4,823 | 3.2 | 0.86 | 31.5/30.9/28.2 | 17.9/18.5/24.7 | 23.5/23.5/27.1 | 27.0/27.1/20.0 |
| 19:25:07–19:25:37 | 28 | 1,079 | 38.88 | 4,751 | 3.6 | 0.83 | 28.6/28.0/27.0 | 18.7/19.2/19.5 | 28.7/28.1/25.8 | 24.1/24.7/27.7 |
| 19:25:37–19:26:07 | 60 | 1,067 | 17.88 | 4,794 | 4.7 | 0.85 | 32.2/31.4/27.1 | 16.7/17.3/23.1 | 34.2/33.9/21.9 | 16.9/17.5/27.9 |
| 19:26:07–19:26:37 | 128 | 1,063 | 8.32 | 4,752 | 7.3 | 0.79 | 26.6/26.5/29.6 | 19.7/19.9/21.7 | 22.9/22.9/29.1 | 30.7/30.7/19.6 |
| 19:26:37–19:27:07 | 266 | 996 | 3.74 | 9,664 | 14.9 | 1.09 | 24.8/24.8/32.3 | 26.1/26.1/20.9 | 26.1/26.1/26.9 | 22.9/23.0/19.9 |
| 19:27:07–19:27:37 | 560 | 1,012 | 1.81 | 4,832 | 19.8 | 1.22 | 22.4/22.4/30.7 | 23.2/23.2/21.2 | 28.6/28.6/20.7 | 25.8/25.8/27.3 |
| 19:27:37–19:28:07 | 1,056 | 963 | 0.91 | 5,154 | 24.2 | 1.15 | 22.2/22.2/25.7 | 24.7/24.7/22.9 | 26.7/26.8/28.3 | 26.3/26.3/23.1 |
| 19:28:07–19:28:37 | 1,560 | 925 | 0.59 | 6,963 | 25.3 | 1.04 | 24.8/24.8/23.2 | 26.1/26.1/21.6 | 24.4/24.4/29.4 | 24.8/24.8/25.7 |
| 19:28:37–19:29:07 | 1,588 | 985 | 0.62 | 9,904 | 26.6 | 1.06 | 24.2/24.2/25.6 | 25.7/25.7/22.7 | 25.3/25.3/26.7 | 24.8/24.8/24.9 |
| 19:29:07–19:29:37 | 1,700 | 957 | 0.56 | 9,126 | 29.7 | 1.37 | 23.8/23.8/25.1 | 26.3/26.3/26.8 | 23.9/23.9/24.9 | 26.0/26.0/23.2 |
| 19:29:37–19:30:07 | 1,309 | 971 | 0.74 | 13,706 | 28.1 | 1.47 | 24.5/24.5/25.0 | 25.6/25.6/25.8 | 23.8/23.8/24.8 | 26.1/26.1/24.4 |
| 19:30:07–19:30:37 | 1,318 | 944 | 0.72 | 7,525 | 23.2 | 1.06 | 25.5/25.5/24.5 | 24.9/24.9/23.3 | 26.4/26.4/25.7 | 23.2/23.2/26.5 |
| 19:30:37–19:31:07 | 1,490 | 878 | 0.59 | 7,076 | 24.6 | 1.15 | 24.7/24.8/25.0 | 25.0/25.0/26.9 | 27.2/27.2/22.9 | 23.0/23.0/25.2 |
| 19:31:07–19:31:37 | 1,478 | 921 | 0.62 | 6,463 | 24.4 | 1.04 | 23.6/23.6/23.5 | 25.1/25.1/26.5 | 25.7/25.6/27.0 | 25.6/25.6/23.0 |
| 19:31:37–19:32:07 | 1,590 | 937 | 0.59 | 6,142 | 24.9 | 1.01 | 24.3/24.3/22.8 | 25.8/25.8/26.3 | 25.0/24.9/25.6 | 25.0/25.0/25.4 |
| 19:32:07–19:32:37 | 1,501 | 862 | 0.57 | 5,743 | 23.4 | 0.93 | 23.2/23.3/24.1 | 25.7/25.7/25.9 | 25.9/25.9/24.4 | 25.2/25.2/25.6 |
| 19:32:37–19:33:07 | 1,341 | 953 | 0.71 | 5,489 | 23.1 | 0.88 | 25.4/25.4/22.5 | 25.1/25.1/25.8 | 24.6/24.6/25.4 | 24.9/24.9/26.3 |
| 19:33:07–19:33:37 | 1,334 | 878 | 0.66 | 5,367 | 23.1 | 0.87 | 24.3/24.3/24.2 | 25.3/25.3/26.2 | 25.2/25.2/24.1 | 25.2/25.2/25.5 |
| 19:33:37–19:34:07 | 1,466 | 931 | 0.63 | 7,128 | 24.5 | 1.12 | 24.6/24.6/24.0 | 23.5/23.5/26.2 | 26.2/26.2/24.2 | 25.7/25.7/25.6 |
| 19:34:07–19:34:37 | 1,429 | 971 | 0.68 | 5,106 | 23.5 | 1.10 | 24.6/24.6/23.8 | 25.2/25.2/25.5 | 24.6/24.6/24.5 | 25.6/25.6/26.2 |
| 19:34:37–19:35:07 Stops | 1,303 | 78 | 0.06 | 4,944 | 22.2 | 0.96 | 24.6/24.6/24.4 | 23.4/23.4/23.9 | 24.7/24.7/25.2 | 27.3/27.3/26.5 |
| 19:35:07–19:35:37 Off | 1,397 | 0 | 0.00 | 4,878 | 21.3 | 1.00 | 25.6/25.6/22.9 | 25.5/25.5/25.4 | 23.1/23.1/24.8 | 25.8/25.8/26.8 |
| 19:35:37–19:36:07 Off | 1,642 | 0 | 0.00 | 5,454 | 24.4 | 1.00 | 25.3/25.3/24.7 | 24.1/24.1/23.3 | 25.8/25.8/23.2 | 24.8/24.8/28.8 |
| 19:36:07–19:36:37 Off | 1,539 | 0 | 0.00 | 6,739 | 26.9 | 1.70 | 25.8/25.8/24.6 | 25.0/25.0/25.6 | 24.3/24.3/24.8 | 24.9/24.9/25.0 |
| 19:36:37–19:37:07 Off | 1,361 | 0 | 0.00 | 8,038 | 22.8 | 1.67 | 24.9/24.9/25.0 | 26.0/26.0/25.0 | 24.1/24.2/24.2 | 24.9/24.9/25.8 |
| 19:37:07–19:37:37 Off | 1,309 | 0 | 0.00 | 4,430 | 22.0 | 1.03 | 25.3/25.3/24.3 | 25.1/25.1/26.5 | 24.6/24.6/23.5 | 25.0/25.0/25.7 |
| 19:37:37–19:38:07 Off | 1,444 | 0 | 0.00 | 4,401 | 22.8 | 1.13 | 26.4/26.3/24.2 | 24.0/24.0/26.4 | 24.2/24.2/24.7 | 25.5/25.5/24.7 |
| 19:38:07–19:38:37 Off | 1,600 | 0 | 0.00 | 4,444 | 22.9 | 1.01 | 25.6/25.6/24.9 | 24.5/24.5/24.3 | 24.3/24.3/23.3 | 25.6/25.6/27.5 |
| 19:38:37–19:39:07 Off | 1,350 | 0 | 0.00 | 4,441 | 22.4 | 1.20 | 24.5/24.5/27.7 | 24.6/24.6/23.5 | 24.9/24.9/23.8 | 26.0/25.9/25.0 |
| 19:39:07–19:39:37 Off | 1,421 | 0 | 0.00 | 4,340 | 22.4 | 1.08 | 24.9/24.9/22.6 | 23.4/23.5/25.8 | 25.0/25.0/24.7 | 26.6/26.6/26.9 |
| 19:39:37–19:40:07 Off | 1,420 | 0 | 0.00 | 4,332 | 22.4 | 1.01 | 25.2/25.2/24.2 | 24.1/24.1/23.5 | 25.5/25.5/25.0 | 25.1/25.1/27.2 |
| 19:40:07–19:40:37 Off | 1,440 | 0 | 0.00 | 4,354 | 21.8 | 1.03 | 25.4/25.3/24.7 | 24.1/24.1/24.3 | 25.5/25.5/25.0 | 25.0/25.1/26.1 |
| 19:40:37–19:41:07 Off | 1,494 | 0 | 0.00 | 4,375 | 24.9 | 1.12 | 22.3/22.4/25.1 | 25.0/25.0/26.1 | 26.9/26.9/23.6 | 25.8/25.7/25.2 |
| 19:41:07–19:41:37 Off | 1,485 | 0 | 0.00 | 4,234 | 23.1 | 1.07 | 23.4/23.4/21.1 | 23.2/23.2/24.9 | 28.1/28.0/27.7 | 25.4/25.4/26.4 |
| 19:41:37–19:42:07 Off | 1,263 | 0 | 0.00 | 4,273 | 21.3 | 1.02 | 22.3/22.3/23.3 | 25.1/25.1/22.9 | 23.9/23.9/27.4 | 28.7/28.7/26.5 |
| 19:42:07–19:42:37 Off | 1,454 | 0 | 0.00 | 4,224 | 21.9 | 1.00 | 24.0/24.0/22.2 | 25.9/25.9/25.6 | 25.3/25.3/24.5 | 24.8/24.8/27.7 |
| 19:42:37–19:43:07 Off | 1,488 | 0 | 0.00 | 4,383 | 22.1 | 0.97 | 22.5/22.5/24.4 | 25.4/25.4/25.8 | 26.6/26.6/24.7 | 25.5/25.5/25.0 |
| 19:43:07–19:43:37 Off | 1,552 | 0 | 0.00 | 4,315 | 33.9 | 0.94 | 22.6/22.6/23.1 | 24.4/24.4/24.9 | 25.0/25.0/26.3 | 28.1/28.1/25.7 |
| 19:43:37–19:44:07 Off | 1,609 | 0 | 0.00 | 4,284 | 12.4 | 1.41 | 24.9/24.9/22.1 | 26.4/26.4/27.0 | 24.0/24.0/25.4 | 24.6/24.6/25.5 |
| 19:44:07–19:44:37 Off | 1,310 | 0 | 0.00 | 4,421 | 21.9 | 1.31 | 25.1/25.1/23.8 | 24.8/24.8/25.3 | 25.3/25.3/24.3 | 24.8/24.8/26.6 |
| 19:44:37–19:45:07 Off | 1,506 | 0 | 0.00 | 4,297 | 22.6 | 0.96 | 23.8/23.8/23.1 | 24.1/24.1/26.5 | 25.9/25.9/24.3 | 26.2/26.2/26.2 |
| 19:45:07–19:45:37 Off | 1,240 | 0 | 0.00 | 4,161 | 20.4 | 0.94 | 23.9/23.9/24.3 | 25.7/25.7/23.8 | 25.4/25.4/24.5 | 25.0/25.0/27.3 |
| 19:45:37–19:46:07 Off | 1,385 | 0 | 0.00 | 4,354 | 20.8 | 1.02 | 25.4/25.4/23.1 | 24.4/24.4/27.7 | 25.8/25.7/23.5 | 24.4/24.4/25.6 |
| 19:46:07–19:46:37 Off | 1,495 | 0 | 0.00 | 4,244 | 21.6 | 0.99 | 24.8/24.8/24.5 | 24.6/24.6/22.7 | 24.4/24.4/27.5 | 26.2/26.2/25.3 |
| 19:46:37–19:47:07 Off | 1,249 | 0 | 0.00 | 4,171 | 20.9 | 0.89 | 25.7/25.8/26.2 | 24.3/24.3/24.7 | 23.9/23.9/23.3 | 26.1/26.1/25.8 |
| 19:47:07–19:47:37 Off | 1,221 | 0 | 0.00 | 4,193 | 20.5 | 0.92 | 26.1/26.1/25.7 | 25.8/25.8/24.9 | 27.0/27.0/22.4 | 21.1/21.1/27.1 |
| 19:47:37–19:48:07 Off | 1,516 | 0 | 0.00 | 4,239 | 24.8 | 1.32 | 23.3/23.3/24.6 | 28.2/28.2/25.9 | 24.5/24.4/25.4 | 24.1/24.1/24.1 |
| 19:48:07–19:48:37 Off | 1,112 | 0 | 0.00 | 4,338 | 22.0 | 1.06 | 28.8/28.8/22.8 | 22.4/22.4/27.2 | 23.8/23.8/26.1 | 25.0/25.0/23.9 |
| 19:48:37–19:49:07 Off | 1,445 | 0 | 0.00 | 4,974 | 20.4 | 2.57 | 25.8/25.7/25.2 | 25.1/25.1/25.7 | 24.1/24.2/24.5 | 25.1/25.1/24.5 |
| 19:49:07–19:49:37 Off | 1,315 | 0 | 0.00 | 5,320 | 19.4 | 3.19 | 25.6/25.6/27.0 | 25.0/25.0/25.0 | 24.8/24.8/22.3 | 24.5/24.5/25.7 |
| 19:49:37–19:50:07 Off | 1,287 | 0 | 0.00 | 5,118 | 20.5 | 2.70 | 24.5/24.6/24.9 | 25.7/25.6/25.7 | 25.4/25.4/24.1 | 24.4/24.4/25.3 |
| 19:50:07–19:50:37 Off | 1,124 | 0 | 0.00 | 4,282 | 21.7 | 1.93 | 23.7/23.8/24.2 | 25.2/25.2/26.1 | 25.0/25.1/24.8 | 26.0/26.0/24.9 |
| 19:50:37–19:51:07 Off | 1,242 | 0 | 0.00 | 4,465 | 21.8 | 1.71 | 23.6/23.6/24.6 | 27.0/27.0/25.4 | 23.8/23.8/25.0 | 25.7/25.7/25.0 |
| 19:51:07–19:51:37 Off | 1,145 | 0 | 0.00 | 4,227 | 21.9 | 1.55 | 24.4/24.4/23.6 | 26.0/26.0/27.2 | 24.8/24.8/23.7 | 24.7/24.7/25.5 |
| 19:51:37–19:52:07 Off | 1,022 | 0 | 0.00 | 4,216 | 22.6 | 1.54 | 24.8/24.8/23.1 | 25.1/25.1/27.9 | 24.1/24.2/22.8 | 25.9/25.9/26.2 |
| 19:52:07–19:52:37 Off | 980 | 0 | 0.00 | 4,214 | 21.6 | 1.32 | 24.8/24.8/24.2 | 25.0/25.0/23.5 | 23.9/23.9/26.5 | 26.2/26.2/25.8 |
| 19:52:37–19:52:40 Off | 762 | NV | NV | NV | NV | NV | 25.4/25.4/NV | 22.8/22.9/NV | 28.7/28.7/NV | 23.0/23.0/NV |

### Writes

| Window UTC | Finishes/s | Changes/s | Changes/finish | WAL B/finish | Disk busy s | ms/device write | 4sjgn | qfd8s | wtxqw | wwm78 |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | --- | --- | --- | --- |
| 20:01:38–20:01:49 Off | NV | 0 | NV | NV | 0.1 | 1.47 | 53.2/42.9/21.9 | 19.8/23.7/28.1 | 9.5/12.5/21.9 | 17.4/20.9/28.1 |
| 20:01:49–20:02:19 Off | 13 | 0 | 0.00 | 4,087 | 0.8 | 1.60 | 22.6/21.4/25.4 | 40.7/39.8/29.7 | 15.2/16.4/18.1 | 21.5/22.4/26.8 |
| 20:02:19–20:02:49 Off | 26 | 0 | 0.00 | 3,993 | 1.5 | 1.24 | 29.4/29.5/25.8 | 25.7/26.0/33.5 | 19.7/19.8/17.7 | 25.2/24.7/23.1 |
| 20:02:49–20:03:19 Off | 53 | 0 | 0.00 | 3,996 | 3.1 | 1.03 | 30.6/30.7/25.4 | 25.2/25.2/28.9 | 22.6/22.7/20.6 | 21.5/21.4/25.1 |
| 20:03:19–20:03:49 Off | 108 | 0 | 0.00 | 4,002 | 5.6 | 1.05 | 22.9/23.0/25.7 | 27.1/27.1/27.8 | 26.2/26.2/20.4 | 23.7/23.7/26.1 |
| 20:03:49–20:04:19 Off | 227 | 0 | 0.00 | 4,083 | 10.7 | 1.09 | 26.2/26.2/22.4 | 23.6/23.6/27.3 | 26.2/26.2/24.7 | 24.0/24.0/25.6 |
| 20:04:19–20:04:49 Off | 262 | 0 | 0.00 | 3,798 | 8.8 | 1.06 | 29.5/29.5/24.5 | 22.5/22.5/23.2 | 25.2/25.2/26.9 | 22.8/22.8/25.3 |
| 20:04:49–20:05:19 Off | 3 | 0 | 0.00 | 4,928 | 0.3 | 1.42 | 34.1/33.4/27.3 | 29.1/28.6/20.9 | 20.5/20.8/27.4 | 16.3/17.1/24.4 |
| 20:05:19–20:05:49 Off | 13 | 0 | 0.00 | 4,083 | 0.7 | 1.05 | 24.7/24.6/33.8 | 17.1/18.0/32.3 | 25.4/25.6/21.6 | 32.8/31.8/12.3 |
| 20:05:49–20:06:19 Off | 26 | 0 | 0.00 | 4,048 | 1.2 | 1.01 | 23.8/23.8/22.2 | 19.0/19.7/22.2 | 24.0/24.0/28.4 | 33.2/32.5/27.3 |
| 20:06:19–20:06:49 Off | 53 | 0 | 0.00 | 3,988 | 2.4 | 0.89 | 24.9/24.9/20.1 | 21.4/21.7/21.2 | 28.4/28.1/30.5 | 25.3/25.3/28.1 |
| 20:06:49–20:07:19 Off | 111 | 0 | 0.00 | 4,009 | 4.3 | 0.80 | 27.5/27.4/29.2 | 20.5/20.5/22.4 | 27.5/27.6/25.5 | 24.5/24.6/22.9 |
| 20:07:19–20:07:49 Off | 234 | 0 | 0.00 | 4,057 | 8.3 | 0.82 | 26.4/26.4/29.6 | 21.0/21.0/23.2 | 23.3/23.4/24.7 | 29.2/29.3/22.5 |
| 20:07:49–20:08:19 Off | 503 | 0 | 0.00 | 4,128 | 13.9 | 0.78 | 21.1/21.1/25.5 | 25.0/25.0/22.4 | 29.7/29.7/26.3 | 24.2/24.2/25.8 |
| 20:08:19–20:08:49 Off | 1,021 | 0 | 0.00 | 4,295 | 20.2 | 0.86 | 25.7/25.7/21.4 | 24.2/24.3/28.1 | 22.5/22.5/24.1 | 27.6/27.5/26.5 |
| 20:08:49–20:09:19 Off | 1,787 | 0 | 0.00 | 4,567 | 26.2 | 1.01 | 25.6/25.5/21.3 | 22.8/22.9/27.2 | 24.7/24.7/25.0 | 26.9/26.9/26.5 |
| 20:09:19–20:09:49 Off | 2,364 | 0 | 0.00 | 5,158 | 25.0 | 2.09 | 25.5/25.5/25.6 | 24.8/24.8/23.5 | 25.2/25.2/22.8 | 24.5/24.5/28.1 |
| 20:09:49–20:10:19 Off | 2,272 | 0 | 0.00 | 5,702 | 20.6 | 2.27 | 25.2/25.2/25.7 | 25.1/25.1/24.7 | 25.1/25.1/24.4 | 24.6/24.6/25.3 |
| 20:10:19–20:10:49 Off | 2,448 | 0 | 0.00 | 5,063 | 20.7 | 1.72 | 24.8/24.8/24.8 | 25.0/25.0/25.6 | 25.2/25.2/24.6 | 24.9/24.9/25.0 |
| 20:10:49–20:11:19 Off | 2,365 | 0 | 0.00 | 5,813 | 20.4 | 1.95 | 24.3/24.3/24.1 | 24.7/24.8/25.8 | 25.9/25.9/24.6 | 25.1/25.0/25.5 |
| 20:11:19–20:11:49 Off | 2,456 | 0 | 0.00 | 4,793 | 18.8 | 1.84 | 24.8/24.8/23.4 | 25.0/25.0/25.8 | 25.4/25.4/24.8 | 24.8/24.8/26.1 |
| 20:11:49–20:12:19 Off | 2,335 | 0 | 0.00 | 5,319 | 21.5 | 2.18 | 25.3/25.3/23.5 | 25.3/25.3/26.0 | 25.2/25.2/24.3 | 24.1/24.1/26.2 |
| 20:12:19–20:12:49 Off | 2,359 | 0 | 0.00 | 5,190 | 21.3 | 1.63 | 25.4/25.4/24.6 | 25.3/25.3/25.8 | 25.7/25.6/24.5 | 23.6/23.7/25.1 |
| 20:12:49–20:13:19 Off | 2,284 | 0 | 0.00 | 5,401 | 19.7 | 2.27 | 25.5/25.4/24.5 | 25.0/25.0/25.8 | 25.3/25.3/25.1 | 24.2/24.3/24.6 |
| 20:13:19–20:13:49 Off | 2,333 | 0 | 0.00 | 5,449 | 19.9 | 2.36 | 25.1/25.1/25.1 | 24.5/24.5/25.4 | 25.5/25.5/25.0 | 25.0/25.0/24.5 |
| 20:13:49–20:14:19 Off | 1,690 | 0 | 0.00 | 4,680 | 13.1 | 1.03 | 25.9/26.0/25.1 | 24.0/24.0/24.8 | 26.5/26.4/24.7 | 23.6/23.6/25.4 |
| 20:14:19–20:14:49 Off | 3 | 0 | 0.00 | 4,651 | 1.5 | 2.73 | 30.2/30.9/25.3 | 15.7/16.3/24.5 | 31.5/29.9/24.9 | 22.6/22.9/25.3 |
| 20:14:49–20:15:19 Off | 12 | 0 | 0.00 | 4,243 | 1.1 | 1.60 | 27.2/26.9/12.1 | 31.5/31.2/29.2 | 16.0/16.5/35.9 | 25.4/25.4/22.8 |
| 20:15:19–20:15:49 Off | 26 | 0 | 0.00 | 4,028 | 1.5 | 1.43 | 21.1/21.4/38.4 | 24.7/24.5/20.5 | 28.8/28.4/21.9 | 25.4/25.6/19.2 |
| 20:15:49–20:16:19 Off | 50 | 0 | 0.00 | 4,049 | 2.2 | 0.89 | 23.4/24.1/27.6 | 16.8/17.3/24.6 | 28.6/28.3/23.5 | 31.2/30.4/24.2 |
| 20:16:19–20:16:49 Off | 107 | NV | NV | NV | NV | NV | NV/NV/22.6 | NV/NV/22.4 | NV/NV/25.3 | NV/NV/29.7 |
| 20:16:49–20:17:19 Off | 225 | NV | NV | NV | NV | NV | NV/NV/23.3 | NV/NV/21.3 | NV/NV/28.2 | NV/NV/27.1 |
| 20:17:19–20:17:49 Off | 488 | 0 | 0.00 | 4,145 | 14.6 | 0.93 | NV/NV/24.2 | NV/NV/22.5 | NV/NV/28.0 | NV/NV/25.2 |
| 20:17:49–20:18:19 Off | 963 | 0 | 0.00 | 4,479 | 22.9 | 1.05 | 24.9/24.9/26.3 | 22.5/22.5/23.9 | 26.0/26.0/23.5 | 26.7/26.6/26.3 |
| 20:18:19–20:18:49 Off | 1,171 | 0 | 0.00 | 4,131 | 21.7 | 1.64 | 24.0/24.0/26.0 | 22.3/22.3/22.7 | 26.3/26.4/22.8 | 27.4/27.4/28.4 |
| 20:18:49–20:19:19 Off | 595 | 0 | 0.00 | 4,246 | 16.4 | 1.05 | 23.4/23.5/24.4 | 25.3/25.3/23.3 | 26.0/26.0/23.2 | 25.3/25.3/29.1 |
| 20:19:19–20:19:49 Off | 599 | 0 | 0.00 | 3,977 | 15.0 | 1.30 | 24.2/24.2/26.6 | 25.9/25.9/25.9 | 24.3/24.3/22.3 | 25.7/25.6/25.2 |
| 20:19:49–20:20:19 Off | 695 | 0 | 0.00 | 4,151 | 18.1 | 1.28 | 26.8/26.8/20.8 | 22.9/22.9/28.8 | 23.1/23.1/22.4 | 27.2/27.1/28.0 |
| 20:20:19–20:20:49 Off | 771 | 0 | 0.00 | 4,509 | 19.6 | 1.41 | 24.3/24.3/24.3 | 24.4/24.3/24.1 | 23.6/23.6/22.6 | 27.8/27.7/29.0 |
| 20:20:49–20:21:19 Off | 1,021 | 0 | 0.00 | 4,718 | 20.5 | 1.45 | 25.5/25.4/22.8 | 24.5/24.5/25.6 | 27.0/27.0/23.8 | 23.0/23.1/27.8 |
| 20:21:19–20:21:49 Off | 1,326 | 0 | 0.00 | NV | 29.9 | 1.53 | 25.7/25.6/22.2 | 25.4/25.4/26.5 | 24.3/24.4/25.8 | 24.5/24.6/25.6 |
| 20:21:49–20:22:02 Off | 1,613 | 0 | 0.00 | NV | 4.7 | 2.87 | 26.1/26.0/NV | 25.8/25.8/NV | 23.6/23.7/NV | 24.4/24.4/NV |

## Run 13 and rerun step comparison

Each cell shows workers / replies per second / writes per second / busiest thread as a percent of one core. An asterisk marks a thread at or above 80% before rounding. The burst and step numbers refer to the same bench schedule. Worker counts and capture state can differ between runs. Run 14 replies/s, writes/s and busiest thread are NV for every corresponding step. (F and NV, `/var/tmp/wamn-bench/run13/*/report.json` and `/var/tmp/wamn-bench/run13r/*/report.json`)

| Burst.step | Mixed run 13 | Mixed rerun | Writes run 13 | Writes rerun |
| --- | ---: | ---: | ---: | ---: |
| 1.1 | 1 / 10.97 / 5.50 / 0.9% | 1 / 10.97 / 5.50 / 0.6% | 1 / 11.37 / 11.37 / 0.7% | 1 / 9.73 / 9.73 / 0.6% |
| 1.2 | 2 / 23.20 / 11.60 / 1.8% | 2 / 22.20 / 11.07 / 1.3% | 2 / 22.57 / 22.57 / 1.3% | 2 / 20.13 / 20.13 / 1.1% |
| 1.3 | 4 / 45.20 / 22.57 / 3.5% | 4 / 44.87 / 22.43 / 2.5% | 4 / 44.80 / 44.80 / 2.5% | 4 / 41.53 / 41.53 / 2.3% |
| 1.4 | 8 / 91.83 / 45.97 / 6.8% | 8 / 90.40 / 45.20 / 4.6% | 8 / 89.53 / 89.53 / 4.7% | 8 / 85.10 / 85.10 / 4.4% |
| 1.5 | 16 / 212.00 / 105.93 / 13.2% | 16 / 199.73 / 99.87 / 8.9% | 16 / 224.47 / 224.47 / 9.7% | 16 / 175.90 / 175.90 / 7.9% |
| 1.6 | 32 / 445.38 / 222.76 / 23.6% | 32 / 421.20 / 210.72 / 16.0% | 32 / 425.87 / 425.87 / 13.0% | 32 / 390.85 / 390.85 / 15.4% |
| 2.1 | 1 / 11.40 / 5.70 / 0.9% | 1 / 10.40 / 5.17 / 0.6% | 1 / 10.27 / 10.27 / 0.6% | 1 / 10.33 / 10.33 / 0.6% |
| 2.2 | 2 / 22.67 / 11.33 / 1.9% | 2 / 22.33 / 11.17 / 1.3% | 2 / 21.13 / 21.13 / 1.1% | 2 / 21.30 / 21.30 / 1.2% |
| 2.3 | 4 / 47.20 / 23.57 / 3.4% | 4 / 45.27 / 22.67 / 2.4% | 4 / 43.37 / 43.37 / 2.3% | 4 / 42.63 / 42.63 / 2.4% |
| 2.4 | 8 / 92.90 / 46.47 / 6.0% | 8 / 90.97 / 45.47 / 4.3% | 8 / 86.30 / 86.30 / 4.1% | 8 / 86.27 / 86.27 / 4.3% |
| 2.5 | 16 / 220.67 / 110.33 / 10.3% | 16 / 198.97 / 99.43 / 8.3% | 16 / 221.57 / 221.57 / 8.4% | 16 / 182.83 / 182.83 / 8.1% |
| 2.6 | 32 / 451.47 / 225.70 / 14.6% | 32 / 427.37 / 213.60 / 15.6% | 32 / 412.60 / 412.60 / 14.4% | 32 / 396.63 / 396.63 / 15.4% |
| 2.7 | 64 / 895.03 / 447.53 / 28.0% | 64 / 898.70 / 449.60 / 29.9% | 64 / 815.63 / 815.63 / 26.2% | 64 / 813.97 / 813.97 / 28.7% |
| 2.8 | 128 / 1,704.37 / 852.27 / 66.0% | 128 / 1,750.30 / 875.00 / 57.5% | 128 / 1,559.13 / 1,559.13 / 50.8% | 128 / 1,267.33 / 1,267.33 / 43.0% |
| 2.9 | 256 / 2,941.13 / 1,470.77 / 93.8%\* | 256 / 1,961.37 / 979.97 / 63.3% | 256 / 1,864.57 / 1,864.57 / 61.5% | 256 / 1,087.30 / 1,087.30 / 35.1% |
| 2.10 | 501 / 2,829.50 / 1,411.37 / 94.4%\* | 501 / 2,044.40 / 1,020.63 / 66.9% | 501 / 1,800.17 / 1,800.17 / 55.1% | 501 / 1,057.10 / 1,044.77 / 34.8% |
| 2.11 | 501 / 2,732.80 / 1,364.40 / 88.7%\* | 501 / 2,087.03 / 1,042.30 / 67.7% | 501 / 1,534.23 / 1,523.03 / 44.7% | 128 / 1,256.13 / 1,256.13 / 42.2% |
| 2.12 | 256 / 2,579.73 / 1,288.80 / 89.0%\* | 256 / 2,357.20 / 1,178.60 / 77.7% | 501 / 1,340.80 / 1,335.10 / 39.1% | 128 / 1,365.90 / 1,365.90 / 50.5% |
| 2.13 | 256 / 2,287.17 / 1,144.77 / 85.9%\* | 256 / 2,399.03 / 1,199.60 / 78.9% | 501 / 1,322.73 / 1,316.43 / 35.8% | 128 / 1,450.00 / 1,450.00 / 50.6% |
| 2.14 | 256 / 2,236.93 / 1,118.07 / 91.9%\* | 256 / 2,355.77 / 1,177.93 / 79.0% | 501 / 1,751.70 / 1,736.73 / 51.8% | 128 / 1,290.10 / 1,290.10 / 42.2% |
| 2.15 | 256 / 2,821.40 / 1,411.57 / 80.9%\* | 256 / 2,347.60 / 1,173.53 / 77.5% | 501 / 1,431.13 / 1,430.37 / 42.2% | 128 / 1,146.07 / 1,146.07 / 36.7% |
| 2.16 | 256 / 2,852.77 / 1,425.60 / 95.8%\* | 256 / 2,375.00 / 1,187.90 / 79.0% | 501 / 1,318.93 / 1,304.57 / 35.7% | 128 / 1,440.13 / 1,440.13 / 49.2% |
| 2.17 | 256 / 3,090.60 / 1,545.33 / 95.9%\* | 256 / 2,296.50 / 1,147.90 / 76.1% | 501 / 1,375.17 / 1,365.00 / 41.5% | 128 / 1,423.37 / 1,423.37 / 48.2% |
| 2.18 | 256 / 3,112.78 / 1,556.94 / 89.8%\* | 256 / 2,351.99 / 1,176.51 / 77.5% | 501 / 1,254.90 / 1,238.20 / 35.7% | 128 / 1,218.42 / 1,218.42 / 38.8% |
| 3.1 | 1 / 10.20 / 5.10 / 0.7% | 1 / 11.03 / 5.53 / 0.7% | 1 / 9.93 / 9.93 / 0.6% | 1 / 9.17 / 9.17 / 0.6% |
| 3.2 | 2 / 21.83 / 10.90 / 1.3% | 2 / 21.50 / 10.70 / 1.2% | 2 / 21.53 / 21.53 / 1.2% | 2 / 20.07 / 20.07 / 1.1% |
| 3.3 | 4 / 43.97 / 22.03 / 2.8% | 4 / 44.67 / 22.37 / 2.4% | 4 / 44.07 / 44.07 / 2.5% | 4 / 39.87 / 39.87 / 2.3% |
| 3.4 | 8 / 91.07 / 45.50 / 5.2% | 8 / 91.50 / 45.67 / 4.4% | 8 / 90.20 / 90.20 / 4.5% | 8 / 81.77 / 81.77 / 4.2% |
| 3.5 | 16 / 214.47 / 107.30 / 8.9% | 16 / 201.10 / 100.57 / 8.5% | 16 / 227.47 / 227.47 / 10.2% | 16 / 175.77 / 175.77 / 8.1% |
| 3.6 | 32 / 438.50 / 219.13 / 15.6% | 32 / 423.97 / 212.07 / 16.5% | 32 / 415.77 / 415.77 / 13.6% | 32 / 375.63 / 375.63 / 14.8% |
| 3.7 | 64 / 884.27 / 442.17 / 33.9% | 64 / 902.47 / 451.30 / 29.8% | 64 / 879.30 / 879.30 / 22.8% | 64 / 739.33 / 739.33 / 25.9% |
| 3.8 | 128 / 1,814.93 / 907.53 / 57.0% | 128 / 1,714.23 / 856.97 / 56.0% | 128 / 1,525.80 / 1,525.80 / 40.2% | 128 / 1,103.90 / 1,103.90 / 36.3% |
| 3.9 | 256 / 3,137.90 / 1,568.23 / 92.0%\* | 256 / 2,375.27 / 1,187.07 / 79.4% | 256 / 1,750.27 / 1,750.27 / 45.4% | 256 / 1,101.90 / 1,101.90 / 37.4% |
| 3.10 | 501 / 3,210.37 / 1,602.03 / 96.5%\* | 501 / 2,367.40 / 1,181.03 / 78.3% | 501 / 1,452.70 / 1,443.17 / 36.6% | 501 / 1,192.27 / 1,192.27 / 40.9% |
| 3.11 | 501 / 3,329.13 / 1,660.43 / 96.5%\* | 501 / 2,326.57 / 1,160.90 / 76.9% | 501 / 1,241.00 / 1,223.97 / 33.7% | 501 / 1,400.33 / 1,400.33 / 47.8% |
| 3.12 | 256 / 2,553.23 / 1,276.73 / 69.1% | 256 / 2,028.53 / 1,014.33 / 65.0% | 501 / 1,319.63 / 1,296.67 / 34.6% | 501 / 1,224.27 / 1,224.27 / 40.9% |
| 3.13 | 256 / 2,598.13 / 1,299.23 / 79.9% | 256 / 2,001.47 / 1,000.40 / 65.5% | 501 / 1,720.03 / 1,719.07 / 46.1% | 501 / 1,393.97 / 1,393.93 / 47.9% |
| 3.14 | 256 / 2,847.33 / 1,423.20 / 80.0%\* | 256 / 2,353.97 / 1,176.83 / 78.5% | 501 / 1,379.43 / 1,379.43 / 41.1% | 501 / 1,577.30 / 1,577.30 / 54.2% |
| 3.15 | 256 / 2,938.07 / 1,469.43 / 87.2%\* | 256 / 2,358.50 / 1,179.87 / 79.8% | 501 / 1,492.67 / 1,492.67 / 48.5% | 501 / 1,434.23 / 1,434.23 / 50.6% |
| 3.16 | 256 / 2,883.73 / 1,442.17 / 83.1%\* | 256 / 2,388.83 / 1,194.30 / 79.2% | 501 / 1,418.37 / 1,418.37 / 45.0% | 501 / 1,350.80 / 1,350.80 / 46.8% |
| 3.17 | 256 / 2,972.57 / 1,486.07 / 93.0%\* | 256 / 2,392.73 / 1,196.30 / 80.1%\* | 501 / 1,276.80 / 1,269.00 / 40.0% | 501 / 1,499.83 / 1,499.83 / 52.4% |
| 3.18 | 256 / 2,703.70 / 1,351.80 / 85.0%\* | 256 / 2,139.60 / 1,070.10 / 70.1% | 501 / 1,510.27 / 1,499.00 / 43.7% | 501 / 1,467.50 / 1,467.50 / 52.1% |
| 3.19 | 256 / 2,993.93 / 1,497.37 / 88.6%\* | 256 / 2,360.20 / 1,179.53 / 78.7% | 501 / 1,724.03 / 1,724.03 / 51.1% | 501 / 1,475.53 / 1,475.53 / 51.4% |
| 3.20 | 256 / 3,007.10 / 1,503.53 / 93.8%\* | 256 / 2,373.53 / 1,187.27 / 78.5% | 501 / 1,454.47 / 1,442.63 / 42.1% | 501 / 1,448.40 / 1,448.40 / 50.0% |
| 3.21 | 256 / 3,029.23 / 1,513.97 / 85.9%\* | 256 / 2,365.50 / 1,182.20 / 78.6% | 501 / 1,254.07 / 1,235.67 / 33.9% | 501 / 1,398.90 / 1,398.90 / 48.9% |
| 3.22 | 256 / 2,551.70 / 1,276.17 / 81.7%\* | 256 / 2,321.70 / 1,161.07 / 77.0% | 501 / 1,343.53 / 1,334.07 / 36.2% | 501 / 1,055.90 / 1,055.90 / 36.6% |
| 3.23 | 256 / 2,124.13 / 1,061.77 / 76.6% | 256 / 2,316.20 / 1,157.77 / 76.8% | 501 / 1,398.03 / 1,398.03 / 41.3% | 501 / 1,052.17 / 1,052.17 / 36.8% |
| 3.24 | 256 / 2,319.17 / 1,160.37 / 72.6% | 256 / 2,119.03 / 1,060.17 / 69.6% | 501 / 1,334.97 / 1,324.70 / 35.2% | 501 / 1,173.37 / 1,173.37 / 40.6% |
| 3.25 | 256 / 2,884.77 / 1,441.80 / 89.5%\* | 256 / 1,979.33 / 988.67 / 64.7% | 501 / 1,259.23 / 1,257.90 / 33.4% | 501 / 1,231.63 / 1,231.63 / 42.6% |
| 3.26 | 256 / 2,753.97 / 1,377.03 / 93.7%\* | 256 / 1,773.47 / 887.07 / 57.1% | 501 / 1,172.03 / 1,167.13 / 32.0% | 501 / 1,547.10 / 1,547.10 / 55.9% |
| 3.27 | 256 / 2,601.50 / 1,300.63 / 89.6%\* | 256 / 1,936.43 / 968.23 / 64.7% | 501 / 1,240.27 / 1,240.27 / 31.0% | 501 / 1,543.13 / 1,543.13 / 51.7% |
| 3.28 | 256 / 2,544.70 / 1,272.50 / 92.5%\* | 256 / 2,173.30 / 1,086.90 / 71.5% | 501 / 1,490.07 / 1,490.07 / 37.7% | 501 / 1,538.57 / 1,538.53 / 50.7% |
| 3.29 | 256 / 3,050.77 / 1,525.20 / 90.2%\* | 256 / 2,275.00 / 1,137.73 / 75.1% | 501 / 1,714.73 / 1,714.73 / 44.2% | 501 / 1,434.97 / 1,434.93 / 46.7% |
| 3.30 | 256 / 2,050.20 / 1,026.17 / 67.1% | 256 / 2,403.28 / 1,202.11 / 79.8% | 501 / 1,668.20 / 1,668.20 / 43.3% | 501 / 1,217.01 / 1,217.01 / 38.3% |
| 4.1 | 1 / 11.73 / 5.87 / 0.8% | 1 / 11.20 / 5.60 / 0.7% | 1 / 9.60 / 9.60 / 0.6% | 1 / 10.23 / 10.23 / 0.6% |
| 4.2 | 2 / 22.47 / 11.23 / 1.3% | 2 / 22.77 / 11.40 / 1.2% | 2 / 21.63 / 21.63 / 1.1% | 2 / 20.93 / 20.93 / 1.2% |
| 4.3 | 4 / 46.73 / 23.33 / 2.7% | 4 / 44.53 / 22.23 / 2.3% | 4 / 45.17 / 45.17 / 2.4% | 4 / 42.40 / 42.40 / 2.2% |
| 4.4 | 8 / 90.80 / 45.43 / 4.7% | 8 / 90.40 / 45.23 / 4.4% | 8 / 90.53 / 90.53 / 4.7% | 8 / 84.63 / 84.63 / 4.1% |
| 4.5 | 16 / 227.60 / 113.80 / 8.9% | 16 / 193.50 / 96.70 / 7.4% | 16 / 227.50 / 227.50 / 8.7% | 16 / 178.97 / 178.97 / 7.9% |
| 4.6 | 32 / 449.37 / 224.53 / 14.9% | 32 / 416.20 / 208.00 / 16.0% | 32 / 421.00 / 421.00 / 13.6% | 32 / 390.23 / 390.23 / 14.6% |
| 4.7 | 64 / 934.23 / 467.23 / 34.5% | 64 / 881.53 / 440.60 / 31.6% | 64 / 856.37 / 856.37 / 27.1% | 64 / 811.57 / 811.57 / 26.6% |
| 4.8 | 128 / 1,746.40 / 873.37 / 65.6% | 128 / 1,752.37 / 876.33 / 58.1% | 128 / 1,507.13 / 1,507.13 / 53.0% | 128 / 1,470.00 / 1,470.00 / 50.1% |
| 4.9 | 256 / 2,369.77 / 1,184.20 / 88.8%\* | 256 / 2,384.07 / 1,192.03 / 79.8% | 256 / 1,624.93 / 1,624.93 / 62.6% | 256 / 1,521.33 / 1,521.33 / 58.2% |
| 4.10 | 501 / 1,892.07 / 944.23 / 82.1%\* | 501 / 2,310.03 / 1,152.60 / 76.9% | 501 / 1,633.23 / 1,626.57 / 50.3% | 501 / 1,314.20 / 1,314.20 / 44.0% |
| 4.11 | 501 / 2,770.03 / 1,382.27 / 92.3%\* | 501 / 2,300.00 / 1,147.43 / 75.9% | 501 / 1,414.07 / 1,414.07 / 45.5% | 501 / 1,434.80 / 1,434.80 / 36.7% |
| 4.12 | 501 / 2,802.70 / 1,398.07 / 93.4%\* | 256 / 2,317.40 / 1,158.60 / 75.9% | 501 / 1,201.43 / 1,188.97 / 35.3% | 501 / 1,308.43 / 1,308.43 / 46.2% |
| 4.13 | 501 / 2,451.87 / 1,223.50 / 66.8% | 256 / 2,377.97 / 1,188.87 / 79.5% | 501 / 1,302.40 / 1,294.07 / 33.4% | 501 / 1,162.90 / 1,162.90 / 39.3% |
| 4.14 | 501 / 2,493.20 / 1,242.67 / 91.1%\* | 256 / 2,367.73 / 1,184.00 / 78.7% | 501 / 1,289.10 / 1,281.33 / 43.9% | 501 / 1,144.40 / 1,144.40 / 47.1% |
| 4.15 | 501 / 2,577.47 / 1,286.13 / 93.6%\* | 256 / 2,141.53 / 1,070.30 / 70.7% | 501 / 1,245.07 / 1,229.03 / 36.4% | 501 / 1,023.20 / 1,016.03 / 38.4% |
| 4.16 | 501 / 2,561.90 / 1,278.60 / 87.0%\* | 256 / 1,950.60 / 975.30 / 64.6% | 501 / 1,326.60 / 1,314.20 / 39.1% | 501 / 1,044.17 / 1,044.17 / 33.6% |
| 4.17 | 501 / 2,773.40 / 1,384.17 / 96.3%\* | 256 / 2,122.33 / 1,061.03 / 72.2% | 501 / 1,384.40 / 1,368.50 / 50.6% | 501 / 1,020.73 / 1,018.97 / 29.8% |
| 4.18 | 501 / 2,438.93 / 1,216.70 / 92.1%\* | 256 / 2,338.90 / 1,170.40 / 81.6%\* | 501 / 1,321.53 / 1,300.97 / 52.1% | 501 / 1,287.50 / 1,286.47 / 39.0% |
| 4.19 | 501 / 2,662.50 / 1,328.23 / 91.1%\* | 256 / 2,360.50 / 1,180.03 / 82.4%\* | 501 / 1,281.87 / 1,272.87 / 48.5% | 501 / 1,261.40 / 1,261.40 / 31.1% |
| 4.20 | 501 / 1,880.40 / 938.13 / 82.7%\* | 256 / 2,325.33 / 1,162.70 / 83.9%\* | 501 / 1,200.87 / 1,190.47 / 48.6% | 501 / 1,448.43 / 1,448.43 / 36.1% |
| 4.21 | 501 / 2,420.77 / 1,208.60 / 88.3%\* | 256 / 2,185.67 / 1,092.97 / 75.3% | 501 / 1,504.83 / 1,496.67 / 61.1% | 501 / 1,206.80 / 1,206.80 / 31.5% |
| 4.22 | 501 / 2,576.10 / 1,284.30 / 90.9%\* | 256 / 2,214.30 / 1,107.03 / 75.2% | 501 / 1,633.97 / 1,633.97 / 68.6% | 501 / 1,238.00 / 1,238.00 / 35.0% |
| 4.23 | 501 / 2,911.70 / 1,453.80 / 94.4%\* | 256 / 2,362.60 / 1,180.87 / 80.0% | 501 / 1,561.13 / 1,560.07 / 61.7% | 501 / 1,212.17 / 1,212.17 / 44.7% |
| 4.24 | 501 / 2,904.00 / 1,448.33 / 91.4%\* | 256 / 2,325.90 / 1,163.20 / 80.2%\* | 501 / 1,685.90 / 1,681.40 / 65.1% | 501 / 1,099.77 / 1,099.73 / 39.0% |
| 4.25 | 501 / 2,355.33 / 1,175.33 / 61.8% | 256 / 2,353.10 / 1,177.00 / 81.2%\* | 501 / 1,501.60 / 1,501.60 / 53.8% | 501 / 1,138.07 / 1,138.07 / 42.3% |
| 4.26 | 501 / 2,897.83 / 1,445.37 / 88.4%\* | 256 / 2,338.63 / 1,169.03 / 79.5% | 501 / 1,326.93 / 1,308.47 / 48.9% | 501 / 1,270.77 / 1,270.77 / 44.9% |
| 4.27 | 501 / 2,943.60 / 1,469.67 / 89.8%\* | 256 / 2,332.60 / 1,166.40 / 80.1%\* | 501 / 1,213.03 / 1,213.03 / 53.7% | 501 / 1,169.87 / 1,169.83 / 32.2% |
| 4.28 | 501 / 2,952.43 / 1,471.93 / 91.6%\* | 256 / 2,304.70 / 1,152.13 / 78.5% | 501 / 1,071.07 / 1,047.43 / 41.5% | 501 / 1,438.23 / 1,438.23 / 46.2% |
| 4.29 | 501 / 2,622.70 / 1,308.83 / 80.0%\* | 256 / 2,295.30 / 1,147.90 / 79.1% | 501 / 1,470.47 / 1,469.10 / 59.5% | 501 / 1,505.87 / 1,505.87 / 52.5% |
| 4.30 | 501 / 2,973.37 / 1,483.00 / 87.8%\* | 256 / 2,303.97 / 1,151.97 / 79.6% | 501 / 1,673.37 / 1,673.37 / 62.9% | 501 / 1,485.90 / 1,485.90 / 53.5% |
| 4.31 | 501 / 2,811.67 / 1,403.20 / 82.9%\* | 256 / 2,332.90 / 1,166.20 / 81.5%\* | 501 / 1,573.07 / 1,572.53 / 60.6% | 501 / 1,440.63 / 1,440.63 / 51.7% |
| 4.32 | 501 / 2,403.63 / 1,199.53 / 71.2% | 256 / 2,186.37 / 1,092.77 / 72.8% | 501 / 1,636.77 / 1,622.17 / 62.2% | 501 / 1,393.67 / 1,393.67 / 52.6% |
| 4.33 | 501 / 2,852.13 / 1,423.10 / 85.4%\* | 256 / 2,073.97 / 1,038.00 / 70.2% | 501 / 1,368.63 / 1,368.63 / 56.2% | 501 / 1,232.47 / 1,232.47 / 46.8% |
| 4.34 | 501 / 2,814.90 / 1,404.27 / 95.6%\* | 256 / 2,009.53 / 1,004.00 / 69.9% | 501 / 1,222.17 / 1,211.57 / 43.8% | 501 / 1,085.87 / 1,085.87 / 45.6% |
| 4.35 | 501 / 2,582.67 / 1,288.57 / 90.4%\* | 256 / 1,974.87 / 987.70 / 69.4% | 501 / 1,201.87 / 1,169.27 / 39.7% | 501 / 1,073.20 / 1,065.30 / 42.6% |
| 4.36 | 501 / 2,437.13 / 1,215.73 / 88.9%\* | 256 / 2,232.13 / 1,115.73 / 78.3% | 501 / 1,194.10 / 1,184.30 / 36.0% | 501 / 1,150.20 / 1,143.03 / 43.7% |
| 4.37 | 501 / 2,310.03 / 1,153.23 / 92.8%\* | 256 / 2,008.23 / 1,004.27 / 67.4% | 501 / 1,218.83 / 1,213.17 / 42.9% | 501 / 1,513.57 / 1,513.57 / 62.6% |
| 4.38 | 501 / 2,855.93 / 1,424.17 / 94.2%\* | 256 / 2,139.43 / 1,069.90 / 72.2% | 501 / 1,245.47 / 1,227.87 / 49.4% | 501 / 1,514.83 / 1,514.83 / 64.7% |
| 4.39 | 501 / 2,395.27 / 1,195.43 / 70.3% | 256 / 2,136.10 / 1,068.23 / 70.1% | 501 / 1,413.47 / 1,413.47 / 66.6% | 501 / 1,514.17 / 1,514.17 / 55.9% |
| 4.40 | 501 / 2,939.47 / 1,466.10 / 86.7%\* | 256 / 2,069.50 / 1,033.60 / 68.4% | 501 / 1,645.10 / 1,645.10 / 73.1% | 501 / 1,459.13 / 1,459.13 / 40.6% |
| 4.41 | 501 / 2,739.50 / 1,367.17 / 86.1%\* | 256 / 2,274.57 / 1,138.40 / 74.8% | 501 / 1,395.93 / 1,395.93 / 61.5% | 501 / 1,365.33 / 1,365.33 / 49.3% |
| 4.42 | 501 / 2,807.67 / 1,400.87 / 94.7%\* | 256 / 2,254.80 / 1,127.37 / 74.3% | 501 / 1,193.33 / 1,193.33 / 52.0% | 501 / 1,477.27 / 1,477.27 / 54.3% |
| 4.43 | 501 / 2,579.67 / 1,283.97 / 71.8% | 256 / 2,333.17 / 1,166.27 / 78.8% | 501 / 1,066.90 / 1,040.10 / 46.5% | 501 / 1,526.97 / 1,526.97 / 62.4% |
| 4.44 | 501 / 2,420.40 / 1,207.23 / 68.7% | 256 / 2,367.97 / 1,184.10 / 78.7% | 501 / 1,250.37 / 1,243.00 / 53.8% | 501 / 1,546.07 / 1,546.07 / 72.4% |
| 4.45 | 501 / 2,328.43 / 1,162.23 / 60.9% | 256 / 2,066.57 / 1,033.53 / 67.8% | 501 / 1,550.73 / 1,541.43 / 65.0% | 501 / 1,520.20 / 1,520.20 / 58.2% |
| 4.46 | 501 / 2,677.33 / 1,336.07 / 73.5% | 256 / 1,996.87 / 998.07 / 68.0% | 501 / 1,643.17 / 1,637.93 / 67.1% | 501 / 1,467.63 / 1,467.63 / 39.4% |
| 4.47 | 501 / 2,878.87 / 1,435.87 / 78.3% | 256 / 2,314.60 / 1,157.40 / 80.9%\* | 501 / 1,479.83 / 1,461.47 / 55.1% | 501 / 1,122.37 / 1,122.37 / 39.3% |
| 4.48 | 501 / 2,881.33 / 1,436.80 / 85.2%\* | 256 / 2,368.30 / 1,184.43 / 81.4%\* | 501 / 1,613.30 / 1,613.30 / 65.1% | 501 / 1,083.87 / 1,083.87 / 33.9% |
| 4.49 | 501 / 2,539.23 / 1,267.03 / 67.3% | 256 / 2,346.97 / 1,173.27 / 78.8% | 501 / 1,352.27 / 1,349.60 / 59.5% | 501 / 1,119.53 / 1,119.53 / 37.6% |
| 4.50 | 501 / 2,828.90 / 1,405.37 / 83.0%\* | 256 / 2,365.37 / 1,182.87 / 78.8% | 501 / 1,171.67 / 1,171.67 / 51.3% | 501 / 1,102.37 / 1,102.37 / 32.8% |
| 4.51 | 501 / 3,015.83 / 1,504.50 / 94.6%\* | 256 / 2,393.50 / 1,196.60 / 80.1%\* | 501 / 1,212.23 / 1,202.27 / 48.3% | 501 / 1,261.33 / 1,261.33 / 41.5% |
| 4.52 | 501 / 2,661.63 / 1,324.83 / 88.0%\* | 256 / 2,251.77 / 1,126.00 / 74.4% | 501 / 1,310.40 / 1,300.10 / 53.6% | 501 / 1,356.93 / 1,356.93 / 53.3% |
| 4.53 | 501 / 2,351.33 / 1,172.73 / 74.4% | 256 / 2,331.30 / 1,165.57 / 77.9% | 501 / 1,653.40 / 1,653.40 / 62.5% | 501 / 1,243.37 / 1,243.37 / 42.4% |
| 4.54 | 501 / 2,482.50 / 1,238.77 / 82.1%\* | 256 / 2,376.03 / 1,188.00 / 79.6% | 501 / 1,591.00 / 1,591.00 / 58.9% | 501 / 1,408.47 / 1,408.47 / 53.4% |
| 4.55 | 501 / 2,783.43 / 1,389.23 / 89.4%\* | 256 / 2,309.73 / 1,154.67 / 77.3% | 501 / 1,329.40 / 1,322.93 / 51.9% | 501 / 1,533.90 / 1,533.87 / 60.1% |
| 4.56 | 501 / 2,539.13 / 1,266.37 / 81.4%\* | 256 / 2,328.33 / 1,164.13 / 79.3% | 501 / 1,178.13 / 1,172.10 / 45.1% | 501 / 1,415.10 / 1,415.10 / 54.8% |
| 4.57 | 501 / 2,748.97 / 1,370.50 / 85.8%\* | 256 / 2,377.07 / 1,188.73 / 81.8%\* | 501 / 1,132.50 / 1,101.17 / 44.5% | 501 / 1,202.50 / 1,195.93 / 57.5% |
| 4.58 | 501 / 2,892.87 / 1,443.07 / 86.3%\* | 256 / 2,314.50 / 1,157.23 / 80.2%\* | 501 / 1,270.17 / 1,253.83 / 44.8% | 501 / 1,043.80 / 1,042.33 / 39.3% |
| 4.59 | 501 / 2,366.80 / 1,181.50 / 66.7% | 256 / 2,142.73 / 1,071.00 / 72.1% | 501 / 1,272.60 / 1,261.47 / 41.0% | 501 / 1,189.63 / 1,189.63 / 46.0% |
| 4.60 | 501 / 2,409.13 / 1,202.77 / 81.5%\* | 256 / 2,331.86 / 1,166.51 / 77.3% | 501 / 1,325.67 / 1,289.47 / 35.9% | 501 / 1,132.56 / 1,121.32 / 43.6% |
