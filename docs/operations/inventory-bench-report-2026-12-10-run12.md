# Inventory bench on GKE: run 12 on platform 0.1.153

Date: 2026-12-10 (UTC). Cluster `wamn` in project `wamn-dev`, zone `us-central1-a`, org `dkk`, environment `prod`, app `inventory`. Epic `wamn-1iurh`, the caller as transaction settings.
This report continues [the run 9 report](inventory-bench-report-2026-12-10-run9.md). Run 9 was the only one of runs 9 to 11 that ran, so run 12 uses its bench setup.

Marks: F is a fact from the cited file or output. I is an inference from facts. NV is not verified.
Evidence paths are on the agent machine under `/var/tmp/wamn-bench/` and `/var/tmp/wamn-rt/`. They are not committed, and no trace data is committed.
Burst and step numbers count from 0, as in `report.json`. `run.txt` and the trace outputs count from 1. The start time names each step.

## First lines

- Run 12: 1,681.5 replies per second at 128 workers (burst 1, step 7, 19:07:46Z) (F). Run 9: 1,688.0 at 128 workers (F).
- The limit is the single edge pod, as in run 9 (I, see "What limited run 12"). Every 128-worker ramp step completes with 0 unknown results (F). After the first 256-worker step, the 128-worker holds swing from 0.5 to 1,486.6 replies per second (F). The failed requests are fast 5xx replies that never reach the edge forward span or the database (I). The edge p50 stays at 3.3 to 14.3 ms per step (F). The run folder has no load balancer log and no edge pod events (F). So the readiness failures of run 9 are not shown for run 12 (NV). Bead `wamn-vqkgd`. Its fix is on branch `edge-overload` and is not deployed (F, orchestrator record).
- Trips: a read takes 3 database trips and a write 4, as planned (F, traces, 8 to 256 workers). Run 9 took 2 and 3 (F).
- Database execution time: 0.134 ms for a read by id and 1.910 ms for a move (I, from `pg_stat_statements`). Run 9: 0.191 ms and 2.014 ms (I).
- Identity functions: 4.5 percent of the top-level database execution time, and the caller settings 1.1 percent (I). Run 9: 15.0 percent, and the `platform.tx_identity` insert with its settings 3.4 percent (I).
- CPU per reply in the last hold: database 2.74 ms against 2.98 ms in run 9, host 2.57 ms against 1.84 ms (I).

## Platform 0.1.153 and the rollout

| Item | Result |
|---|---|
| Build | Platform 0.1.153 from main `d85d29098`. Start 18:24:16Z, end 18:56:37Z (F, `/var/tmp/wamn-rt/gke/p153-build.txt`) |
| Change against run 9 | Block Y landed in `f2b332fe5` (F). The revert of epic `wamn-n2cre` (`7c2f265ad`) also lies between `877f14123` and `f2b332fe5` (F, `git log`). So run 12 differs from run 9 by block Y and by a guest SQL path that is SQLx only again (F) |
| Deploy | Start 18:56:47Z. `wamn platform deploy` exit 0 at 18:59:04Z (F, `p153-deploy.txt`) |
| Rollout | `wamn platform rollout` exit 0 at 19:00:59Z after 115 s (F, `p153-deploy.txt`) |
| Reads before the bench | 200 reads by id in a row, all 200, from 19:03:21Z to 19:04:33Z (F, `p153-reads/reads.csv`) |

### Failure windows during the rollout

A poller ran every 1 to 2 s from 18:56:47Z (F, `p153-rollout-poll.txt`, `p153-rollout-signin.txt`, `p153-rollout-control.txt`). Block Y accepts refused requests during this rollout (F, block Y section 7).

