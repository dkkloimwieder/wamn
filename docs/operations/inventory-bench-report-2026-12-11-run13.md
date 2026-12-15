# Inventory bench on GKE, run 13 (F)

F marks a fact from the cited files, including counts and direct comparisons. I marks an inference or estimate. NV marks a value the evidence cannot establish. (F)
Evidence paths start at `/var/tmp/wamn-bench/run13/` unless shown in full. All times are UTC. Burst and step numbers start at 1, as in `run.txt`. (F)
CDC means change data capture, which sends database changes to NATS. In the tables, On includes steps where the reader fell behind. Stops marks the step that contains the loss. Stopped marks the steps after it. (F, `activity.tsv` and `/var/tmp/wamn-rt/brief-r13.md`)

## First lines (F)

- r13a peaked at 2,063.37 replies/s at 256 workers, with 1,035.90 reads/s and 1,027.47 writes/s. The step started at 23:17:22Z with CDC on. (F, `r13a/report.json`)
- r13a ended with the 540 s burst. It held 256 workers at 1,978.98 replies/s, 990.13 reads/s and 988.85 writes/s. Median step p50/p95/p99 was 124.7/152.2/197.4 ms. (F, `r13a/report.json`)
- The one active host node limited r13a. It reached 99% in both 501-worker steps, where the rate roughly halved. The host logged core instance pool exhaustion. (I, `r13a/top-nodes.txt`, `r13a/report.json`, `r13a/host-log-counts.txt`)

- r13b-mixed still gained replies at 501 workers, the measured maximum after the bench reduced 512 to 501 for the available rows. Burst 3 gained 6.1% from step 9 to step 11, with all sampled nodes at 80% CPU or less. CDC was stopped. (F, `r13b-mixed/report.json`, `r13b-mixed/top-nodes.txt`)
- The r13b-mixed peak was 3,329.13 replies/s at 501 workers, with 1,668.70 reads/s and 1,660.43 writes/s. The step started at 02:22:03Z with CDC stopped. (F, `r13b-mixed/report.json`)
- In the 1,800 s burst, r13b-mixed held 501 workers at 2,644.26 replies/s, 1,325.25 reads/s and 1,319.01 writes/s. Median step p50/p95/p99 was 135.4/219.3/484.9 ms. (F, `r13b-mixed/report.json`)
- The bench client likely limited the measured r13b-mixed peak. Its busiest thread used 96% of one core there, and it flagged 36 of 47 steps in the last hold. (I, `r13b-mixed/report.json`)

- r13b-writes peaked at 1,864.57 replies/s at 256 workers, with 0.00 reads/s and 1,864.57 writes/s. The step started at 03:13:17Z with CDC stopped. (F, `r13b-writes/report.json`)
- In the 1,800 s burst, r13b-writes held 501 workers at 1,377.07 replies/s, 8.71 reads/s and 1,368.36 writes/s. Median step p50/p95/p99 was 275.3/979.5/1,992.8 ms. (F, `r13b-writes/report.json`)
- PostgreSQL contention around write-ahead log (WAL) writes was the likely limit in r13b-writes. `LWLock/WALWrite` led the active waits at the peak and in the hold. (I, `r13b-writes/activity.tsv`)

- r13b-reads still gained replies at 501 workers, the measured maximum after the bench reduced 512 to 501 for the available rows. Burst 3 gained 3.7% from step 9 to step 10, with all sampled nodes at 83% CPU or less. CDC was stopped. (F, `r13b-reads/report.json`, `r13b-reads/top-nodes.txt`)
- The r13b-reads peak was 3,559.17 replies/s at 501 workers, with 3,559.17 reads/s and 0.00 writes/s. The step started at 04:24:57Z with CDC stopped. (F, `r13b-reads/report.json`)
- In the 1,800 s burst, r13b-reads held 256 workers at 3,160.63 replies/s, 3,160.63 reads/s and 0.00 writes/s. Median step p50/p95/p99 was 68.6/83.5/110.4 ms. (F, `r13b-reads/report.json`)
- The bench client likely limited r13b-reads. Its busiest thread used 93% of one core at the peak. All 49 steps of the last hold carried the client CPU flag. (I, `r13b-reads/report.json`)
- The true rate at 512 workers and the pooled request p50, p95 and p99 for each hold are NV. The report uses the median of the saved step percentiles. (NV, `*/report.json`)

## Platforms and rollout (F)

- r13a used platform 0.1.154, one host pod and a WorkloadDeployment. The collection window was 23:07:45Z to 23:21:42Z on December 10. (F, `r13a.out` and `/var/tmp/wamn-rt/brief-r13.md`)
- The 0.1.156 rollout passed at 01:52:29Z on December 11. After it passed, 334 reads returned 502 from 01:52:39Z to 01:54:57Z. (F, `/var/tmp/wamn-rt/gke/p156-deploy.txt` and `/var/tmp/wamn-rt/gke/p156-reads-rollout/reads.txt`)
- The first environment apply for 50 GiB and two hosts exited at 01:59:06Z. PostgreSQL restarted in place and configuration timed out. (F, `r13b-apply/apply.txt`)
- The second apply passed at 02:00:48Z. The subsequent read check got 200 successful replies in a row. (F, `r13b-apply2/apply.txt` and `r13b-apply2/reads-200/reads.txt`)
- All r13b runs used platform 0.1.156, a WorkloadDaemonSet and two host pods, one per host node. All four runs used three edge pods and a core instance limit of 1,200. (F, `*/placement.txt` and `/var/tmp/wamn-rt/brief-r13.md`)
- The owner asked to set the limit so host CPU runs out first. The calculation used to choose 1,200 is NV. (NV, `/var/tmp/wamn-rt/block-ab.txt` and `/var/tmp/wamn-rt/brief-r13.md`)
- The guest pool configuration for r13b was 32 per host. The configure step looked for 64 app connections and 102 maximum PostgreSQL connections. (F, `r13b-apply2/env-prod.yaml` and `r13b-apply/apply.txt`)

## Rate and latency (F)

Hold rates and median step percentiles come from `*/report.json`. A 1,800 s burst includes its ramp before the hold. (F)

| Mark | Run | CDC during hold | Burst | Held steps | Workers | Replies/s | Reads/s | Writes/s | Median step p50/p95/p99 ms |
|---|---|---|---:|---|---:|---:|---:|---:|---|
| F | r13a | On | 2 | 12–18 | 256 | 1,978.98 | 990.13 | 988.85 | 124.7/152.2/197.4 |
| F | r13b-mixed | Stops, then stopped | 2 | 12–18 | 256 | 2,711.86 | 1,355.87 | 1,355.98 | 77.0/132.4/166.1 |
| F | r13b-mixed | Stopped | 3 | 12–30 | 256 | 2,705.57 | 1,352.72 | 1,352.85 | 75.7/131.8/179.5 |
| F | r13b-mixed | Stopped | 4 | 14–60 | 501 | 2,644.26 | 1,325.25 | 1,319.01 | 135.4/219.3/484.9 |
| F | r13b-writes | Stopped | 3 | 13–30 | 501 | 1,436.30 | 4.23 | 1,432.07 | 290.1/868.0/1775.7 |
| F | r13b-writes | Stopped | 4 | 19–60 | 501 | 1,377.07 | 8.71 | 1,368.36 | 275.3/979.5/1992.8 |
| F | r13b-reads | Stopped | 3 | 16–30 | 501 | 2,804.26 | 2,804.26 | 0.00 | 109.5/151.7/169.9 |
| F | r13b-reads | Stopped | 4 | 12–60 | 256 | 3,160.63 | 3,160.63 | 0.00 | 68.6/83.5/110.4 |

- The 1,800 s hold starts at 02:39:04Z for mixed, 03:43:17Z for writes and 04:41:53Z for reads. The 540 s hold starts at 23:17:22Z for r13a. (F, `*/report.json`)
- The break rule held 256 workers in r13a after error share and low gain. In the last r13b bursts it held 501 for low gain in mixed and 501 for error share in writes. It held 256 for low gain in reads. (F, `*/report.json`)

### The two shared bursts (F)

Rates are replies/reads/writes per second. The second burst includes the loss of change capture in r13b-mixed. (F, `r13a/report.json`, `r13b-mixed/report.json` and `r13b-mixed/activity.tsv`)

| Mark | Window | r13a workers and rates | r13a CDC | r13b-mixed workers and rates | r13b-mixed CDC |
|---|---|---|---|---|---|
| F | 180 s burst average | 1–32, 138.76/69.36/69.40 | On | 1–32, 138.30/69.14/69.15 | On |
| F | 180 s best step | 32, 448.46/224.16/224.30 | On | 32, 445.38/222.62/222.76 | On |
| F | 540 s burst average | 1–501, 1,188.78/620.83/567.95 | On | 1–501, 1,718.68/859.60/859.07 | On, then stopped |
| F | 540 s best step with CDC on | 256, 2,063.37/1,035.90/1,027.47 at step 12 | On | 256, 2,941.13/1,470.37/1,470.77 at step 9 | On, falling behind |
| F | 540 s best step after the loss in r13b-mixed | 256, 2,063.37/1,035.90/1,027.47 at step 12, same reference | On | 256, 3,112.78/1,555.84/1,556.94 at step 18 | Stopped |

- r13b-mixed reached about 3,100 replies/s after the loss, against 2,063 in r13a. The after-loss steps and r13b-writes measure the system with change capture stopped. The reads mix recorded zero completed writes. (F, `*/report.json` and `/var/tmp/wamn-rt/brief-r13.md`)
- Platform, placement and disk size changed between r13a and r13b-mixed. The separate effect of each change is NV. (NV, `*/placement.txt`, `*/guard.tsv` and `/var/tmp/wamn-rt/brief-r13.md`)

### Best step per worker count (F)

Each cell gives burst.step, CDC state, replies/reads/writes per second, then p50/p95/p99 in ms. The table selects the highest reply rate among 30 s send windows. It includes the client CPU flagged steps. (F, `*/report.json`)

