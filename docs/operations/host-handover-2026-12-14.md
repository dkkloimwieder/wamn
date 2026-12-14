# Host handover measurement, 2026-12-14

This report records what Kubernetes does while a platform rollout replaces the host pods.
One case has one host pod, and one case has two.

## Withdrawn conclusion

The first version of this report said that no public read failed.
That conclusion is withdrawn (`wamn-ea7dx`).
The load sent `GET /widget/list` without the required `selector`.
The route refuses such a request with HTTP status 200 and the error `invalid_input` in a body of 63 bytes.
The test counted the status only and did not save the bodies.
The saved traces hold 8,983 of the 9,019 requests, and each of them has an answer of 63 bytes.
No request asked for application data in a valid form, so these runs do not show if application reads fail during a handover.
The requests did pass through the web proxy to a host, and each got an HTTP answer.
The times of the pods, the hosts, the application workloads and the addresses do not depend on the content of the answers, so they stay valid.

The plan is [decision 1 of the audit](../plan/audit.md).

## Corrected runs

The test now creates one widget before the load, and each request sends the selector `{}`.
A request succeeds only if its answer contains that widget.
One read must succeed before the load starts.
The test records the HTTP status, the success, the timeout and the latency of each request, but no row content.

Each case ran one more time, on a fresh kind cluster, with the same load and the same strategy as the first runs.
The platform and the test came from `83b8426cd92f4f1282882fcfe7ed566d6e02459f`.
Its product code is the code of `main` at `2bc324ea3456c9a8a31b77c25a9f2a0b15259278`.

| | One host pod | Two host pods |
|---|---:|---:|
| Requests sent | 3,774 | 4,895 |
| Requests that returned the widget | 3,774 | 4,895 |
| Failed requests | 0 | 0 |
| HTTP status 200 | 3,774 | 4,895 |
| Timeouts | 0 | 0 |
| Time with no host that ran the application | 0 s | 0 s |
| Time with no ready address in the endpoints | 0 s | 0 s |
| Database restart during the load | no | no |
| Result of the test process | failed in the trace capture | passed |

Each request read the widget, also while the rollout replaced the host pods.
This result is valid for short reads at 10 requests each second, in one run of each case.

The process of the first case ended with exit code 101 after the measurement.
The error was `capture traces: the collector trace file returned a short read`, as in the first runs (`wamn-dfuk7`).
All measurement files of the case were complete at that time.
The case did not run again.

Latency in milliseconds. All requests succeeded, so the latency of successful requests is the same:

| | Requests | p50 | p95 | p99 | Maximum |
|---|---:|---:|---:|---:|---:|
| One host pod, before | 1,663 | 3 | 5 | 10 | 44 |
| One host pod, during | 310 | 3 | 11 | 15 | 33 |
| One host pod, after | 1,801 | 4 | 13 | 17 | 30 |
| Two host pods, before | 1,653 | 3 | 4 | 8 | 44 |
| Two host pods, during | 1,441 | 3 | 10 | 14 | 36 |
| Two host pods, after | 1,801 | 3 | 4 | 6 | 11 |

The times are seconds after the change of the pod template.
In the first case, the old pod and the new pod ran on the same node, `wamn-local-worker2`.
In the second case, each pair ran on its own node.

| Event | One host pod | Two host pods, first pair | Two host pods, second pair |
|---|---:|---:|---:|
| `wamn platform rollout` starts | -46.3 | -45.2 | - |
| New host is registered | 1.8 | 1.8 | 8.5 |
| Application is ready on the new host | 3.9 | 3.8 | 10.5 |
| New address is in the endpoints | 4.0 | 3.9 | 10.6 |
| New pod is ready | 6.5 | 6.4 | 12.6 |
| Deletion of the old pod starts | 6.6 | 6.4 | 12.7 |
| `wamn platform rollout` ends with exit code 0 | 10.4 | 15.9 | - |
| Application is not ready on the old host | 13.4 | 35.5 | 16.9 |
| Old address leaves the endpoints | 13.5 | 35.6 | 17.0 |
| Old container ends | 17.6 | 40.3 | 21.3 |
| Old pod is not ready | 18.6 | 33.8 | 22.0 |
| Old pod is gone | 19.5 | 41.4 | 22.7 |
| New state is settled | 31.0 | 144.2 | - |

The new address was ready before the deletion of the old pod started.
Each old address left the endpoints between 4 and 5 seconds before its container ended.
In both cases, the command ended before the old pods were gone.

The files of these runs are in [one host pod](host-handover-2026-12-14-corrected/one_host_pod_handover/) and [two host pods](host-handover-2026-12-14-corrected/two_host_pods_handover/).
The sections below describe the first runs.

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
The load then sent 10 requests each second to `GET /widget/list` through the edge.
Each request used a new client connection and had its own timeout of 70 seconds.
The web proxy ends a request after 60 seconds.
The load ran for 120 seconds before the command started.
It continued for 120 seconds after the wait for the settled state.

## Results

| | One host pod | Two host pods |
|---|---:|---:|
| Requests sent | 4,214 | 4,805 |
| HTTP status 200, without application data | 4,214 | 4,805 |
| Other status | 0 | 0 |
| Requests that read application data | 0 | 0 |
| Timeouts | 0 | 0 |
| Time with no host that ran the application | 0 s | 0 s |
| Time with no ready address in the endpoints | 0 s | 0 s |
| Lowest number of hosts with a ready application | 1 | 2 |
| Highest number of hosts with a ready application | 2 | 4 |
| Database restart during the load | no | no |

Latency of these requests in milliseconds. It does not include a query of application data:

| | Requests | p50 | p95 | p99 | Maximum |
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

- The request log does not name the host that answered a request.
- The web proxy ran as one pod. It tries a failed connection again after one second. No request during the rollout took longer than 27 ms.
- The run does not measure application reads, long requests, writes or a higher rate.
- The nodes are containers on one machine.
- The start and end of a container have a resolution of one second. The other times are the moments at which the test saw each change.
- The watches had no gap.
- The run does not cover the loss of a node, a drain of a node or a PodDisruptionBudget.
- The test process of the first case ended with an error after the measurement: `capture traces: the collector trace file returned a short read`. The shared failure code of the journeys reported it when it copied the traces. All files of the case were complete at that time, so the case did not run again. The second case passed.

## Files

Each case has a directory: [one host pod](host-handover-2026-12-14/one_host_pod_handover/) and [two host pods](host-handover-2026-12-14/two_host_pods_handover/).

- `requests.csv`: one line for each request, with its start time, HTTP status and latency.
- `timeline.jsonl`: one line for each observed change of an object. A null change means that the object is gone.
- `markers.json`: the start and end of the load and of the rollout.
- `summary.json`: the figures of this report.

Times in the files are UTC milliseconds since the Unix epoch.
[Host handover](running-tests.md#host-handover) has the commands.