| Surface | Failures | Source (F) |
|---|---|---|
| Control | 503 from 18:57:19Z to 18:59:14Z, then 502 from 18:59:16Z to 19:00:05Z. 200 from 19:00:07Z (F) | `p153-rollout-control.txt` |
| Sign-in | 5 of 25 tries failed, at 18:57:18Z, 18:57:29Z, 18:58:43Z, 18:59:45Z and 19:00:49Z (F) | `p153-rollout-signin.txt` |
| App read by id, poller | 503 at 18:59:01Z and 19:00:13Z, and at every poll from 19:00:31Z to the poller end at 19:00:59Z (F) | `p153-rollout-poll.txt` |
| App read by id, read check | 502 for 336 of 536 reads, from 19:01:17.619Z to 19:03:20.787Z. Every read from 19:03:21.173Z answers 200 (F) | `p153-reads/reads.csv`, `p153-reads/reads.txt` |
| First poller column | 503 at 18:59:01Z, 18:59:31Z and 19:00:59Z (F). That this column is the app health check is I | `p153-rollout-poll.txt` |

- App reads by id failed from 19:00:31Z to 19:03:20Z, about 2 min 50 s (I). The poller ended at 19:00:59Z and the read check started at 19:01:15Z, so those 16 s are not observed (F).
- Cause of the long app read gap: the app Workload was placed on the stale Host record of the stopped host pod (F, orchestrator record). This is the known host handover fault, bead `wamn-5irew`.

## Run 12

| Item | Value |
|---|---|
| Bench setup | `long.yaml` with `clients: 8`, protocol HTTP/2, stream limit 100. The same as run 9 (F, `config.diff`, `run.txt`) |
| Guest pool | 32 (F, orchestrator record) |
| Node pools | The same six nodes and machine types as run 9 (F, `p153-reads/reads.txt`) |
| Host pods | 1 (F, `placement.txt`) |
| Statement statistics reset | 19:04:50Z (F, `statements-reset.txt`) |
| Bench | 19:05:04Z to 19:26:45Z, exit 0 (F, `run.txt`) |
| Workers held | 128 in bursts 1, 2 and 3. Step 9 (501 workers) broke the error share and the throughput gain rules (F, `report.json`) |
| Pod restarts during the bench | none (F, `before.txt`, `after.txt`) |
| Bench machine | This workstation, 8 cores. No other build ran on it during run 12 (F, orchestrator record) |

- Only the 501-worker step of burst 2 has `bench_near_limit`, at 5.01 of 8 cores busy (F). No other step is affected (I).
- At the best step the bench process used 1.43 cores and the machine was 2.92 of 8 cores busy (F). No step went above 63 requests in flight per connection, under the stream limit of 100 (F). The bench machine did not limit the best rate (I).

Pods of each role, the same at 19:05:04Z and 19:26:46Z (F, `/var/tmp/wamn-bench/run12/placement.txt`). The run 9 column is from the run 9 report (F).

| Pod | Run 9 node | Run 12 node |
|---|---|---|
| The inventory database | `lpf3` (database) | `lpf3` (database) |
| The host pod | `l8j2` (host) | `f86c` (host) |
| `wamn-edge` | `6dng` (platform) | `7r3s` (platform) |
| CDC reader | `7r3s` | `7r3s` |
| `wamn-nats-0`, `-1`, `-2` | `7r3s`, `zvgw`, `6dng` | `7r3s`, `zvgw`, `6dng` |
| `wamn-pg-1`, `wamn-pg-apply`, `wamn-pg-control` | `6dng` | `6dng` |

In run 12, node `7r3s` holds the edge, the CDC reader, `wamn-nats-0`, one identity pod, the org pod and the runtime operator (F).

### Rate and latency beside run 9

For each worker count, the step with the highest reply rate. Run 12 uses every burst and leaves out the one step with `bench_near_limit`. Run 9 left out burst 0 and its steps with `bench_near_limit`. Rates are replies per second, and the other columns are milliseconds (F, `report.json` of each run).