| Mark | Workers | r13a | r13b-mixed | r13b-writes | r13b-reads |
| --- | --- | --- | --- | --- | --- |
| F | 1 | 2.1 On, 12.07/6.03/6.03, 82.7/88.9/95.9 | 4.1 Stopped, 11.73/5.87/5.87, 84.8/96.3/103.8 | 1.1 Stopped, 11.37/0.00/11.37, 86.7/95.9/98.9 | 4.1 Stopped, 12.27/12.27/0.00, 84.0/90.9/109.9 |
| F | 2 | 2.2 On, 23.87/11.97/11.90, 83.4/92.9/100.3 | 1.2 On, 23.20/11.60/11.60, 86.4/98.7/108.5 | 1.2 Stopped, 22.57/0.00/22.57, 87.7/97.1/102.3 | 2.2 Stopped, 25.07/25.07/0.00, 83.2/91.5/104.1 |
| F | 4 | 2.3 On, 46.07/23.00/23.07, 85.1/101.1/133.7 | 2.3 On, 47.20/23.63/23.57, 84.9/96.9/106.5 | 4.3 Stopped, 45.17/0.00/45.17, 86.8/98.1/109.4 | 4.3 Stopped, 50.43/50.43/0.00, 82.9/87.6/90.9 |
| F | 8 | 1.4 On, 91.23/45.67/45.57, 87.0/105.9/128.7 | 2.4 On, 92.90/46.43/46.47, 85.6/98.9/118.8 | 4.4 Stopped, 90.53/0.00/90.53, 86.4/98.2/111.4 | 4.4 Stopped, 100.50/100.50/0.00, 82.8/92.5/109.8 |
| F | 16 | 1.5 On, 211.67/105.73/105.93, 70.0/101.1/128.9 | 4.5 Stopped, 227.60/113.80/113.80, 65.3/93.7/129.1 | 4.5 Stopped, 227.50/0.00/227.50, 64.0/96.5/104.7 | 3.5 Stopped, 234.37/234.37/0.00, 65.1/85.0/90.3 |
| F | 32 | 1.6 On, 448.46/224.16/224.30, 66.6/98.2/111.0 | 2.6 On, 451.47/225.77/225.70, 66.3/98.1/111.9 | 1.6 Stopped, 425.87/0.00/425.87, 70.8/98.9/105.2 | 4.6 Stopped, 494.67/494.67/0.00, 63.0/77.2/90.2 |
| F | 64 | 2.7 On, 920.53/460.27/460.27, 65.1/99.2/109.6 | 4.7 Stopped, 934.23/467.00/467.23, 63.5/98.4/114.9 | 3.7 Stopped, 879.30/0.00/879.30, 66.4/100.0/104.2 | 4.7 Stopped, 1,001.67/1,001.67/0.00, 61.8/77.7/99.1 |
| F | 128 | 2.8 On, 1,696.37/848.10/848.27, 68.7/110.7/156.1 | 3.8 Stopped, 1,814.93/907.40/907.53, 65.3/102.5/115.9 | 2.8 Stopped, 1,559.13/0.00/1,559.13, 71.1/114.7/144.4 | 3.8 Stopped, 2,021.23/2,021.23/0.00, 60.5/75.0/84.3 |
| F | 256 | 2.12 On, 2,063.37/1,035.90/1,027.47, 121.7/147.2/243.0 | 3.9 Stopped, 3,137.90/1,569.67/1,568.23, 71.3/110.6/129.2 | 2.9 Stopped, 1,864.57/0.00/1,864.57, 124.9/196.8/275.7 | 3.9 Stopped, 3,432.97/3,432.97/0.00, 66.5/82.1/97.7 |
| F | 501 | 2.10 On, 1,052.80/760.63/292.17, 303.6/413.2/459.2 | 3.11 Stopped, 3,329.13/1,668.70/1,660.43, 110.3/157.1/184.9 | 2.10 Stopped, 1,800.17/0.00/1,800.17, 239.6/390.0/1400.5 | 3.10 Stopped, 3,559.17/3,559.17/0.00, 100.2/154.4/196.7 |

## CPU per reply (I)

Each cell gives mean millicores, then CPU ms per completed reply. A millicore is one thousandth of a CPU core. Divide millicores by replies per second to get CPU ms per reply. (I, `*/top-pods.txt` and `*/report.json`)
NATS and `anetd` sum all three and all six pods, respectively. Host and edge columns name each pod by its node suffix from `placement.txt`. Missing pod samples are NV. (F)

| Mark | Run and window | CDC | Database | Host l8j2 | Host f86c | NATS | anetd | Edge 6dng | Edge 7r3s | Edge zvgw | Reader |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| I | r13a Best | On | 6,285 / 3.046 | 3,145 / 1.524 | No host | 1,698 / 0.823 | 974 / 0.472 | 202 / 0.098 | 273 / 0.132 | 197 / 0.096 | 289 / 0.140 |
| I | r13a 540 s hold | On | 4,315 / 2.180 | 3,601 / 1.820 | No host | 1,712 / 0.865 | 583 / 0.294 | 206 / 0.104 | 286 / 0.145 | 202 / 0.102 | 294 / 0.148 |
| I | r13b-mixed burst 2, step 9 | On, falling behind | 2,798 / 0.951 | 1,621 / 0.551 | 1,478 / 0.503 | 1,665 / 0.566 | 296 / 0.101 | 143 / 0.049 | 168 / 0.057 | 137 / 0.047 | 324 / 0.110 |
| I | r13b-mixed Best | Stopped | 5,398 / 1.621 | 2,963 / 0.890 | 2,991 / 0.898 | 41 / 0.012 | 524 / 0.157 | 279 / 0.084 | 382 / 0.115 | 280 / 0.084 | NV |
| I | r13b-mixed 1,800 s hold | Stopped | 4,515 / 1.707 | 2,578 / 0.975 | 2,504 / 0.947 | 40 / 0.015 | 613 / 0.232 | 248 / 0.094 | 330 / 0.125 | 243 / 0.092 | NV |
| I | r13b-writes Best | Stopped | 3,800 / 2.038 | 1,468 / 0.787 | 1,240 / 0.665 | 36 / 0.020 | 360 / 0.193 | 140 / 0.075 | 206 / 0.110 | 131 / 0.070 | NV |
| I | r13b-writes 1,800 s hold | Stopped | 3,680 / 2.672 | 1,431 / 1.039 | 1,363 / 0.990 | 38 / 0.028 | 580 / 0.421 | 162 / 0.117 | 199 / 0.145 | 156 / 0.113 | NV |
| I | r13b-reads Best | Stopped | 2,044 / 0.574 | 2,621 / 0.736 | 2,508 / 0.705 | 35 / 0.010 | 328 / 0.092 | 234 / 0.066 | 278 / 0.078 | 231 / 0.065 | NV |
| I | r13b-reads 1,800 s hold | Stopped | 2,082 / 0.659 | 2,815 / 0.891 | 2,774 / 0.878 | 39 / 0.012 | 336 / 0.106 | 245 / 0.077 | 313 / 0.099 | 258 / 0.082 | NV |

## Node pool CPU (F)

Values are mean/peak reported CPU percent per node. The host pool has two nodes and the platform pool has three. The single database node is lpf3. (F, `*/top-nodes.txt` and `*/placement.txt`)

| Mark | Run and window | CDC | Database lpf3 | Host f86c | Host l8j2 | Platform 6dng | Platform 7r3s | Platform zvgw | Samples/node |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| F | r13a Best | On | 82.0/94% | 1.0/1% | 95.0/96% | 29.7/30% | 45.0/45% | 25.3/26% | 3 |
| F | r13a 540 s hold | On | 56.2/94% | 1.2/2% | 98.3/101% | 29.2/30% | 45.6/47% | 24.6/26% | 18 |
| F | r13b-mixed burst 2, step 9 | On, falling behind | 43.0/43% | 41.0/41% | 38.0/38% | 32.0/32% | 37.0/37% | 21.0/21% | 2 |
| F | r13b-mixed Best | Stopped | 69.0/69% | 79.0/79% | 80.0/80% | 16.0/16% | 21.0/21% | 22.0/22% | 3 |
| F | r13b-mixed 1,800 s hold | Stopped | 58.1/65% | 67.0/77% | 69.2/81% | 15.4/18% | 20.1/24% | 19.4/23% | 118 |
| F | r13b-writes Best | Stopped | 50.0/58% | 39.0/46% | 40.5/48% | 10.0/12% | 14.0/16% | 12.0/13% | 2 |
| F | r13b-writes 1,800 s hold | Stopped | 47.6/56% | 37.9/45% | 39.9/48% | 12.0/13% | 14.7/17% | 13.9/17% | 104 |
| F | r13b-reads Best | Stopped | 26.0/30% | 69.0/78% | 72.3/83% | 14.3/16% | 17.0/19% | 18.3/20% | 3 |
| F | r13b-reads 1,800 s hold | Stopped | 27.8/29% | 72.4/83% | 74.6/83% | 13.9/15% | 17.2/19% | 19.1/21% | 118 |

The host node l8j2 reached 101% in the r13a hold. The table keeps the reported percentage. The reads run's host node f86c reached 88% in burst 3 step 11, after the peak. (F, `r13a/top-nodes.txt` and `r13b-reads/top-nodes.txt`)

| Mark | Run | CDC during run | Peak bench process cores | Peak thread cores | Peak machine busy cores out of 8 | Steps near CPU limit | Peak in flight per connection |
| --- | --- | --- | --- | --- | --- | --- | --- |
| F | r13a | On | 1.55 | 0.55 | 2.01 | 0 | 63 |
| F | r13b-mixed | On, then stopped | 2.71 | 0.97 | 6.79 | 67 | 63 |
| F | r13b-writes | Stopped | 1.91 | 0.73 | 5.78 | 0 | 63 |
| F | r13b-reads | Stopped | 2.66 | 0.98 | 6.15 | 83 | 63 |

Bench measurements come from `*/report.json`. The independent `*/bench-machine-vmstat.txt` logs show peak sampled user and system CPU of 40%, 91%, 85% and 80% in run order. (F)

## Database waits and guest connection wait (F)

Each count is a sampled backend observation from `activity.tsv`. A backend is a PostgreSQL process. The same backend can appear in multiple samples. `ClientRead` while idle in a transaction means PostgreSQL waits for the client. (F)

| Mark | Run and window | CDC | Idle in transaction, ClientRead | LWLock/WALWrite | IO/WalSync | IO/DataFileRead | IO/DataFileWrite | Regular Lock |
| --- | --- | --- | --- | --- | --- | --- | --- | --- |
| F | r13a Best | On | 107 | 7 | 5 | 0 | 0 | 0 |
| F | r13a 540 s hold | On | 689 | 82 | 24 | 6 | 0 | 0 |
| F | r13b-mixed Best | Stopped | 70 | 18 | 3 | 4 | 0 | 0 |
| F | r13b-mixed 1,800 s hold | Stopped | 2,385 | 4,659 | 215 | 1,034 | 224 | 0 |
| F | r13b-writes Best | Stopped | 22 | 249 | 6 | 66 | 0 | 0 |
| F | r13b-writes 1,800 s hold | Stopped | 730 | 8,682 | 180 | 2,298 | 1,004 | 1 |
| F | r13b-reads Best | Stopped | 84 | 0 | 0 | 0 | 0 | 0 |
| F | r13b-reads 1,800 s hold | Stopped | 1,832 | 0 | 0 | 0 | 0 | 0 |

- Guest connection wait in milliseconds is NV for all four runs. The saved files contain database activity and statement counters. A request that waits to get a guest SQL connection has no database backend at that point. (NV, `*/activity.tsv`, `*/snap.tsv` and `*/statements.tsv`)
- A `Lock` wait is a regular PostgreSQL lock wait. `LWLock` is an internal lock. `LWLock/WALWrite` leads active waits in the writes run, together with file reads and writes. Exact time spent in each wait and the first component to time out are NV. (F and NV, `r13b-writes/activity.tsv`)
- Across the full runs, regular lock waits appeared twice in r13b-mixed and twice in r13b-writes. All four were `extend` waits, which occur during file extension. r13a and r13b-reads had zero sampled regular lock waits. (F, `*/activity.tsv`)

## HTTP 503 and 500 replies (F)

The load balancer backend is the edge. A backend reply shows that the edge sent it to the load balancer. It can include a reply that the edge forwarded from the host. (F, `lb/*.tsv` and `/var/tmp/wamn-rt/brief-r13.md`)

| Mark | Run | CDC during run | HTTP 503 in load balancer log | HTTP 500 in load balancer log | Host pool refusal log lines | Bench header-only status replies |
|---|---|---|---|---|---:|---:|
| F | r13a | On | 8 load balancer connection failures to the edge | 59,061 backend replies and 7 client disconnects after a partial response | 4,258 | 59,076 |
| F | r13b-mixed | On, then stopped | 775 backend replies, all in burst 4 after capture stopped | 0 | 0 | 775 |
| F | r13b-writes | Stopped | 20,161 backend replies | 0 | 0 | 20,161 |
| F | r13b-reads | Stopped | 57 from the load balancer, 56 connect failures and one edge connection that closed before sending data | 0 | 0 | 57 |

