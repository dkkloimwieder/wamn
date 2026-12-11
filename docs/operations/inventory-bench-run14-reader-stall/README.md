# Run 14 change reader stall: evidence

The change reader of dkk/prod inventory stopped publishing at 19:34:40Z on 2026-12-11. Root captured this evidence from 20:38Z to 20:48Z with read-only commands. Nobody restarted, deleted or recovered the reader before or during the capture. The files hold no Secret data, row values or parameter values. A scan for password, secret, bearer and private key text found 0 matches.

| File | Content |
| --- | --- |
| reader-log-since-1900Z.txt.gz | Full reader log from Cloud Logging, 19:00Z to 20:48Z |
| reader-log-since-1900Z-without-repeats.txt | The same log without the standby status lines and the CDC_SLOT_WAL_UNRESERVED lines |
| reader-log-summary.txt | Counts of the repeated lines |
| reader-proc.txt | Process status, each thread (name, state, wait channel), open descriptors and TCP sockets with queues |
| reader-threads-again.txt | Thread states and CPU ticks 20 s later |
| reader-readyz.txt | The container has no wget, so root could not call /readyz from inside |
| reader-pod.txt | Pod conditions, container state, pod IPs, and what /readyz reports |
| nats-N-connz.json | The reader's NATS connection as each server reports it |
| nats-N-jsz.json | Stream EVT_3_dkk_4_prod_9_inventory state and configuration on each server |
| pg-sample-1..3.tsv | pg_stat_replication and pg_replication_slots, three samples one minute apart |
| reader-top-from-sampler.tsv | Reader CPU and memory (kubectl top, every 30 s), stream last sequence and confirmed position, 18:55Z to 20:22Z |

Cloud Monitoring answered HTTP 403 to the agent account, so the sampler rows stand in for CPU and memory.

The reader exposes no count of batches in flight or of unsettled transactions. Its /readyz answers 200 while the replication session is open (services/cdc-reader/src/readiness.rs:57).

Socket addresses in /proc/net/tcp are little-endian hex. EB0B1E0A:1538 is 10.30.11.235:5432, the database service. BC0A1E0A:107E is 10.30.10.188:4222, the NATS service. 1805140A is the reader pod, 10.20.5.24. The replication socket (inode 1558740) holds 0x54B5C2 = 5551554 unread bytes.