| Workers | Rate 9 | Rate 12 | p50 9 | p50 12 | p95 9 | p95 12 | p99 9 | p99 12 |
|---|---|---|---|---|---|---|---|---|
| 1 | 10.4 | 11.2 | 97.7 | 88.2 | 107.3 | 99.7 | 113.0 | 109.9 |
| 2 | 21.6 | 23.6 | 89.8 | 84.3 | 112.4 | 95.4 | 130.5 | 104.4 |
| 4 | 45.8 | 45.3 | 85.2 | 86.6 | 100.0 | 100.6 | 127.8 | 130.1 |
| 8 | 90.7 | 89.1 | 85.2 | 87.0 | 101.4 | 111.8 | 160.4 | 163.4 |
| 16 | 222.0 | 208.7 | 67.5 | 72.3 | 97.0 | 100.8 | 115.9 | 118.4 |
| 32 | 435.3 | 419.1 | 69.4 | 73.2 | 100.2 | 102.1 | 121.5 | 109.2 |
| 64 | 894.9 | 859.8 | 66.5 | 69.6 | 100.7 | 103.3 | 107.4 | 111.1 |
| 128 | 1688.0 | 1681.5 | 68.3 | 68.1 | 106.7 | 106.3 | 124.1 | 123.1 |
| 256 | 1540.7 | 1575.0 | 69.6 | 70.8 | 108.9 | 109.0 | 129.2 | 130.0 |
| 501 | 1366.0 | 1278.0 | 62.9 | 62.3 | 154.6 | 127.4 | 3721.2 | 3492.7 |

- The best rates differ by 0.4 percent (F).
- In run 12 the rate doubles with the workers up to 128 (F). The 1-worker row is from burst 0 (F).
- At 16 to 64 workers run 12 is 4 to 6 percent slower, and its p50 is 3 to 5 ms higher (F). At 16 workers the time outside the edge is 66.6 ms in run 12 and 61.0 ms in run 9 (F, `stage.out`). This time is the bench p50 minus the edge p50 (F). So most of this difference is outside the edge (I). Its cause is NV.
- The run 12 rows at 256 and 501 workers include 39 and 13,254 unknown results (F).

### Refusals, unknown results and transport errors

| Item | Run 9 | Run 12, where (F, `report.json`) |
|---|---|---|
| Requests sent | 1,355,215 | 1,278,031 |
| Completed | 535,006 | 500,271 |
| Refusals | 2, both `stale_revision` | 2, both `stale_revision`, in the 256-worker steps of bursts 2 and 3 |
| Unknown results | 819,877 | 777,434. 710,398 in the 128-worker holds. 66,171 in the 501-worker steps. 865 in the 256-worker steps. 0 in the ramp steps at 1 to 128 workers |
| Header-only status replies | Equal to the unknown results in every step | Equal to the unknown results in all 114 steps |
| Transport errors | 330 | 324. 303 of them in the second hold step after each 501-worker step |
| HTTP 401 | 0 | 0 |

- All unknown results are 5xx replies, by the same rule as in run 9 (I).
- The traces show 40 host replies with status 500 in run 12 and none in run 9 (F, `r3.out`). All 40 are in the 501-worker steps of bursts 1 and 3 and the 256-worker step of burst 3 (F). 32 of them have no operation span (F). Their cause is NV.
- The host logged 1,318 lines in the bench time, against 20 in run 9 (F, `host-log-counts.txt`). The file has counts only (F). What the lines say is NV.

### CPU per reply

`kubectl top` values change only about every 35 s, so a 10 s step has no CPU value of its own (F, run 9 report). As in run 9, the table uses the 128-worker hold of burst 3 and the whole bench (F, `top-pods.txt`, `report.json`). The per-reply value divides the mean CPU by the mean reply rate (I). Run 12 hold: 19:17:37Z to 19:26:15Z. Run 9 hold: 16:16:57Z to 16:25:17Z (F).

| Role | Run 12 hold, 404.7 replies per second | Run 9 hold, 471.9 replies per second | Run 12 whole bench, 384.7 replies per second | Run 9 whole bench, 415.6 replies per second |
|---|---|---|---|---|
| Database (inventory database pod) | 1107 m, 2.74 ms | 1407 m, 2.98 ms | 852 m, 2.21 ms | 1175 m, 2.83 ms |
| Host | 1038 m, 2.57 ms | 870 m, 1.84 ms | 802 m, 2.08 ms | 712 m, 1.71 ms |
| NATS, 3 pods | 775 m, 1.92 ms | 832 m, 1.76 ms | 625 m, 1.63 ms | 703 m, 1.69 ms |
| `anetd`, 6 pods | 224 m, 0.55 ms | 224 m, 0.47 ms | 211 m, 0.55 ms | 213 m, 0.51 ms |
| Edge | 148 m, 0.36 ms | 147 m, 0.31 ms | 112 m, 0.29 ms | 129 m, 0.31 ms |
| CDC reader | 147 m, 0.36 ms | 144 m, 0.31 ms | 118 m, 0.31 ms | 120 m, 0.29 ms |