- Sources for the counts are `lb/*.tsv`, `*/report.json` and `*/host-log-counts.txt`. Each run's load balancer count matches its bench header-only total. (F)
- r13a's host logged 4,258 `pool_exhausted` lines. If each line maps to one backend 500, the split is 4,258 core instance pool refusals and 54,803 other backend 500s. The seven partial-response 500s are outside that split. (I, `r13a/host-log-counts.txt` and `lb/r13a.tsv`)
- The exact split of backend 500s between the two r13a groups is NV without a request-level match. For the 775 and 20,161 backend 503s, no host log line matched `pool_exhausted` or `unavailable`. The edge versus host origin is NV. (F and NV, `*/host-log-counts.txt`, `lb/*.tsv`)
- The r13b-writes 503s coincide with database pressure and late write replies. That pattern points to the database write path. (I, `r13b-writes/activity.tsv` and `r13b-writes/report.json`)

## Change capture fell behind (F)

- At 02:13:29Z the reader became inactive. The saved slot query reports `wal_status=lost` and `invalidation_reason=wal_removed`. The two settings `max_slot_wal_keep_size` and `max_wal_size` were each 1 GB. (F, `cdc-recover/recover.txt`, `r13b-mixed/activity.tsv` and root query in `/var/tmp/wamn-rt/brief-r13.md`)
- The first time and step are NV for `CDC_SLOT_WAL_LOW`, `CDC_SLOT_WAL_EXTENDED`, `CDC_SLOT_WAL_UNRESERVED` and the invalidation warning. The source calls the last warning `CDC_SLOT_INVALIDATED`. (NV and F, `cdc-facts/` and `services/cdc-reader/src/replication.rs`)
- The operator saw `CDC_CAPTURE_GAP`. Its first time and step are NV. (F and NV, `/var/tmp/wamn-rt/brief-r13.md` and `cdc-facts/`)
- The saved Cloud Logging query returned no CDC entries, and the saved OTel log files contain no CDC entries. Earlier pod logs were lost after restarts. See `wamn-s0mwx`. (F, `cdc-facts/` and `/var/tmp/wamn-rt/brief-r13.md`)
- The walsender, the PostgreSQL process that streams changes, waited for new WAL at 02:11:29Z in burst 2 step 8. WAL is the database write-ahead log. (F, `r13b-mixed/activity.tsv`)
- From step 9 through step 12, samples show `IO/WalRead` and `Client/WalSenderWriteData`. The last sender sample was at 02:13:24Z. The pattern indicates that the reader fell behind. (F and I, `r13b-mixed/activity.tsv`)
- r13a showed the same backlog pattern from 23:15:26Z, at burst 2 step 8. The reader still ran at the end with zero restarts. (I and F, `r13a/activity.tsv` and `r13a/after.txt`)

| Mark | Run and window | CDC | Completed writes/s | CDC reader CPU samples |
|---|---|---|---:|---|
| F | r13b-mixed burst 2, step 6 | On | 225.70 | 68m at 02:10:08Z |
| F | r13b-mixed burst 2, step 7 | On | 447.53 | 150m at 02:10:42Z |
| F | r13b-mixed burst 2, step 8 | On | 852.27 | 255m at 02:11:05Z |
| F | r13b-mixed burst 2, step 9 | On | 1,470.77 | 324m at 02:11:41Z |
| F | r13b-mixed burst 2, step 10 | On | 1,411.37 | 249m at 02:12:05Z |
| F | r13b-mixed burst 2, step 11 | On | 1,364.40 | 238m at 02:12:41Z |
| F | r13b-mixed burst 2, step 12 | Stops at 02:13:29Z | 1,288.80 | 168m at 02:13:05Z |
| F | r13b-mixed burst 2, steps 13–18, and bursts 3–4 | Stopped | See per-step table | No sustained reader samples |
| F | r13b-writes and r13b-reads, all steps | Stopped | See per-step tables | No sustained reader samples |

- The table shows first samples of distinct CPU readings and uses reported time to place them in steps. Kubernetes can report CPU from an earlier interval. (F, `r13b-mixed/top-pods.txt` and `r13b-mixed/report.json`)
- The reader requested 100m CPU and had a 2 GiB memory limit. Its peak was 324m, with no CPU limit. Its node stayed at or below 37% CPU in the steps above. Restart counts went from 0 to 14 in mixed, 15 to 26 in writes and 26 to 38 in reads. (F, `r13b-mixed/top-pods.txt`, `r13b-mixed/top-nodes.txt`, `*/before.txt`, `*/after.txt` and `deploy/charts/project/values.yaml`)
- Published changes/s before the stop and WAL bytes/write for a single step are NV. The saved stream samples give retained counts after eviction. The step snapshots have no stream sequence or WAL position. (NV, `r13b-mixed/guard.tsv`, `r13b-mixed/snap.tsv` and `/var/tmp/wamn-rt/brief-r13.md`)
- The lost slot's restart position and the new slot's first position span 90,055,534,976 WAL bytes, about 83.87 GiB. (F, `cdc-recover/recover.txt`)
- The first fully stopped mixed step through the end of the reads run accounts for 7,150,296 completed bench writes. Including about 6,000 writes for the last 4.7 s of mixed step 12 gives about 7.16 million. (I, `r13b-*/report.json`)
- The recovery positions give about 12.6 kB of WAL per completed bench write over that period. The old position precedes the stop. The byte count also includes background WAL and work outside the bench reply count. (I, `cdc-recover/recover.txt` and `r13b-*/report.json`)
- At each `Commit`, the reader waits for every pending JetStream acknowledgement in that transaction before reading the next frame. That makes broker round-trip time part of each transaction's progress. (F, `crates/event/src/reader.rs`)
- This wait explains how capture can fall behind with CPU available. The share of lag from broker acknowledgements is NV. See `wamn-226u4` for the diagnosis, `wamn-msaeg` for the fix and `wamn-jzzbz` for the rerun. (I and NV, `crates/event/src/reader.rs`, `r13b-mixed/top-pods.txt` and `/var/tmp/wamn-rt/brief-r13.md`)
- After the bench, `wamn recover-capture-gap` finished at 05:07:34Z and `wamn close-capture-gap` finished at 05:07:55Z. At 05:07:56Z the reader ran and the new slot was active and `reserved`. (F, `cdc-recover/recover.txt`)
- Recovery starts capture at the new slot's position. Whether application data in the gap was resynchronized is NV in the saved run evidence. (F and NV, `cdc-recover/recover.txt` and `docs/operations/backup-and-recovery.md`)

## Storage before and after (F)

Values are GiB for the database volume and database size, and exact bytes and messages for the stream on NATS pod 0. The other two NATS pods show the same pattern. (F, `*/guard.tsv`)

| Mark | Run | CDC during run | Database volume used / total, before → after | Database size, before → after | Stream bytes, before → after | Retained messages, before → after |
| --- | --- | --- | --- | --- | --- | --- |
| F | r13a | On | 3.44 / 9.81 (35%) → 5.01 / 9.81 (51%) | 2.75 → 3.37 | 268,435,238 → 268,435,361 | 241,186 → 241,200 |
| F | r13b-mixed | On, then stopped | 4.18 / 49.18 (8%) → 12.09 / 49.18 (24%) | 3.37 → 10.05 | 268,435,229 → 268,434,758 | 241,179 → 241,158 |
| F | r13b-writes | Stopped | 12.09 / 49.18 (24%) → 21.24 / 49.18 (43%) | 10.05 → 17.31 | 268,434,758 → 268,434,758 | 241,158 → 241,158 |
| F | r13b-reads | Stopped | 21.24 / 49.18 (43%) → 21.19 / 49.18 (43%) | 17.31 → 17.31 | 268,434,758 → 268,434,758 | 241,158 → 241,158 |

- The highest sampled database volume use was 51%. The NATS store readings stayed at 1% of the 16 GiB per-pod limit on the guard display. The stream was near its 256 MiB limit and evicted its oldest messages. (F, `*/guard.tsv`)

## Method notes (F)

- All runs used 30 s send steps and eight HTTP/2 clients. The peak was 63 in flight per connection against a limit of 100. The last step of each burst can include extra time to finish replies. (F, `*/run.txt`)
- A rate counts completed operations. A hold starts after the recorded break step. The hold rate divides completed operations by elapsed step time, including the last step's drain. (F, `*/report.json` and `xtask/src/inventory_bench/metrics.rs`)
- The gain rule counts recovery reads. Those reads refresh the benchmark's state after a write with an unknown outcome. Mixed runs finish slightly above 50% reads. Every `current_read` in the writes mix is a recovery read. (F, `*/report.json`, `xtask/src/inventory_bench/stock.rs` and the bench review in `/var/tmp/wamn-rt/brief-r13.md` and `packages/apps/wamn_inventory/README.md`)
- Run totals include 347,860 reads in 667,158 completions for r13a and 3,552,490 in 7,094,838 for r13b-mixed. r13b-writes finished 20,161 recovery reads. (F, `*/report.json`)
- The 10 s node and pod readings can repeat one metrics sample and lag a step boundary. Node and pod values describe samples within each window. (F, `*/top-nodes.txt` and `*/top-pods.txt`)
- The bench CPU flag starts at 80% for its busiest thread, its whole process, or the machine. Hot threads can slow the bench while other cores stay idle. (F, `xtask/src/inventory_bench/cpu.rs` and `*/report.json`)
- The host restart check removed one of the two host pods at 05:08:48.763Z, after capture recovery. It got 448 HTTP 200, one 502 and two 503 replies. (F, `host-restart/restart.txt`)
- The three failures ran from 05:08:54.803Z to 05:08:57.471Z, a span of 2.668 s. The load balancer records all three as backend replies. The exact source inside the backend is NV. (F and NV, `host-restart/restart.txt` and `lb/host-restart.tsv`)
- The earlier host handover problem under `wamn-5irew` had a 160 s gap in the owner record. (F, `/var/tmp/wamn-rt/brief-r13.md`)

## Per-step rates and latency (F)

Each row comes from that run's `report.json`. Latency uses the benchmark's p50/p95/p99. For status replies without a body, the sample ends when the headers arrive. (F)

### r13a (F)

