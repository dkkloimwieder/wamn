# Run 16 raw data

This folder holds the raw data that the [run 16 report](../inventory-bench-report-2026-12-12-run16.md) cites. Root copied it from `/var/tmp/wamn-bench/run16/` on 2026-12-12 before the GKE cluster `wamn` was deleted. The reader log and the settings were read with read-only commands at 05:18Z. The files hold no Secret data, passwords or row values. A scan for password, secret, bearer and private key text found 0 matches. The `primary_conninfo` line was deleted from the settings file.

| File | Content |
| --- | --- |
| chain.txt | Start and end of each mix, driver exit codes and reader restart changes |
| 13b-MIX/report.json | Bench report for one mix: configuration, bursts and every 30 s step |
| 13b-MIX/cdc.tsv | Slot state, lag, positions, stream sequence, and reader CPU, memory and restarts, every 30 s |
| 13b-MIX/disk.tsv | Block device counters of the database volume and each NATS volume, every 30 s |
| 13b-MIX/pgstat-before.txt, pgstat-after.txt | Selected `pg_settings`, `pg_stat_checkpointer` and `pg_stat_wal` before and after the mix |
| 13b-MIX/guard.tsv | Guard readings: database volume, size, memory and restarts, and NATS stores |
| 13b-MIX/top-nodes.txt, top-pods.txt | `kubectl top` for nodes and pods every 10 s |
| reader-log-previous.txt | Log of the last reader start, which shows `CDC_SLOT_INVALIDATED` and `CDC_CAPTURE_GAP` |
| reader-pod.txt | Reader container state, restart count and events |
| pg-settings-and-slot.txt | All non-default `pg_settings`, the replication slot record and the database start time |

Earlier reader logs are not available. Each restart deletes the previous log, and the cluster sends no container logs to Cloud Logging (wamn-zracf.2).
