# Inventory bench report, run 16, 2026-12-12

Run 16 ran the three run 13 mixes on the cluster that was created again on 2026-12-11. Capture was on for all three mixes. No build, deploy, environment apply or parameter change happened before or during the run.

## Result

- All three mixes ran to the end before 07:45Z. Each driver exited 0. No guard stopped a run.
- The database did not restart. Its start time is 2026-12-11 23:31:16Z.
- The database volume reached 37 % at most. Each NATS store stayed at 1 %.
- The capture position was lost in 13b-writes. The reader fell behind at about 2,900 writes/s. The slot became `unreserved` at 02:57:07Z and PostgreSQL invalidated it at 03:14:52Z with reason `wal_removed`.
- After the loss, the reader logged `CDC_SLOT_INVALIDATED` and `CDC_CAPTURE_GAP` and exited with code 1 on each start. It restarted 22 times between 03:15Z and 04:47Z and is now in `CrashLoopBackOff`. This is the documented capture gap behavior, but it means that no changes were published after 03:14:52Z.
- Because of the loss, the 1800 s burst of 13b-writes and all of 13b-reads ran without capture. The 13b-reads mix has no writes, so its capture figures do not change its result.

## Idle check before the run

The reader log lines since 23:53Z with the database idle were counted before the run. There were 0 "CDC wait exceeded 30 seconds" lines, 0 session reopens and 0 restarts. No bead was filed.

## Summary per mix

| Mix | Best 30 s step | Held in the 1800 s burst | Workers held | p95 in the hold, mean and highest | Errors in the mix |
|---|---|---|---:|---|---|
| 13b-mixed | 3,456 replies/s at 02:31:24Z, 1,728 writes/s, 1,728 reads/s, p95 148 ms | 3,409 replies/s, 1,704 writes/s, 1,704 reads/s | 500 | 147 ms, 178 ms | transport 11 |
| 13b-writes | 3,088 replies/s at 03:03:50Z, all writes, p95 191 ms | 2,454 writes/s | 256 | 133 ms, 191 ms | transport 12, unknown result 2 (both header-only status replies) |
| 13b-reads | 3,867 replies/s at 04:21:17Z, all reads, p95 105 ms | 3,697 reads/s | 256 | 76 ms, 95 ms | transport 14 |

The bench reduced the highest worker count from 512 to 500, because the app has 500 rows. The "held" rate is the mean of the steps in the 1800 s burst after the last change in workers. No reply was refused with an application error code in any mix.

In 13b-writes, the held rate in the 1800 s burst was 2,454 writes/s. In the 900 s burst at 256 workers, it was about 2,990 writes/s. The drop started after the slot loss, at 03:20Z to 03:26Z. The database grew from 19.1 GB to 27.1 GB in that burst. This report does not find the cause of the drop.

## Capture: changes published against writes

The sampler read the slot and the stream every 30 s. "Published" is the change in the stream's last sequence divided by the time.

| Mix and burst | Changes published/s | Writes/s | Highest lag, bytes | wal_status |
|---|---:|---:|---:|---|
| mixed 180 s | 106 | 65 | 21,488 | reserved |
| mixed 540 s | 1,228 | 1,033 | 32,295,896 | reserved |
| mixed 900 s | 1,508 | 1,304 | 166,977,240 | reserved |
| mixed 1800 s | 1,612 | 1,502 | 1,372,971,672 | reserved, then unreserved from 02:40:35Z |
| writes 180 s | 202 | 121 | 10,760 | reserved |
| writes 540 s | 1,493 | 1,774 | 1,825,512,704 | reserved, then unreserved from 02:57:07Z |
| writes 900 s | 1,999 | 2,286 | 4,574,902,472 | unreserved, reserved at 03:01Z, unreserved again from 03:05Z |
| writes 1800 s | 0 | 2,201 | 34,956,316,960 | lost from 03:14:52Z |
| reads, all bursts | 0 | 0 | 35,170,546,840 | lost |

In 13b-mixed, the reader published about 1.07 to 1.19 changes per write and kept up until the last minutes of the 1800 s burst. The slot was `unreserved` from 02:40:35Z with a highest lag of 1.37 GB. It returned to `reserved` with lag 0 before 13b-writes started.

In 13b-writes, the reader published at most about 2,000 to 2,100 changes/s. For example, from 02:57:07Z to 03:12:49Z it published 2,033 changes/s while the bench wrote about 2,950 writes/s. The reader CPU stayed at about 600m in every busy sample, and the highest was 664m. The reader has no CPU limit and its host node had free CPU, so the reader did not reach a CPU limit. Its memory stayed at 14Mi or less.

The lag passed `max_slot_wal_keep_size` (1024 MB). At the next checkpoint, PostgreSQL removed the WAL and invalidated the slot. The last stream sequence stayed at 10,014,295 from 03:15Z to the end of the run. The existing beads wamn-226u4 (the reader is slower than sustained writes) and wamn-faeo7 (position lost in a 13b-writes rerun) cover this. Run 16 adds evidence to them and does not file a new bead.

The reader restart count was 1 at the start and end of mixed. It was 11 at the end of writes and 24 at the end of reads. All restarts after 1 came after the slot loss.

## CPU

Node capacity: database node 16 vCPU, each host node 8 vCPU, each platform node 4 vCPU. The values come from `kubectl top nodes` every 10 s during the bench.

| Node | mixed highest | mixed mean in hold | writes highest | writes mean in hold | reads highest | reads mean in hold |
|---|---:|---:|---:|---:|---:|---:|
| database (e2-standard-16) | 11,897m | 10,322m | 15,052m | 11,302m | 4,330m | 4,006m |
| host 9452 (e2-standard-8) | 6,187m | 5,689m | 5,756m | 4,714m | 6,175m | 5,625m |
| host jlhh (e2-standard-8) | 6,100m | 5,607m | 5,530m | 4,596m | 5,972m | 5,589m |
| platform ddq1 (e2-standard-4) | 1,740m | 1,639m | 1,584m | 768m | 1,105m | 828m |
| platform jxxd (e2-standard-4) | 1,432m | 1,274m | 1,315m | 718m | 897m | 817m |
| platform kd6c (e2-standard-4) | 2,144m | 1,785m | 2,148m | 981m | 1,206m | 1,098m |

CPU per reply is the mean CPU of all six nodes in the 1800 s hold divided by the held replies/s.

| Mix | All nodes, mean in hold | CPU per reply |
|---|---:|---:|
| 13b-mixed | 26,316m | 7.7 ms |
| 13b-writes | 23,077m | 9.4 ms (without the reader, after the slot loss) |
| 13b-reads | 17,962m | 4.9 ms |

## The part that reached its limit first

- 13b-mixed: the bench client. The busiest client thread was 0.93 to 0.98 of one core in every step at 256 and 500 workers. Replies/s stayed at about 3,400 from 256 to 500 workers. The database node used at most 11.9 of 16 cores, and each host node at most 6.2 of 8 cores.
- 13b-writes: the database node CPU and the reader, at the same time. At 500 workers (02:54:20Z to 02:55:20Z), the database node reached 15,052m of 16 cores. Writes/s did not rise above the 256-worker step, and p95 rose to 219 to 228 ms. The bench then held 256 workers. In the same minutes, the reader published about 2,000 changes/s against about 2,900 writes/s, and the slot became `unreserved` at 02:57:07Z. The busiest client thread was 0.77 to 0.86 in these steps, so the client was near its limit too.
- 13b-reads: the bench client. The busiest client thread was 0.91 to 0.98 in every step at 256 and 500 workers. The database node used at most 4.3 of 16 cores, and each host node at most 6.2 of 8 cores.

## Database disk and WAL

The disk figures come from the block device counters of the database volume and each NATS volume. The sampler read them every 30 s during each bench.