| Mark | Burst.step | Start UTC | CDC | Workers | Replies/s | Reads/s | Writes/s | p50/p95/p99 ms |
| --- | --- | --- | --- | --- | --- | --- | --- | --- |
| F | 1.1 | 23:08:22Z | On | 1 | 11.63 | 5.80 | 5.83 | 85.3/103.8/120.7 |
| F | 1.2 | 23:08:52Z | On | 2 | 22.83 | 11.43 | 11.40 | 86.2/108.5/121.3 |
| F | 1.3 | 23:09:22Z | On | 4 | 45.77 | 22.90 | 22.87 | 86.1/105.0/129.3 |
| F | 1.4 | 23:09:52Z | On | 8 | 91.23 | 45.67 | 45.57 | 87.0/105.9/128.7 |
| F | 1.5 | 23:10:22Z | On | 16 | 211.67 | 105.73 | 105.93 | 70.0/101.1/128.9 |
| F | 1.6 | 23:10:52Z | On | 32 | 448.46 | 224.16 | 224.30 | 66.6/98.2/111.0 |
| F | 2.1 | 23:11:52Z | On | 1 | 12.07 | 6.03 | 6.03 | 82.7/88.9/95.9 |
| F | 2.2 | 23:12:22Z | On | 2 | 23.87 | 11.97 | 11.90 | 83.4/92.9/100.3 |
| F | 2.3 | 23:12:52Z | On | 4 | 46.07 | 23.00 | 23.07 | 85.1/101.1/133.7 |
| F | 2.4 | 23:13:22Z | On | 8 | 90.97 | 45.60 | 45.37 | 87.3/103.4/129.5 |
| F | 2.5 | 23:13:52Z | On | 16 | 209.57 | 104.80 | 104.77 | 73.4/101.5/128.8 |
| F | 2.6 | 23:14:22Z | On | 32 | 445.87 | 222.87 | 223.00 | 67.6/99.0/116.0 |
| F | 2.7 | 23:14:52Z | On | 64 | 920.53 | 460.27 | 460.27 | 65.1/99.2/109.6 |
| F | 2.8 | 23:15:22Z | On | 128 | 1,696.37 | 848.10 | 848.27 | 68.7/110.7/156.1 |
| F | 2.9 | 23:15:52Z | On | 256 | 2,045.60 | 1,022.50 | 1,023.10 | 122.8/146.8/165.6 |
| F | 2.10 | 23:16:22Z | On | 501 | 1,052.80 | 760.63 | 292.17 | 303.6/413.2/459.2 |
| F | 2.11 | 23:16:52Z | On | 501 | 996.57 | 736.00 | 260.57 | 312.9/415.2/473.9 |
| F | 2.12 | 23:17:22Z | On | 256 | 2,063.37 | 1,035.90 | 1,027.47 | 121.7/147.2/243.0 |
| F | 2.13 | 23:17:52Z | On | 256 | 1,990.67 | 995.37 | 995.30 | 125.9/152.2/176.4 |
| F | 2.14 | 23:18:22Z | On | 256 | 1,933.63 | 967.03 | 966.60 | 124.7/163.5/310.2 |
| F | 2.15 | 23:18:52Z | On | 256 | 1,990.90 | 996.03 | 994.87 | 125.1/158.0/197.4 |
| F | 2.16 | 23:19:22Z | On | 256 | 1,979.17 | 989.17 | 990.00 | 118.5/147.8/195.2 |
| F | 2.17 | 23:19:52Z | On | 256 | 2,038.90 | 1,019.50 | 1,019.40 | 123.2/147.1/170.3 |
| F | 2.18 | 23:20:22Z | On | 256 | 1,857.02 | 928.33 | 928.69 | 128.9/186.1/300.4 |

### r13b-mixed (F)