- The run 9 hold column equals the run 9 report (F). The run 9 whole bench column is computed again with the same script as run 12. The run 9 report gives 1164 m and 2.80 ms for its database, from a slightly different sample range (F).
- Database CPU per reply is 8 percent lower in the hold and 22 percent lower over the whole bench (I).
- Host CPU per reply is 40 percent higher in the hold and 22 percent higher over the whole bench (I). Why is NV. The host code differs from run 9 by block Y and by the revert of `wamn-n2cre` (F).
- The hold rates are low because many hold steps carry almost no replies (I). So these values include CPU that does not grow with the replies (I).
- The platform databases use 13 to 15 m, and the identity pods 2 m, in every window (F).

### Node pool CPU at the best rate

The readings from 19:07:35Z to 19:07:58Z repeat one value (F, `top-nodes.txt`). The reading at 19:08:10Z is the first new one after the best step started (F). Its window covers the best step and parts of the steps around it (I).

| Pool | At 19:08:10Z | Highest reading of the bench | Run 9 at its best rate (F, run 9 report) |
|---|---|---|---|
| database | `lpf3` 2.55 cores, 32 % | 3.44 cores, 43 %, at 19:17:40Z | 23 %, highest 42 % |
| host | `f86c` 2.17 cores, 55 %. `l8j2` 0.07 cores, 1 % | `f86c` 3.00 cores, 76 %, at 19:17:40Z | `l8j2` 26 %, highest 67 % |
| platform | 2.89 cores. `6dng` 21 %, `7r3s` 38 %, `zvgw` 14 % | `7r3s` 1.55 cores, 39 %, at 19:17:40Z | 17 %, highest 27 % |

The reading at 19:17:40Z covers the 256-worker and 501-worker steps of burst 3 (I). The host node `l8j2` stays idle because the product runs one host pod (F).

## Database time of a read by id and of a move

Source: `pg_stat_statements` `total_exec_time` since 19:04:50Z (F, `statements.tsv`). The file also records nested statements and has no top-level flag (F). I sum only the statements that the host or the guest sends: the begin batch, the guest statements and the commit batch (I, from the statement text, the call counts and the code at `f2b332fe5`). A statement that every transaction runs is divided by all transactions (I). Execution time includes waits, so it is an upper bound for CPU (I). Planning time is not in these rows.

| Item | Run 9 | Run 12 |
|---|---|---|
| Read transactions (`BEGIN ISOLATION LEVEL REPEATABLE READ`) | 181,984 (F) | 172,770 (F) |
| Write transactions (`BEGIN ISOLATION LEVEL READ COMMITTED`) | 353,079 (F) | 327,641 (F) |
| Statements that every transaction runs, per transaction | 0.138 ms (I) | 0.082 ms (I) |
| Read only statements of the begin batch, per read | 0.014 ms (I) | 0.012 ms (I) |
| The guest statement of a read by id | 0.040 ms (F) | 0.041 ms (F) |
| A read by id, total | 0.191 ms (I) | 0.134 ms (I) |
| Write only statements: begin, write log claim, causation message, write log finish, per write | 0.215 ms (I) | 0.323 ms (I) |
| Guest statement 1 of a move | 0.248 ms (F) | 0.257 ms (F) |
| Guest statement 2 of a move | 1.413 ms (F) | 1.248 ms (F) |
| A move, total | 2.014 ms (I) | 1.910 ms (I) |
| Top-level execution time of all transactions | 739.6 s, 1.38 ms per transaction (I) | 641.2 s, 1.28 ms per transaction (I) |
| Planning time of all statements | 85.7 s (F) | 32.2 s (F) |

