# Edge device

Run `wamn-edge` on the device. See [building the binary](building.md#the-edge-device-binary) and [edge architecture](../architecture/edge.md).

## Serve

Before upgrading, drain the old database with the old binary. Stop the edge and move the old database aside.
Schema version 3 refuses older files. Delete an old file only if you can discard all its requests and claims.

Copy [edge.example.toml](../../services/edge/edge.example.toml) and set the release, device and platform addresses.
Run the edge with a configuration file.

```bash
wamn-edge --config /etc/wamn-edge/edge.toml
```

Without `--config`, set `WAMN_EDGE_CONFIG` to the file path.
The edge derives `project_env_key` as `<org>--<env>--<project>`.
Send SIGINT or SIGTERM to stop after the current device call finishes.

## Settings

Omit `[device]` to serve HTTP routes alone.
For the device loop, set `connection = "scale"` in `[device]` and configure `[connection.scale]` with `type = "serial"`.
The edge opens this port at startup. Keep the loop connection out of `wamn.k` and use a different path for each serial connection.
Add one `[connection.<name>]` section per connection declared in `wamn.k`.
Connection names must match `^[a-z][a-z0-9-]{0,62}$`.
Keep settings for a removed connection until its requests drain.
The edge refuses to start if a declaration lacks settings.

| Setting | Default | Meaning |
| --- | --- | --- |
| `target.org` | Required | Organization ID |
| `target.project` | Required | Project ID |
| `target.env` | Required | Environment name |
| `release.dir` | Required | Directory of the release bundle |
| `release.digest` | Required | Pinned SHA-256 digest of `edge-release.json` |
| `store.db` | Required | SQLite file for HTTP claims and outgoing writes |
| `store.max_bytes` | `1073741824` | Maximum bytes in SQLite pages in use after saving a request |
| `store.when_full` | `"refuse_new"` | Refuse the write or use `"delete_oldest"` |
| `http.route_host` | Required | Host name for local HTTP requests |
| `http.listen` | Required | Loopback address and port |
| `device.attachment` | Required with device | Write attachment without an idempotency key field |
| `device.principal` | Required with device | Local caller ID |
| `device.role` | Required with device | Role in `grants.json` with permission to call the operation |
| `device.connection` | Required with device | Name of the serial connection reserved for the loop |
| `platform.url` | Required with platform | `wss://wamn-nats.<platform domain>:443`. Use only `wss`, a host and an optional port |
| `platform.creds_file` | Required with platform | NATS credentials file. Only its owner can have access: mode `0400` or `0600` |
| `platform.ca_file` | System roots only | Optional PEM file of additional trusted certificates |
| `platform.max_reconnect_wait_seconds` | `60` | Maximum delay between attempts to connect to NATS. Use a positive number |
| `connection.<name>.type` | Required | `"http"`, `"tcp"` or `"serial"`. The loop requires `"serial"` |
| `connection.<name>.address` | Required for TCP | Host name or IP address and nonzero port. Enclose IPv6 addresses in brackets |
| `connection.<name>.path` | Required for serial | Serial device path |
| `connection.<name>.baud` | Required for serial | Serial speed in baud |
| `connection.<name>.max_frame` | Required for serial, `4096` for TCP | Positive byte limit before the newline, including any carriage return |
| `connection.<name>.url` | Required for HTTP | HTTP or HTTPS base URL, including the application path |
| `connection.<name>.token_file` | Optional | HTTPS bearer token file. Only its owner can have access: mode `0400` or `0600`. Required for store and forward |
| `connection.<name>.ca_file` | System roots only | Optional PEM file of additional trusted certificates |
| `connection.<name>.store_and_forward` | `false` | Save writes and send them in the background over HTTPS with a token |
| `connection.<name>.max_attempts` | `20` | Counted attempts before a request fails |
| `connection.<name>.retry_wait_seconds` | `5` | First delay for a retry or reconnect |
| `connection.<name>.max_retry_wait_seconds` | `900` | Longest delay for one request |
| `connection.<name>.max_reconnect_wait_seconds` | `60` | Longest delay while the connection is down |
| `connection.<name>.timeout_seconds` | `70` | Time allowed for one background send |

Use the last five settings only with `store_and_forward = true`.
They and `max_bytes` must be positive. Neither maximum wait can be shorter than the first delay.
Keep `timeout_seconds` above 60. The platform allows 30 seconds for a call and its web service answers within 60 seconds.
A shorter wait can make a slow request look like a lost connection, blocking other requests on that connection.

For a local container, set `url` to its address, for example `http://127.0.0.1:9000/api`.
Plain HTTP allows only direct calls. Omit `token_file` and leave `store_and_forward` off.
Without a token file the edge sends no authorization header. The application cannot supply one.

When configured, the edge reads the token before each send. Only the file owner may have access.

## Connect to the platform

As a project admin, select the environment file and an existing private output directory.
Use the device name from your installation. Repeat `--role` for each application role.

```bash
wamn edge-device create --project "$PROJECT" --env "$ENV_FILE" --name device \
  --display-name "Plant scale" --role "$ROLE" --lifetime-seconds 86400 \
  --output-dir "$OUTPUT_DIR"
```

The CLI generates the key locally. It prints only the principal ID and the two file paths.
Neither command replaces a file. If either file exists, `create` stops before it contacts control.
The CLI writes both files with mode `0600`. Install them on the device so that only the user of the edge has access.

- Set `token_file` on each HTTPS connection to the path of `<name>.pat`.
- Set `creds_file` in `[platform]` to the path of `<name>.creds`. This file contains the NATS login and private key.

The NATS login expires with the token. The example gives both a lifetime of one day.
Before they expire, run `create` again with the same name and a new output directory.
A second successful `create` invalidates the previous token and key.
Install both new files and restart the edge. The edge reads the credentials file only at startup.

To disable the device permanently, run this command.

```bash
wamn edge-device revoke --project "$PROJECT" --env "$ENV_FILE" --name device
```

You cannot reuse a revoked name in that project and environment.
If identity fails during either command, run that command again.
The old token can already be invalid.

The application can accept an old token for up to `revocation_seconds` of the environment after either command.
NATS disconnects an old key at once.

### NATS connection

Omit `[platform]` to run without a NATS connection.
The `[connection.platform]` section in the example configures HTTP separately.
The edge uses the first address that DNS returns for the host name.
The edge tries to connect to NATS immediately. After a failure it waits one second.
The delay doubles up to `platform.max_reconnect_wait_seconds`. The edge keeps trying without a limit.
The edge does not yet listen for calls from the platform.

## Print a label, ask a scale and call a local container

Today the device loop calls operations because the edge refuses routes that require a login and `wamn.k` declares only such routes.
Declare each connection in [wamn.k](../../packages/fixtures/edge_device/wamn.k) and include its name in the component’s `connections` list.
See the [settings](../../services/edge/edge.example.toml) and [operation code](../../packages/fixtures/edge_device/component/src/operations.rs).

1. **Print a label.** Declare `printer` with interface `wamn:device/bytes@0.1.0` and mode `"write"`.
   Under `[connection.printer]`, set `type = "tcp"` and `address = "192.168.1.40:9100"`.
   Call `bytes::write("printer".into(), text.into_bytes()).await`.
   On success, `label.print` returns `{"sent":true}`.
2. **Ask a scale.** Declare `"scale-command"` with interface `wamn:device/bytes@0.1.0` and mode `"write"`.
   Under `[connection.scale-command]`, set `type = "serial"`, `path = "/dev/ttyUSB1"`, `baud = 9600` and `max_frame = 256`.
   Reserve this port for commands. Call `bytes::ask("scale-command".into(), command.into_bytes()).await`.
   The answer is one line. `weight.read` returns it in `value.line` without the line ending.
3. **Call a local container.** Declare `platform` with interface `wamn:connection/http@0.1.0` and mode `"read"`.
   Under `[connection.platform]`, set `type = "http"` and `url = "http://127.0.0.1:9000/api"`.
   Omit `token_file` and leave `store_and_forward` off.
   Build a GET request for `/counter/get?id=%22one%22` with `platform` as its requirement.
   Call `http::send(request).await`. The operation `counter.ask` returns the counter label.

A successful print call means the edge handed over the bytes. It cannot confirm that the printer produced a label.
After an error the label may already be printed. Check before sending it again.
The app cannot send a login to a local device. The edge never saves or repeats these calls.

## Post a reading and ask a question

See the [device application](../../packages/fixtures/edge_device/README.md) and [its operations](../../packages/fixtures/edge_device/component/src/operations.rs).
Declare `readings` for writes and `platform` for reads. Set both URLs to `https://<host>/<project>/<app>/api`.
Enable store and forward on `readings` only.

1. Call `reading.send` once per frame. Send a JSON list to `POST /counter/create` on `readings`.
   The app must set an `idempotency_key` for each create. An update or delete uses its `request_id`.
   Use the input request ID and the trimmed frame, for example `[{"request_id":"r1","idempotency_key":"r1","label":"12.5 kg"}]`.
   HTTP 202 confirms a local commit. The platform may still be offline.
2. Call `counter.ask` with the counter ID. Send `GET /counter/get?id=%22one%22` on `platform` for ID `one`.
   Read the label from the first result. If a direct call gets no answer, the edge logs a warning with the connection name and cause and returns an error. The edge saves nothing.

Use paths relative to the base URL, starting with one slash. Leave authorization to the edge.
Read-only connections allow GET, HEAD and OPTIONS. These methods always run directly.
Store and forward saves POST, PUT, PATCH and DELETE. Each body must be a nonempty JSON list with a nonempty string `request_id` per element. Request IDs must be unique within the list.

## Read the status of a running edge

```bash
wamn-edge --config /etc/wamn-edge/edge.toml status
curl --unix-socket /var/lib/wamn-edge/status.sock http://localhost/status
```

The command prints one tab-separated name and value per line, such as `connection.readings.waiting` and its count.
The socket beside the database serves JSON with mode `0600`.
Device counts and `lost` start at zero at `started_at`. Check serial settings for dropped frames and application errors for failed calls.

With `[platform]`, check `platform.up` for the current NATS connection state.
`platform.last_success` gives the time when the connection last came up.
`platform.last_error` gives the latest cause of failure. The edge clears it when it connects.

For HTTP connections, check these fields.

- **Down**. The connection down warning and `last_error` include the cause, up to 1 KiB. Check the network, URL, CA and token permissions. Replace an expired token without restarting.
  A new connection shows `up=false` until it receives an answer other than HTTP 401.
  A missing answer, timeout, unreadable token or HTTP 401 pauses the sender without counting an attempt.
  The delay doubles up to the reconnect limit. New writes do not shorten it.
- **Waiting**. Check `waiting`, `oldest` and `last_success` to follow delivery.
  After an outage, new requests wait behind saved requests. A retry can arrive after later requests.
  A 2xx response must contain a value for every request ID. Other complete answers except HTTP 401 count as attempts.
  The delay for that request doubles up to the retry limit.
- **Failed**. Inspect failed requests below. Correct the cause before retrying. If a connection has no sender, restore its settings and restart.
- **Lost**. `lost` counts requests deleted or refused because the store was full. The edge logs the first deletion and first refusal for each connection. Increase `max_bytes` or restore connectivity. Recover lost readings from the source if possible.

After inserting a request, the edge multiplies the number of used SQLite pages by the page size to check the limit.
With `refuse_new`, the application gets an error. With `delete_oldest`, the edge deletes failed requests first, oldest first, then other requests in age order.
If the new request still cannot fit, the edge refuses it and rolls back the deletions.

## Manage stored requests

Stop the edge first. Set `WAMN_EDGE_CONFIG` or use `--config` before `requests`.

```bash
wamn-edge requests list
wamn-edge requests list --failed
wamn-edge requests retry 42
wamn-edge requests retry --all
wamn-edge requests delete 42
```

Use the row ID from the list. The columns show ID, connection, method, path, creation time, attempts, next attempt and last error.
Retry resets the attempt count for one failed request or all failed requests. Restart the edge to send them.
Delete permanently removes one waiting or failed request.

The platform remembers a request key for 30 days.
If the platform stored a write but its answer was lost, delivery after 30 days offline can store the write twice.

## Serve the cluster web edge

The `edge-web` image runs `wamn-web`, a separate service from the device binary.
Its JSON settings name the web bucket, identity password listener HTTPS URL and `trusted_proxy_hops`. The service listens on port 8080 and reads the identity CA from a mounted file.
Set `edge.upstreamConnectionRenewalSeconds` in the platform Helm values to change how long the edge can reuse an upstream connection.
The chart writes it as `upstream_connection_renewal_seconds` in the JSON settings.
Both the platform chart and `wamn-web` default to three seconds and accept whole seconds from one through four.
If the field is absent from `web.json`, `wamn-web` uses three seconds.
The environment chart requires a host drain delay of at least five seconds.
Every environment chart version from 0.1.143 through 0.1.150 defaults to five seconds. See the [environment values](../../deploy/charts/env/values.yaml).
The bundled runtime-operator also sets five seconds in `runtime-operator/values.yaml` inside the [chart archive](../../deploy/charts/env/charts/runtime-operator-2.14.0.tgz).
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