| Mark | Burst.step | Start UTC | CDC | Workers | Replies/s | Reads/s | Writes/s | p50/p95/p99 ms |
| --- | --- | --- | --- | --- | --- | --- | --- | --- |
| F | 1.1 | 02:04:03Z | On | 1 | 10.97 | 5.47 | 5.50 | 89.9/106.6/115.2 |
| F | 1.2 | 02:04:33Z | On | 2 | 23.20 | 11.60 | 11.60 | 86.4/98.7/108.5 |
| F | 1.3 | 02:05:03Z | On | 4 | 45.20 | 22.63 | 22.57 | 86.6/107.4/134.0 |
| F | 1.4 | 02:05:33Z | On | 8 | 91.83 | 45.87 | 45.97 | 86.5/100.8/120.0 |
| F | 1.5 | 02:06:03Z | On | 16 | 212.00 | 106.07 | 105.93 | 72.1/98.9/112.2 |
| F | 1.6 | 02:06:33Z | On | 32 | 445.38 | 222.62 | 222.76 | 67.0/98.7/108.7 |
| F | 2.1 | 02:07:33Z | On | 1 | 11.40 | 5.70 | 5.70 | 86.1/102.0/118.6 |
| F | 2.2 | 02:08:03Z | On | 2 | 22.67 | 11.33 | 11.33 | 85.9/104.4/164.5 |
| F | 2.3 | 02:08:33Z | On | 4 | 47.20 | 23.63 | 23.57 | 84.9/96.9/106.5 |
| F | 2.4 | 02:09:03Z | On | 8 | 92.90 | 46.43 | 46.47 | 85.6/98.9/118.8 |
| F | 2.5 | 02:09:33Z | On | 16 | 220.67 | 110.33 | 110.33 | 67.7/97.0/115.1 |
| F | 2.6 | 02:10:03Z | On | 32 | 451.47 | 225.77 | 225.70 | 66.3/98.1/111.9 |
| F | 2.7 | 02:10:33Z | On | 64 | 895.03 | 447.50 | 447.53 | 66.3/101.3/122.6 |
| F | 2.8 | 02:11:03Z | On | 128 | 1,704.37 | 852.10 | 852.27 | 66.4/106.5/134.6 |
| F | 2.9 | 02:11:33Z | On | 256 | 2,941.13 | 1,470.37 | 1,470.77 | 73.0/115.0/137.4 |
| F | 2.10 | 02:12:03Z | On | 501 | 2,829.50 | 1,418.13 | 1,411.37 | 121.3/191.0/256.1 |
| F | 2.11 | 02:12:33Z | On | 501 | 2,732.80 | 1,368.40 | 1,364.40 | 146.0/234.7/349.4 |
| F | 2.12 | 02:13:03Z | Stops | 256 | 2,579.73 | 1,290.93 | 1,288.80 | 77.0/143.7/196.7 |
| F | 2.13 | 02:13:33Z | Stopped | 256 | 2,287.17 | 1,142.40 | 1,144.77 | 84.2/151.3/187.4 |
| F | 2.14 | 02:14:03Z | Stopped | 256 | 2,236.93 | 1,118.87 | 1,118.07 | 85.2/132.4/166.1 |
| F | 2.15 | 02:14:33Z | Stopped | 256 | 2,821.40 | 1,409.83 | 1,411.57 | 77.5/143.0/193.9 |
| F | 2.16 | 02:15:03Z | Stopped | 256 | 2,852.77 | 1,427.17 | 1,425.60 | 73.4/112.1/126.8 |
| F | 2.17 | 02:15:33Z | Stopped | 256 | 3,090.60 | 1,545.27 | 1,545.33 | 70.6/108.9/117.4 |
| F | 2.18 | 02:16:03Z | Stopped | 256 | 3,112.78 | 1,555.84 | 1,556.94 | 70.3/113.5/144.2 |
| F | 3.1 | 02:17:03Z | Stopped | 1 | 10.20 | 5.10 | 5.10 | 99.1/111.9/128.8 |
| F | 3.2 | 02:17:33Z | Stopped | 2 | 21.83 | 10.93 | 10.90 | 91.5/106.9/116.2 |
| F | 3.3 | 02:18:03Z | Stopped | 4 | 43.97 | 21.93 | 22.03 | 87.0/116.4/171.4 |
| F | 3.4 | 02:18:33Z | Stopped | 8 | 91.07 | 45.57 | 45.50 | 86.8/105.0/125.0 |
| F | 3.5 | 02:19:03Z | Stopped | 16 | 214.47 | 107.17 | 107.30 | 68.9/101.1/114.8 |
| F | 3.6 | 02:19:33Z | Stopped | 32 | 438.50 | 219.37 | 219.13 | 67.8/99.9/120.9 |
| F | 3.7 | 02:20:03Z | Stopped | 64 | 884.27 | 442.10 | 442.17 | 66.7/101.7/129.0 |
| F | 3.8 | 02:20:33Z | Stopped | 128 | 1,814.93 | 907.40 | 907.53 | 65.3/102.5/115.9 |
| F | 3.9 | 02:21:03Z | Stopped | 256 | 3,137.90 | 1,569.67 | 1,568.23 | 71.3/110.6/129.2 |
| F | 3.10 | 02:21:33Z | Stopped | 501 | 3,210.37 | 1,608.33 | 1,602.03 | 110.7/156.1/188.1 |
| F | 3.11 | 02:22:03Z | Stopped | 501 | 3,329.13 | 1,668.70 | 1,660.43 | 110.3/157.1/184.9 |
| F | 3.12 | 02:22:33Z | Stopped | 256 | 2,553.23 | 1,276.50 | 1,276.73 | 83.8/153.0/221.9 |
| F | 3.13 | 02:23:03Z | Stopped | 256 | 2,598.13 | 1,298.90 | 1,299.23 | 81.0/146.7/192.5 |
| F | 3.14 | 02:23:33Z | Stopped | 256 | 2,847.33 | 1,424.13 | 1,423.20 | 78.5/140.1/179.5 |
| F | 3.15 | 02:24:03Z | Stopped | 256 | 2,938.07 | 1,468.63 | 1,469.43 | 73.6/132.5/169.5 |
| F | 3.16 | 02:24:33Z | Stopped | 256 | 2,883.73 | 1,441.57 | 1,442.17 | 73.9/131.8/200.4 |
| F | 3.17 | 02:25:03Z | Stopped | 256 | 2,972.57 | 1,486.50 | 1,486.07 | 73.9/115.4/141.8 |
| F | 3.18 | 02:25:33Z | Stopped | 256 | 2,703.70 | 1,351.90 | 1,351.80 | 79.4/136.1/203.7 |
| F | 3.19 | 02:26:03Z | Stopped | 256 | 2,993.93 | 1,496.57 | 1,497.37 | 71.7/112.5/260.0 |
| F | 3.20 | 02:26:33Z | Stopped | 256 | 3,007.10 | 1,503.57 | 1,503.53 | 72.9/112.4/133.2 |
| F | 3.21 | 02:27:03Z | Stopped | 256 | 3,029.23 | 1,515.27 | 1,513.97 | 73.4/123.7/174.1 |
| F | 3.22 | 02:27:33Z | Stopped | 256 | 2,551.70 | 1,275.53 | 1,276.17 | 82.4/145.1/199.8 |
| F | 3.23 | 02:28:03Z | Stopped | 256 | 2,124.13 | 1,062.37 | 1,061.77 | 86.7/187.2/273.1 |
| F | 3.24 | 02:28:33Z | Stopped | 256 | 2,319.17 | 1,158.80 | 1,160.37 | 86.2/155.5/605.6 |
| F | 3.25 | 02:29:03Z | Stopped | 256 | 2,884.77 | 1,442.97 | 1,441.80 | 74.5/125.6/159.8 |
| F | 3.26 | 02:29:33Z | Stopped | 256 | 2,753.97 | 1,376.93 | 1,377.03 | 75.7/118.3/142.5 |
| F | 3.27 | 02:30:03Z | Stopped | 256 | 2,601.50 | 1,300.87 | 1,300.63 | 75.3/128.8/166.6 |
| F | 3.28 | 02:30:33Z | Stopped | 256 | 2,544.70 | 1,272.20 | 1,272.50 | 77.7/123.5/157.9 |
| F | 3.29 | 02:31:03Z | Stopped | 256 | 3,050.77 | 1,525.57 | 1,525.20 | 71.8/117.2/158.3 |
| F | 3.30 | 02:31:33Z | Stopped | 256 | 2,050.20 | 1,024.04 | 1,026.17 | 86.1/212.9/905.9 |
| F | 4.1 | 02:32:34Z | Stopped | 1 | 11.73 | 5.87 | 5.87 | 84.8/96.3/103.8 |
| F | 4.2 | 02:33:04Z | Stopped | 2 | 22.47 | 11.23 | 11.23 | 87.9/102.1/175.9 |
| F | 4.3 | 02:33:34Z | Stopped | 4 | 46.73 | 23.40 | 23.33 | 85.2/96.8/107.1 |
| F | 4.4 | 02:34:04Z | Stopped | 8 | 90.80 | 45.37 | 45.43 | 86.5/100.9/182.1 |
| F | 4.5 | 02:34:34Z | Stopped | 16 | 227.60 | 113.80 | 113.80 | 65.3/93.7/129.1 |
| F | 4.6 | 02:35:04Z | Stopped | 32 | 449.37 | 224.83 | 224.53 | 66.5/99.2/133.2 |
| F | 4.7 | 02:35:34Z | Stopped | 64 | 934.23 | 467.00 | 467.23 | 63.5/98.4/114.9 |
| F | 4.8 | 02:36:04Z | Stopped | 128 | 1,746.40 | 873.03 | 873.37 | 63.3/102.2/126.2 |
| F | 4.9 | 02:36:34Z | Stopped | 256 | 2,369.77 | 1,185.57 | 1,184.20 | 79.9/132.9/172.8 |
| F | 4.10 | 02:37:04Z | Stopped | 501 | 1,892.07 | 947.83 | 944.23 | 158.3/241.9/286.4 |
| F | 4.11 | 02:37:34Z | Stopped | 501 | 2,770.03 | 1,387.77 | 1,382.27 | 109.4/190.9/255.0 |
| F | 4.12 | 02:38:04Z | Stopped | 501 | 2,802.70 | 1,404.63 | 1,398.07 | 117.1/181.4/239.8 |
| F | 4.13 | 02:38:34Z | Stopped | 501 | 2,451.87 | 1,228.37 | 1,223.50 | 153.8/314.5/1187.2 |
| F | 4.14 | 02:39:04Z | Stopped | 501 | 2,493.20 | 1,250.53 | 1,242.67 | 135.4/213.1/296.6 |
| F | 4.15 | 02:39:34Z | Stopped | 501 | 2,577.47 | 1,291.33 | 1,286.13 | 125.0/169.6/194.8 |
| F | 4.16 | 02:40:04Z | Stopped | 501 | 2,561.90 | 1,283.30 | 1,278.60 | 122.0/207.2/811.9 |
| F | 4.17 | 02:40:34Z | Stopped | 501 | 2,773.40 | 1,389.23 | 1,384.17 | 121.3/174.5/202.2 |
| F | 4.18 | 02:41:04Z | Stopped | 501 | 2,438.93 | 1,222.23 | 1,216.70 | 133.6/205.4/258.1 |
| F | 4.19 | 02:41:34Z | Stopped | 501 | 2,662.50 | 1,334.27 | 1,328.23 | 142.8/229.0/282.9 |
| F | 4.20 | 02:42:04Z | Stopped | 501 | 1,880.40 | 942.27 | 938.13 | 168.5/265.2/575.4 |
| F | 4.21 | 02:42:34Z | Stopped | 501 | 2,420.77 | 1,212.17 | 1,208.60 | 140.2/221.8/391.1 |
| F | 4.22 | 02:43:04Z | Stopped | 501 | 2,576.10 | 1,291.80 | 1,284.30 | 122.1/206.6/509.0 |
| F | 4.23 | 02:43:34Z | Stopped | 501 | 2,911.70 | 1,457.90 | 1,453.80 | 115.8/180.4/229.2 |
| F | 4.24 | 02:44:04Z | Stopped | 501 | 2,904.00 | 1,455.67 | 1,448.33 | 123.4/205.0/276.9 |
| F | 4.25 | 02:44:34Z | Stopped | 501 | 2,355.33 | 1,180.00 | 1,175.33 | 143.5/479.2/1520.1 |
| F | 4.26 | 02:45:04Z | Stopped | 501 | 2,897.83 | 1,452.47 | 1,445.37 | 128.4/204.8/293.9 |
| F | 4.27 | 02:45:34Z | Stopped | 501 | 2,943.60 | 1,473.93 | 1,469.67 | 142.0/208.2/248.7 |
| F | 4.28 | 02:46:04Z | Stopped | 501 | 2,952.43 | 1,480.50 | 1,471.93 | 123.1/205.8/297.6 |
| F | 4.29 | 02:46:34Z | Stopped | 501 | 2,622.70 | 1,313.87 | 1,308.83 | 143.4/235.8/876.3 |
| F | 4.30 | 02:47:04Z | Stopped | 501 | 2,973.37 | 1,490.37 | 1,483.00 | 137.7/220.4/305.0 |
| F | 4.31 | 02:47:34Z | Stopped | 501 | 2,811.67 | 1,408.47 | 1,403.20 | 141.3/219.3/961.4 |
| F | 4.32 | 02:48:04Z | Stopped | 501 | 2,403.63 | 1,204.10 | 1,199.53 | 148.4/322.0/1083.2 |
| F | 4.33 | 02:48:34Z | Stopped | 501 | 2,852.13 | 1,429.03 | 1,423.10 | 138.0/233.9/354.9 |
| F | 4.34 | 02:49:04Z | Stopped | 501 | 2,814.90 | 1,410.63 | 1,404.27 | 121.2/179.3/225.5 |
| F | 4.35 | 02:49:34Z | Stopped | 501 | 2,582.67 | 1,294.10 | 1,288.57 | 142.5/230.1/315.6 |
| F | 4.36 | 02:50:04Z | Stopped | 501 | 2,437.13 | 1,221.40 | 1,215.73 | 125.6/195.8/732.4 |
| F | 4.37 | 02:50:34Z | Stopped | 501 | 2,310.03 | 1,156.80 | 1,153.23 | 133.9/192.1/255.1 |
| F | 4.38 | 02:51:04Z | Stopped | 501 | 2,855.93 | 1,431.77 | 1,424.17 | 117.4/188.2/251.6 |
| F | 4.39 | 02:51:34Z | Stopped | 501 | 2,395.27 | 1,199.83 | 1,195.43 | 145.2/312.8/1865.2 |
| F | 4.40 | 02:52:04Z | Stopped | 501 | 2,939.47 | 1,473.37 | 1,466.10 | 128.3/217.8/484.9 |
| F | 4.41 | 02:52:34Z | Stopped | 501 | 2,739.50 | 1,372.33 | 1,367.17 | 132.5/208.4/773.2 |
| F | 4.42 | 02:53:04Z | Stopped | 501 | 2,807.67 | 1,406.80 | 1,400.87 | 118.9/173.8/207.0 |
| F | 4.43 | 02:53:34Z | Stopped | 501 | 2,579.67 | 1,295.70 | 1,283.97 | 141.5/279.6/1057.7 |
| F | 4.44 | 02:54:04Z | Stopped | 501 | 2,420.40 | 1,213.17 | 1,207.23 | 147.7/273.2/1537.3 |
| F | 4.45 | 02:54:34Z | Stopped | 501 | 2,328.43 | 1,166.20 | 1,162.23 | 160.3/443.8/1323.3 |
| F | 4.46 | 02:55:04Z | Stopped | 501 | 2,677.33 | 1,341.27 | 1,336.07 | 152.4/255.4/1117.2 |
| F | 4.47 | 02:55:34Z | Stopped | 501 | 2,878.87 | 1,443.00 | 1,435.87 | 121.0/240.2/1056.7 |
| F | 4.48 | 02:56:04Z | Stopped | 501 | 2,881.33 | 1,444.53 | 1,436.80 | 127.9/230.6/475.2 |
| F | 4.49 | 02:56:34Z | Stopped | 501 | 2,539.23 | 1,272.20 | 1,267.03 | 157.2/281.8/953.7 |
| F | 4.50 | 02:57:04Z | Stopped | 501 | 2,828.90 | 1,423.53 | 1,405.37 | 122.2/205.1/928.8 |
| F | 4.51 | 02:57:34Z | Stopped | 501 | 3,015.83 | 1,511.33 | 1,504.50 | 113.6/183.6/236.2 |
| F | 4.52 | 02:58:04Z | Stopped | 501 | 2,661.63 | 1,336.80 | 1,324.83 | 119.8/174.3/269.0 |
| F | 4.53 | 02:58:34Z | Stopped | 501 | 2,351.33 | 1,178.60 | 1,172.73 | 145.6/291.1/1024.0 |
| F | 4.54 | 02:59:04Z | Stopped | 501 | 2,482.50 | 1,243.73 | 1,238.77 | 140.7/222.3/1176.6 |
| F | 4.55 | 02:59:34Z | Stopped | 501 | 2,783.43 | 1,394.20 | 1,389.23 | 145.9/216.3/253.2 |
| F | 4.56 | 03:00:04Z | Stopped | 501 | 2,539.13 | 1,272.77 | 1,266.37 | 124.0/255.2/1240.3 |
| F | 4.57 | 03:00:34Z | Stopped | 501 | 2,748.97 | 1,378.47 | 1,370.50 | 140.3/223.7/374.0 |
| F | 4.58 | 03:01:04Z | Stopped | 501 | 2,892.87 | 1,449.80 | 1,443.07 | 111.3/185.3/939.0 |
| F | 4.59 | 03:01:34Z | Stopped | 501 | 2,366.80 | 1,185.30 | 1,181.50 | 145.6/376.4/1388.3 |
| F | 4.60 | 03:02:04Z | Stopped | 501 | 2,409.13 | 1,206.35 | 1,202.77 | 136.5/241.8/1166.3 |

### r13b-writes (F)