- The statements that every transaction runs cost 0.056 ms less in run 12 (I). Run 12 has no transaction id test (0.049 ms in run 9) and no prepared statement check (0.023 ms) (F). It also has no `platform.tx_identity` insert (0.038 ms) and none of six other reset statements (F, `statements.tsv`).
- The statement cache owner lookup costs 0.052 ms per transaction in run 12 (F). It is not in the run 9 statements (F). It is 4.0 percent of the run 12 top-level time (I).
- The write log functions cost more. In run 12, `platform.claim_write_log` takes 0.210 ms and `platform.finish_write_log` 0.103 ms per write (F). In run 9 the claim statement took 0.162 ms and the finish statement 0.045 ms (F). Why is NV.
- A database pod CPU of 2.2 to 2.7 ms per reply is about twice the top-level execution time of 1.28 ms per transaction (I). The rest is outside the statements, for example parsing, the protocol and WAL work (NV).

## Share of the identity functions

Same source and the same top-level total (I). For each identity function I count the outermost statement only, so nested calls are not counted twice (I).

| Item | Run 9 | Run 12 |
|---|---|---|
| `(SELECT wamn_authority.current_principal_id())` | 50.7 s, 1,412,304 calls (F) | 12.9 s, 1,310,344 calls (F) |
| `(SELECT (wamn_authority.current_identity()).operation)` | 6.9 s (F) | 10.3 s (F) |
| The body of `wamn_authority.current_app()` | 27.4 s (F) | 2.4 s (F) |
| Transaction id test in the commit batch | 26.3 s (F) | removed (F) |
| `platform.require_caller()` | none (F) | 3.1 s (F) |
| Identity functions, total | 111.3 s, 15.0 % (I) | 28.6 s, 4.5 % (I) |
| Caller bind: `platform.tx_identity` insert | 20.6 s, 2.8 %, and 6.3 s of planning (F) | removed (F) |
| Caller bind: the `set_config` batch | 4.3 s, 0.6 % (F) | 7.2 s, 1.1 % (F) |
| Identity functions and caller bind, total | 136.2 s, 18.4 %, 0.25 ms per transaction (I) | 35.9 s, 5.6 %, 0.07 ms per transaction (I) |

- In run 9 the `platform.tx_identity` lookup inside `current_identity()` took 22.3 s over 3,006,754 calls (F). That time is inside the run 9 rows above (I).
- In run 12 no statement reads or writes `platform.tx_identity` (F).
- One `current_principal_id()` call costs 0.010 ms in run 12 and 0.036 ms in run 9 (F).
- The number sequence lookup that calls `current_app()` fell from 22.5 s to 7.2 s (F).

## Database trips per read and per write

Trips from the traces. A guest prepare counts as a trip only for a time over 0.1 ms (F, `r3.out` of each run).

| Request | Planned for run 12 | Run 9 (planned 2 and 3), 4 to 501 workers | Run 12, 8 to 256 workers | Run 12, 1 to 4 workers | Run 12, 501 workers |
|---|---|---|---|---|---|
| Read | 3 | 2.00 to 2.02 | 3.00 to 3.01 | 3.02 to 3.56 | 2.96 |
| Write | 4 | 3.00 to 3.01 | 4.00 to 4.01 | 4.04 to 4.47 | 3.99 |

- A read is the begin batch (`wamn.postgres.bind_identity`), one guest statement and the commit batch (F, span names in `r3.out`). A write is the begin batch, two guest statements and the commit batch (F).
- At 1 and 2 workers the extra trips are pool pings (F, `wamn.postgres.ping` spans). At 501 workers some requests end before the commit (I).

From `pg_stat_statements` since 19:04:50Z (F, `statements.tsv`):

| Item | Run 9 | Run 12 |
|---|---|---|
| All statement calls per transaction, nested calls included | 48.3 (F) | 38.8 (F) |
| Top-level statements per read | 20 (I) | 12 (I) |
| Top-level statements per write | 20 (I) | 12 (I) |
| Transactions against completed and refused replies | 535,063 against 535,008 (F) | 500,411 against 500,273 (F) |

