# Inventory bench on GKE, run 13 rerun

F marks a fact from the evidence. I marks an estimate or interpretation. NV marks a value the evidence cannot establish. All times are UTC on December 11, 2026.

Rerun paths start at `/var/tmp/wamn-bench/run13r/`. Run 13 paths start at `/var/tmp/wamn-bench/run13/`. Root observations come from [the rerun brief](/var/tmp/wamn-rt/brief-r13r.md) and [block AF](/var/tmp/wamn-rt/block-af.txt).

## First lines

- The nodes and the reader both changed. The NATS stores also changed. This rerun is a new baseline. The effect of each change is NV. (F, root observations)
- Mixed stayed `reserved`. Its sampled lag peaked at 88.6 MB and returned to zero. The reader recorded zero restarts and zero occurrences of NATS error `10158`. (F, root observations and `r13b-mixed/sampler/cdc.tsv`)
- Writes lost its replication position at 12:38:01.143Z, in burst 4 step 33. The reader restarted seven times by the end. The cause of the loss is unknown. (F and NV, root observations, `r13b-writes/report.json`, `r13b-writes/sampler/cdc.tsv` and `r13b-writes.driver.txt`)
- Mixed kept pace at 1,177 writes/s for 3.5 minutes. Writes kept pace at 1,365 writes/s for 10.5 minutes before the later loss. A shorter writes interval reached 1,456 writes/s. (I, `*/report.json` and `*/sampler/cdc.tsv`)
- The sampled NATS devices reached at most 4.3% busy time. The available data gives no reason to move from `pd-balanced` to `pd-ssd`. (I, `*/sampler/disk.tsv`)

## Rates and lag

Change data capture (CDC) sends database changes to NATS. Lag is the write-ahead log (WAL) byte count from the reader's confirmed position to the current WAL position. A flat lag here means the samples show no sustained growth across a fixed worker range. Brief increases can occur within that range. The true maximum sustainable rate is NV because the bench used finite steps and writes later lost its position. (I and NV, `*/sampler/cdc.tsv` and `*/report.json`)

The mixed collection window was 10:50:29Z to 11:50:49Z. The writes collection window was 11:52:49Z to 12:52:49Z. The timed writes workload ran from 11:53:09Z to 12:51:40Z. The bench process exited successfully in each run. The capture loss happened during the timed writes workload. (F, root observations, `r13b-*.driver.txt` and `r13b-writes/run.txt`)

| Rerun window | Workers | Minutes | Completed writes/s | Published changes/s (I) | WAL B/write (I) | First / last / peak sampled lag (MB) |
| --- | ---: | ---: | ---: | ---: | ---: | --- |
| Mixed burst 2, steps 12–18 | 256 | 3.5 | 1,177.42 | 3,457.6 | 12,110 | 28.3 / 11.8 / 28.3 |
| Mixed burst 4, steps 12–60 | 256 | 24.5 | 1,125.80 | 3,355.7 | 12,427 | 24.3 / 21.2 / 67.3 |
| Writes burst 3, steps 10–30 | 501 | 10.5 | 1,364.54 | 4,062.2 | 13,390 | 27.4 / 21.5 / 172.7 |
| Writes burst 3, steps 26–30 | 501 | 2.5 | 1,455.55 | 4,182.8 | 12,316 | 9.0 / 21.5 / 39.6 |

Mixed reached its highest full fixed-worker average without lag growth in burst 2. Writes reached that rate in burst 3. After burst 3, writes reached zero lag at 12:21:16Z. The shorter writes stretch at the end of burst 3 kept lag below 40 MB. It demonstrates 1,456 writes/s for 2.5 minutes. (I, `*/report.json` and `*/sampler/cdc.tsv`)

Across the two collections, WAL grew by 37.23 GB for mixed and 48.69 GB for writes. Divide by the completed bench writes to get about 12,405 and 13,661 WAL bytes per write. The writes figure includes WAL after CDC stopped. WAL can also include background work and writes whose replies did not complete. Run 13's recovery-position estimate was about 12,600 bytes/write over a different window. Its per-step WAL bytes/write and pre-loss publish rates are NV. The old sampler lacked WAL positions and stream sequences. (I and NV, `*/report.json`, `*/sampler/cdc.tsv` and [run 13 report](inventory-bench-report-2026-12-11-run13.md#change-capture-fell-behind-f))

## Change capture lost its position