| Mark | Burst.step | Start UTC | CDC | Workers | Replies/s | Reads/s | Writes/s | p50/p95/p99 ms |
| --- | --- | --- | --- | --- | --- | --- | --- | --- |
| F | 1.1 | 03:05:47Z | Stopped | 1 | 11.37 | 0.00 | 11.37 | 86.7/95.9/98.9 |
| F | 1.2 | 03:06:17Z | Stopped | 2 | 22.57 | 0.00 | 22.57 | 87.7/97.1/102.3 |
| F | 1.3 | 03:06:47Z | Stopped | 4 | 44.80 | 0.00 | 44.80 | 88.0/98.0/115.2 |
| F | 1.4 | 03:07:17Z | Stopped | 8 | 89.53 | 0.00 | 89.53 | 86.8/98.9/118.8 |
| F | 1.5 | 03:07:47Z | Stopped | 16 | 224.47 | 0.00 | 224.47 | 65.1/96.6/106.6 |
| F | 1.6 | 03:08:17Z | Stopped | 32 | 425.87 | 0.00 | 425.87 | 70.8/98.9/105.2 |
| F | 2.1 | 03:09:17Z | Stopped | 1 | 10.27 | 0.00 | 10.27 | 96.2/103.6/114.1 |
| F | 2.2 | 03:09:47Z | Stopped | 2 | 21.13 | 0.00 | 21.13 | 93.8/102.9/126.7 |
| F | 2.3 | 03:10:17Z | Stopped | 4 | 43.37 | 0.00 | 43.37 | 90.9/101.2/116.3 |
| F | 2.4 | 03:10:47Z | Stopped | 8 | 86.30 | 0.00 | 86.30 | 90.1/103.6/132.7 |
| F | 2.5 | 03:11:17Z | Stopped | 16 | 221.57 | 0.00 | 221.57 | 67.2/97.3/110.6 |
| F | 2.6 | 03:11:47Z | Stopped | 32 | 412.60 | 0.00 | 412.60 | 72.7/102.4/120.2 |
| F | 2.7 | 03:12:17Z | Stopped | 64 | 815.63 | 0.00 | 815.63 | 71.6/108.3/130.9 |
| F | 2.8 | 03:12:47Z | Stopped | 128 | 1,559.13 | 0.00 | 1,559.13 | 71.1/114.7/144.4 |
| F | 2.9 | 03:13:17Z | Stopped | 256 | 1,864.57 | 0.00 | 1,864.57 | 124.9/196.8/275.7 |
| F | 2.10 | 03:13:47Z | Stopped | 501 | 1,800.17 | 0.00 | 1,800.17 | 239.6/390.0/1400.5 |
| F | 2.11 | 03:14:17Z | Stopped | 501 | 1,534.23 | 11.20 | 1,523.03 | 251.8/699.3/1650.2 |
| F | 2.12 | 03:14:47Z | Stopped | 501 | 1,340.80 | 5.70 | 1,335.10 | 294.5/981.5/2053.0 |
| F | 2.13 | 03:15:17Z | Stopped | 501 | 1,322.73 | 6.30 | 1,316.43 | 298.0/1328.3/2059.6 |
| F | 2.14 | 03:15:47Z | Stopped | 501 | 1,751.70 | 14.97 | 1,736.73 | 244.0/361.4/2055.3 |
| F | 2.15 | 03:16:17Z | Stopped | 501 | 1,431.13 | 0.77 | 1,430.37 | 283.8/562.6/1730.2 |
| F | 2.16 | 03:16:47Z | Stopped | 501 | 1,318.93 | 14.37 | 1,304.57 | 276.2/1300.0/2064.0 |
| F | 2.17 | 03:17:17Z | Stopped | 501 | 1,375.17 | 10.17 | 1,365.00 | 293.0/1105.8/2049.2 |
| F | 2.18 | 03:17:47Z | Stopped | 501 | 1,254.90 | 16.69 | 1,238.20 | 293.7/1346.0/2079.3 |
| F | 3.1 | 03:18:47Z | Stopped | 1 | 9.93 | 0.00 | 9.93 | 97.5/111.0/186.9 |
| F | 3.2 | 03:19:17Z | Stopped | 2 | 21.53 | 0.00 | 21.53 | 92.7/101.0/105.0 |
| F | 3.3 | 03:19:47Z | Stopped | 4 | 44.07 | 0.00 | 44.07 | 87.4/99.6/117.8 |
| F | 3.4 | 03:20:17Z | Stopped | 8 | 90.20 | 0.00 | 90.20 | 86.8/97.8/103.7 |
| F | 3.5 | 03:20:47Z | Stopped | 16 | 227.47 | 0.00 | 227.47 | 66.4/94.6/100.7 |
| F | 3.6 | 03:21:17Z | Stopped | 32 | 415.77 | 0.00 | 415.77 | 71.5/100.0/116.7 |
| F | 3.7 | 03:21:47Z | Stopped | 64 | 879.30 | 0.00 | 879.30 | 66.4/100.0/104.2 |
| F | 3.8 | 03:22:17Z | Stopped | 128 | 1,525.80 | 0.00 | 1,525.80 | 69.3/117.0/397.0 |
| F | 3.9 | 03:22:47Z | Stopped | 256 | 1,750.27 | 0.00 | 1,750.27 | 128.2/202.6/690.9 |
| F | 3.10 | 03:23:17Z | Stopped | 501 | 1,452.70 | 9.53 | 1,443.17 | 279.6/734.0/1903.7 |
| F | 3.11 | 03:23:47Z | Stopped | 501 | 1,241.00 | 17.03 | 1,223.97 | 313.8/1156.0/2060.4 |
| F | 3.12 | 03:24:17Z | Stopped | 501 | 1,319.63 | 22.97 | 1,296.67 | 252.3/1539.2/2069.0 |
| F | 3.13 | 03:24:47Z | Stopped | 501 | 1,720.03 | 0.97 | 1,719.07 | 236.6/368.9/1659.2 |
| F | 3.14 | 03:25:17Z | Stopped | 501 | 1,379.43 | 0.00 | 1,379.43 | 316.8/674.5/1271.6 |
| F | 3.15 | 03:25:47Z | Stopped | 501 | 1,492.67 | 0.00 | 1,492.67 | 321.8/473.4/756.7 |
| F | 3.16 | 03:26:17Z | Stopped | 501 | 1,418.37 | 0.00 | 1,418.37 | 292.8/531.2/1851.9 |
| F | 3.17 | 03:26:47Z | Stopped | 501 | 1,276.80 | 7.80 | 1,269.00 | 295.5/1415.9/2031.3 |
| F | 3.18 | 03:27:17Z | Stopped | 501 | 1,510.27 | 11.27 | 1,499.00 | 256.9/902.5/1956.7 |
| F | 3.19 | 03:27:47Z | Stopped | 501 | 1,724.03 | 0.00 | 1,724.03 | 251.4/506.7/1167.8 |
| F | 3.20 | 03:28:17Z | Stopped | 501 | 1,454.47 | 11.83 | 1,442.63 | 278.6/888.2/2055.3 |
| F | 3.21 | 03:28:47Z | Stopped | 501 | 1,254.07 | 18.40 | 1,235.67 | 287.2/1253.6/2070.7 |
| F | 3.22 | 03:29:17Z | Stopped | 501 | 1,343.53 | 9.47 | 1,334.07 | 287.3/1222.2/2050.5 |
| F | 3.23 | 03:29:47Z | Stopped | 501 | 1,398.03 | 0.00 | 1,398.03 | 308.5/693.2/1214.3 |
| F | 3.24 | 03:30:17Z | Stopped | 501 | 1,334.97 | 10.27 | 1,324.70 | 299.6/1003.0/2050.9 |
| F | 3.25 | 03:30:47Z | Stopped | 501 | 1,259.23 | 1.33 | 1,257.90 | 310.6/1157.8/1976.3 |
| F | 3.26 | 03:31:17Z | Stopped | 501 | 1,172.03 | 4.90 | 1,167.13 | 307.6/1397.5/2049.4 |
| F | 3.27 | 03:31:47Z | Stopped | 501 | 1,240.27 | 0.00 | 1,240.27 | 324.7/1038.1/1699.5 |
| F | 3.28 | 03:32:17Z | Stopped | 501 | 1,490.07 | 0.00 | 1,490.07 | 283.7/728.7/1499.4 |
| F | 3.29 | 03:32:47Z | Stopped | 501 | 1,714.73 | 0.00 | 1,714.73 | 242.7/667.4/1514.5 |
| F | 3.30 | 03:33:17Z | Stopped | 501 | 1,668.20 | 0.00 | 1,668.20 | 249.6/847.9/1281.5 |
| F | 4.1 | 03:34:17Z | Stopped | 1 | 9.60 | 0.00 | 9.60 | 92.1/153.8/432.7 |
| F | 4.2 | 03:34:47Z | Stopped | 2 | 21.63 | 0.00 | 21.63 | 89.4/103.5/130.1 |
| F | 4.3 | 03:35:17Z | Stopped | 4 | 45.17 | 0.00 | 45.17 | 86.8/98.1/109.4 |
| F | 4.4 | 03:35:47Z | Stopped | 8 | 90.53 | 0.00 | 90.53 | 86.4/98.2/111.4 |
| F | 4.5 | 03:36:17Z | Stopped | 16 | 227.50 | 0.00 | 227.50 | 64.0/96.5/104.7 |
| F | 4.6 | 03:36:47Z | Stopped | 32 | 421.00 | 0.00 | 421.00 | 72.0/99.5/111.4 |
| F | 4.7 | 03:37:17Z | Stopped | 64 | 856.37 | 0.00 | 856.37 | 67.7/101.9/119.1 |
| F | 4.8 | 03:37:47Z | Stopped | 128 | 1,507.13 | 0.00 | 1,507.13 | 72.2/132.2/169.1 |
| F | 4.9 | 03:38:17Z | Stopped | 256 | 1,624.93 | 0.00 | 1,624.93 | 126.6/242.6/467.1 |
| F | 4.10 | 03:38:47Z | Stopped | 501 | 1,633.23 | 6.67 | 1,626.57 | 251.4/830.3/1942.3 |
| F | 4.11 | 03:39:17Z | Stopped | 501 | 1,414.07 | 0.00 | 1,414.07 | 298.1/819.6/1496.1 |
| F | 4.12 | 03:39:47Z | Stopped | 501 | 1,201.43 | 12.47 | 1,188.97 | 285.7/1605.4/2060.7 |
| F | 4.13 | 03:40:17Z | Stopped | 501 | 1,302.40 | 8.33 | 1,294.07 | 299.7/1223.0/2050.8 |
| F | 4.14 | 03:40:47Z | Stopped | 501 | 1,289.10 | 7.77 | 1,281.33 | 297.0/1215.0/2051.2 |
| F | 4.15 | 03:41:17Z | Stopped | 501 | 1,245.07 | 16.03 | 1,229.03 | 303.5/1453.8/2068.4 |
| F | 4.16 | 03:41:47Z | Stopped | 501 | 1,326.60 | 12.40 | 1,314.20 | 308.2/1004.4/2050.8 |
| F | 4.17 | 03:42:17Z | Stopped | 501 | 1,384.40 | 15.90 | 1,368.50 | 290.2/723.6/2076.0 |
| F | 4.18 | 03:42:47Z | Stopped | 501 | 1,321.53 | 20.57 | 1,300.97 | 261.1/999.0/2057.7 |
| F | 4.19 | 03:43:17Z | Stopped | 501 | 1,281.87 | 9.00 | 1,272.87 | 281.2/1029.8/2004.2 |
| F | 4.20 | 03:43:47Z | Stopped | 501 | 1,200.87 | 10.40 | 1,190.47 | 302.1/1034.7/2060.6 |
| F | 4.21 | 03:44:17Z | Stopped | 501 | 1,504.83 | 8.17 | 1,496.67 | 271.0/721.9/1900.0 |
| F | 4.22 | 03:44:47Z | Stopped | 501 | 1,633.97 | 0.00 | 1,633.97 | 226.5/361.8/1631.7 |
| F | 4.23 | 03:45:17Z | Stopped | 501 | 1,561.13 | 1.07 | 1,560.07 | 255.5/454.9/1402.9 |
| F | 4.24 | 03:45:47Z | Stopped | 501 | 1,685.90 | 4.50 | 1,681.40 | 233.1/535.4/2017.0 |
| F | 4.25 | 03:46:17Z | Stopped | 501 | 1,501.60 | 0.00 | 1,501.60 | 268.5/736.0/1361.4 |
| F | 4.26 | 03:46:47Z | Stopped | 501 | 1,326.93 | 18.47 | 1,308.47 | 308.3/983.5/2056.2 |
| F | 4.27 | 03:47:17Z | Stopped | 501 | 1,213.03 | 0.00 | 1,213.03 | 302.8/1071.7/1963.5 |
| F | 4.28 | 03:47:47Z | Stopped | 501 | 1,071.07 | 23.63 | 1,047.43 | 316.1/1680.0/2081.2 |
| F | 4.29 | 03:48:17Z | Stopped | 501 | 1,470.47 | 1.37 | 1,469.10 | 279.0/644.5/1325.3 |
| F | 4.30 | 03:48:47Z | Stopped | 501 | 1,673.37 | 0.00 | 1,673.37 | 245.6/586.1/989.2 |
| F | 4.31 | 03:49:17Z | Stopped | 501 | 1,573.07 | 0.53 | 1,572.53 | 260.8/516.2/1337.4 |
| F | 4.32 | 03:49:47Z | Stopped | 501 | 1,636.77 | 14.60 | 1,622.17 | 224.3/799.6/2054.9 |
| F | 4.33 | 03:50:17Z | Stopped | 501 | 1,368.63 | 0.00 | 1,368.63 | 281.7/911.4/1599.2 |
| F | 4.34 | 03:50:47Z | Stopped | 501 | 1,222.17 | 10.60 | 1,211.57 | 294.1/1424.0/2052.0 |
| F | 4.35 | 03:51:17Z | Stopped | 501 | 1,201.87 | 32.60 | 1,169.27 | 304.5/1336.9/2068.0 |
| F | 4.36 | 03:51:47Z | Stopped | 501 | 1,194.10 | 9.80 | 1,184.30 | 300.8/1209.1/2054.5 |
| F | 4.37 | 03:52:17Z | Stopped | 501 | 1,218.83 | 5.67 | 1,213.17 | 306.2/1273.1/1981.4 |
| F | 4.38 | 03:52:47Z | Stopped | 501 | 1,245.47 | 17.60 | 1,227.87 | 308.7/1150.7/2062.7 |
| F | 4.39 | 03:53:17Z | Stopped | 501 | 1,413.47 | 0.00 | 1,413.47 | 283.8/636.9/1353.5 |
| F | 4.40 | 03:53:47Z | Stopped | 501 | 1,645.10 | 0.00 | 1,645.10 | 244.1/392.0/1120.1 |
| F | 4.41 | 03:54:17Z | Stopped | 501 | 1,395.93 | 0.00 | 1,395.93 | 248.2/717.8/1955.1 |
| F | 4.42 | 03:54:47Z | Stopped | 501 | 1,193.33 | 0.00 | 1,193.33 | 304.7/1144.1/1761.3 |
| F | 4.43 | 03:55:17Z | Stopped | 501 | 1,066.90 | 26.80 | 1,040.10 | 290.9/1304.7/2085.0 |
| F | 4.44 | 03:55:47Z | Stopped | 501 | 1,250.37 | 7.37 | 1,243.00 | 316.7/1167.3/2063.9 |
| F | 4.45 | 03:56:17Z | Stopped | 501 | 1,550.73 | 9.30 | 1,541.43 | 244.3/678.6/1538.8 |
| F | 4.46 | 03:56:47Z | Stopped | 501 | 1,643.17 | 5.23 | 1,637.93 | 239.0/372.8/1714.4 |
| F | 4.47 | 03:57:17Z | Stopped | 501 | 1,479.83 | 18.37 | 1,461.47 | 258.7/609.9/2055.8 |
| F | 4.48 | 03:57:47Z | Stopped | 501 | 1,613.30 | 0.00 | 1,613.30 | 242.2/578.2/1316.7 |
| F | 4.49 | 03:58:17Z | Stopped | 501 | 1,352.27 | 2.67 | 1,349.60 | 228.9/975.4/2051.5 |
| F | 4.50 | 03:58:47Z | Stopped | 501 | 1,171.67 | 0.00 | 1,171.67 | 291.0/1250.2/1974.3 |
| F | 4.51 | 03:59:17Z | Stopped | 501 | 1,212.23 | 9.97 | 1,202.27 | 274.2/1247.4/2054.1 |
| F | 4.52 | 03:59:47Z | Stopped | 501 | 1,310.40 | 10.30 | 1,300.10 | 276.4/907.3/2052.5 |
| F | 4.53 | 04:00:17Z | Stopped | 501 | 1,653.40 | 0.00 | 1,653.40 | 221.0/832.6/1629.3 |
| F | 4.54 | 04:00:47Z | Stopped | 501 | 1,591.00 | 0.00 | 1,591.00 | 212.8/1008.6/1459.4 |
| F | 4.55 | 04:01:17Z | Stopped | 501 | 1,329.40 | 6.47 | 1,322.93 | 262.8/947.8/2057.6 |
| F | 4.56 | 04:01:47Z | Stopped | 501 | 1,178.13 | 6.03 | 1,172.10 | 302.8/1334.5/1860.8 |
| F | 4.57 | 04:02:17Z | Stopped | 501 | 1,132.50 | 31.33 | 1,101.17 | 265.1/1721.7/2074.1 |
| F | 4.58 | 04:02:47Z | Stopped | 501 | 1,270.17 | 16.33 | 1,253.83 | 310.3/1187.7/2057.7 |
| F | 4.59 | 04:03:17Z | Stopped | 501 | 1,272.60 | 11.13 | 1,261.47 | 294.5/1080.3/2056.7 |
| F | 4.60 | 04:03:47Z | Stopped | 501 | 1,325.67 | 36.21 | 1,289.47 | 232.1/1775.2/2130.4 |