- The run 9 report counted 21 statements per request by sorting call counts (F). This report counts the top-level statements by their text (I).
- Run 12 read: a begin batch of 7 statements, 1 guest statement and a commit batch of 4 statements (I, code at `f2b332fe5` and call counts).
- The read begin batch starts with a WAL position transaction: `BEGIN READ ONLY`, the WAL position and `COMMIT` (F, `crates/postgres/src/transaction_identity.rs:209` to `:210` and `:317`). Then come the transaction begin, the caller settings and `SET TRANSACTION READ ONLY` (F, same file, `:469` to `:489`). The statement cache owner lookup ends the batch (F, same file, `:212` to `:214` and `:319`).
- The commit batch is `SET LOCAL statement_timeout`, `COMMIT`, `RESET ALL` and the statement timeout `set_config` (F, `crates/plugin/src/operation_sql/write_log.rs:52` to `:66` and `crates/plugin/src/operation_sql/identity.rs:76` to `:77`).
- Run 12 write: the begin batch with the write log claim, 2 guest statements, and the commit batch with `platform.finish_write_log` (I). Sources: the same files, `write_log.rs:120` to `:128`, and the call counts.
- So in run 12 a read has 2 `COMMIT` calls, because its begin batch ends the WAL position transaction first (F). This answers for run 12 the question that the run 9 report left NV.

### Stage time at 128 workers

All 128-worker steps, mean milliseconds per traced request (F, `stage.out` of each run).

| Stage | Read 9 | Read 12 | Write 9 | Write 12 |
|---|---|---|---|---|
| Edge mean | 3.27 | 4.18 | 16.93 | 17.05 |
| Host request | 2.48 | 3.37 | 16.10 | 16.21 |
| Host time outside the operation | 0.51 | 0.53 | 9.37 | 9.44 |
| Operation | 1.97 | 2.85 | 6.72 | 6.77 |
| Guest connection wait | 0.25 | 0.22 | 0.22 | 0.28 |
| Begin batch | none | 0.71 | none | 0.95 |
| Component invoke | 1.24 | 0.94 | 4.01 | 3.27 |
| Guest statements, execute and rows | 0.99 | 0.69 | 3.56 | 2.79 |
| Commit batch | 0.87 | 0.49 | 2.05 | 1.82 |
| Traced requests | 14,350 | 12,996 | 27,324 | 24,089 |

- A read operation takes 0.88 ms more in run 12 (F). The added begin batch trip takes 0.71 ms (F). The trip explains most of the difference (I).
- A write operation takes the same time in both runs (F). The begin batch time is offset by shorter guest statements and a shorter commit batch (F). In run 9 the first guest statement carried the begin (I, from the trip counts).

## What limited run 12

- In the holds, 24 of 78 steps complete fewer than 50 replies per second, and 11 complete over 1,000 (F, `report.json`).
- In every burst, the 128-worker ramp step before the first 256-worker step completes with 0 unknown results (F). After each 30 s cooldown, the ramp is clean again up to 128 workers (F).
- Example: burst 1, step 15 at 19:09:06Z completed 79 replies and had 14,820 unknown results (F). The edge traced 11 requests in that step (F, `r3.out`). The edge traces about 10 percent of requests: 49,896 traced for 500,271 completed (F). Failed requests at the forward span add about 1,480 traced requests to this step (I). These traced requests do not show (F).
- The database ran 74 transactions from 19:09:07Z to 19:09:17Z (F, 5 s snapshots in `snap.tsv`). The failed requests made no database work (I).
- No edge or host span is longer than 258 ms in the bench (F, `spans.db`). The slowest request took 30.0 s, the bench client timeout (F, `report.json`, run 9 report). So the long stalls happen before the forward span starts (I).
- No node goes above 43 percent CPU, except the host node at 76 percent in one reading during a 501-worker step (F). The host p50 stays at 2.7 to 11.7 ms per step (F, `r3.out`).
- This is the run 9 pattern (I). In run 9 the load balancer log showed 503 `failed_to_pick_backend`, and the edge pod logged 69 readiness probe failures (F, run 9 report). The run 12 folder has no load balancer log and no edge pod events (F). So the same cause in run 12 is an inference (I).
- The limit is the single edge pod (I). Bead `wamn-vqkgd`. Its fix is on branch `edge-overload` and is not deployed (F, orchestrator record).

## Tests that block Y deleted or rewrote