| Mix | Database disk busy | Disk writes/s | Time per disk write | Disk write MB/s | NATS disks busy |
|---|---:|---:|---:|---:|---:|
| 13b-mixed | 55.2 % | 1,122 | 0.86 ms | 18.9 | 0.6 to 0.7 % |
| 13b-writes | 60.3 % | 1,315 | 1.34 ms | 34.8 | 0.4 to 0.6 % |
| 13b-reads | 0.4 % | 16 | 1.66 ms | 0.5 | 0.0 % |

The WAL and checkpoint figures are the change in `pg_stat_wal` and `pg_stat_checkpointer` from before to after each mix.

| Mix | WAL bytes | WAL bytes per write | Checkpoints timed | Checkpoints requested | Full page images | Buffers written by checkpoints |
|---|---:|---:|---:|---:|---:|---:|
| 13b-mixed | 25,008,532,728 | 5,623 | 2 | 4 | 873,810 | 735,615 |
| 13b-writes | 52,371,283,135 | 7,482 | 0 | 12 | 3,003,126 | 2,008,686 |
| 13b-reads | 26,736 | no writes | 4 | 0 | 8 | 213,838 |

In 13b-writes, all checkpoints were requested because the WAL reached `max_wal_size` (8 GB) before `checkpoint_timeout` (15 min).

## Database size

| Mix | Size at the start | Size at the end | Volume used at the end |
|---|---:|---:|---:|
| 13b-mixed | 3,885,283,007 bytes | 12,905,707,199 bytes | 21 % of 100Gi |
| 13b-writes | 12,905,707,199 bytes | 27,128,084,159 bytes | 37 % |
| 13b-reads | 27,128,084,159 bytes | 27,128,084,159 bytes | 37 % |

## Client-limited steps

If the busiest bench client thread used more than 0.8 of one core in a step, that step is client-limited. The tables below mark each such step.

| Mix | Client-limited steps | All steps |
|---|---:|---:|
| 13b-mixed | 84 | 114 |
| 13b-writes | 71 | 114 |
| 13b-reads | 83 | 114 |

Every step at 256 or 500 workers was client-limited except some 13b-writes steps (0.69 to 0.80) and one 13b-reads step at 03:57:46Z (0.79). The highest process CPU of the bench client was 2.6 to 2.7 cores of 8.

## Guard

The guard read the database volume, the NATS stores, database memory, database restarts and the database size every minute. It recorded one over-limit reading in 13b-mixed at 02:41:38Z: the store of NATS member 2 was unreadable for one reading. The next reading was good, so the guard did not stop the run. The stream `EVT_3_dkk_4_prod_9_inventory` stayed at its limit of 268,435,456 bytes with `discard=old` through the run.

## Values in force

- Platform 0.1.159. Host image `wamn-host:0.1.159@sha256:d3b7af28e69c4f45d98df8e3dbf164f69a2fb5d90ea640d0f948163a50ee4020`. The reader uses the same image.
- GKE cluster in us-central1-a: platform pool 3 × e2-standard-4, host pool 2 × e2-standard-8, database pool 1 × e2-standard-16. The default pool has 0 nodes.
- Environment dkk/prod: 4 host pods. Database memory request and limit 8Gi, CPU request 500m with no CPU limit, storage 100Gi on premium-rwo.
- Reader: CPU request 100m with no CPU limit, memory request 256Mi and limit 2Gi.
- PostgreSQL 18.7.
- Bench: 8 clients over HTTP/2 and 30 s steps. Bursts 180 s, 540 s, 900 s and 1800 s with a 30 s cooldown.
- Workers start at 1 and double up to 512. The bench used 500.

The PostgreSQL parameters from `pg_settings` before the run:

| Name | Setting | Unit | Source |
|---|---|---|---|
| checkpoint_completion_target | 0.9 | | default |
| checkpoint_timeout | 900 | s | configuration file |
| effective_cache_size | 786432 | 8kB | configuration file |
| effective_io_concurrency | 200 | | configuration file |
| full_page_writes | on | | configuration file |
| huge_pages | try | | default |
| maintenance_work_mem | 524288 | kB | configuration file |
| max_connections | 182 | | configuration file |
| max_replication_slots | 32 | | configuration file |
| max_slot_wal_keep_size | 1024 | MB | configuration file |
| max_wal_size | 8192 | MB | configuration file |
| min_wal_size | 2048 | MB | configuration file |
| random_page_cost | 1.1 | | configuration file |
| shared_buffers | 262144 | 8kB | configuration file |
| synchronous_commit | on | | default |
| wal_buffers | 2048 | 8kB | default |
| wal_compression | off | | default |
| wal_keep_size | 512 | MB | configuration file |
| wal_level | logical | | configuration file |
| work_mem | 4096 | kB | default |

Root set eight parameters by hand on the database cluster object after the environment apply. They are shared_buffers, effective_cache_size, maintenance_work_mem, max_wal_size, min_wal_size, checkpoint_timeout, random_page_cost and effective_io_concurrency. The platform does not set them. The other values come from the platform or from PostgreSQL defaults.

## Data

The run data is in `/var/tmp/wamn-bench/run16/` on the bench machine. The folder holds `chain.txt`. For each mix, it holds `r13b-<mix>/report.json`, `sampler/cdc.tsv`, `sampler/disk.tsv`, `pgstat-before.txt`, `pgstat-after.txt`, `guard.tsv`, `top-nodes.txt` and `top-pods.txt`. The files hold no Secret data, credentials or row values.

## Per-step results

Errors by kind are transport errors, unknown results, HTTP 401 replies and header-only status replies. The tables show a refused reply with its code. No reply was refused.

### 13b-mixed steps

