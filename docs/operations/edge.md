# Edge device

Run the `wamn-edge` commands on the edge device. See [building the binary](building.md#the-edge-device-binary) and [edge architecture](../architecture/edge.md).

## Serve

Serve the release that the configuration names. The listener must use a loopback address:

```bash
wamn-edge --config <path>
```

Without `--config`, `WAMN_EDGE_CONFIG` names the file. [`edge.example.toml`](../../services/edge/edge.example.toml) shows every key.
The `[target]` keys `org`, `project`, and `env` name the environment of the device.
The release names no environment key.
The edge derives `project_env_key` as `<org>--<env>--<project>` from that coordinate.
Send SIGINT or SIGTERM to stop the edge after the current device call finishes.

## Read the status of a running edge

Run this command on the device while the edge runs:

```bash
wamn-edge --config <path> status
```

The command reads `status.sock` in the directory of the run-state file. It prints the start time, dropped frames, and failed device calls. It also prints credential failures and whether the forward stopped. It reports the pending sample count and one line per refused sample.

If the forward stops, read the edge log. After a 404 or 405 response, correct the forward URL. After repeated credential failures, renew the token file. Restart the edge to forward the pending samples.

A process on the device can also read the JSON answer. Use this command with the run-state path in `edge.example.toml`.

```bash
curl --unix-socket /var/lib/wamn-edge/status.sock http://localhost/status
```

## Resolve refused samples

The edge counts HTTP 5xx, 408, and 429 statuses even if it cannot read the response body.
It also counts an HTTP 200 response that omits the sample's request element.
After 20 such responses, the edge refuses the sample and proceeds to the next one.
Timeouts and connection errors alone update the sample's last error without increasing its attempt count.
Credential failures and HTTP 404 or 405 also leave the sample's attempt count unchanged.

Stop the edge first, because a running edge holds the run-state file.
After opening the store, the command waits up to 30 seconds for its SQLite connection to close.

```bash
wamn-edge --config <path> samples list
wamn-edge --config <path> samples resolve <sample_key>
```

The resolve command deletes the sample and its claim.

## Serve the cluster web edge

The `edge-web` image runs `wamn-web`, a separate service from the device binary.
Its JSON settings name the web bucket, identity password listener HTTPS URL and `trusted_proxy_hops`. The service listens on port 8080 and reads the identity CA from a mounted file.
Set `edge.upstreamConnectionRenewalSeconds` in the platform Helm values to change how long the edge can reuse an upstream connection.
The chart writes it as `upstream_connection_renewal_seconds` in the JSON settings.
Both the platform chart and `wamn-web` default to three seconds and accept whole seconds from one through four.
If the field is absent from `web.json`, `wamn-web` uses three seconds.
The environment chart requires a host drain delay of at least five seconds.
Every environment chart version from 0.1.143 through 0.1.150 defaults to five seconds. See the [environment values](../../deploy/charts/env/values.yaml).
The bundled runtime-operator also sets five seconds in `runtime-operator/values.yaml` inside the [chart archive](../../deploy/charts/env/charts/runtime-operator-2.13.1.tgz).
Each edge process keeps up to 32 idle upstream connections across all origins.
The same renewal time applies to host, control, and identity connections. A request already in progress can finish after the connection reaches that age.
Count trusted proxies from the direct peer toward the client. Zero uses the direct peer.
Direct requests without a forwarded header also use the peer, including Kubernetes port forwards.
The installer selects two for GCP: its load balancer appends the client and its own address to `X-Forwarded-For`.
Local ingress uses one. The front forwards only the selected client address for throttling.
TLS for browser traffic terminates at ingress.

```bash
wamn-web --settings <path>
```

Web watches Services with the `wamn.dev/web-release=true` label and Namespaces with the `wamn.dev/org-name` label.
It keeps its route table in memory.
Web returns HTTP 503 for routed requests and `/healthz` until both initial lists finish. Then `/healthz` returns HTTP 200, even for an empty route table.
If a watch ends, web keeps its routes while it requests a fresh list.

### Health port, connection limit and pod count

The service answers `/healthz` on port 8081, its own listener. The readiness probe and the GCP load balancer health check use that port, so a probe never waits in the listen queue behind request connections.
On SIGTERM, the edge stops accepting connections and gives active requests up to 10 seconds to finish.
Both listeners use a listen queue of 4096. The kernel caps it at `net.core.somaxconn`.

`max_connections` in the JSON settings is the most connections that one edge pod serves at once. The default is 1024.
Set `edge.maxConnections` in the platform Helm values to change it. Leave it out to use the default.
The edge accepts every connection. On a connection over the limit, it answers the request with HTTP 503 at once and closes the connection. The pod stays ready and stays a load balancer backend.
A connection keeps its place in the limit while it is open, idle keep-alive time included. Hyper closes an idle connection after 30 seconds.
The reason for the default is memory. One idle connection measured 18 KiB, and a proxied request adds its upstream connection. 1024 connections take about 40 MiB of the 128 MiB edge memory limit. The rest holds the route table and the short-lived refused connections of a burst.
If you raise the limit, raise `edge.resources.limits.memory` by about 40 KiB for each added connection.

Set `edge.replicas` in the platform Helm values to change the edge pod count. The default is 1.
The chart spreads the edge pods evenly over the nodes that they can use, with a skew of at most one pod. The spread does not count tainted database and host nodes. When the pod count equals the node count, each node holds one edge pod.
With more than one pod, a rollout removes one old pod before it adds a new pod, so the new pod goes to the free node. With one pod, a rollout adds the new pod first.
Any count of 1 or more is correct:

- Each pod watches the routes and keeps its own route table. A new pod serves HTTP 503 for routes until its own lists finish.
- Browser sessions live in cookies. The edge sends them to identity and keeps no session state.
- Each pod keeps its own pool of idle upstream connections.
- The connection limit applies to each pod. The limit of the service is the pod count times `max_connections`.
- Throttling happens upstream. The edge only forwards the client address.