Source: `git diff f1ab93631 f2b332fe5` and `git log` on `origin/main` (F). `f1ab93631` is the merge of the `wamn-n2cre` revert and the base of the block Y commits (F). All tests below are in `crates/plugin/src/operation_sql/prepared_statement_tests.rs` (F).

| Test | Change | Commit | Reason |
|---|---|---|---|
| `guest_commit_and_chain_fails_host_rollback` | deleted | `78bbb930b`, `9c7220c9f` | It bound a caller row with `bind_transaction_identity` and relied on the transaction id test of the rollback. Both are removed (F) |
| `guest_sql_prepare_discards_connection_after_rollback` | deleted | `78bbb930b` | It tested the prepared statement check, which is removed (F) |
| `guest_deallocate_of_host_plan_discards_connection` | deleted | `78bbb930b` | Same (F) |
| `guest_can_never_return_a_replaced_host_plan_to_the_pool` | deleted | `78bbb930b` | Same (F) |
| `guest_commit_and_rollback_reset_session_state_before_reuse` | renamed to `guest_commit_and_rollback_reset_session_settings_before_reuse` and rewritten | `78bbb930b` | It now checks only the settings that `RESET ALL` resets. The advisory lock, temporary table and `LISTEN` checks are removed with their reset statements (F) |
| `guest_statement_error_allows_rollback_and_connection_reuse` | rewritten | `78bbb930b` | The advisory lock checks are removed (F) |
| `guest_commit_allows_later_statements_but_fails_host_commit` | kept, body the same as at `f1ab93631` | deleted in `78bbb930b`, restored in merge `e134047d6` | It asserts that the host commit reports an unknown result, `CommitFailure::Uncertain` (F) |

Tests that block Y added (F):

- `a_read_by_id_takes_no_transaction_id_and_writes_no_row` in `crates/plugin/src/operation_sql/read_caller_tests.rs`.
- `a_committed_key_answers_its_claim`, `a_key_of_an_open_transaction_waits_for_its_end` and `a_write_whose_sql_ends_its_transaction_leaves_the_claim_open` in `crates/plugin/src/operation_sql/write_log.rs`.

Tests where block Y changed only a call or a list entry that the change removed (F):

- `transaction_identity_sql` became `caller_settings_sql`, and its bind became `SELECT` or `PERFORM` of the settings: `live_generated_inserts_and_updates_stamp_only_changed_rows` (`crates/codegen/tests/internal/numbering.rs`), `author_sql_cannot_write_the_relations_that_authorize_it` and `author_sql_reads_app_history_and_cannot_write_it_directly` (`crates/env/src/tests/project_authority.rs`), `app_schema_applies_and_enforces_isolation_on_postgres`, `project_history_covers_platform_and_catalog_writes`, `platform_relations_log_every_row_change_on_postgres`, `app_history_keeps_bound_actor_and_records_scale_changes` and `history_refuses_unattributed_or_invalid_writes_atomically` (`crates/env/src/tests/project_schema.rs`).
- `project_history_covers_platform_and_catalog_writes` no longer lists `tx_identity`, because the table is removed (F).
- `app_mutations_require_row_security_in_each_database` (`crates/platform-install/tests/protected_relations_live.rs`) no longer exempts `platform.write_log` and `platform.tx_identity` (F).
- `retention_deletes_only_values_with_a_successor_at_least_five_minutes_old` (`services/control/src/retention/tests.rs`) calls `prune_credentials`, the new name of `prune_identities` (F).

## Not verified

- Whether the edge readiness probe failed in run 12 as in run 9. The run folder has no load balancer log or edge pod events (NV, bead `wamn-vqkgd`).
- The cause of the 40 traced host replies with status 500, and what the 1,318 host log lines say (NV).
- Why the host uses 22 to 40 percent more CPU per reply than in run 9 (NV).
- Why the write log functions cost about 0.1 ms more per write than the run 9 statements (NV).
- Why run 12 is 4 to 6 percent slower at 16 to 64 workers, outside the edge (NV).
- What the database pod CPU does outside the statement execution time (NV).
- The share of block Y and of the `wamn-n2cre` revert in each change against run 9 (NV).
- Where the 20 to 30 s write stalls wait (NV, as in run 9).