### r13b-reads (F)

| Mark | Burst.step | Start UTC | CDC | Workers | Replies/s | Reads/s | Writes/s | p50/p95/p99 ms |
| --- | --- | --- | --- | --- | --- | --- | --- | --- |
| F | 1.1 | 04:07:26Z | Stopped | 1 | 11.37 | 11.37 | 0.00 | 86.0/111.6/148.4 |
| F | 1.2 | 04:07:56Z | Stopped | 2 | 24.30 | 24.30 | 0.00 | 83.3/99.8/121.7 |
| F | 1.3 | 04:08:26Z | Stopped | 4 | 48.67 | 48.67 | 0.00 | 82.9/93.8/109.1 |
| F | 1.4 | 04:08:56Z | Stopped | 8 | 98.43 | 98.43 | 0.00 | 82.4/94.5/105.6 |
| F | 1.5 | 04:09:26Z | Stopped | 16 | 207.90 | 207.90 | 0.00 | 67.8/98.9/229.6 |
| F | 1.6 | 04:09:56Z | Stopped | 32 | 478.12 | 478.12 | 0.00 | 64.1/84.7/96.1 |
| F | 2.1 | 04:10:56Z | Stopped | 1 | 12.13 | 12.13 | 0.00 | 85.1/90.6/95.1 |
| F | 2.2 | 04:11:26Z | Stopped | 2 | 25.07 | 25.07 | 0.00 | 83.2/91.5/104.1 |
| F | 2.3 | 04:11:56Z | Stopped | 4 | 48.73 | 48.73 | 0.00 | 81.9/98.9/130.6 |
| F | 2.4 | 04:12:26Z | Stopped | 8 | 100.37 | 100.37 | 0.00 | 81.1/92.0/117.7 |
| F | 2.5 | 04:12:56Z | Stopped | 16 | 231.03 | 231.03 | 0.00 | 65.1/87.1/106.4 |
| F | 2.6 | 04:13:26Z | Stopped | 32 | 491.77 | 491.77 | 0.00 | 63.4/78.6/96.2 |
| F | 2.7 | 04:13:56Z | Stopped | 64 | 1,001.07 | 1,001.07 | 0.00 | 62.0/77.6/94.8 |
| F | 2.8 | 04:14:26Z | Stopped | 128 | 1,935.20 | 1,935.20 | 0.00 | 61.0/81.4/142.6 |
| F | 2.9 | 04:14:56Z | Stopped | 256 | 2,854.63 | 2,854.63 | 0.00 | 71.1/98.3/113.8 |
| F | 2.10 | 04:15:26Z | Stopped | 501 | 2,846.53 | 2,846.53 | 0.00 | 112.8/155.3/181.5 |
| F | 2.11 | 04:15:56Z | Stopped | 501 | 2,533.73 | 2,533.73 | 0.00 | 121.8/174.6/263.9 |
| F | 2.12 | 04:16:26Z | Stopped | 501 | 2,266.33 | 2,266.33 | 0.00 | 133.6/194.9/228.8 |
| F | 2.13 | 04:16:56Z | Stopped | 501 | 2,179.53 | 2,179.53 | 0.00 | 136.2/210.1/254.2 |
| F | 2.14 | 04:17:26Z | Stopped | 501 | 2,436.23 | 2,436.23 | 0.00 | 127.1/183.1/220.1 |
| F | 2.15 | 04:17:56Z | Stopped | 501 | 2,308.97 | 2,308.97 | 0.00 | 129.9/196.8/286.9 |
| F | 2.16 | 04:18:26Z | Stopped | 501 | 2,566.57 | 2,566.57 | 0.00 | 121.2/171.8/200.3 |
| F | 2.17 | 04:18:56Z | Stopped | 501 | 2,644.17 | 2,644.17 | 0.00 | 118.1/166.0/224.3 |
| F | 2.18 | 04:19:26Z | Stopped | 501 | 3,251.79 | 3,251.79 | 0.00 | 106.1/133.0/182.2 |
| F | 3.1 | 04:20:27Z | Stopped | 1 | 11.77 | 11.77 | 0.00 | 85.8/100.9/120.6 |
| F | 3.2 | 04:20:57Z | Stopped | 2 | 23.83 | 23.83 | 0.00 | 86.8/93.7/118.0 |
| F | 3.3 | 04:21:27Z | Stopped | 4 | 49.03 | 49.03 | 0.00 | 83.4/90.0/98.3 |
| F | 3.4 | 04:21:57Z | Stopped | 8 | 99.93 | 99.93 | 0.00 | 82.8/90.8/95.0 |
| F | 3.5 | 04:22:27Z | Stopped | 16 | 234.37 | 234.37 | 0.00 | 65.1/85.0/90.3 |
| F | 3.6 | 04:22:57Z | Stopped | 32 | 494.20 | 494.20 | 0.00 | 63.2/74.9/85.7 |
| F | 3.7 | 04:23:27Z | Stopped | 64 | 964.90 | 964.90 | 0.00 | 63.5/75.7/83.3 |
| F | 3.8 | 04:23:57Z | Stopped | 128 | 2,021.23 | 2,021.23 | 0.00 | 60.5/75.0/84.3 |
| F | 3.9 | 04:24:27Z | Stopped | 256 | 3,432.97 | 3,432.97 | 0.00 | 66.5/82.1/97.7 |
| F | 3.10 | 04:24:57Z | Stopped | 501 | 3,559.17 | 3,559.17 | 0.00 | 100.2/154.4/196.7 |
| F | 3.11 | 04:25:27Z | Stopped | 501 | 3,039.73 | 3,039.73 | 0.00 | 109.9/144.6/162.2 |
| F | 3.12 | 04:25:57Z | Stopped | 501 | 3,064.57 | 3,064.57 | 0.00 | 108.6/148.9/166.3 |
| F | 3.13 | 04:26:27Z | Stopped | 501 | 2,951.83 | 2,951.83 | 0.00 | 112.2/140.7/158.9 |
| F | 3.14 | 04:26:57Z | Stopped | 501 | 3,003.57 | 3,003.57 | 0.00 | 109.5/151.7/168.8 |
| F | 3.15 | 04:27:27Z | Stopped | 501 | 2,969.30 | 2,969.30 | 0.00 | 110.2/151.8/165.7 |
| F | 3.16 | 04:27:57Z | Stopped | 501 | 2,878.10 | 2,878.10 | 0.00 | 114.9/146.3/164.6 |
| F | 3.17 | 04:28:27Z | Stopped | 501 | 2,939.03 | 2,939.03 | 0.00 | 111.9/148.8/165.5 |
| F | 3.18 | 04:28:57Z | Stopped | 501 | 3,014.07 | 3,014.07 | 0.00 | 109.3/148.7/164.6 |
| F | 3.19 | 04:29:27Z | Stopped | 501 | 3,033.90 | 3,033.90 | 0.00 | 109.0/152.1/169.9 |
| F | 3.20 | 04:29:57Z | Stopped | 501 | 2,944.87 | 2,944.87 | 0.00 | 111.9/177.4/248.9 |
| F | 3.21 | 04:30:27Z | Stopped | 501 | 3,031.53 | 3,031.53 | 0.00 | 108.1/154.1/178.2 |
| F | 3.22 | 04:30:57Z | Stopped | 501 | 2,923.53 | 2,923.53 | 0.00 | 113.2/153.4/169.6 |
| F | 3.23 | 04:31:27Z | Stopped | 501 | 3,085.70 | 3,085.70 | 0.00 | 107.3/147.7/165.9 |
| F | 3.24 | 04:31:57Z | Stopped | 501 | 2,779.13 | 2,779.13 | 0.00 | 116.2/153.8/193.1 |
| F | 3.25 | 04:32:27Z | Stopped | 501 | 3,012.80 | 3,012.80 | 0.00 | 107.7/151.7/180.0 |
| F | 3.26 | 04:32:57Z | Stopped | 501 | 3,016.87 | 3,016.87 | 0.00 | 108.5/151.1/172.4 |
| F | 3.27 | 04:33:27Z | Stopped | 501 | 2,877.60 | 2,877.60 | 0.00 | 114.8/144.2/165.5 |
| F | 3.28 | 04:33:57Z | Stopped | 501 | 2,896.07 | 2,896.07 | 0.00 | 112.7/153.4/176.9 |
| F | 3.29 | 04:34:27Z | Stopped | 501 | 3,017.40 | 3,017.40 | 0.00 | 109.5/147.4/167.8 |
| F | 3.30 | 04:34:57Z | Stopped | 501 | 1,622.94 | 1,622.94 | 0.00 | 109.5/166.1/246.6 |
| F | 4.1 | 04:36:23Z | Stopped | 1 | 12.27 | 12.27 | 0.00 | 84.0/90.9/109.9 |
| F | 4.2 | 04:36:53Z | Stopped | 2 | 24.90 | 24.90 | 0.00 | 83.0/88.1/98.7 |
| F | 4.3 | 04:37:23Z | Stopped | 4 | 50.43 | 50.43 | 0.00 | 82.9/87.6/90.9 |
| F | 4.4 | 04:37:53Z | Stopped | 8 | 100.50 | 100.50 | 0.00 | 82.8/92.5/109.8 |
| F | 4.5 | 04:38:23Z | Stopped | 16 | 232.70 | 232.70 | 0.00 | 64.1/88.6/103.4 |
| F | 4.6 | 04:38:53Z | Stopped | 32 | 494.67 | 494.67 | 0.00 | 63.0/77.2/90.2 |
| F | 4.7 | 04:39:23Z | Stopped | 64 | 1,001.67 | 1,001.67 | 0.00 | 61.8/77.7/99.1 |
| F | 4.8 | 04:39:53Z | Stopped | 128 | 1,946.83 | 1,946.83 | 0.00 | 61.4/81.8/142.2 |
| F | 4.9 | 04:40:23Z | Stopped | 256 | 3,138.53 | 3,138.53 | 0.00 | 68.6/90.9/155.1 |
| F | 4.10 | 04:40:53Z | Stopped | 501 | 3,208.03 | 3,208.03 | 0.00 | 106.6/127.1/165.7 |
| F | 4.11 | 04:41:23Z | Stopped | 501 | 3,113.50 | 3,113.50 | 0.00 | 108.2/133.4/179.5 |
| F | 4.12 | 04:41:53Z | Stopped | 256 | 3,143.77 | 3,143.77 | 0.00 | 69.1/86.7/130.8 |
| F | 4.13 | 04:42:23Z | Stopped | 256 | 3,188.80 | 3,188.80 | 0.00 | 68.5/81.6/101.8 |
| F | 4.14 | 04:42:53Z | Stopped | 256 | 3,191.33 | 3,191.33 | 0.00 | 68.5/82.6/104.3 |
| F | 4.15 | 04:43:23Z | Stopped | 256 | 3,217.70 | 3,217.70 | 0.00 | 68.6/82.3/103.9 |
| F | 4.16 | 04:43:53Z | Stopped | 256 | 3,184.23 | 3,184.23 | 0.00 | 68.7/83.3/104.9 |
| F | 4.17 | 04:44:23Z | Stopped | 256 | 3,189.80 | 3,189.80 | 0.00 | 68.9/83.9/102.3 |
| F | 4.18 | 04:44:53Z | Stopped | 256 | 3,210.63 | 3,210.63 | 0.00 | 68.5/82.6/104.6 |
| F | 4.19 | 04:45:23Z | Stopped | 256 | 3,086.13 | 3,086.13 | 0.00 | 68.8/103.5/164.4 |
| F | 4.20 | 04:45:53Z | Stopped | 256 | 3,216.37 | 3,216.37 | 0.00 | 68.4/82.1/96.5 |
| F | 4.21 | 04:46:23Z | Stopped | 256 | 3,239.47 | 3,239.47 | 0.00 | 68.5/81.8/96.9 |
| F | 4.22 | 04:46:53Z | Stopped | 256 | 3,124.13 | 3,124.13 | 0.00 | 69.1/88.7/131.4 |
| F | 4.23 | 04:47:23Z | Stopped | 256 | 3,129.37 | 3,129.37 | 0.00 | 69.6/85.2/118.3 |
| F | 4.24 | 04:47:53Z | Stopped | 256 | 3,267.77 | 3,267.77 | 0.00 | 68.1/86.6/110.6 |
| F | 4.25 | 04:48:23Z | Stopped | 256 | 3,100.93 | 3,100.93 | 0.00 | 69.1/88.1/116.4 |
| F | 4.26 | 04:48:53Z | Stopped | 256 | 3,257.20 | 3,257.20 | 0.00 | 68.2/81.3/110.9 |
| F | 4.27 | 04:49:23Z | Stopped | 256 | 3,245.07 | 3,245.07 | 0.00 | 67.9/80.7/102.9 |
| F | 4.28 | 04:49:53Z | Stopped | 256 | 3,185.10 | 3,185.10 | 0.00 | 68.6/84.2/107.9 |
| F | 4.29 | 04:50:23Z | Stopped | 256 | 3,022.20 | 3,022.20 | 0.00 | 68.9/113.8/175.0 |
| F | 4.30 | 04:50:53Z | Stopped | 256 | 3,240.90 | 3,240.90 | 0.00 | 68.3/80.8/95.2 |
| F | 4.31 | 04:51:23Z | Stopped | 256 | 3,210.33 | 3,210.33 | 0.00 | 68.4/80.8/97.6 |
| F | 4.32 | 04:51:53Z | Stopped | 256 | 3,178.53 | 3,178.53 | 0.00 | 69.0/86.8/116.9 |
| F | 4.33 | 04:52:23Z | Stopped | 256 | 3,230.23 | 3,230.23 | 0.00 | 68.4/81.8/96.9 |
| F | 4.34 | 04:52:53Z | Stopped | 256 | 3,160.60 | 3,160.60 | 0.00 | 68.9/86.7/123.2 |
| F | 4.35 | 04:53:23Z | Stopped | 256 | 3,217.50 | 3,217.50 | 0.00 | 68.3/82.5/103.8 |
| F | 4.36 | 04:53:53Z | Stopped | 256 | 3,193.93 | 3,193.93 | 0.00 | 68.5/83.2/110.4 |
| F | 4.37 | 04:54:23Z | Stopped | 256 | 3,190.57 | 3,190.57 | 0.00 | 68.6/83.5/103.3 |
| F | 4.38 | 04:54:53Z | Stopped | 256 | 3,121.03 | 3,121.03 | 0.00 | 68.9/85.1/105.3 |
| F | 4.39 | 04:55:23Z | Stopped | 256 | 2,898.27 | 2,898.27 | 0.00 | 70.0/115.3/169.2 |
| F | 4.40 | 04:55:53Z | Stopped | 256 | 3,292.30 | 3,292.30 | 0.00 | 67.7/79.1/87.7 |
| F | 4.41 | 04:56:23Z | Stopped | 256 | 3,248.03 | 3,248.03 | 0.00 | 67.7/81.1/101.2 |
| F | 4.42 | 04:56:53Z | Stopped | 256 | 3,216.47 | 3,216.47 | 0.00 | 68.3/81.9/100.2 |
| F | 4.43 | 04:57:23Z | Stopped | 256 | 3,175.67 | 3,175.67 | 0.00 | 68.6/89.3/115.0 |
| F | 4.44 | 04:57:53Z | Stopped | 256 | 3,203.17 | 3,203.17 | 0.00 | 68.5/83.1/108.8 |
| F | 4.45 | 04:58:23Z | Stopped | 256 | 3,191.53 | 3,191.53 | 0.00 | 68.5/88.8/116.5 |
| F | 4.46 | 04:58:53Z | Stopped | 256 | 3,207.47 | 3,207.47 | 0.00 | 68.3/82.2/114.5 |
| F | 4.47 | 04:59:23Z | Stopped | 256 | 3,210.80 | 3,210.80 | 0.00 | 68.4/83.1/99.9 |
| F | 4.48 | 04:59:53Z | Stopped | 256 | 3,141.13 | 3,141.13 | 0.00 | 69.0/83.3/108.7 |
| F | 4.49 | 05:00:23Z | Stopped | 256 | 3,070.30 | 3,070.30 | 0.00 | 68.7/101.3/173.3 |
| F | 4.50 | 05:00:53Z | Stopped | 256 | 2,856.17 | 2,856.17 | 0.00 | 72.1/100.5/118.7 |
| F | 4.51 | 05:01:23Z | Stopped | 256 | 2,949.70 | 2,949.70 | 0.00 | 70.8/90.2/114.1 |
| F | 4.52 | 05:01:53Z | Stopped | 256 | 3,024.73 | 3,024.73 | 0.00 | 70.0/89.3/120.0 |
| F | 4.53 | 05:02:23Z | Stopped | 256 | 3,185.57 | 3,185.57 | 0.00 | 68.5/82.6/109.2 |
| F | 4.54 | 05:02:53Z | Stopped | 256 | 3,198.20 | 3,198.20 | 0.00 | 68.3/83.3/120.9 |
| F | 4.55 | 05:03:23Z | Stopped | 256 | 3,219.50 | 3,219.50 | 0.00 | 68.1/83.9/115.0 |
| F | 4.56 | 05:03:53Z | Stopped | 256 | 3,142.17 | 3,142.17 | 0.00 | 69.0/101.6/138.0 |
| F | 4.57 | 05:04:23Z | Stopped | 256 | 3,177.03 | 3,177.03 | 0.00 | 68.8/89.2/110.1 |
| F | 4.58 | 05:04:53Z | Stopped | 256 | 3,071.60 | 3,071.60 | 0.00 | 70.3/105.6/139.6 |
| F | 4.59 | 05:05:23Z | Stopped | 256 | 3,239.73 | 3,239.73 | 0.00 | 68.2/83.2/113.3 |
| F | 4.60 | 05:05:53Z | Stopped | 256 | 3,008.30 | 3,008.30 | 0.00 | 69.0/119.4/179.9 |
