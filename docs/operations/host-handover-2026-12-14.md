# Host handover measurement, 2026-12-14

This report measures public reads while a platform rollout replaces the host pods.
One case has one host pod, and one case has two.
No read failed in either case.
The plan is [decision 1 of the audit](../plan/audit.md).

## What ran

| | |
|---|---|
| Product commit | `2c085b2631d9ee84b1173bb0f34e73449e3bbcc0` |
| Test commit | `cb6a4dbd6987c4705271e325a051fac998c28c1e`, which adds only the test, its kind file and its instructions |
| Test | `tests/journey-tests/tests/host_handover.rs` |
| Cluster | kind with one control-plane node and two workers, `deploy/kind/kind-config-host-handover.yaml`, a fresh cluster for each case |
| Old host image | `sha256:132d5f516fb0ad5cdbdcbd59fc94ef40ef19ad7bfbd6201ed550c3fd3ca9d17a` |
| New host image | `sha256:14775f11f526ad1d03d1c048b865a4434f4185288cd209442e1adc9a9bb4926b` |

The command `wamn platform rollout` caused both rollouts.
Two platform bundles came from the product commit.
The second bundle has the same host image with one more label, so its digest differs.
Between the bundles, only the host image and the chart reference differ.
The test pinned the second bundle with `wamn platform deploy` before the load started.
The pin did not change the host pods.

Each case ran once.
The test set `host_pods` through the environment apply, and then waited for 60 seconds without a change.
The wait included the database: its pod was ready and no setting waited for a restart.
The load then sent 10 reads each second to `GET /widget/list` through the edge.
Each read used a new client connection and had its own timeout of 70 seconds.
The web proxy ends a request after 60 seconds.
The load ran for 120 seconds before the command started.
It continued for 120 seconds after the wait for the settled state.

## Results

| | One host pod | Two host pods |
|---|---:|---:|
| Reads sent | 4,214 | 4,805 |
| Status 200 | 4,214 | 4,805 |
| Other status | 0 | 0 |
| Failed reads | 0 | 0 |
| Timeouts | 0 | 0 |
| Longest run of failures | 0 | 0 |
| Time from first to last failure | none | none |
| Time with no host that ran the application | 0 s | 0 s |
| Time with no ready address in the endpoints | 0 s | 0 s |
| Lowest number of hosts with a ready application | 1 | 2 |
| Highest number of hosts with a ready application | 2 | 4 |
| Database restart during the load | no | no |

Latency in milliseconds, for all reads:

| | Reads | p50 | p95 | p99 | Maximum |
|---|---:|---:|---:|---:|---:|
| One host pod, before | 1,630 | 3 | 4 | 7 | 47 |
| One host pod, during | 783 | 3 | 9 | 14 | 27 |
| One host pod, after | 1,801 | 3 | 6 | 8 | 11 |
| Two host pods, before | 1,637 | 3 | 6 | 9 | 51 |
| Two host pods, during | 1,367 | 3 | 8 | 11 | 27 |
| Two host pods, after | 1,801 | 3 | 4 | 6 | 13 |

The period before ends when the pod template of the host Deployment changes.
The period during ends when the new state is settled, which is 78.3 s later with one pod and 136.7 s later with two.
A settled state has the new pods only, with each host, application workload and address ready.

## Deployment and nodes

The cluster reports the same strategy in both cases: `RollingUpdate` with `maxSurge` 25% and `maxUnavailable` 25%.
`minReadySeconds` is 0 and `terminationGracePeriodSeconds` is 300.
The Deployment had at most 2 pods in the first case and at most 3 in the second, without the pods that were in deletion.
The ready pods never fell below the requested count.

| Case | Pod | Node |
|---|---|---|
| One host pod | old | `wamn-local-worker` |
| One host pod | new | `wamn-local-worker2` |
| Two host pods | old 1 | `wamn-local-worker` |
| Two host pods | old 2 | `wamn-local-worker2` |
| Two host pods | new 1 | `wamn-local-worker` |
| Two host pods | new 2 | `wamn-local-worker2` |

The run did not change the scheduling.

## Timelines

All times are seconds after the change of the pod template, on the clock of the test process.
A dash means that the event does not apply.

| Event | One host pod | Two host pods, first pair | Two host pods, second pair |
|---|---:|---:|---:|
| Load starts | -163.0 | -163.6 | - |
| `wamn platform rollout` starts | -43.0 | -43.6 | - |
| Pod template changes | 0.0 | 0.0 | - |
| New pod appears | 0.0 | 0.0 | 5.7 |
| New host is registered | 1.8 | 1.8 | 7.7 |
| Application is ready on the new host | 3.8 | 4.4 | 10.4 |
| New address is in the endpoints | 3.9 | 4.5 | 10.5 |
| New pod is ready | 6.3 | 5.5 | 11.4 |
| Deletion of the old pod starts | 6.4 | 5.6 | 11.4 |
| `wamn platform rollout` ends with exit code 0 | 10.4 | 15.5 | - |
| Old pod is not ready | 29.4 | 25.7 | 24.8 |
| Application is not ready on the old host | 34.8 | 35.1 | 19.7 |
| Old address leaves the endpoints | 34.9 | 35.2 | 19.8 |
| Old container ends | 39.2 | 39.7 | 24.7 |
| Old pod is gone | 40.1 | 40.6 | 25.4 |
| New state is settled | 78.3 | 136.7 | - |
| Old `Host` object is removed | 139.3 | 136.7 | 110.7 |
| Load ends | 258.4 | 316.8 | - |
| First failed read | none | none | - |
| Last failed read | none | none | - |

The first pair is old 1 and new 1. The second pair is old 2 and new 2.
The command ended before the old pods were gone in both cases.

## Address of a stopped host

| | One host pod | Two host pods, old 1 | Two host pods, old 2 |
|---|---:|---:|---:|
| Listed after the deletion started | 28.5 s | 29.6 s | 8.4 s |
| Listed after the pod was not ready | 5.5 s | 9.5 s | 0 s |
| Listed after the container ended | 0 s | 0 s | 0 s |

Each old address left the endpoints between 4 and 6 seconds before its container ended.
Until it left, the endpoints listed each old address as ready.

## Limits

- The request log does not name the host that answered a read.
- The web proxy ran as one pod. It tries a failed connection again after one second. No read during the rollout took longer than 27 ms.
- The reads are short and do not write. The run does not measure long requests, writes or a higher rate.
- The nodes are containers on one machine.
- The start and end of a container have a resolution of one second. The other times are the moments at which the test saw each change.
- The watches had no gap.
- The run does not cover the loss of a node, a drain of a node or a PodDisruptionBudget.
- The test process of the first case ended with an error after the measurement: `capture traces: the collector trace file returned a short read`. The shared failure code of the journeys reported it when it copied the traces. All files of the case were complete at that time, so the case did not run again. The second case passed.

## Files

Each case has a directory: [one host pod](host-handover-2026-12-14/one_host_pod_handover/) and [two host pods](host-handover-2026-12-14/two_host_pods_handover/).

- `requests.csv`: one line for each read, with its start time, status and latency.
- `timeline.jsonl`: one line for each observed change of an object. A null change means that the object is gone.
- `markers.json`: the start and end of the load and of the rollout.
- `summary.json`: the figures of this report.

Times in the files are UTC milliseconds since the Unix epoch.
[Host handover](running-tests.md#host-handover) has the commands.