| Burst | Start (Z) | Workers | Replies/s | Writes/s | Reads/s | p95 ms | Errors by kind | Busiest client thread | Client-limited |
|---|---|---:|---:|---:|---:|---:|---|---:|---|
| 180s | 01:44:23 | 1 | 10.6 | 5.3 | 5.3 | 107.4 | 0 | 0.01 | no |
| 180s | 01:44:53 | 2 | 22.3 | 11.1 | 11.2 | 102.3 | 0 | 0.01 | no |
| 180s | 01:45:23 | 4 | 44.7 | 22.4 | 22.3 | 104.1 | 0 | 0.02 | no |
| 180s | 01:45:53 | 8 | 90.0 | 45.0 | 45.0 | 102.9 | 0 | 0.04 | no |
| 180s | 01:46:23 | 16 | 195.3 | 97.6 | 97.7 | 102.2 | 0 | 0.08 | no |
| 180s | 01:46:53 | 32 | 414.1 | 207.1 | 207.0 | 101.6 | 0 | 0.13 | no |
| 540s | 01:47:53 | 1 | 11.0 | 5.5 | 5.5 | 103.4 | 0 | 0.01 | no |
| 540s | 01:48:23 | 2 | 21.9 | 11.0 | 11.0 | 104.1 | 0 | 0.01 | no |
| 540s | 01:48:53 | 4 | 45.7 | 22.8 | 22.8 | 100.5 | 0 | 0.02 | no |
| 540s | 01:49:23 | 8 | 87.3 | 43.6 | 43.7 | 115.6 | 0 | 0.04 | no |
| 540s | 01:49:53 | 16 | 194.9 | 97.5 | 97.4 | 102.8 | 0 | 0.08 | no |
| 540s | 01:50:23 | 32 | 416.2 | 208.3 | 207.9 | 101.7 | 0 | 0.13 | no |
| 540s | 01:50:53 | 64 | 887.2 | 443.6 | 443.6 | 101.4 | 0 | 0.22 | no |
| 540s | 01:51:23 | 128 | 1830.0 | 915.1 | 914.9 | 103.1 | 0 | 0.44 | no |
| 540s | 01:51:53 | 256 | 3260.5 | 1630.3 | 1630.1 | 110.2 | 0 | 0.93 | yes |
| 540s | 01:52:23 | 500 | 3251.9 | 1625.4 | 1626.5 | 145.1 | 0 | 0.97 | yes |
| 540s | 01:52:53 | 500 | 3431.6 | 1717.1 | 1714.6 | 142.2 | 0 | 0.97 | yes |
| 540s | 01:53:23 | 500 | 3416.8 | 1707.8 | 1709.0 | 142.1 | 0 | 0.97 | yes |
| 540s | 01:53:53 | 500 | 3339.9 | 1670.4 | 1669.5 | 143.7 | 0 | 0.97 | yes |
| 540s | 01:54:23 | 500 | 3337.0 | 1667.8 | 1669.2 | 162.6 | 0 | 0.94 | yes |
| 540s | 01:54:53 | 500 | 3433.5 | 1716.9 | 1716.5 | 143.0 | transport 1 | 0.97 | yes |
| 540s | 01:55:23 | 500 | 3398.8 | 1698.8 | 1700.0 | 143.0 | 0 | 0.97 | yes |
| 540s | 01:55:53 | 500 | 3418.1 | 1709.4 | 1708.7 | 142.1 | 0 | 0.97 | yes |
| 540s | 01:56:23 | 500 | 3403.8 | 1703.2 | 1700.5 | 142.5 | 0 | 0.97 | yes |
| 900s | 01:57:23 | 1 | 10.6 | 5.3 | 5.3 | 107.3 | 0 | 0.01 | no |
| 900s | 01:57:53 | 2 | 22.1 | 11.1 | 11.0 | 103.1 | 0 | 0.01 | no |
| 900s | 01:58:23 | 4 | 43.7 | 21.8 | 21.9 | 103.8 | 0 | 0.02 | no |
| 900s | 01:58:53 | 8 | 89.2 | 44.6 | 44.6 | 102.2 | 0 | 0.04 | no |
| 900s | 01:59:23 | 16 | 193.5 | 96.8 | 96.7 | 106.7 | 0 | 0.07 | no |
| 900s | 01:59:53 | 32 | 409.0 | 204.4 | 204.6 | 104.3 | 0 | 0.13 | no |
| 900s | 02:00:23 | 64 | 875.8 | 438.1 | 437.7 | 102.7 | 0 | 0.22 | no |
| 900s | 02:00:53 | 128 | 1835.0 | 916.9 | 918.0 | 102.8 | 0 | 0.44 | no |
| 900s | 02:01:23 | 256 | 3304.7 | 1652.0 | 1652.7 | 108.9 | transport 1 | 0.95 | yes |
| 900s | 02:01:53 | 500 | 3376.0 | 1687.7 | 1688.3 | 142.5 | 0 | 0.97 | yes |
| 900s | 02:02:23 | 500 | 3400.4 | 1700.0 | 1700.4 | 143.0 | 0 | 0.97 | yes |
| 900s | 02:02:53 | 500 | 3419.5 | 1710.1 | 1709.4 | 142.1 | 0 | 0.97 | yes |
| 900s | 02:03:23 | 500 | 3424.6 | 1712.2 | 1712.4 | 141.9 | 0 | 0.97 | yes |
| 900s | 02:03:53 | 500 | 3414.9 | 1707.1 | 1707.8 | 141.8 | 0 | 0.97 | yes |
| 900s | 02:04:23 | 500 | 3423.4 | 1711.3 | 1712.1 | 142.4 | 0 | 0.97 | yes |
| 900s | 02:04:53 | 500 | 3393.5 | 1697.4 | 1696.1 | 148.4 | 0 | 0.96 | yes |
| 900s | 02:05:23 | 500 | 3438.6 | 1718.9 | 1719.7 | 141.7 | 0 | 0.97 | yes |
| 900s | 02:05:53 | 500 | 3394.4 | 1696.8 | 1697.6 | 143.2 | 0 | 0.97 | yes |
| 900s | 02:06:23 | 500 | 3425.0 | 1713.3 | 1711.7 | 142.4 | 0 | 0.97 | yes |
| 900s | 02:06:53 | 500 | 3336.4 | 1667.7 | 1668.7 | 145.0 | 0 | 0.97 | yes |
| 900s | 02:07:23 | 500 | 3387.5 | 1694.7 | 1692.9 | 143.7 | transport 1 | 0.97 | yes |
| 900s | 02:07:53 | 500 | 3434.6 | 1717.4 | 1717.2 | 142.2 | 0 | 0.97 | yes |
| 900s | 02:08:23 | 500 | 3413.6 | 1706.4 | 1707.2 | 141.4 | transport 1 | 0.97 | yes |
| 900s | 02:08:53 | 500 | 3410.9 | 1705.4 | 1705.6 | 141.5 | 0 | 0.97 | yes |
| 900s | 02:09:23 | 500 | 3398.7 | 1699.2 | 1699.4 | 141.9 | 0 | 0.97 | yes |
| 900s | 02:09:53 | 500 | 3352.2 | 1676.2 | 1675.9 | 164.7 | 0 | 0.93 | yes |
| 900s | 02:10:23 | 500 | 3394.8 | 1697.1 | 1697.6 | 142.4 | 0 | 0.97 | yes |
| 900s | 02:10:53 | 500 | 3443.3 | 1721.3 | 1722.0 | 141.4 | 0 | 0.97 | yes |
| 900s | 02:11:23 | 500 | 3413.8 | 1708.0 | 1705.8 | 143.1 | 0 | 0.97 | yes |
| 900s | 02:11:53 | 500 | 3408.4 | 1703.8 | 1704.6 | 143.0 | transport 1 | 0.97 | yes |
| 1800s | 02:12:54 | 1 | 10.9 | 5.5 | 5.4 | 104.1 | 0 | 0.01 | no |
| 1800s | 02:13:24 | 2 | 22.3 | 11.1 | 11.2 | 102.6 | 0 | 0.01 | no |
| 1800s | 02:13:54 | 4 | 44.0 | 22.0 | 22.0 | 102.2 | 0 | 0.02 | no |
| 1800s | 02:14:24 | 8 | 89.4 | 44.8 | 44.7 | 101.8 | 0 | 0.04 | no |
| 1800s | 02:14:54 | 16 | 184.7 | 92.4 | 92.4 | 117.8 | 0 | 0.07 | no |
| 1800s | 02:15:24 | 32 | 426.3 | 213.1 | 213.1 | 100.7 | 0 | 0.13 | no |
| 1800s | 02:15:54 | 64 | 861.6 | 430.8 | 430.7 | 103.1 | 0 | 0.21 | no |
| 1800s | 02:16:24 | 128 | 1726.4 | 863.2 | 863.2 | 108.3 | 0 | 0.42 | no |
| 1800s | 02:16:54 | 256 | 3000.4 | 1500.2 | 1500.2 | 139.2 | 0 | 0.84 | yes |
| 1800s | 02:17:24 | 500 | 3398.6 | 1698.0 | 1700.5 | 152.1 | 0 | 0.96 | yes |
| 1800s | 02:17:54 | 500 | 3357.8 | 1680.0 | 1677.8 | 159.0 | 0 | 0.96 | yes |
| 1800s | 02:18:24 | 500 | 3447.8 | 1723.7 | 1724.1 | 142.9 | transport 1 | 0.98 | yes |
| 1800s | 02:18:54 | 500 | 3408.6 | 1704.3 | 1704.3 | 143.4 | 0 | 0.97 | yes |
| 1800s | 02:19:24 | 500 | 3412.5 | 1706.4 | 1706.1 | 145.7 | 0 | 0.96 | yes |
| 1800s | 02:19:54 | 500 | 3360.7 | 1680.0 | 1680.7 | 156.0 | 0 | 0.94 | yes |
| 1800s | 02:20:24 | 500 | 3439.8 | 1720.2 | 1719.6 | 143.5 | 0 | 0.97 | yes |
| 1800s | 02:20:54 | 500 | 3388.0 | 1693.8 | 1694.2 | 144.2 | 0 | 0.97 | yes |
| 1800s | 02:21:24 | 500 | 3390.4 | 1694.0 | 1696.4 | 150.5 | 0 | 0.96 | yes |
| 1800s | 02:21:54 | 500 | 3305.6 | 1654.4 | 1651.2 | 165.1 | 0 | 0.95 | yes |
| 1800s | 02:22:24 | 500 | 3389.8 | 1694.3 | 1695.4 | 144.6 | 0 | 0.97 | yes |
| 1800s | 02:22:54 | 500 | 3383.9 | 1692.5 | 1691.5 | 144.9 | 0 | 0.97 | yes |
| 1800s | 02:23:24 | 500 | 3405.6 | 1702.5 | 1703.1 | 145.8 | 0 | 0.97 | yes |
| 1800s | 02:23:54 | 500 | 3309.5 | 1655.2 | 1654.3 | 148.8 | 0 | 0.97 | yes |
| 1800s | 02:24:24 | 500 | 3432.1 | 1715.1 | 1716.9 | 148.8 | 0 | 0.97 | yes |
| 1800s | 02:24:54 | 500 | 3381.4 | 1691.5 | 1689.9 | 155.4 | 0 | 0.95 | yes |
| 1800s | 02:25:24 | 500 | 3446.3 | 1722.7 | 1723.6 | 147.5 | 0 | 0.97 | yes |
| 1800s | 02:25:54 | 500 | 3436.3 | 1718.2 | 1718.2 | 143.4 | 0 | 0.97 | yes |
| 1800s | 02:26:24 | 500 | 3439.3 | 1719.6 | 1719.7 | 143.3 | 0 | 0.97 | yes |
| 1800s | 02:26:54 | 500 | 3407.4 | 1703.9 | 1703.5 | 143.1 | 0 | 0.97 | yes |
| 1800s | 02:27:24 | 500 | 3421.5 | 1710.7 | 1710.8 | 145.1 | transport 1 | 0.97 | yes |
| 1800s | 02:27:54 | 500 | 3444.6 | 1722.3 | 1722.3 | 144.1 | 0 | 0.97 | yes |
| 1800s | 02:28:24 | 500 | 3442.9 | 1721.8 | 1721.1 | 145.4 | transport 1 | 0.97 | yes |
| 1800s | 02:28:54 | 500 | 3407.2 | 1703.7 | 1703.6 | 145.1 | 0 | 0.96 | yes |
| 1800s | 02:29:24 | 500 | 3420.8 | 1710.1 | 1710.7 | 146.4 | 0 | 0.97 | yes |
| 1800s | 02:29:54 | 500 | 3341.7 | 1670.9 | 1670.8 | 148.1 | 0 | 0.96 | yes |
| 1800s | 02:30:24 | 500 | 3352.9 | 1676.6 | 1676.3 | 167.9 | 0 | 0.93 | yes |
| 1800s | 02:30:54 | 500 | 3449.3 | 1724.7 | 1724.6 | 144.9 | 0 | 0.97 | yes |
| 1800s | 02:31:24 | 500 | 3456.2 | 1727.7 | 1728.4 | 148.1 | 0 | 0.97 | yes |
| 1800s | 02:31:54 | 500 | 3405.9 | 1702.9 | 1703.0 | 146.1 | 0 | 0.97 | yes |
| 1800s | 02:32:24 | 500 | 3433.9 | 1717.4 | 1716.5 | 144.7 | transport 2 | 0.97 | yes |
| 1800s | 02:32:54 | 500 | 3443.6 | 1721.4 | 1722.2 | 142.2 | 0 | 0.97 | yes |
| 1800s | 02:33:24 | 500 | 3442.5 | 1721.6 | 1720.9 | 142.9 | 0 | 0.97 | yes |
| 1800s | 02:33:54 | 500 | 3440.7 | 1720.7 | 1719.9 | 142.6 | 0 | 0.97 | yes |
| 1800s | 02:34:24 | 500 | 3444.2 | 1721.9 | 1722.3 | 143.0 | 0 | 0.97 | yes |
| 1800s | 02:34:54 | 500 | 3452.8 | 1726.2 | 1726.7 | 142.8 | 0 | 0.97 | yes |
| 1800s | 02:35:24 | 500 | 3406.2 | 1703.5 | 1702.7 | 149.3 | 0 | 0.95 | yes |
| 1800s | 02:35:54 | 500 | 3444.3 | 1721.5 | 1722.8 | 141.4 | 0 | 0.98 | yes |
| 1800s | 02:36:24 | 500 | 3425.6 | 1712.9 | 1712.7 | 144.6 | 0 | 0.97 | yes |
| 1800s | 02:36:54 | 500 | 3437.3 | 1718.2 | 1719.1 | 141.9 | 0 | 0.98 | yes |
| 1800s | 02:37:24 | 500 | 3439.9 | 1720.2 | 1719.6 | 141.7 | 0 | 0.97 | yes |
| 1800s | 02:37:54 | 500 | 3448.7 | 1725.0 | 1723.7 | 141.5 | 0 | 0.97 | yes |
| 1800s | 02:38:24 | 500 | 3435.0 | 1716.5 | 1718.4 | 142.7 | 0 | 0.97 | yes |
| 1800s | 02:38:54 | 500 | 3439.4 | 1720.1 | 1719.3 | 142.5 | 0 | 0.97 | yes |
| 1800s | 02:39:24 | 500 | 3422.9 | 1711.3 | 1711.6 | 144.4 | 0 | 0.97 | yes |
| 1800s | 02:39:54 | 500 | 3429.8 | 1715.7 | 1714.1 | 144.7 | 0 | 0.97 | yes |
| 1800s | 02:40:24 | 500 | 3114.3 | 1555.7 | 1558.5 | 177.6 | transport 1 | 0.86 | yes |
| 1800s | 02:40:54 | 500 | 3419.7 | 1710.3 | 1709.4 | 141.9 | 0 | 0.97 | yes |
| 1800s | 02:41:24 | 500 | 3441.0 | 1720.7 | 1720.3 | 143.0 | 0 | 0.97 | yes |
| 1800s | 02:41:54 | 500 | 3398.0 | 1699.4 | 1698.6 | 143.1 | 0 | 0.97 | yes |
| 1800s | 02:42:24 | 500 | 3404.1 | 1702.4 | 1701.7 | 142.1 | 0 | 0.97 | yes |