- Mixed started active and `reserved` and stayed that way in all 105 samples. The last two samples showed zero lag. (F, `r13b-mixed/sampler/cdc.tsv`)
- Writes reached 234.4 MB of lag at 12:27:30Z and fell to 2.2 MB at 12:30:58Z. At 12:31:33Z it was `reserved` at 70.9 MB. (F, `r13b-writes/sampler/cdc.tsv`)
- The PostgreSQL process that sends WAL reported `WalSenderWaitForWal` around 12:31Z to 12:32Z. It had sent the available WAL in those samples. Later samples included `IO/WalRead`. WAL lag at 12:31:33Z shows that confirmation was behind at that sample. (F, `r13b-writes/activity.tsv`, `r13b-writes/sampler/cdc.tsv` and root observations)
- At 12:38:01.143Z, PostgreSQL logged “invalidating obsolete replication slot” after “terminating process ... to release replication slot”. The server's retention limit for the slot was 1 GB (`max_slot_wal_keep_size`). The reader then logged `CDC_SLOT_INVALIDATED` and `CDC_CAPTURE_GAP` with `wal_removed` as it restarted. (F, root observations)
- The sampler's command inside `wamn-nats-0` hung for about 16 minutes. Root killed it at 12:47Z. The next CDC row, at 12:48:18Z, showed `lost`, inactive, 11.87 GB of lag and six restarts. The stream sequence stayed fixed in every later sample. The driver recorded seven restarts by the end. (F, root observations, `r13b-writes/sampler.err`, `r13b-writes/sampler/cdc.tsv` and `r13b-writes.driver.txt`)
- WAL grew by 18,345,344,120 bytes from 12:31:33Z through 12:48:18Z. Over 1,005 seconds that was 18.25 MB/s (17.41 MiB/s), or about 13,887 bytes per completed write. The stream advanced by 1,426,686 changes across the gap. The samples cannot show when individual changes arrived or how fast WAL grew before invalidation alone. (F, I and NV, `r13b-writes/sampler/cdc.tsv` and `r13b-writes/report.json`)
- At 12:48:18Z, the last confirmed WAL position was 6.55 GB ahead of its 12:31:33Z value. Subtract the sampled lag from the current WAL position at each end of the sampler gap to get that advance. The recovery log places the last valid change's commit about 21 seconds before invalidation. (F, `r13b-writes/sampler/cdc.tsv`, `cdc-recover/recover.txt` and [recovery guide](backup-and-recovery.md#recover-a-lost-cdc-slot))
- The cause of the loss is unknown. A later confirmation stall fits the evidence. PostgreSQL uses `restart_lsn` to track the earliest WAL the slot can still need. An open transaction can also hold `restart_lsn` more than 1 GB behind while confirmations advance. The sampler did not record `restart_lsn`, so it cannot distinguish these cases. (I and NV, [brief addendum](/var/tmp/wamn-rt/brief-r13r.md#addendum-after-the-report-root-1255z), `r13b-writes/sampler/cdc.tsv` and `wamn-faeo7`)
- Root found no NATS warnings in that window. The reader logs from before the first restart are missing from Cloud Logging and the saved pod logs. The record lacks publish attempts, acknowledgement results, retry times and PostgreSQL confirmation times for the failure window. (F and NV, root observations and `wamn-s0mwx`)
- The mixed `10158` count is zero. Writes recorded zero in the available samples. The full writes count is NV because the missing reader logs cover the first failure and restarts. (F and NV, root observations and `*/sampler/cdc.tsv`)
- The owner approved recovery after the rerun. `recover-capture-gap` (`op-87fae0c2`) succeeded at 12:54:26Z. The gap spans 15.86 GB of WAL. `close-capture-gap` (`op-b4d87507`) succeeded at 12:54:50Z. At 12:54:51Z the reader was 1/1 Running and the new slot was active and `reserved`. Application data resynchronization is NV because the log has no evidence of that work. (F and NV, [brief addendum](/var/tmp/wamn-rt/brief-r13r.md#addendum-after-the-report-root-1255z), `cdc-recover/recover.txt` and `wamn-faeo7`)

## WAL write wait against run 13

PostgreSQL activity showed active project backends in `LWLock/WALWrite` about every five seconds. Each backend is a database process. The table shows the count, mean waiting backends per sample, and estimated backend-seconds. Multiply the count by five for that estimate. Concurrent waits add together. Exact wait time is NV because `activity.tsv` samples state. The saved `snap.tsv` files track statements and give no wait durations. (F, I and NV, both runs' `*/activity.tsv` and `*/snap.tsv`)

| Mix and window | Run | Capture state | Burst.step range | Samples | WALWrite observations | Mean waiting | Approx. backend-seconds | IO/WalSync observations |
| --- | --- | --- | --- | ---: | ---: | ---: | ---: | ---: |
| Mixed peak | 13 | Stopped | 3.11 | 6 | 18 | 3.00 | 90 | 3 |
| Mixed peak | 13r | Active | 3.30 | 6 | 13 | 2.17 | 65 | 5 |
| Mixed final hold | 13 | Stopped | 4.14–4.60 | 282 | 4,659 | 16.52 | 23,295 | 215 |
| Mixed final hold | 13r | Active | 4.12–4.60 | 294 | 2,431 | 8.27 | 12,155 | 224 |
| Writes peak | 13 | Stopped | 2.9 | 6 | 249 | 41.50 | 1,245 | 6 |
| Writes peak | 13r | Active | 3.14 | 6 | 140 | 23.33 | 700 | 5 |
| Writes final 42 steps | 13 | Stopped | 4.19–4.60 | 252 | 8,682 | 34.45 | 43,410 | 180 |
| Writes final 42 steps | 13r | Active, then stopped | 4.19–4.60 | 252 | 7,255 | 28.79 | 36,275 | 206 |

Mean WAL write lock waiters fell about 50% in the mixed hold and 16% in the last 42 writes steps. Rates and capture state also differed. The final writes window in the rerun includes the loss. `IO/WalSync` counts samples waiting for WAL to reach durable storage. The WAL write lock counts do not give disk latency. (I, both runs' `*/activity.tsv` and `*/report.json`, rerun `*/sampler/cdc.tsv` and [run 13 report](inventory-bench-report-2026-12-11-run13.md#database-waits-and-guest-connection-wait-f))

Database storage limited WAL writes at full load in the writes rerun. In the 35 seconds to 12:11:59Z, the database disk was 96.8% busy and averaged 8.5 ms per write. At light load, the interval ending at 11:53:22Z averaged 1.0 ms per write. The database node reported 84% CPU near the full-load disk sample. Across the writes rerun, `activity.tsv` recorded 818 rows for `LWLock/WALWrite` and 458 for `IO/WalSync`. (F and I, `r13b-writes/sampler/disk.tsv`, `r13b-writes/top-nodes.txt`, `r13b-writes/activity.tsv` and [brief addendum](/var/tmp/wamn-rt/brief-r13r.md#addendum-after-the-report-root-1255z))

## CPU per reply and node peaks

CPU per reply divides each pool's mean sampled millicores by the completed reply rate. A millicore is one thousandth of a CPU core. This gives CPU milliseconds per reply. Each pool includes all its nodes and their system work. The previous report's per-pod values cover fewer processes. Kubernetes can repeat a sample or report CPU from before the step. (I, both runs' `*/top-nodes.txt`, `*/placement.txt` and `*/report.json`, rerun `*/sampler/cdc.tsv` and [run 13 report](inventory-bench-report-2026-12-11-run13.md#cpu-per-reply-i))

| Mix and window | Run | Capture state | Workers | Replies/s | Writes/s | Database CPU ms/reply | Host CPU ms/reply | Platform CPU ms/reply |
| --- | --- | --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Mixed peak | 13 | Stopped | 501 | 3,329.13 | 1,660.43 | 1.66 | 1.88 | 0.71 |
| Mixed peak | 13r | Active | 256 | 2,403.28 | 1,202.11 | 2.86 | 3.10 | 2.05 |
| Mixed final hold | 13 | Stopped | 501 | 2,644.26 | 1,319.01 | 1.76 | 2.04 | 0.83 |
| Mixed final hold | 13r | Active | 256 | 2,251.60 | 1,125.80 | 3.14 | 3.32 | 2.32 |
| Writes peak | 13 | Stopped | 256 | 1,864.57 | 1,864.57 | 2.15 | 1.69 | 0.78 |
| Writes peak | 13r | Active | 501 | 1,577.30 | 1,577.30 | 4.26 | 3.37 | 3.25 |
| Writes final 42 steps | 13 | Stopped | 501 | 1,377.07 | 1,368.36 | 2.76 | 2.24 | 1.20 |
| Writes final 42 steps | 13r | Active, then stopped | 501 | 1,308.79 | 1,307.97 | 4.61 | 3.83 | 2.41 |

| Pool | Run 13 node suffix | Mixed peak | Writes peak | Rerun node suffix | Mixed peak | Writes peak |
| --- | --- | ---: | ---: | --- | ---: | ---: |
| Database | lpf3 | 78% | 83% | f961 | 94% | 92% |
| Host | f86c | 85% | 48% | 31c8 | 100% | 70% |
| Host | l8j2 | 81% | 50% | 71qh | 101% | 78% |
| Platform | 6dng | 34% | 14% | 6f8z | 49% | 46% |
| Platform | 7r3s | 38% | 19% | 8l8x | 42% | 40% |
| Platform | zvgw | 28% | 17% | qvtj | 58% | 60% |

The node table uses the highest reported CPU percentage for each node in each collection. Kubernetes reported 101% on mixed host 71qh. The rows group nodes by pool. (F, both runs' `*/top-nodes.txt` and `*/placement.txt`)

The busiest client thread reached 83.9% of one core in mixed, with 13 steps at or above 80%. In writes it reached 72.4%, with zero such steps. Run 13 reached 96.5% in mixed and 73.1% in writes. The independent `vmstat` samples reached 62% user plus system CPU in mixed and 80% in writes across the client machine. Run 13 reached 91% and 85%. (F, both runs' `*/report.json` and `*/bench-machine-vmstat.txt`)

## Storage

IOPS counts reads or writes per second. The tables give Google's published limits for zonal disks. Size limits use the disk alone. The node shares its baseline across attached disks of the same type. The lower of the size limit and machine limit applies under these assumptions. (F, [Google Cloud Persistent Disk performance](https://docs.cloud.google.com/compute/docs/disks/performance))

| Disk size and location | Disk type | Read / write IOPS from size | Read / write MiB/s from size |
| --- | --- | ---: | ---: |
| 20 GiB, each NATS member | `pd-balanced` | 3,120 / 3,120 | 145.6 / 145.6 |
| 20 GiB, each NATS member before the move | `pd-standard` | 15 / 30 | 2.4 / 2.4 |
| 50 GiB, database | `pd-balanced` | 3,300 / 3,300 | 154 / 154 |
| 50 GiB, database size for comparison | `pd-standard` | 37.5 / 75 | 6 / 6 |

| Node type | Disk type | Read / write IOPS per node | Read / write MiB/s per node |
| --- | --- | ---: | ---: |
| `e2-standard-4`, host and platform | `pd-balanced` | 15,000 / 15,000 | 240 / 240 |
| `e2-standard-4`, host and platform | `pd-standard` | 3,000 / 15,000 | 240 / 240 |
| `e2-standard-8`, database | `pd-balanced` | 15,000 / 15,000 | 800 / 800 |
| `e2-standard-8`, database | `pd-standard` | 5,000 / 15,000 | 800 / 400 |

- In valid sampler intervals, the highest NATS device write rates were about 42 writes/s and 8.2 MiB/s. Peak busy time was 3.9% in mixed and 4.3% in writes. The largest summed write time was 0.89 seconds per elapsed second. (I, `*/sampler/disk.tsv`)
- The data shows no need for `pd-ssd` at this load. The rerun used SSD-backed `pd-balanced`. Sampled writes exceeded the published `pd-standard` size estimate. Run 13 had no matching disk counters, so whether the old class could sustain this load is NV. Storage behavior during the sampler gap is also NV. (I and NV, `*/sampler/disk.tsv` and [Google Cloud Persistent Disk performance](https://docs.cloud.google.com/compute/docs/disks/performance#choose_a_persistent_disk_type))
- Run 13 disk IOPS, throughput and busy time at its best all-writes step (2.9, 1,864.57 writes/s) are NV. The benchmark account lacks Cloud Monitoring access and the saved run has no disk counters. File occupancy is a different measure. The rerun guard reported 42% to 56% database volume use in mixed and 56% to 73% in writes. (F and NV, root observations, run 13 `r13b-writes/report.json` and rerun `*/guard.tsv`)

## Decisions

- Root changed all pools in place while the nightly guard left them empty. This kept their names, labels and taints and avoided moving pods. The database used one `e2-standard-8` node. The host used two `e2-standard-4` nodes, and the platform used three `e2-standard-4` nodes. The rerun used two host pods and the same bench mixes. (F, root observations, `wamn-n4djy` and `*/placement.txt`)
- The owner chose to publish ahead in reader 0.1.157 to reduce time spent waiting for broker replies. The 256-event limit bounds memory. The reader confirms a transaction only after its events and all earlier events settle. Every publish sends an expected last sequence. After a refusal the reader reads stream information and resends in order from the first unsettled event. Its grant allows stream information for its own project. (F, root observations, `wamn-8f6el`, commits `a4bf0e37d` and `620952165`)
- The owner chose to stop capture when an acknowledgement gives a wrong sequence, so the reader cannot confirm past it. NATS error `10158` gets up to five retries so a temporary refusal can clear. Consecutive refusals give 15.5 seconds of backoff, plus request time. If the retries run out, the reader stops and records the same capture-gap report. (F, root observations, block AF and [reader recovery guide](backup-and-recovery.md))
- In round 5, root kept crash and rollout recovery at the last confirmed position. An outage with no stored publish stays a stall. The reader saves a stop marker for a wrong sequence or exhausted `10158` retries. The team recorded duplicates after the 120-second duplicate window in `wamn-8cqa6`. (F, `wamn-8f6el` and [round 5 notes](/var/tmp/wamn-rt/report-cr-r5.md))
- In round 6, root required the reader to save the marker before it releases the slot. A replacement reads the marker after it acquires the slot. Root required the marker store, preserved reply handling during shutdown and recorded long-transaction duplicates on `wamn-8cqa6`. The next round refined the replay size rule. (F, `wamn-8f6el` and [round 6 notes](/var/tmp/wamn-rt/report-cr-r6.md))
- In round 7, the reader kept answering PostgreSQL at its last confirmed position while saving the stop. It inspected pending replies on replication failure and gave a wrong sequence priority. It trimmed oversized replay events before deciding whether it needed a duplicate-only request. This let valid trimmed events publish. (F, [round 7 notes](/var/tmp/wamn-rt/report-cr-r7.md))
- In round 8, the reader ended its session when it detected a PostgreSQL disconnect. A replacement checks the stop marker after it acquires the replication slot. Every drain error checked pending replies for a wrong sequence. Root merged with three P1 findings (`wamn-v6ybm`, `wamn-mesgc`, `wamn-xmzsc`) and one P2 finding (`wamn-u0vr2`) filed. (F, `wamn-8f6el`, [round 8 notes](/var/tmp/wamn-rt/report-cr-r8.md) and [round 8 review](/var/tmp/wamn-rt/review-change-reader-8.md))

  While the reader retries a NATS request, it can miss a PostgreSQL disconnect. A replacement can acquire the slot and save a stop marker. The old reader can then resume publishing without seeing the stop. (F, `wamn-v6ybm`, `crates/event/src/reader.rs` at `a4bf0e37d`)

  If PostgreSQL disconnects during a stop marker write, a replacement can acquire the slot and see no saved stop. The replacement can start publishing before the first reader saves the marker. (F, `wamn-mesgc`, `services/cdc-reader/src/lib.rs` at `a4bf0e37d`)

  Whether either race occurred during the rerun is NV. The missing logs and samples leave that interval unresolved. ([Capture loss evidence](#change-capture-lost-its-position))

  Replay can check up to 256 event IDs at once. If the reader loses acknowledgements for all 256 stored events, it retries them one at a time. For each event, it requests stream information and then checks whether NATS still remembers the ID. At an illustrative 250 ms per request, the two requests per event take 128 seconds for the batch. That exceeds the 120-second duplicate window, so even an immediate restart can require manual recovery. (F and I, [round 8 notes](/var/tmp/wamn-rt/report-cr-r8.md) and [round 8 review](/var/tmp/wamn-rt/review-change-reader-8.md))
- The owner limited the storage change to the three 20 GiB NATS stores and chose `pd-balanced` (`standard-rwo`). The database kept its 50 GiB `pd-balanced` volume. Root moved one NATS member at a time from 10:45:48Z to 10:48:40Z to keep two members Ready. After each move, the stream matched the baseline of 241,158 messages and last sequence 5,715,118. Root set the old volumes to `Retain` to preserve them. (F, root observations, `wamn-hf2pd` and [move record](/var/tmp/wamn-rt/nats-disk/move.txt))
- The install file still sets NATS to `OnDelete` for the one-member-at-a-time move. Restoring `RollingUpdate` requires one more deploy of the same release. (F, root observations and [install file](/var/tmp/wamn-b2/install/platform-gcp.yaml))

## Per-step results

Writes/s counts completed bench writes. The busiest thread column shows the share of one core. An asterisk marks at least 80% before rounding. Each step sends for 30 seconds. The last step in a burst can also include time to finish pending replies. (F, `*/run.txt` and `*/report.json`)

The change rate uses the increase in the stream's last sequence per second. WAL B/write uses the increase in the WAL position divided by completed writes. The estimates interpolate cumulative samples to the step boundaries. They assume a steady rate between samples. Normal samples were about 34 seconds apart, with up to 55 seconds in mixed. The method can shift work between adjacent steps, especially at load changes. (I, `*/report.json` and `*/sampler/cdc.tsv`)

Each disk cell gives estimated write seconds / busy seconds for that device in the step. Write time adds time for concurrent requests. Busy time counts time with I/O in progress. The sampler used the same timestamp for sequential reads. Some database busy-time estimates exceed the step length because actual read times differed from those timestamps. Exact device utilization per step is NV. (I and NV, `*/sampler/disk.tsv` and [Linux kernel disk statistics](https://cdn.kernel.org/doc/html/latest/admin-guide/iostats.html))

Writes steps 4.20–4.54 overlap the CDC sampler gap. Their change rate and WAL bytes/write are NV. Disk estimates are also NV in step 4.19. The sampler missed the first disk read at 12:31:33Z and stamped later reads with that earlier time. Disk readings resume with usable step coverage at 4.55. (NV, `r13b-writes/sampler.err` and `r13b-writes/sampler/*.tsv`)

### r13b-mixed

| Burst.step | Start UTC | Workers | Writes/s | Changes/s (I) | WAL B/write (I) | Busiest thread | NATS 0 (s) | NATS 1 (s) | NATS 2 (s) | Database (s) |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 1.1 | 10:50:49 | 1 | 5.50 | 17.4 | 12,121 | 0.6% | 0.05 / 0.02 | 0.02 / 0.01 | 0.04 / 0.01 | 0.24 / 0.57 |
| 1.2 | 10:51:19 | 2 | 11.07 | 39.0 | 12,328 | 1.3% | 0.07 / 0.02 | 0.05 / 0.02 | 0.07 / 0.03 | 0.47 / 0.97 |
| 1.3 | 10:51:49 | 4 | 22.43 | 78.0 | 11,632 | 2.5% | 0.12 / 0.03 | 0.08 / 0.03 | 0.12 / 0.06 | 0.84 / 1.66 |
| 1.4 | 10:52:19 | 8 | 45.20 | 157.8 | 11,576 | 4.6% | 0.19 / 0.07 | 0.15 / 0.04 | 0.14 / 0.10 | 1.56 / 2.90 |
| 1.5 | 10:52:49 | 16 | 99.87 | 313.7 | 10,336 | 8.9% | 0.20 / 0.13 | 0.25 / 0.04 | 0.13 / 0.09 | 3.33 / 4.69 |
| 1.6 | 10:53:19 | 32 | 210.72 | 568.4 | 8,730 | 16.0% | 0.17 / 0.10 | 0.26 / 0.05 | 0.31 / 0.15 | 8.50 / 7.01 |
| 2.1 | 10:54:19 | 1 | 5.17 | 18.7 | 11,687 | 0.6% | 0.05 / 0.02 | 0.06 / 0.02 | 0.06 / 0.02 | 3.14 / 0.45 |
| 2.2 | 10:54:49 | 2 | 11.17 | 38.6 | 13,168 | 1.3% | 0.10 / 0.03 | 0.07 / 0.02 | 0.05 / 0.02 | 1.12 / 0.81 |
| 2.3 | 10:55:19 | 4 | 22.67 | 78.6 | 12,197 | 2.4% | 0.09 / 0.03 | 0.12 / 0.03 | 0.10 / 0.03 | 1.96 / 1.49 |
| 2.4 | 10:55:49 | 8 | 45.47 | 166.4 | 12,406 | 4.3% | 0.08 / 0.04 | 0.11 / 0.03 | 0.14 / 0.07 | 3.19 / 2.78 |
| 2.5 | 10:56:19 | 16 | 99.43 | 359.1 | 11,914 | 8.3% | 0.12 / 0.08 | 0.29 / 0.07 | 0.19 / 0.10 | 6.08 / 5.12 |
| 2.6 | 10:56:49 | 32 | 213.60 | 753.0 | 11,249 | 15.6% | 0.56 / 0.14 | 0.37 / 0.09 | 0.31 / 0.14 | 15.37 / 9.01 |
| 2.7 | 10:57:19 | 64 | 449.60 | 1,475.0 | 10,027 | 29.9% | 1.00 / 0.17 | 5.15 / 0.21 | 1.76 / 0.28 | 34.78 / 14.26 |
| 2.8 | 10:57:49 | 128 | 875.00 | 2,398.2 | 8,802 | 57.5% | 2.87 / 0.24 | 15.85 / 0.56 | 5.53 / 0.50 | 87.35 / 20.06 |
| 2.9 | 10:58:19 | 256 | 979.97 | 2,920.1 | 12,921 | 63.3% | 15.20 / 0.92 | 8.22 / 0.49 | 8.54 / 0.49 | 255.09 / 27.59 |
| 2.10 | 10:58:49 | 501 | 1,020.63 | 3,192.8 | 19,949 | 66.9% | 6.90 / 0.55 | 4.44 / 0.40 | 14.64 / 0.50 | 315.83 / 30.08 |
| 2.11 | 10:59:19 | 501 | 1,042.30 | 3,189.5 | 17,733 | 67.7% | 5.66 / 0.43 | 7.18 / 0.62 | 6.94 / 0.67 | 157.29 / 23.90 |
| 2.12 | 10:59:49 | 256 | 1,178.60 | 3,371.3 | 13,777 | 77.7% | 8.28 / 0.67 | 21.53 / 0.79 | 5.64 / 0.63 | 95.69 / 22.15 |
| 2.13 | 11:00:19 | 256 | 1,199.60 | 3,571.1 | 11,268 | 78.9% | 11.55 / 0.59 | 13.04 / 0.66 | 6.38 / 0.57 | 75.11 / 21.72 |
| 2.14 | 11:00:49 | 256 | 1,177.93 | 3,588.6 | 12,186 | 79.0% | 13.33 / 0.55 | 4.28 / 0.49 | 9.56 / 0.68 | 82.44 / 21.85 |
| 2.15 | 11:01:19 | 256 | 1,173.53 | 3,509.2 | 13,118 | 77.5% | 11.45 / 0.66 | 5.94 / 0.50 | 9.49 / 0.72 | 88.68 / 22.01 |
| 2.16 | 11:01:49 | 256 | 1,187.90 | 3,535.7 | 10,984 | 79.0% | 7.58 / 0.71 | 7.99 / 0.65 | 3.28 / 0.49 | 79.57 / 22.07 |
| 2.17 | 11:02:19 | 256 | 1,147.90 | 3,486.2 | 14,942 | 76.1% | 8.64 / 0.75 | 4.76 / 0.53 | 4.11 / 0.54 | 96.96 / 22.18 |
| 2.18 | 11:02:49 | 256 | 1,176.51 | 3,141.9 | 8,606 | 77.5% | 5.11 / 0.54 | 6.10 / 0.50 | 6.24 / 0.46 | 64.80 / 18.23 |
| 3.1 | 11:03:49 | 1 | 5.53 | 17.9 | 10,760 | 0.7% | 0.04 / 0.02 | 0.25 / 0.06 | 0.29 / 0.06 | 1.55 / 0.42 |
| 3.2 | 11:04:19 | 2 | 10.70 | 38.5 | 11,624 | 1.2% | 0.06 / 0.02 | 0.08 / 0.03 | 0.10 / 0.03 | 1.33 / 0.78 |
| 3.3 | 11:04:49 | 4 | 22.37 | 78.1 | 11,218 | 2.4% | 0.09 / 0.03 | 0.11 / 0.03 | 0.16 / 0.03 | 2.23 / 1.50 |
| 3.4 | 11:05:19 | 8 | 45.67 | 166.6 | 11,646 | 4.4% | 0.11 / 0.03 | 0.16 / 0.04 | 0.17 / 0.04 | 4.14 / 2.99 |
| 3.5 | 11:05:49 | 16 | 100.57 | 348.6 | 20,092 | 8.5% | 0.13 / 0.03 | 0.22 / 0.05 | 0.16 / 0.04 | 9.21 / 5.91 |
| 3.6 | 11:06:19 | 32 | 212.07 | 719.3 | 19,264 | 16.5% | 0.25 / 0.06 | 0.54 / 0.08 | 0.30 / 0.07 | 17.84 / 10.04 |
| 3.7 | 11:06:49 | 64 | 451.30 | 1,416.4 | 9,760 | 29.8% | 0.83 / 0.13 | 2.25 / 0.20 | 1.43 / 0.17 | 41.51 / 15.16 |
| 3.8 | 11:07:19 | 128 | 856.97 | 2,440.2 | 9,529 | 56.0% | 2.90 / 0.25 | 6.51 / 0.47 | 6.61 / 0.54 | 128.40 / 25.22 |
| 3.9 | 11:07:49 | 256 | 1,187.07 | 3,666.4 | 9,716 | 79.4% | 11.47 / 0.82 | 7.31 / 0.69 | 12.53 / 0.64 | 75.46 / 21.36 |
| 3.10 | 11:08:19 | 501 | 1,181.03 | 5,305.8 | 15,072 | 78.3% | 14.37 / 1.14 | 11.06 / 0.80 | 22.69 / 1.09 | 106.02 / 32.64 |
| 3.11 | 11:08:49 | 501 | 1,160.90 | 2,805.2 | 11,408 | 76.9% | 6.97 / 0.53 | 5.95 / 0.51 | 12.00 / 0.47 | 145.48 / 21.06 |
| 3.12 | 11:09:19 | 256 | 1,014.33 | 1,969.3 | 11,438 | 65.0% | 4.56 / 0.33 | 4.22 / 0.41 | 8.31 / 0.27 | 156.64 / 17.06 |
| 3.13 | 11:09:49 | 256 | 1,000.40 | 3,043.1 | 15,111 | 65.5% | 1.93 / 0.27 | 8.07 / 0.48 | 5.33 / 0.50 | 237.02 / 25.44 |
| 3.14 | 11:10:19 | 256 | 1,176.83 | 3,914.8 | 11,384 | 78.5% | 9.43 / 0.69 | 15.63 / 0.80 | 6.68 / 0.63 | 133.67 / 25.48 |
| 3.15 | 11:10:49 | 256 | 1,179.87 | 3,427.0 | 11,599 | 79.8% | 13.89 / 0.61 | 7.20 / 0.48 | 6.76 / 0.61 | 83.14 / 21.11 |
| 3.16 | 11:11:19 | 256 | 1,194.30 | 3,256.2 | 11,270 | 79.2% | 17.69 / 0.65 | 7.99 / 0.47 | 8.32 / 0.62 | 73.00 / 20.04 |
| 3.17 | 11:11:49 | 256 | 1,196.30 | 3,542.1 | 11,837 | 80.1% * | 19.24 / 0.84 | 16.75 / 0.76 | 10.74 / 0.65 | 86.06 / 22.42 |
| 3.18 | 11:12:19 | 256 | 1,070.10 | 3,222.9 | 20,540 | 70.1% | 4.65 / 0.41 | 2.72 / 0.35 | 6.49 / 0.47 | 127.24 / 23.20 |
| 3.19 | 11:12:49 | 256 | 1,179.53 | 3,556.9 | 10,006 | 78.7% | 11.70 / 0.87 | 9.52 / 0.80 | 11.29 / 0.72 | 85.62 / 22.35 |
| 3.20 | 11:13:19 | 256 | 1,187.27 | 3,575.8 | 10,099 | 78.5% | 6.64 / 0.50 | 6.04 / 0.42 | 22.73 / 0.85 | 77.43 / 21.96 |
| 3.21 | 11:13:49 | 256 | 1,182.20 | 3,573.0 | 9,847 | 78.6% | 9.38 / 0.58 | 9.75 / 0.56 | 8.79 / 0.54 | 74.04 / 21.75 |
| 3.22 | 11:14:19 | 256 | 1,161.07 | 3,479.3 | 9,459 | 77.0% | 9.22 / 0.60 | 9.67 / 0.66 | 3.38 / 0.44 | 75.51 / 21.46 |
| 3.23 | 11:14:49 | 256 | 1,157.77 | 3,355.1 | 9,613 | 76.8% | 6.29 / 0.53 | 7.20 / 0.54 | 6.87 / 0.61 | 130.52 / 23.60 |
| 3.24 | 11:15:19 | 256 | 1,060.17 | 3,027.7 | 13,172 | 69.6% | 5.56 / 0.55 | 9.34 / 0.54 | 9.29 / 0.71 | 230.91 / 30.06 |
| 3.25 | 11:15:49 | 256 | 988.67 | 2,599.8 | 18,001 | 64.7% | 8.62 / 0.69 | 15.05 / 0.74 | 6.08 / 0.54 | 314.53 / 35.74 |
| 3.26 | 11:16:19 | 256 | 887.07 | 3,078.1 | 14,468 | 57.1% | 8.35 / 0.62 | 4.38 / 0.34 | 5.31 / 0.44 | 264.80 / 21.51 |
| 3.27 | 11:16:49 | 256 | 968.23 | 3,159.2 | 15,466 | 64.7% | 5.21 / 0.46 | 3.87 / 0.41 | 6.36 / 0.52 | 260.73 / 25.60 |
| 3.28 | 11:17:19 | 256 | 1,086.90 | 3,230.9 | 13,014 | 71.5% | 9.09 / 0.53 | 6.70 / 0.61 | 8.57 / 0.51 | 240.70 / 27.19 |
| 3.29 | 11:17:49 | 256 | 1,137.73 | 3,353.5 | 10,219 | 75.1% | 12.09 / 0.66 | 10.96 / 0.76 | 9.44 / 0.50 | 178.41 / 24.74 |
| 3.30 | 11:18:19 | 256 | 1,202.11 | 3,063.3 | 8,454 | 79.8% | 2.35 / 0.42 | 10.41 / 0.64 | 6.39 / 0.53 | 66.75 / 18.76 |
| 4.1 | 11:19:20 | 1 | 5.60 | 18.6 | 10,705 | 0.7% | 0.05 / 0.02 | 0.04 / 0.01 | 0.06 / 0.02 | 1.08 / 0.51 |
| 4.2 | 11:19:50 | 2 | 11.40 | 38.8 | 10,085 | 1.2% | 0.07 / 0.02 | 0.08 / 0.03 | 0.12 / 0.03 | 1.46 / 0.83 |
| 4.3 | 11:20:20 | 4 | 22.23 | 78.0 | 10,439 | 2.3% | 0.09 / 0.03 | 0.09 / 0.03 | 0.08 / 0.03 | 2.26 / 1.59 |
| 4.4 | 11:20:50 | 8 | 45.23 | 164.2 | 10,699 | 4.4% | 0.13 / 0.03 | 0.21 / 0.05 | 0.09 / 0.03 | 4.46 / 3.06 |
| 4.5 | 11:21:20 | 16 | 96.70 | 354.6 | 10,686 | 7.4% | 0.12 / 0.03 | 0.26 / 0.06 | 0.20 / 0.05 | 7.15 / 5.75 |
| 4.6 | 11:21:50 | 32 | 208.00 | 741.1 | 10,221 | 16.0% | 0.26 / 0.06 | 0.31 / 0.07 | 0.39 / 0.08 | 15.29 / 9.75 |
| 4.7 | 11:22:20 | 64 | 440.60 | 1,472.2 | 10,097 | 31.6% | 0.53 / 0.11 | 1.76 / 0.19 | 1.16 / 0.19 | 33.23 / 15.04 |
| 4.8 | 11:22:50 | 128 | 876.33 | 2,553.9 | 11,656 | 58.1% | 4.80 / 0.36 | 5.79 / 0.41 | 6.42 / 0.43 | 61.54 / 20.60 |
| 4.9 | 11:23:20 | 256 | 1,192.03 | 3,411.3 | 14,929 | 79.8% | 14.60 / 0.90 | 11.76 / 0.51 | 17.61 / 0.68 | 85.79 / 22.95 |
| 4.10 | 11:23:50 | 501 | 1,152.60 | 3,516.0 | 10,179 | 76.9% | 6.39 / 0.46 | 21.42 / 0.81 | 17.02 / 0.76 | 78.29 / 22.27 |
| 4.11 | 11:24:20 | 501 | 1,147.43 | 3,430.3 | 9,990 | 75.9% | 12.26 / 0.72 | 17.42 / 0.82 | 3.19 / 0.40 | 82.99 / 21.92 |
| 4.12 | 11:24:50 | 256 | 1,158.60 | 3,545.0 | 12,960 | 75.9% | 10.13 / 0.71 | 11.64 / 0.58 | 10.07 / 0.76 | 82.28 / 22.61 |
| 4.13 | 11:25:20 | 256 | 1,188.87 | 3,533.5 | 10,835 | 79.5% | 7.39 / 0.63 | 8.62 / 0.60 | 15.08 / 0.75 | 76.15 / 21.97 |
| 4.14 | 11:25:50 | 256 | 1,184.00 | 3,466.1 | 13,484 | 78.7% | 8.53 / 0.60 | 6.88 / 0.53 | 8.97 / 0.60 | 95.96 / 22.70 |
| 4.15 | 11:26:20 | 256 | 1,070.30 | 3,247.6 | 17,284 | 70.7% | 7.19 / 0.50 | 8.27 / 0.57 | 4.50 / 0.44 | 205.17 / 25.59 |
| 4.16 | 11:26:50 | 256 | 975.30 | 3,011.8 | 19,088 | 64.6% | 4.13 / 0.41 | 11.28 / 0.68 | 6.93 / 0.45 | 304.35 / 27.73 |
| 4.17 | 11:27:20 | 256 | 1,061.03 | 3,142.7 | 18,679 | 72.2% | 7.17 / 0.55 | 9.80 / 0.54 | 8.26 / 0.70 | 183.42 / 24.58 |
| 4.18 | 11:27:50 | 256 | 1,170.40 | 3,543.7 | 9,925 | 81.6% * | 5.56 / 0.44 | 2.89 / 0.28 | 7.04 / 0.64 | 80.57 / 22.11 |
| 4.19 | 11:28:20 | 256 | 1,180.03 | 3,427.3 | 9,711 | 82.4% * | 12.46 / 0.85 | 23.95 / 0.81 | 8.00 / 0.71 | 73.83 / 21.27 |
| 4.20 | 11:28:50 | 256 | 1,162.70 | 3,496.9 | 12,381 | 83.9% * | 11.52 / 0.80 | 10.59 / 0.69 | 3.54 / 0.43 | 87.20 / 23.00 |
| 4.21 | 11:29:20 | 256 | 1,092.97 | 3,280.0 | 12,621 | 75.3% | 11.82 / 0.63 | 6.90 / 0.64 | 12.26 / 0.65 | 178.60 / 25.91 |
| 4.22 | 11:29:50 | 256 | 1,107.03 | 3,410.9 | 10,982 | 75.2% | 5.86 / 0.39 | 9.29 / 0.65 | 14.43 / 0.69 | 139.31 / 24.75 |
| 4.23 | 11:30:20 | 256 | 1,180.87 | 3,531.5 | 9,793 | 80.0% | 4.04 / 0.47 | 9.70 / 0.60 | 14.30 / 0.66 | 82.41 / 22.69 |
| 4.24 | 11:30:50 | 256 | 1,163.20 | 3,472.9 | 10,188 | 80.2% * | 6.51 / 0.68 | 7.09 / 0.54 | 15.18 / 0.67 | 84.10 / 22.20 |
| 4.25 | 11:31:20 | 256 | 1,177.00 | 3,505.5 | 9,914 | 81.2% * | 3.40 / 0.48 | 5.96 / 0.61 | 12.16 / 0.62 | 84.27 / 22.28 |
| 4.26 | 11:31:50 | 256 | 1,169.03 | 3,550.1 | 9,879 | 79.5% | 5.38 / 0.43 | 4.45 / 0.58 | 5.61 / 0.60 | 91.71 / 23.50 |
| 4.27 | 11:32:20 | 256 | 1,166.40 | 3,385.7 | 13,453 | 80.1% * | 6.83 / 0.60 | 6.97 / 0.64 | 12.79 / 0.74 | 87.55 / 23.22 |
| 4.28 | 11:32:50 | 256 | 1,152.13 | 3,393.4 | 13,093 | 78.5% | 12.52 / 0.69 | 5.63 / 0.57 | 7.44 / 0.63 | 96.57 / 23.32 |
| 4.29 | 11:33:20 | 256 | 1,147.90 | 3,471.4 | 14,081 | 79.1% | 19.96 / 0.76 | 12.52 / 0.67 | 4.65 / 0.47 | 89.32 / 22.93 |
| 4.30 | 11:33:50 | 256 | 1,151.97 | 3,532.7 | 12,483 | 79.6% | 15.16 / 0.63 | 10.14 / 0.61 | 8.26 / 0.54 | 85.52 / 22.81 |
| 4.31 | 11:34:20 | 256 | 1,166.20 | 3,458.8 | 9,850 | 81.5% * | 9.13 / 0.59 | 3.90 / 0.47 | 13.24 / 0.68 | 86.68 / 22.91 |
| 4.32 | 11:34:50 | 256 | 1,092.77 | 3,258.0 | 10,811 | 72.8% | 13.94 / 0.83 | 6.75 / 0.55 | 12.25 / 0.66 | 108.65 / 23.57 |
| 4.33 | 11:35:20 | 256 | 1,038.00 | 3,198.9 | 13,216 | 70.2% | 6.69 / 0.59 | 8.79 / 0.69 | 8.58 / 0.67 | 205.34 / 26.58 |
| 4.34 | 11:35:50 | 256 | 1,004.00 | 3,014.7 | 20,087 | 69.9% | 4.81 / 0.40 | 6.36 / 0.39 | 6.19 / 0.49 | 317.06 / 29.59 |
| 4.35 | 11:36:20 | 256 | 987.70 | 2,975.1 | 17,365 | 69.4% | 8.19 / 0.66 | 9.52 / 0.59 | 10.06 / 0.64 | 280.03 / 27.13 |
| 4.36 | 11:36:50 | 256 | 1,115.73 | 3,210.6 | 11,802 | 78.3% | 8.77 / 0.68 | 7.66 / 0.53 | 11.65 / 0.51 | 192.40 / 26.18 |
| 4.37 | 11:37:20 | 256 | 1,004.27 | 3,144.2 | 10,703 | 67.4% | 4.40 / 0.42 | 12.79 / 0.62 | 9.86 / 0.58 | 135.64 / 23.71 |
| 4.38 | 11:37:50 | 256 | 1,069.90 | 3,156.7 | 9,917 | 72.2% | 8.34 / 0.48 | 12.22 / 0.59 | 7.24 / 0.65 | 152.03 / 24.25 |
| 4.39 | 11:38:20 | 256 | 1,068.23 | 3,296.2 | 11,974 | 70.1% | 15.89 / 0.81 | 5.42 / 0.47 | 8.71 / 0.63 | 213.57 / 27.50 |
| 4.40 | 11:38:50 | 256 | 1,033.60 | 3,130.0 | 15,613 | 68.4% | 6.79 / 0.66 | 8.52 / 0.66 | 15.01 / 0.70 | 235.27 / 26.96 |
| 4.41 | 11:39:20 | 256 | 1,138.40 | 3,316.7 | 10,371 | 74.8% | 6.51 / 0.51 | 14.45 / 0.63 | 3.57 / 0.34 | 110.92 / 22.59 |
| 4.42 | 11:39:50 | 256 | 1,127.37 | 3,337.2 | 10,981 | 74.3% | 10.33 / 0.78 | 16.16 / 0.80 | 8.24 / 0.62 | 92.88 / 22.95 |
| 4.43 | 11:40:20 | 256 | 1,166.27 | 3,515.6 | 13,282 | 78.8% | 5.86 / 0.61 | 9.54 / 0.46 | 4.75 / 0.53 | 89.33 / 23.01 |
| 4.44 | 11:40:50 | 256 | 1,184.10 | 3,549.5 | 13,789 | 78.7% | 4.54 / 0.52 | 6.09 / 0.45 | 4.96 / 0.59 | 127.77 / 24.37 |
| 4.45 | 11:41:20 | 256 | 1,033.53 | 3,215.5 | 15,750 | 67.8% | 5.69 / 0.53 | 5.66 / 0.56 | 9.22 / 0.63 | 219.15 / 26.25 |
| 4.46 | 11:41:50 | 256 | 998.07 | 3,037.9 | 15,655 | 68.0% | 6.18 / 0.51 | 5.85 / 0.59 | 10.84 / 0.59 | 243.96 / 26.55 |
| 4.47 | 11:42:20 | 256 | 1,157.40 | 3,404.7 | 11,959 | 80.9% * | 7.48 / 0.47 | 5.26 / 0.53 | 7.81 / 0.58 | 132.92 / 24.31 |
| 4.48 | 11:42:50 | 256 | 1,184.43 | 3,523.2 | 9,669 | 81.4% * | 22.35 / 0.79 | 7.01 / 0.51 | 15.02 / 0.82 | 83.08 / 22.35 |
| 4.49 | 11:43:20 | 256 | 1,173.27 | 3,458.1 | 13,377 | 78.8% | 7.55 / 0.60 | 12.36 / 0.63 | 10.61 / 0.45 | 92.83 / 22.41 |
| 4.50 | 11:43:50 | 256 | 1,182.87 | 3,568.9 | 12,877 | 78.8% | 7.07 / 0.75 | 22.82 / 0.76 | 12.10 / 0.63 | 93.56 / 23.67 |
| 4.51 | 11:44:20 | 256 | 1,196.60 | 3,558.3 | 12,361 | 80.1% * | 10.60 / 0.57 | 13.83 / 0.65 | 15.54 / 0.65 | 85.27 / 23.29 |
| 4.52 | 11:44:50 | 256 | 1,126.00 | 3,483.4 | 12,736 | 74.4% | 9.81 / 0.57 | 7.99 / 0.57 | 12.36 / 0.68 | 83.95 / 22.49 |
| 4.53 | 11:45:20 | 256 | 1,165.57 | 3,457.4 | 11,483 | 77.9% | 9.03 / 0.68 | 5.65 / 0.48 | 8.03 / 0.75 | 83.84 / 22.09 |
| 4.54 | 11:45:50 | 256 | 1,188.00 | 3,511.7 | 10,826 | 79.6% | 10.74 / 0.73 | 4.82 / 0.45 | 6.21 / 0.72 | 84.35 / 22.38 |
| 4.55 | 11:46:20 | 256 | 1,154.67 | 3,515.4 | 14,646 | 77.3% | 6.84 / 0.64 | 13.50 / 0.87 | 1.51 / 0.32 | 106.31 / 23.18 |
| 4.56 | 11:46:50 | 256 | 1,164.13 | 3,498.1 | 10,446 | 79.3% | 2.30 / 0.43 | 2.63 / 0.40 | 7.03 / 0.65 | 81.88 / 22.90 |
| 4.57 | 11:47:20 | 256 | 1,188.73 | 3,551.8 | 12,852 | 81.8% * | 2.17 / 0.38 | 7.32 / 0.56 | 11.73 / 0.83 | 84.80 / 22.51 |
| 4.58 | 11:47:50 | 256 | 1,157.23 | 3,489.2 | 10,830 | 80.2% * | 9.85 / 0.74 | 11.50 / 0.61 | 5.02 / 0.48 | 130.55 / 24.38 |
| 4.59 | 11:48:20 | 256 | 1,071.00 | 3,300.3 | 10,414 | 72.1% | 10.39 / 0.70 | 10.17 / 0.72 | 9.49 / 0.52 | 156.10 / 24.42 |
| 4.60 | 11:48:50 | 256 | 1,166.51 | 2,348.7 | 6,877 | 77.3% | 6.11 / 0.47 | 4.94 / 0.48 | 13.41 / 0.54 | 103.39 / 16.19 |

### r13b-writes

| Burst.step | Start UTC | Workers | Writes/s | Changes/s (I) | WAL B/write (I) | Busiest thread | NATS 0 (s) | NATS 1 (s) | NATS 2 (s) | Database (s) |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 1.1 | 11:53:09 | 1 | 9.73 | 31.0 | 10,749 | 0.6% | 0.05 / 0.02 | 0.04 / 0.01 | 0.05 / 0.02 | 0.91 / 0.81 |
| 1.2 | 11:53:39 | 2 | 20.13 | 70.7 | 13,457 | 1.1% | 0.10 / 0.03 | 0.10 / 0.03 | 0.10 / 0.03 | 1.22 / 1.53 |
| 1.3 | 11:54:09 | 4 | 41.53 | 143.2 | 12,731 | 2.3% | 0.16 / 0.04 | 0.15 / 0.04 | 0.15 / 0.04 | 1.88 / 2.72 |
| 1.4 | 11:54:39 | 8 | 85.10 | 284.6 | 11,212 | 4.4% | 0.34 / 0.05 | 0.16 / 0.04 | 0.19 / 0.05 | 3.97 / 4.83 |
| 1.5 | 11:55:09 | 16 | 175.90 | 555.1 | 10,341 | 7.9% | 0.63 / 0.07 | 0.18 / 0.05 | 0.19 / 0.05 | 8.71 / 7.93 |
| 1.6 | 11:55:39 | 32 | 390.85 | 1,067.9 | 8,743 | 15.4% | 0.21 / 0.06 | 0.28 / 0.07 | 0.41 / 0.10 | 19.91 / 12.03 |
| 2.1 | 11:56:39 | 1 | 10.33 | 35.7 | 10,843 | 0.6% | 0.13 / 0.04 | 0.09 / 0.03 | 0.10 / 0.03 | 1.09 / 0.70 |
| 2.2 | 11:57:09 | 2 | 21.30 | 75.3 | 10,880 | 1.2% | 0.09 / 0.03 | 0.11 / 0.03 | 0.15 / 0.04 | 2.06 / 1.45 |
| 2.3 | 11:57:39 | 4 | 42.63 | 152.6 | 10,899 | 2.4% | 0.17 / 0.04 | 0.15 / 0.03 | 0.14 / 0.04 | 3.42 / 2.86 |
| 2.4 | 11:58:09 | 8 | 86.27 | 310.5 | 10,897 | 4.3% | 0.17 / 0.04 | 0.14 / 0.04 | 0.14 / 0.04 | 6.13 / 5.03 |
| 2.5 | 11:58:39 | 16 | 182.83 | 656.2 | 11,262 | 8.1% | 0.63 / 0.12 | 0.27 / 0.06 | 0.24 / 0.05 | 13.27 / 8.64 |
| 2.6 | 11:59:09 | 32 | 396.63 | 1,385.1 | 11,248 | 15.4% | 0.70 / 0.14 | 0.57 / 0.10 | 0.48 / 0.10 | 27.58 / 14.34 |
| 2.7 | 11:59:39 | 64 | 813.97 | 2,523.4 | 11,948 | 28.7% | 3.91 / 0.30 | 4.09 / 0.37 | 1.67 / 0.26 | 77.39 / 20.48 |
| 2.8 | 12:00:09 | 128 | 1,267.33 | 3,514.2 | 13,223 | 43.0% | 11.38 / 0.76 | 9.93 / 0.80 | 7.39 / 0.57 | 216.44 / 25.33 |
| 2.9 | 12:00:39 | 256 | 1,087.30 | 3,288.7 | 16,507 | 35.1% | 6.60 / 0.48 | 3.39 / 0.46 | 23.44 / 0.90 | 477.96 / 31.03 |
| 2.10 | 12:01:09 | 501 | 1,044.77 | 2,970.3 | 18,755 | 34.8% | 6.86 / 0.51 | 10.81 / 0.41 | 11.43 / 0.47 | 485.58 / 26.82 |
| 2.11 | 12:01:39 | 128 | 1,256.13 | 3,928.9 | 12,449 | 42.2% | 11.98 / 0.74 | 5.02 / 0.52 | 9.37 / 0.72 | 207.72 / 25.12 |
| 2.12 | 12:02:09 | 128 | 1,365.90 | 4,174.3 | 13,394 | 50.5% | 7.23 / 0.62 | 9.65 / 0.78 | 14.47 / 0.80 | 149.09 / 24.96 |
| 2.13 | 12:02:39 | 128 | 1,450.00 | 4,265.9 | 11,583 | 50.6% | 11.99 / 0.80 | 9.05 / 0.77 | 12.52 / 0.80 | 147.48 / 25.44 |
| 2.14 | 12:03:09 | 128 | 1,290.10 | 3,852.2 | 12,153 | 42.2% | 14.42 / 0.77 | 9.76 / 0.71 | 7.11 / 0.70 | 208.96 / 26.72 |
| 2.15 | 12:03:39 | 128 | 1,146.07 | 3,453.3 | 15,051 | 36.7% | 9.69 / 0.54 | 13.41 / 0.76 | 6.86 / 0.59 | 250.54 / 27.16 |
| 2.16 | 12:04:09 | 128 | 1,440.13 | 4,304.7 | 10,597 | 49.2% | 13.52 / 0.92 | 9.76 / 0.76 | 12.88 / 0.64 | 109.94 / 24.36 |
| 2.17 | 12:04:39 | 128 | 1,423.37 | 4,369.4 | 10,378 | 48.2% | 26.79 / 1.15 | 19.52 / 0.80 | 10.74 / 0.81 | 114.71 / 24.98 |
| 2.18 | 12:05:09 | 128 | 1,218.42 | 2,783.4 | 10,416 | 38.8% | 3.79 / 0.33 | 4.07 / 0.36 | 16.81 / 0.74 | 121.20 / 20.81 |
| 3.1 | 12:06:09 | 1 | 9.17 | 30.7 | 10,111 | 0.6% | 0.31 / 0.06 | 0.39 / 0.08 | 0.07 / 0.02 | 2.21 / 0.85 |
| 3.2 | 12:06:39 | 2 | 20.07 | 70.0 | 10,572 | 1.1% | 0.13 / 0.03 | 0.09 / 0.03 | 0.12 / 0.03 | 2.87 / 1.71 |
| 3.3 | 12:07:09 | 4 | 39.87 | 139.5 | 10,462 | 2.3% | 0.14 / 0.04 | 0.14 / 0.04 | 0.13 / 0.03 | 5.15 / 3.38 |
| 3.4 | 12:07:39 | 8 | 81.77 | 280.9 | 10,191 | 4.2% | 0.12 / 0.04 | 0.17 / 0.04 | 0.14 / 0.04 | 7.69 / 5.73 |
| 3.5 | 12:08:09 | 16 | 175.77 | 587.9 | 10,060 | 8.1% | 0.22 / 0.06 | 0.39 / 0.07 | 0.23 / 0.06 | 13.35 / 9.34 |
| 3.6 | 12:08:39 | 32 | 375.63 | 1,182.3 | 10,116 | 14.8% | 0.76 / 0.14 | 1.20 / 0.17 | 1.07 / 0.13 | 42.65 / 16.28 |
| 3.7 | 12:09:09 | 64 | 739.33 | 2,254.5 | 11,307 | 25.9% | 3.44 / 0.38 | 0.19 / 0.07 | 7.28 / 0.56 | 163.50 / 26.12 |
| 3.8 | 12:09:39 | 128 | 1,103.90 | 3,166.6 | 16,511 | 36.3% | 8.70 / 0.50 | 16.78 / 0.77 | 13.15 / 0.65 | 403.15 / 28.80 |
| 3.9 | 12:10:09 | 256 | 1,101.90 | 3,300.6 | 16,566 | 37.4% | 13.53 / 0.79 | 14.46 / 0.59 | 7.20 / 0.49 | 433.03 / 28.73 |
| 3.10 | 12:10:39 | 501 | 1,192.27 | 3,959.7 | 14,249 | 40.9% | 12.87 / 0.82 | 13.44 / 0.81 | 16.24 / 0.69 | 333.00 / 26.89 |
| 3.11 | 12:11:09 | 501 | 1,400.33 | 3,963.4 | 10,795 | 47.8% | 9.50 / 0.67 | 10.99 / 0.71 | 16.54 / 0.83 | 345.27 / 27.58 |
| 3.12 | 12:11:39 | 501 | 1,224.27 | 3,836.2 | 12,609 | 40.9% | 11.30 / 0.66 | 12.08 / 0.66 | 9.36 / 0.69 | 365.81 / 28.18 |
| 3.13 | 12:12:09 | 501 | 1,393.93 | 4,206.2 | 13,417 | 47.9% | 19.41 / 0.93 | 16.13 / 0.90 | 7.94 / 0.55 | 285.97 / 26.68 |
| 3.14 | 12:12:39 | 501 | 1,577.30 | 4,513.5 | 12,804 | 54.2% | 19.76 / 1.05 | 9.19 / 0.77 | 22.38 / 1.25 | 248.32 / 26.92 |
| 3.15 | 12:13:09 | 501 | 1,434.23 | 4,243.2 | 14,700 | 50.6% | 20.68 / 0.80 | 6.68 / 0.53 | 11.42 / 0.74 | 273.33 / 25.78 |
| 3.16 | 12:13:39 | 501 | 1,350.80 | 4,292.0 | 16,560 | 46.8% | 7.39 / 0.62 | 17.23 / 1.05 | 7.86 / 0.70 | 279.16 / 26.07 |
| 3.17 | 12:14:09 | 501 | 1,499.83 | 4,225.6 | 11,838 | 52.4% | 9.54 / 0.76 | 12.26 / 0.71 | 10.45 / 0.72 | 270.26 / 25.66 |
| 3.18 | 12:14:39 | 501 | 1,467.50 | 3,899.4 | 11,034 | 52.1% | 11.42 / 0.91 | 13.46 / 0.70 | 11.27 / 0.65 | 273.55 / 26.48 |
| 3.19 | 12:15:09 | 501 | 1,475.53 | 3,991.6 | 10,871 | 51.4% | 11.51 / 0.88 | 15.78 / 0.78 | 12.76 / 0.63 | 276.94 / 26.37 |
| 3.20 | 12:15:39 | 501 | 1,448.40 | 4,440.8 | 10,703 | 50.0% | 9.70 / 0.69 | 12.90 / 0.69 | 15.35 / 0.74 | 279.90 / 25.41 |
| 3.21 | 12:16:09 | 501 | 1,398.90 | 4,017.5 | 11,736 | 48.9% | 3.30 / 0.51 | 5.79 / 0.62 | 13.63 / 0.84 | 317.22 / 27.89 |
| 3.22 | 12:16:39 | 501 | 1,055.90 | 4,162.6 | 18,623 | 36.6% | 13.78 / 0.89 | 13.35 / 0.93 | 8.90 / 0.63 | 433.29 / 27.03 |
| 3.23 | 12:17:09 | 501 | 1,052.17 | 3,448.3 | 18,070 | 36.8% | 10.40 / 0.83 | 7.17 / 0.61 | 12.77 / 0.60 | 509.66 / 29.60 |
| 3.24 | 12:17:39 | 501 | 1,173.37 | 3,300.3 | 19,757 | 40.6% | 6.09 / 0.54 | 5.59 / 0.59 | 7.16 / 0.62 | 459.96 / 28.70 |
| 3.25 | 12:18:09 | 501 | 1,231.63 | 3,889.3 | 16,556 | 42.6% | 7.50 / 0.64 | 10.77 / 0.76 | 8.60 / 0.75 | 339.99 / 27.41 |
| 3.26 | 12:18:39 | 501 | 1,547.10 | 4,504.2 | 10,996 | 55.9% | 12.99 / 0.84 | 12.54 / 0.84 | 11.78 / 0.85 | 252.53 / 26.41 |
| 3.27 | 12:19:09 | 501 | 1,543.13 | 4,656.4 | 11,032 | 51.7% | 17.80 / 0.88 | 10.61 / 0.78 | 14.76 / 0.87 | 246.45 / 25.71 |
| 3.28 | 12:19:39 | 501 | 1,538.53 | 4,516.9 | 10,863 | 50.7% | 16.25 / 0.77 | 19.21 / 0.88 | 23.49 / 0.88 | 258.34 / 25.02 |
| 3.29 | 12:20:09 | 501 | 1,434.93 | 4,296.0 | 14,175 | 46.7% | 18.04 / 0.84 | 14.81 / 0.94 | 16.66 / 0.88 | 312.00 / 27.09 |
| 3.30 | 12:20:39 | 501 | 1,217.01 | 2,955.9 | 15,232 | 38.3% | 6.47 / 0.61 | 7.41 / 0.63 | 9.74 / 0.75 | 272.31 / 25.43 |
| 4.1 | 12:21:39 | 1 | 10.23 | 33.7 | 10,826 | 0.6% | 0.55 / 0.07 | 0.07 / 0.02 | 0.06 / 0.02 | 1.62 / 0.75 |
| 4.2 | 12:22:09 | 2 | 20.93 | 74.9 | 11,215 | 1.2% | 0.09 / 0.03 | 0.06 / 0.02 | 0.08 / 0.03 | 2.06 / 1.54 |
| 4.3 | 12:22:39 | 4 | 42.40 | 148.1 | 10,967 | 2.2% | 0.20 / 0.05 | 0.14 / 0.03 | 0.11 / 0.03 | 3.32 / 2.79 |
| 4.4 | 12:23:09 | 8 | 84.63 | 295.0 | 10,831 | 4.1% | 0.35 / 0.07 | 0.19 / 0.05 | 0.19 / 0.04 | 5.67 / 4.88 |
| 4.5 | 12:23:39 | 16 | 178.97 | 594.3 | 10,174 | 7.9% | 0.36 / 0.08 | 0.18 / 0.06 | 0.37 / 0.07 | 11.02 / 8.29 |
| 4.6 | 12:24:09 | 32 | 390.23 | 1,238.9 | 9,887 | 14.6% | 0.91 / 0.13 | 0.99 / 0.14 | 1.69 / 0.18 | 27.44 / 13.90 |
| 4.7 | 12:24:39 | 64 | 811.57 | 2,315.6 | 9,662 | 26.6% | 5.46 / 0.47 | 5.66 / 0.53 | 8.69 / 0.56 | 58.15 / 21.04 |
| 4.8 | 12:25:09 | 128 | 1,470.00 | 4,562.3 | 10,120 | 50.1% | 13.59 / 0.65 | 20.28 / 0.87 | 18.48 / 0.77 | 146.04 / 25.04 |
| 4.9 | 12:25:39 | 256 | 1,521.33 | 4,027.7 | 10,439 | 58.2% | 18.22 / 0.93 | 13.37 / 0.62 | 9.08 / 0.69 | 231.65 / 24.95 |
| 4.10 | 12:26:09 | 501 | 1,314.20 | 3,290.5 | 14,421 | 44.0% | 11.55 / 0.77 | 8.01 / 0.55 | 10.06 / 0.49 | 280.20 / 25.21 |
| 4.11 | 12:26:39 | 501 | 1,434.80 | 3,604.3 | 12,289 | 36.7% | 13.12 / 0.82 | 5.53 / 0.59 | 15.90 / 0.57 | 298.24 / 25.70 |
| 4.12 | 12:27:09 | 501 | 1,308.43 | 4,145.7 | 11,075 | 46.2% | 15.25 / 0.90 | 10.28 / 0.69 | 21.72 / 0.86 | 332.87 / 27.13 |
| 4.13 | 12:27:39 | 501 | 1,162.90 | 4,026.3 | 12,698 | 39.3% | 9.14 / 0.74 | 21.22 / 0.80 | 21.67 / 1.05 | 399.37 / 29.31 |
| 4.14 | 12:28:09 | 501 | 1,144.40 | 4,115.7 | 18,596 | 47.1% | 7.26 / 0.62 | 20.27 / 1.05 | 10.87 / 0.67 | 409.59 / 29.32 |
| 4.15 | 12:28:39 | 501 | 1,016.03 | 3,314.6 | 16,566 | 38.4% | 14.56 / 0.67 | 2.77 / 0.38 | 7.04 / 0.60 | 511.97 / 26.74 |
| 4.16 | 12:29:09 | 501 | 1,044.17 | 3,117.1 | 17,060 | 33.6% | 10.41 / 0.74 | 2.21 / 0.27 | 5.09 / 0.43 | 407.08 / 25.89 |
| 4.17 | 12:29:39 | 501 | 1,018.97 | 3,104.8 | 17,182 | 29.8% | 6.95 / 0.54 | 13.07 / 0.65 | 13.36 / 0.69 | 320.28 / 25.72 |
| 4.18 | 12:30:09 | 501 | 1,286.47 | 3,687.1 | 11,928 | 39.0% | 8.49 / 0.62 | 12.77 / 0.80 | 14.87 / 0.74 | 341.38 / 28.03 |
| 4.19 | 12:30:39 | 501 | 1,261.40 | 4,195.4 | 12,248 | 31.1% | NV | NV | NV | NV |
| 4.20 | 12:31:09 | 501 | 1,448.43 | NV | NV | 36.1% | NV | NV | NV | NV |
| 4.21 | 12:31:39 | 501 | 1,206.80 | NV | NV | 31.5% | NV | NV | NV | NV |
| 4.22 | 12:32:09 | 501 | 1,238.00 | NV | NV | 35.0% | NV | NV | NV | NV |
| 4.23 | 12:32:39 | 501 | 1,212.17 | NV | NV | 44.7% | NV | NV | NV | NV |
| 4.24 | 12:33:09 | 501 | 1,099.73 | NV | NV | 39.0% | NV | NV | NV | NV |
| 4.25 | 12:33:39 | 501 | 1,138.07 | NV | NV | 42.3% | NV | NV | NV | NV |
| 4.26 | 12:34:09 | 501 | 1,270.77 | NV | NV | 44.9% | NV | NV | NV | NV |
| 4.27 | 12:34:39 | 501 | 1,169.83 | NV | NV | 32.2% | NV | NV | NV | NV |
| 4.28 | 12:35:09 | 501 | 1,438.23 | NV | NV | 46.2% | NV | NV | NV | NV |
| 4.29 | 12:35:39 | 501 | 1,505.87 | NV | NV | 52.5% | NV | NV | NV | NV |
| 4.30 | 12:36:09 | 501 | 1,485.90 | NV | NV | 53.5% | NV | NV | NV | NV |
| 4.31 | 12:36:39 | 501 | 1,440.63 | NV | NV | 51.7% | NV | NV | NV | NV |
| 4.32 | 12:37:09 | 501 | 1,393.67 | NV | NV | 52.6% | NV | NV | NV | NV |
| 4.33 | 12:37:39 | 501 | 1,232.47 | NV | NV | 46.8% | NV | NV | NV | NV |
| 4.34 | 12:38:09 | 501 | 1,085.87 | NV | NV | 45.6% | NV | NV | NV | NV |
| 4.35 | 12:38:39 | 501 | 1,065.30 | NV | NV | 42.6% | NV | NV | NV | NV |
| 4.36 | 12:39:09 | 501 | 1,143.03 | NV | NV | 43.7% | NV | NV | NV | NV |
| 4.37 | 12:39:39 | 501 | 1,513.57 | NV | NV | 62.6% | NV | NV | NV | NV |
| 4.38 | 12:40:09 | 501 | 1,514.83 | NV | NV | 64.7% | NV | NV | NV | NV |
| 4.39 | 12:40:39 | 501 | 1,514.17 | NV | NV | 55.9% | NV | NV | NV | NV |
| 4.40 | 12:41:09 | 501 | 1,459.13 | NV | NV | 40.6% | NV | NV | NV | NV |
| 4.41 | 12:41:39 | 501 | 1,365.33 | NV | NV | 49.3% | NV | NV | NV | NV |
| 4.42 | 12:42:09 | 501 | 1,477.27 | NV | NV | 54.3% | NV | NV | NV | NV |
| 4.43 | 12:42:39 | 501 | 1,526.97 | NV | NV | 62.4% | NV | NV | NV | NV |
| 4.44 | 12:43:09 | 501 | 1,546.07 | NV | NV | 72.4% | NV | NV | NV | NV |
| 4.45 | 12:43:39 | 501 | 1,520.20 | NV | NV | 58.2% | NV | NV | NV | NV |
| 4.46 | 12:44:09 | 501 | 1,467.63 | NV | NV | 39.4% | NV | NV | NV | NV |
| 4.47 | 12:44:39 | 501 | 1,122.37 | NV | NV | 39.3% | NV | NV | NV | NV |
| 4.48 | 12:45:09 | 501 | 1,083.87 | NV | NV | 33.9% | NV | NV | NV | NV |
| 4.49 | 12:45:39 | 501 | 1,119.53 | NV | NV | 37.6% | NV | NV | NV | NV |
| 4.50 | 12:46:09 | 501 | 1,102.37 | NV | NV | 32.8% | NV | NV | NV | NV |
| 4.51 | 12:46:39 | 501 | 1,261.33 | NV | NV | 41.5% | NV | NV | NV | NV |
| 4.52 | 12:47:09 | 501 | 1,356.93 | NV | NV | 53.3% | NV | NV | NV | NV |
| 4.53 | 12:47:39 | 501 | 1,243.37 | NV | NV | 42.4% | NV | NV | NV | NV |
| 4.54 | 12:48:09 | 501 | 1,408.47 | NV | NV | 53.4% | NV | NV | NV | NV |
| 4.55 | 12:48:39 | 501 | 1,533.87 | 0.0 | 11,561 | 60.1% | 0.00 / 0.00 | 0.00 / 0.00 | 0.00 / 0.00 | 309.53 / 26.84 |
| 4.56 | 12:49:09 | 501 | 1,415.10 | 0.0 | 15,853 | 54.8% | 0.00 / 0.00 | 0.00 / 0.00 | 0.00 / 0.00 | 345.60 / 27.74 |
| 4.57 | 12:49:39 | 501 | 1,195.93 | 0.0 | 20,478 | 57.5% | 0.00 / 0.00 | 0.00 / 0.00 | 0.00 / 0.00 | 441.26 / 27.98 |
| 4.58 | 12:50:09 | 501 | 1,042.33 | 0.0 | 16,419 | 39.3% | 0.00 / 0.00 | 0.00 / 0.00 | 0.00 / 0.00 | 517.82 / 27.36 |
| 4.59 | 12:50:39 | 501 | 1,189.63 | 0.0 | 16,624 | 46.0% | 0.00 / 0.00 | 0.00 / 0.00 | 0.00 / 0.00 | 484.75 / 28.53 |
| 4.60 | 12:51:09 | 501 | 1,121.32 | 0.0 | 14,293 | 43.6% | 0.00 / 0.00 | 0.00 / 0.00 | 0.00 / 0.00 | 367.10 / 28.25 |