### 13b-writes steps

| Burst | Start (Z) | Workers | Replies/s | Writes/s | Reads/s | p95 ms | Errors by kind | Busiest client thread | Client-limited |
|---|---|---:|---:|---:|---:|---:|---|---:|---|
| 180s | 02:46:20 | 1 | 10.6 | 10.6 | 0.0 | 103.9 | 0 | 0.01 | no |
| 180s | 02:46:50 | 2 | 20.6 | 20.6 | 0.0 | 106.6 | 0 | 0.01 | no |
| 180s | 02:47:20 | 4 | 40.8 | 40.8 | 0.0 | 107.7 | 0 | 0.02 | no |
| 180s | 02:47:50 | 8 | 83.2 | 83.2 | 0.0 | 105.1 | 0 | 0.04 | no |
| 180s | 02:48:20 | 16 | 184.8 | 184.8 | 0.0 | 104.9 | 0 | 0.07 | no |
| 180s | 02:48:50 | 32 | 386.2 | 386.2 | 0.0 | 106.0 | 0 | 0.13 | no |
| 540s | 02:49:50 | 1 | 10.1 | 10.1 | 0.0 | 108.3 | 0 | 0.01 | no |
| 540s | 02:50:20 | 2 | 20.6 | 20.6 | 0.0 | 105.9 | 0 | 0.01 | no |
| 540s | 02:50:50 | 4 | 42.4 | 42.4 | 0.0 | 104.4 | 0 | 0.02 | no |
| 540s | 02:51:20 | 8 | 84.5 | 84.5 | 0.0 | 104.4 | 0 | 0.04 | no |
| 540s | 02:51:50 | 16 | 179.3 | 179.3 | 0.0 | 104.2 | 0 | 0.07 | no |
| 540s | 02:52:20 | 32 | 392.1 | 392.1 | 0.0 | 103.7 | 0 | 0.13 | no |
| 540s | 02:52:50 | 64 | 817.2 | 817.2 | 0.0 | 104.5 | 0 | 0.21 | no |
| 540s | 02:53:20 | 128 | 1620.6 | 1620.6 | 0.0 | 108.6 | 0 | 0.40 | no |
| 540s | 02:53:50 | 256 | 2802.6 | 2802.6 | 0.0 | 125.9 | 0 | 0.80 | no |
| 540s | 02:54:20 | 500 | 2731.9 | 2731.9 | 0.0 | 227.5 | transport 3 | 0.77 | no |
| 540s | 02:54:50 | 500 | 2823.9 | 2823.9 | 0.0 | 218.8 | 0 | 0.81 | yes |
| 540s | 02:55:20 | 256 | 2782.3 | 2782.3 | 0.0 | 135.8 | transport 1 | 0.79 | no |
| 540s | 02:55:50 | 256 | 2918.4 | 2918.4 | 0.0 | 119.7 | 0 | 0.84 | yes |
| 540s | 02:56:20 | 256 | 2919.0 | 2919.0 | 0.0 | 118.7 | 0 | 0.86 | yes |
| 540s | 02:56:50 | 256 | 2929.9 | 2929.9 | 0.0 | 120.0 | 0 | 0.84 | yes |
| 540s | 02:57:20 | 256 | 2941.3 | 2941.3 | 0.0 | 119.2 | transport 1 | 0.85 | yes |
| 540s | 02:57:50 | 256 | 2923.4 | 2923.4 | 0.0 | 118.8 | 0 | 0.84 | yes |
| 540s | 02:58:20 | 256 | 2976.8 | 2976.8 | 0.0 | 116.4 | 0 | 0.85 | yes |
| 900s | 02:59:20 | 1 | 10.6 | 10.6 | 0.0 | 101.8 | 0 | 0.01 | no |
| 900s | 02:59:50 | 2 | 21.2 | 21.2 | 0.0 | 102.7 | 0 | 0.01 | no |
| 900s | 03:00:20 | 4 | 41.6 | 41.6 | 0.0 | 104.1 | 0 | 0.02 | no |
| 900s | 03:00:50 | 8 | 82.0 | 82.0 | 0.0 | 109.4 | 0 | 0.04 | no |
| 900s | 03:01:20 | 16 | 186.1 | 186.1 | 0.0 | 101.8 | 0 | 0.08 | no |
| 900s | 03:01:50 | 32 | 396.1 | 396.1 | 0.0 | 103.9 | 0 | 0.13 | no |
| 900s | 03:02:20 | 64 | 820.4 | 820.4 | 0.0 | 104.8 | 0 | 0.21 | no |
| 900s | 03:02:50 | 128 | 1670.3 | 1670.2 | 0.0 | 106.3 | unknown result 1, header-only status 1 | 0.41 | no |
| 900s | 03:03:20 | 256 | 3022.1 | 3022.1 | 0.0 | 114.5 | 0 | 0.88 | yes |
| 900s | 03:03:50 | 500 | 3088.3 | 3088.3 | 0.0 | 191.2 | 0 | 0.91 | yes |
| 900s | 03:04:20 | 500 | 3033.3 | 3033.3 | 0.0 | 199.7 | transport 1 | 0.88 | yes |
| 900s | 03:04:50 | 256 | 2903.8 | 2903.8 | 0.0 | 122.1 | 0 | 0.83 | yes |
| 900s | 03:05:20 | 256 | 3006.7 | 3006.7 | 0.0 | 115.8 | 0 | 0.87 | yes |
| 900s | 03:05:50 | 256 | 2756.3 | 2756.3 | 0.0 | 145.3 | 0 | 0.78 | no |
| 900s | 03:06:20 | 256 | 2953.2 | 2953.2 | 0.0 | 118.3 | 0 | 0.84 | yes |
| 900s | 03:06:50 | 256 | 2936.4 | 2936.4 | 0.0 | 118.7 | 0 | 0.85 | yes |
| 900s | 03:07:20 | 256 | 3004.8 | 3004.8 | 0.0 | 115.5 | 0 | 0.89 | yes |
| 900s | 03:07:50 | 256 | 3040.4 | 3040.3 | 0.0 | 115.0 | unknown result 1, header-only status 1 | 0.88 | yes |
| 900s | 03:08:20 | 256 | 2972.8 | 2972.8 | 0.0 | 117.3 | 0 | 0.86 | yes |
| 900s | 03:08:50 | 256 | 3035.1 | 3035.1 | 0.0 | 114.8 | 0 | 0.88 | yes |
| 900s | 03:09:20 | 256 | 3003.5 | 3003.5 | 0.0 | 115.9 | 0 | 0.87 | yes |
| 900s | 03:09:50 | 256 | 3018.0 | 3018.0 | 0.0 | 116.2 | 0 | 0.87 | yes |
| 900s | 03:10:20 | 256 | 3039.7 | 3039.7 | 0.0 | 114.1 | 0 | 0.89 | yes |
| 900s | 03:10:50 | 256 | 2770.8 | 2770.8 | 0.0 | 143.3 | 0 | 0.78 | no |
| 900s | 03:11:20 | 256 | 2920.2 | 2920.2 | 0.0 | 121.3 | 0 | 0.84 | yes |
| 900s | 03:11:50 | 256 | 2994.3 | 2994.3 | 0.0 | 117.2 | 0 | 0.87 | yes |
| 900s | 03:12:20 | 256 | 3040.2 | 3040.2 | 0.0 | 114.4 | 0 | 0.89 | yes |
| 900s | 03:12:50 | 256 | 2997.4 | 2997.4 | 0.0 | 115.9 | 0 | 0.90 | yes |
| 900s | 03:13:20 | 256 | 2993.0 | 2993.0 | 0.0 | 117.5 | transport 1 | 0.87 | yes |
| 900s | 03:13:50 | 256 | 2807.6 | 2807.6 | 0.0 | 145.3 | transport 1 | 0.80 | yes |
| 1800s | 03:14:50 | 1 | 10.2 | 10.2 | 0.0 | 109.7 | 0 | 0.01 | no |
| 1800s | 03:15:20 | 2 | 20.0 | 20.0 | 0.0 | 108.0 | 0 | 0.01 | no |
| 1800s | 03:15:50 | 4 | 39.7 | 39.7 | 0.0 | 112.8 | 0 | 0.02 | no |
| 1800s | 03:16:20 | 8 | 82.7 | 82.7 | 0.0 | 107.2 | 0 | 0.04 | no |
| 1800s | 03:16:50 | 16 | 185.2 | 185.2 | 0.0 | 104.5 | 0 | 0.08 | no |
| 1800s | 03:17:20 | 32 | 386.1 | 386.1 | 0.0 | 105.8 | 0 | 0.13 | no |
| 1800s | 03:17:50 | 64 | 804.0 | 804.0 | 0.0 | 106.6 | 0 | 0.21 | no |
| 1800s | 03:18:20 | 128 | 1632.9 | 1632.9 | 0.0 | 108.7 | 0 | 0.41 | no |
| 1800s | 03:18:50 | 256 | 2869.1 | 2869.1 | 0.0 | 121.9 | transport 1 | 0.85 | yes |
| 1800s | 03:19:20 | 500 | 2848.2 | 2848.2 | 0.0 | 213.3 | 0 | 0.82 | yes |
| 1800s | 03:19:50 | 500 | 2931.7 | 2931.7 | 0.0 | 205.5 | 0 | 0.86 | yes |
| 1800s | 03:20:20 | 256 | 2872.8 | 2872.8 | 0.0 | 123.4 | 0 | 0.84 | yes |
| 1800s | 03:20:50 | 256 | 2626.5 | 2626.5 | 0.0 | 137.1 | 0 | 0.72 | no |
| 1800s | 03:21:20 | 256 | 2514.1 | 2514.1 | 0.0 | 149.0 | 0 | 0.69 | no |
| 1800s | 03:21:50 | 256 | 2530.9 | 2530.9 | 0.0 | 149.8 | 0 | 0.71 | no |
| 1800s | 03:22:20 | 256 | 2834.3 | 2834.3 | 0.0 | 124.7 | transport 1 | 0.81 | yes |
| 1800s | 03:22:50 | 256 | 2861.7 | 2861.7 | 0.0 | 123.1 | 0 | 0.83 | yes |
| 1800s | 03:23:20 | 256 | 2753.8 | 2753.8 | 0.0 | 130.7 | 0 | 0.77 | no |
| 1800s | 03:23:50 | 256 | 2719.1 | 2719.1 | 0.0 | 137.4 | 0 | 0.76 | no |
| 1800s | 03:24:20 | 256 | 2742.1 | 2742.1 | 0.0 | 131.3 | 0 | 0.77 | no |
| 1800s | 03:24:50 | 256 | 2739.0 | 2739.0 | 0.0 | 130.4 | 0 | 0.77 | no |
| 1800s | 03:25:20 | 256 | 2679.5 | 2679.5 | 0.0 | 135.8 | 0 | 0.77 | no |
| 1800s | 03:25:50 | 256 | 1834.9 | 1834.9 | 0.0 | 190.8 | 0 | 0.82 | yes |
| 1800s | 03:26:20 | 256 | 2098.9 | 2098.9 | 0.0 | 144.1 | 0 | 0.88 | yes |
| 1800s | 03:26:50 | 256 | 2265.4 | 2265.4 | 0.0 | 135.3 | 0 | 0.91 | yes |
| 1800s | 03:27:20 | 256 | 2409.2 | 2409.2 | 0.0 | 127.5 | 0 | 0.93 | yes |
| 1800s | 03:27:50 | 256 | 2405.7 | 2405.7 | 0.0 | 128.1 | 0 | 0.92 | yes |
| 1800s | 03:28:20 | 256 | 2356.4 | 2356.4 | 0.0 | 131.9 | transport 1 | 0.91 | yes |
| 1800s | 03:28:50 | 256 | 2284.2 | 2284.2 | 0.0 | 130.9 | transport 1 | 0.92 | yes |
| 1800s | 03:29:20 | 256 | 2426.7 | 2426.7 | 0.0 | 125.6 | 0 | 0.94 | yes |
| 1800s | 03:29:50 | 256 | 2472.0 | 2472.0 | 0.0 | 126.8 | 0 | 0.93 | yes |
| 1800s | 03:30:20 | 256 | 2364.9 | 2364.9 | 0.0 | 130.4 | 0 | 0.92 | yes |
| 1800s | 03:30:50 | 256 | 2415.0 | 2415.0 | 0.0 | 128.3 | 0 | 0.92 | yes |
| 1800s | 03:31:20 | 256 | 2480.3 | 2480.3 | 0.0 | 137.7 | 0 | 0.84 | yes |
| 1800s | 03:31:50 | 256 | 2341.8 | 2341.8 | 0.0 | 131.0 | 0 | 0.92 | yes |
| 1800s | 03:32:20 | 256 | 2372.0 | 2372.0 | 0.0 | 128.3 | 0 | 0.93 | yes |
| 1800s | 03:32:50 | 256 | 2411.1 | 2411.1 | 0.0 | 126.4 | 0 | 0.93 | yes |
| 1800s | 03:33:20 | 256 | 2458.6 | 2458.6 | 0.0 | 124.0 | 0 | 0.94 | yes |
| 1800s | 03:33:50 | 256 | 2424.5 | 2424.5 | 0.0 | 128.0 | 0 | 0.92 | yes |
| 1800s | 03:34:20 | 256 | 2355.2 | 2355.2 | 0.0 | 138.1 | 0 | 0.90 | yes |
| 1800s | 03:34:50 | 256 | 2382.2 | 2382.2 | 0.0 | 129.2 | 0 | 0.92 | yes |
| 1800s | 03:35:20 | 256 | 2468.2 | 2468.2 | 0.0 | 125.7 | 0 | 0.94 | yes |
| 1800s | 03:35:50 | 256 | 2290.8 | 2290.8 | 0.0 | 155.9 | 0 | 0.88 | yes |
| 1800s | 03:36:20 | 256 | 2317.4 | 2317.4 | 0.0 | 144.7 | 0 | 0.88 | yes |
| 1800s | 03:36:50 | 256 | 2297.4 | 2297.4 | 0.0 | 137.5 | 0 | 0.90 | yes |
| 1800s | 03:37:20 | 256 | 2282.8 | 2282.8 | 0.0 | 137.2 | 0 | 0.90 | yes |
| 1800s | 03:37:50 | 256 | 2501.7 | 2501.7 | 0.0 | 125.0 | 0 | 0.93 | yes |
| 1800s | 03:38:20 | 256 | 2332.3 | 2332.3 | 0.0 | 130.4 | 0 | 0.91 | yes |
| 1800s | 03:38:50 | 256 | 2247.9 | 2247.9 | 0.0 | 136.3 | 0 | 0.92 | yes |
| 1800s | 03:39:20 | 256 | 2449.4 | 2449.4 | 0.0 | 123.4 | 0 | 0.95 | yes |
| 1800s | 03:39:50 | 256 | 2477.8 | 2477.8 | 0.0 | 122.8 | 0 | 0.94 | yes |
| 1800s | 03:40:20 | 256 | 2336.2 | 2336.2 | 0.0 | 133.9 | 0 | 0.91 | yes |
| 1800s | 03:40:50 | 256 | 2419.1 | 2419.1 | 0.0 | 126.4 | 0 | 0.93 | yes |
| 1800s | 03:41:20 | 256 | 2474.5 | 2474.5 | 0.0 | 127.9 | 0 | 0.92 | yes |
| 1800s | 03:41:50 | 256 | 2501.0 | 2501.0 | 0.0 | 124.6 | 0 | 0.93 | yes |
| 1800s | 03:42:20 | 256 | 2497.6 | 2497.6 | 0.0 | 125.9 | 0 | 0.93 | yes |
| 1800s | 03:42:50 | 256 | 2452.1 | 2452.1 | 0.0 | 127.5 | 0 | 0.92 | yes |
| 1800s | 03:43:20 | 256 | 2518.3 | 2518.3 | 0.0 | 123.2 | 0 | 0.94 | yes |
| 1800s | 03:43:50 | 256 | 2533.3 | 2533.3 | 0.0 | 125.5 | 0 | 0.93 | yes |
| 1800s | 03:44:20 | 256 | 2428.3 | 2428.3 | 0.0 | 130.6 | 0 | 0.92 | yes |

### 13b-reads steps

| Burst | Start (Z) | Workers | Replies/s | Writes/s | Reads/s | p95 ms | Errors by kind | Busiest client thread | Client-limited |
|---|---|---:|---:|---:|---:|---:|---|---:|---|
| 180s | 03:48:16 | 1 | 11.3 | 0.0 | 11.3 | 104.0 | 0 | 0.01 | no |
| 180s | 03:48:46 | 2 | 23.6 | 0.0 | 23.6 | 93.5 | 0 | 0.01 | no |
| 180s | 03:49:16 | 4 | 48.0 | 0.0 | 48.0 | 92.0 | 0 | 0.02 | no |
| 180s | 03:49:46 | 8 | 96.1 | 0.0 | 96.1 | 95.9 | 0 | 0.04 | no |
| 180s | 03:50:16 | 16 | 221.4 | 0.0 | 221.4 | 89.4 | 0 | 0.08 | no |
| 180s | 03:50:46 | 32 | 472.1 | 0.0 | 472.1 | 82.6 | 0 | 0.14 | no |
| 540s | 03:51:46 | 1 | 11.7 | 0.0 | 11.7 | 93.9 | 0 | 0.01 | no |
| 540s | 03:52:16 | 2 | 23.7 | 0.0 | 23.7 | 92.5 | 0 | 0.01 | no |
| 540s | 03:52:46 | 4 | 47.6 | 0.0 | 47.6 | 93.8 | 0 | 0.03 | no |
| 540s | 03:53:16 | 8 | 94.8 | 0.0 | 94.8 | 96.8 | 0 | 0.05 | no |
| 540s | 03:53:46 | 16 | 222.2 | 0.0 | 222.2 | 90.3 | 0 | 0.09 | no |
| 540s | 03:54:16 | 32 | 471.3 | 0.0 | 471.3 | 83.1 | 0 | 0.18 | no |
| 540s | 03:54:46 | 64 | 927.7 | 0.0 | 927.7 | 84.5 | 0 | 0.42 | no |
| 540s | 03:55:16 | 128 | 1779.9 | 0.0 | 1779.9 | 87.8 | 0 | 0.72 | no |
| 540s | 03:55:46 | 256 | 2628.6 | 0.0 | 2628.6 | 103.3 | transport 1 | 0.92 | yes |
| 540s | 03:56:16 | 500 | 2916.0 | 0.0 | 2916.0 | 149.9 | 0 | 0.94 | yes |
| 540s | 03:56:46 | 500 | 2409.6 | 0.0 | 2409.6 | 222.9 | 0 | 0.89 | yes |
| 540s | 03:57:16 | 500 | 2588.2 | 0.0 | 2588.2 | 172.7 | 0 | 0.93 | yes |
| 540s | 03:57:46 | 500 | 1793.5 | 0.0 | 1793.5 | 283.5 | 0 | 0.79 | no |
| 540s | 03:58:16 | 500 | 2646.7 | 0.0 | 2646.7 | 172.1 | 0 | 0.92 | yes |
| 540s | 03:58:46 | 500 | 3004.6 | 0.0 | 3004.6 | 141.2 | 0 | 0.95 | yes |
| 540s | 03:59:16 | 500 | 2988.1 | 0.0 | 2988.1 | 139.5 | 0 | 0.96 | yes |
| 540s | 03:59:46 | 500 | 3009.4 | 0.0 | 3009.4 | 132.8 | 0 | 0.95 | yes |
| 540s | 04:00:16 | 500 | 2750.5 | 0.0 | 2750.5 | 162.8 | 0 | 0.93 | yes |
| 900s | 04:01:17 | 1 | 11.9 | 0.0 | 11.9 | 92.1 | 0 | 0.01 | no |
| 900s | 04:01:47 | 2 | 23.1 | 0.0 | 23.1 | 100.7 | 0 | 0.02 | no |
| 900s | 04:02:17 | 4 | 46.7 | 0.0 | 46.7 | 91.7 | 0 | 0.03 | no |
| 900s | 04:02:47 | 8 | 93.2 | 0.0 | 93.2 | 95.3 | 0 | 0.06 | no |
| 900s | 04:03:17 | 16 | 215.5 | 0.0 | 215.5 | 92.0 | 0 | 0.10 | no |
| 900s | 04:03:47 | 32 | 471.3 | 0.0 | 471.3 | 83.3 | 0 | 0.18 | no |
| 900s | 04:04:17 | 64 | 949.3 | 0.0 | 949.3 | 82.9 | 0 | 0.34 | no |
| 900s | 04:04:47 | 128 | 1895.0 | 0.0 | 1895.0 | 82.3 | 0 | 0.58 | no |
| 900s | 04:05:17 | 256 | 3531.7 | 0.0 | 3531.7 | 84.9 | 0 | 0.92 | yes |
| 900s | 04:05:47 | 500 | 3666.9 | 0.0 | 3666.9 | 113.5 | 0 | 0.97 | yes |
| 900s | 04:06:17 | 500 | 3670.7 | 0.0 | 3670.7 | 113.9 | transport 1 | 0.97 | yes |
| 900s | 04:06:47 | 500 | 3653.7 | 0.0 | 3653.7 | 133.5 | 0 | 0.94 | yes |
| 900s | 04:07:17 | 500 | 3735.1 | 0.0 | 3735.1 | 108.5 | 0 | 0.97 | yes |
| 900s | 04:07:47 | 500 | 3762.2 | 0.0 | 3762.2 | 109.9 | 0 | 0.97 | yes |
| 900s | 04:08:17 | 500 | 3362.3 | 0.0 | 3362.3 | 129.9 | 0 | 0.96 | yes |
| 900s | 04:08:47 | 500 | 3506.7 | 0.0 | 3506.7 | 132.2 | transport 2 | 0.95 | yes |
| 900s | 04:09:17 | 500 | 3739.0 | 0.0 | 3739.0 | 109.1 | 0 | 0.97 | yes |
| 900s | 04:09:47 | 500 | 3733.2 | 0.0 | 3733.2 | 109.4 | 0 | 0.97 | yes |
| 900s | 04:10:17 | 500 | 3122.0 | 0.0 | 3122.0 | 127.0 | 0 | 0.97 | yes |
| 900s | 04:10:47 | 500 | 3423.3 | 0.0 | 3423.3 | 123.4 | 0 | 0.96 | yes |
| 900s | 04:11:17 | 500 | 3803.3 | 0.0 | 3803.3 | 107.0 | transport 1 | 0.97 | yes |
| 900s | 04:11:47 | 500 | 3772.5 | 0.0 | 3772.5 | 126.2 | 0 | 0.95 | yes |
| 900s | 04:12:17 | 500 | 3792.3 | 0.0 | 3792.3 | 109.6 | transport 1 | 0.98 | yes |
| 900s | 04:12:47 | 500 | 3822.5 | 0.0 | 3822.5 | 107.4 | 0 | 0.97 | yes |
| 900s | 04:13:17 | 500 | 3806.0 | 0.0 | 3806.0 | 107.6 | 0 | 0.97 | yes |
| 900s | 04:13:47 | 500 | 3804.8 | 0.0 | 3804.8 | 107.6 | 0 | 0.97 | yes |
| 900s | 04:14:17 | 500 | 3834.4 | 0.0 | 3834.4 | 106.2 | transport 1 | 0.98 | yes |
| 900s | 04:14:47 | 500 | 3804.6 | 0.0 | 3804.6 | 107.9 | 0 | 0.97 | yes |
| 900s | 04:15:17 | 500 | 3830.1 | 0.0 | 3830.1 | 106.5 | transport 1 | 0.97 | yes |
| 900s | 04:15:47 | 500 | 3824.5 | 0.0 | 3824.5 | 106.8 | 0 | 0.97 | yes |
| 1800s | 04:16:47 | 1 | 11.3 | 0.0 | 11.3 | 106.0 | 0 | 0.01 | no |
| 1800s | 04:17:17 | 2 | 24.0 | 0.0 | 24.0 | 91.9 | 0 | 0.01 | no |
| 1800s | 04:17:47 | 4 | 47.5 | 0.0 | 47.5 | 92.8 | 0 | 0.02 | no |
| 1800s | 04:18:17 | 8 | 96.1 | 0.0 | 96.1 | 93.4 | 0 | 0.04 | no |
| 1800s | 04:18:47 | 16 | 227.4 | 0.0 | 227.4 | 89.5 | 0 | 0.08 | no |
| 1800s | 04:19:17 | 32 | 487.9 | 0.0 | 487.9 | 81.4 | 0 | 0.13 | no |
| 1800s | 04:19:47 | 64 | 983.2 | 0.0 | 983.2 | 80.8 | 0 | 0.22 | no |
| 1800s | 04:20:17 | 128 | 1976.2 | 0.0 | 1976.2 | 79.1 | 0 | 0.44 | no |
| 1800s | 04:20:47 | 256 | 3690.4 | 0.0 | 3690.4 | 75.7 | 0 | 0.94 | yes |
| 1800s | 04:21:17 | 500 | 3866.7 | 0.0 | 3866.7 | 105.3 | 0 | 0.98 | yes |
| 1800s | 04:21:47 | 500 | 3762.3 | 0.0 | 3762.3 | 127.0 | 0 | 0.95 | yes |
| 1800s | 04:22:17 | 256 | 3721.4 | 0.0 | 3721.4 | 75.4 | 0 | 0.94 | yes |
| 1800s | 04:22:47 | 256 | 3689.2 | 0.0 | 3689.2 | 76.6 | 0 | 0.93 | yes |
| 1800s | 04:23:17 | 256 | 3665.2 | 0.0 | 3665.2 | 77.9 | 0 | 0.93 | yes |
| 1800s | 04:23:47 | 256 | 3671.0 | 0.0 | 3671.0 | 77.6 | 0 | 0.91 | yes |
| 1800s | 04:24:17 | 256 | 3682.7 | 0.0 | 3682.7 | 76.2 | 0 | 0.93 | yes |
| 1800s | 04:24:47 | 256 | 3712.0 | 0.0 | 3712.0 | 76.6 | transport 1 | 0.93 | yes |
| 1800s | 04:25:17 | 256 | 3712.7 | 0.0 | 3712.7 | 75.0 | 0 | 0.94 | yes |
| 1800s | 04:25:47 | 256 | 3676.6 | 0.0 | 3676.6 | 76.8 | 0 | 0.94 | yes |
| 1800s | 04:26:17 | 256 | 3668.4 | 0.0 | 3668.4 | 76.8 | 0 | 0.93 | yes |
| 1800s | 04:26:47 | 256 | 3630.6 | 0.0 | 3630.6 | 78.0 | 0 | 0.91 | yes |
| 1800s | 04:27:17 | 256 | 3558.8 | 0.0 | 3558.8 | 83.8 | 0 | 0.89 | yes |
| 1800s | 04:27:47 | 256 | 3680.8 | 0.0 | 3680.8 | 76.0 | 0 | 0.92 | yes |
| 1800s | 04:28:17 | 256 | 3692.8 | 0.0 | 3692.8 | 75.9 | 0 | 0.93 | yes |
| 1800s | 04:28:47 | 256 | 3717.3 | 0.0 | 3717.3 | 75.3 | 0 | 0.94 | yes |
| 1800s | 04:29:17 | 256 | 3720.5 | 0.0 | 3720.5 | 75.6 | 0 | 0.94 | yes |
| 1800s | 04:29:47 | 256 | 3702.8 | 0.0 | 3702.8 | 76.4 | 0 | 0.94 | yes |
| 1800s | 04:30:17 | 256 | 3730.5 | 0.0 | 3730.5 | 74.8 | 0 | 0.94 | yes |
| 1800s | 04:30:47 | 256 | 3737.3 | 0.0 | 3737.3 | 75.0 | 0 | 0.94 | yes |
| 1800s | 04:31:17 | 256 | 3707.7 | 0.0 | 3707.7 | 75.4 | 0 | 0.94 | yes |
| 1800s | 04:31:47 | 256 | 3718.3 | 0.0 | 3718.3 | 74.9 | 0 | 0.94 | yes |
| 1800s | 04:32:17 | 256 | 3409.9 | 0.0 | 3409.9 | 95.1 | 0 | 0.86 | yes |
| 1800s | 04:32:47 | 256 | 3708.2 | 0.0 | 3708.2 | 74.0 | transport 1 | 0.96 | yes |
| 1800s | 04:33:17 | 256 | 3742.3 | 0.0 | 3742.3 | 74.2 | 0 | 0.95 | yes |
| 1800s | 04:33:47 | 256 | 3743.3 | 0.0 | 3743.3 | 73.9 | 0 | 0.95 | yes |
| 1800s | 04:34:17 | 256 | 3747.2 | 0.0 | 3747.2 | 73.7 | transport 1 | 0.95 | yes |
| 1800s | 04:34:47 | 256 | 3713.9 | 0.0 | 3713.9 | 74.7 | 0 | 0.94 | yes |
| 1800s | 04:35:17 | 256 | 3745.3 | 0.0 | 3745.3 | 73.8 | 0 | 0.95 | yes |
| 1800s | 04:35:47 | 256 | 3725.6 | 0.0 | 3725.6 | 74.4 | 0 | 0.95 | yes |
| 1800s | 04:36:17 | 256 | 3719.3 | 0.0 | 3719.3 | 74.6 | transport 1 | 0.94 | yes |
| 1800s | 04:36:47 | 256 | 3712.9 | 0.0 | 3712.9 | 74.5 | 0 | 0.94 | yes |
| 1800s | 04:37:17 | 256 | 3576.9 | 0.0 | 3576.9 | 84.9 | 0 | 0.89 | yes |
| 1800s | 04:37:47 | 256 | 3719.4 | 0.0 | 3719.4 | 74.1 | transport 1 | 0.95 | yes |
| 1800s | 04:38:17 | 256 | 3732.2 | 0.0 | 3732.2 | 74.5 | 0 | 0.94 | yes |
| 1800s | 04:38:47 | 256 | 3716.0 | 0.0 | 3716.0 | 74.9 | 0 | 0.94 | yes |
| 1800s | 04:39:17 | 256 | 3756.8 | 0.0 | 3756.8 | 73.6 | 0 | 0.95 | yes |
| 1800s | 04:39:47 | 256 | 3720.5 | 0.0 | 3720.5 | 74.2 | 0 | 0.95 | yes |
| 1800s | 04:40:17 | 256 | 3754.4 | 0.0 | 3754.4 | 73.9 | 0 | 0.94 | yes |
| 1800s | 04:40:47 | 256 | 3715.5 | 0.0 | 3715.5 | 74.6 | 0 | 0.95 | yes |
| 1800s | 04:41:17 | 256 | 3733.7 | 0.0 | 3733.7 | 74.7 | 0 | 0.94 | yes |
| 1800s | 04:41:47 | 256 | 3716.5 | 0.0 | 3716.5 | 74.9 | 0 | 0.95 | yes |
| 1800s | 04:42:17 | 256 | 3524.1 | 0.0 | 3524.1 | 85.7 | 0 | 0.88 | yes |
| 1800s | 04:42:47 | 256 | 3721.3 | 0.0 | 3721.3 | 74.8 | 0 | 0.95 | yes |
| 1800s | 04:43:17 | 256 | 3714.6 | 0.0 | 3714.6 | 74.9 | 0 | 0.94 | yes |
| 1800s | 04:43:47 | 256 | 3749.4 | 0.0 | 3749.4 | 73.9 | 0 | 0.95 | yes |
| 1800s | 04:44:17 | 256 | 3734.9 | 0.0 | 3734.9 | 73.9 | 0 | 0.95 | yes |
| 1800s | 04:44:47 | 256 | 3740.1 | 0.0 | 3740.1 | 73.9 | 0 | 0.95 | yes |
| 1800s | 04:45:17 | 256 | 3706.9 | 0.0 | 3706.9 | 74.9 | transport 1 | 0.94 | yes |
| 1800s | 04:45:47 | 256 | 3657.1 | 0.0 | 3657.1 | 75.3 | 0 | 0.95 | yes |
| 1800s | 04:46:17 | 256 | 3689.8 | 0.0 | 3689.8 | 75.2 | 0 | 0.94 | yes |
