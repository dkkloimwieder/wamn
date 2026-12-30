# Edge device

Run `wamn-edge` on the device. See [building the binary](building.md#the-edge-device-binary) and [edge architecture](../architecture/edge.md).

## Build and install a bundle

Run this command from the repository root with the [package build tools](building.md#wamn-build).

```bash
wamn edge-bundle packages/fixtures/edge_device \
  --grants packages/fixtures/edge_device/grants.yaml --output ./edge-device
```

The [grants file](../../packages/fixtures/edge_device/grants.yaml) maps each device role to public operations in the package.
For example, to allow a printer operator to print labels, use this YAML.

```yaml
operator:
  - label.print
```

A package declares no roles, so the command accepts every canonical role name. It cannot know which role the device configuration uses.
If the bundle does not have the role of `platform.role`, the edge logs one error at start. If it does not have the role of `device.role`, the edge refuses the operation of the serial loop.
Use canonical role names and local operation names. The command writes the full versioned references to `grants.json`.
It builds and checks the package offline without a registry or database. It refuses SQL, base packages, event handlers, `edge_connections` and imports that the edge does not provide.
Choose a new directory under an existing parent. The command prints the directory on the first line and the SHA-256 digest of `edge-release.json` on the second.

Copy the whole directory to the device, including `manifest.json`, `grants.json`, `edge-release.json` and every `.wasm` file.
Set `release.dir` to the installed directory and `release.digest` to the second line, including `sha256:`. Restart the edge to load the bundle.

## Serve

Copy [edge.example.toml](../../services/edge/edge.example.toml) and set the release, device and platform addresses.
Run the edge with a configuration file.

```bash
wamn-edge --config /etc/wamn-edge/edge.toml
```

Without `--config`, set `WAMN_EDGE_CONFIG` to the file path.
The edge derives `project_env_key` as `<org>--<env>--<project>`.
Send SIGINT or SIGTERM to stop the edge. It lets active calls finish.
It answers waiting calls with 503 `device-busy` if their deadlines have not passed.

## Upgrade

The edge accepts [bundle format 4](../architecture/components.md#edge-bundle) and SQLite schema 6. Neither has an in-place upgrade.
The edge refuses to start with a store of an older schema. The `requests` commands refuse it too.
Follow this order. The platform comes first for these reasons:

- An older identity service signs only logins that the new edge refuses.
- An older host sends no depth, so the new edge answers its calls with 400 `invalid-header`.
- An older host cannot read a message that names a device, so it ends the delivery of that message.

1. [Upgrade the platform](queued-automation.md#upgrade-data-change-workflows), with the identity service and the hosts. Then build and deploy each package with a handler again.
2. On the device, stop new work. Use the old binary to send or delete all [stored requests](#manage-stored-requests), including topic messages. The old binary supports `requests` only while the edge is stopped. Stop the edge to list, retry or delete rows. Start it again to send the rows you retry. Resolve outstanding commands.
3. Stop the old binary. Keep the old store for reference and choose a new, unused `store.db` path. A new store has no record of earlier commands.
4. If you use `[platform]`, [create the device login again](#connect-to-the-platform) and install both files.
5. If the bundle has an older format, install a format 4 bundle. Set `release.dir` and pin the SHA-256 digest of its `edge-release.json` in `release.digest`.
6. If the configuration has an `[http]` section, remove it. Configure [platform calls](#call-a-device) if needed. Start the new binary and [read its status](#read-the-status-of-a-running-edge).

The edge now appends `.sock` to the full store file name. For example, `edge.db` uses `edge.db.sock` in the same directory.
Update tools that read `status.sock` to use the new path.
If you killed the old edge, its `status.sock` file can still be there. You can leave it or delete it.

## Settings

Omit `[device]` to run without the serial loop.
For the device loop, set `connection = "scale"` in `[device]` and configure `[connection.scale]` with `type = "serial"`.
The edge opens this port at startup. Keep the loop connection out of `wamn.k` and use a different path for each serial connection.
Add one `[connection.<name>]` section per connection declared in `wamn.k`.
Connection names must match `^[a-z][a-z0-9-]{0,62}$`.
Keep settings for a removed connection until its requests drain.
Keep `platform.store_and_forward` on until the stored topic messages drain. Without it, they stay in the store and the edge does not send them.
The edge refuses to start if a declaration lacks settings.

| Setting | Default | Meaning |
| --- | --- | --- |
| `target.org` | Required | Organization ID |
| `target.project` | Required | Project ID |
| `target.env` | Required | Environment name |
| `release.dir` | Required | Directory of the release bundle |
| `release.digest` | Required | Pinned SHA-256 digest of `edge-release.json` |
| `store.db` | Required | SQLite file for command claims, outgoing writes and topic messages |
| `store.max_bytes` | `1073741824` | Maximum bytes in SQLite pages in use after saving a request or topic message |
| `store.when_full` | `"refuse_new"` | Refuse the write or use `"delete_oldest"` |
| `device.attachment` | Required with device | Write attachment without an idempotency key field |
| `device.principal` | Required with device | Local caller ID |
| `device.role` | Required with device | Role in `grants.json` with permission to call the operation |
| `device.connection` | Required with device | Name of the serial connection reserved for the loop |
| `device.max_waiting_frames` | `1000` | Most frames that wait for the loop, from 1 to 65535 |
| `platform.role` | No incoming calls | Role in `grants.json` for calls from the platform |
| `platform.url` | Required with platform | `wss://wamn-nats.<platform domain>:443`. Use only `wss`, a host and an optional port |
| `platform.creds_file` | Required with platform | NATS credentials file. Only its owner can have access: mode `0400` or `0600` |
| `platform.ca_file` | System roots only | Optional PEM file of additional trusted certificates |
| `platform.max_reconnect_wait_seconds` | `60` | Longest delay between attempts to connect to NATS, and before the next attempt to send stored messages while the platform does not answer |
| `platform.store_and_forward` | `false` | Save each topic message and send it in the background |
| `platform.max_attempts` | `20` | Counted attempts before a topic message fails |
| `platform.retry_wait_seconds` | `5` | First delay before the next attempt |
| `platform.max_retry_wait_seconds` | `900` | Longest delay for one topic message after a refusal |
| `platform.timeout_seconds` | `5` | Time allowed for one attempt to send a stored message |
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

Use `max_attempts` and the settings that end in `_seconds` only with `store_and_forward = true` in the same section. The exception is `platform.max_reconnect_wait_seconds`, which always applies.
These settings, `max_bytes` and `max_waiting_frames` must be positive. With store and forward, neither maximum wait can be shorter than the first delay.
Keep `timeout_seconds` of an HTTP connection above 60. The platform allows 30 seconds for a call and its web service answers within 60 seconds.
A shorter wait can make a slow request look like a lost connection, blocking other requests on that connection.

For a local container, set `url` to its address, for example `http://127.0.0.1:9000/api`.
Plain HTTP allows only direct calls. Omit `token_file` and leave `store_and_forward` off.
Without a token file the edge sends no authorization header. The application cannot supply one.

When configured, the edge reads the token before each send. Only the file owner may have access.

## Connect to the platform

As an org admin or a project admin of the target environment, select the environment file and an existing private output directory.
Use the device name from your installation. Repeat `--role` for each application role.

```bash
wamn edge-device create --project "$PROJECT" --env "$ENV_FILE" --name device \
  --display-name "Plant scale" --role "$ROLE" --lifetime-seconds 86400 \
  --allow-app orders --output-dir "$OUTPUT_DIR"
```

This creates an `edge` connection named `device`. Repeat `--allow-app` for each calling app.
Omit it to start with no allowed apps. Repeating `create` adds apps and keeps existing grants.
For a device without a connection, repeat `create` and install both replacement files.
The org console shows the devices of a project environment under Edge devices, with their state, allowed apps and login expiry.
The page shows the `create` command for the project. The console cannot create a device, because the private key stays on the computer that runs the CLI.

The CLI generates the key locally. It prints only the principal ID and the two file paths.
The CLI never replaces a file. If either file exists, `create` stops before it contacts control.
The CLI writes both files with mode `0600`. Install them on the device so that only the user of the edge has access.

- Set `token_file` on each HTTPS connection to the path of `<name>.pat`.
- Set `creds_file` in `[platform]` to the path of `<name>.creds`. This file contains the NATS login and private key.

The NATS login expires with the token. The example gives both a lifetime of one day.
Before they expire, run `create` again with the same name and a new output directory.
A second successful `create` invalidates the previous token and key.
Install both new files and restart the edge. The edge reads the credentials file only at startup.

The edge refuses to start if the login belongs to another organization, environment or project than `[target]`.
It also refuses a login from an earlier version. The error tells you to run `wamn edge-device create` again.
Each stored topic message keeps its original device and project. With a different login, the edge refuses messages for another device or project, even offline.
Each refusal counts as an attempt. After `max_attempts`, the message stays in the store as failed. Messages for the current device can still go out.
Restore the original login and restart the edge. Waiting messages go out automatically. [Retry failed messages](#manage-stored-requests) with that login. Each message keeps its message ID.

To grant or remove access without rotating credentials, run the appropriate command as an admin of the device’s project environment.
The change applies on the next call without a deploy. Remove grants before reusing an app name.

```bash
wamn edge-device allow-app --project "$PROJECT" --env "$ENV_FILE" --name device --app orders
wamn edge-device remove-app --project "$PROJECT" --env "$ENV_FILE" --name device --app orders
```

In the org console, open the device and use Allow app or Remove.

To disable the device permanently and deactivate its connection, run this command. In the org console, use Revoke device.

```bash
wamn edge-device revoke --project "$PROJECT" --env "$ENV_FILE" --name device
```

You cannot reuse a revoked name in that project and environment.
If identity fails during `create` or `revoke`, repeat that command. If a revoke failed, you can also use Repeat revoke on the page of the device in the org console.
The old token can already be invalid.

The application can accept an old token for up to `revocation_seconds` of the environment after rotation or revocation.
NATS disconnects an old key at once.

### NATS connection

If no component publishes topic messages, you can omit `[platform]` to run without a NATS connection.
The `[connection.platform]` section in the example configures HTTP separately.
The edge uses the first address that DNS returns for the host name.
The edge tries to connect to NATS immediately. After a failure it waits one second.
The delay doubles up to `platform.max_reconnect_wait_seconds`. The edge keeps trying without a limit.
For an existing environment, apply the environment to refresh the [host NATS login](../architecture/platform-services.md#events).
Restart any host pods that still use the old login.

## Call a device

The app developer imports `wamn:connection/http@0.1.0` and sets `edge_connections = True` on the calling component in `wamn.k`.
The default is `False`.

For example, in the calling package's `manifest.Package` declaration, enable the component named `orders`.

```kcl
components = {orders = {edge_connections = True}}
```

Set `transaction = None` on the operation that calls the device so no database transaction stays open during the call.
See the [edge_caller fixture](../../packages/fixtures/edge_caller/wamn.k).

Three permissions control a call.

| Permission | Who sets it | What to set |
| --- | --- | --- |
| May this user print? | App admin | Give the user a role in the calling app that allows printing. |
| May this app use this device? | Admin of the project environment | [Allow the app](#connect-to-the-platform) with `wamn edge-device allow-app` in the same project and environment. |
| May the platform run this operation on the device? | Device operator | Set `platform.role` to a role that grants the operation in the bundle's `grants.json`. Restart the edge. Without this setting the edge receives no calls. |

If the role is missing from `grants.json`, the edge logs one error naming the role, starts and continues to send readings.

The roles passed to `create --role` govern the service user's access to the platform.
The serial loop uses `device.role` independently.

Leave device names out of the component's connection list and `env.yaml`.
A bound requirement always uses its binding, even if the call fails.
For other names, the host checks the device connection and app permission on every call.

To print with the [device fixture](../../packages/fixtures/edge_device/wamn.k), call `http::send` with requirement `device`, method `POST`, path `/label/print` and this JSON body.

```json
[{"request_id":"order-42-label","value":{"text":"Order 42"}}]
```

Check the [call result](../architecture/edge.md#call-results) and each item in the reply.
A printer that accepts the bytes and closes normally counts as a successful print. Check the printer for physical output.

### Retry a command

Use a unique key for each command. The key is the string in the idempotency field declared by the device operation.
If the operation declares no such field, the key is `request_id`.
Repeat the same key and input to get the stored result. The edge ignores `request_id` and the declared key field when comparing input.
Changing any other input under that key causes a conflict. Keys for finished and unfinished commands expire after 30 days.
Only one machine receives each call, but two machines with the same login have separate stores.
A repeat on another machine or after expiry can run the command again.

If the command fails before sending or saving anything, the edge releases the key. Fix the cause and retry with the same key.
If it fails after writing any device byte, sending or saving an HTTP request other than GET, HEAD or OPTIONS, or [publishing a topic message](../architecture/edge.md#topic-messages), the edge stores `outcome-unknown`.
Repeating that key in the same store returns the error without running the command.
An interrupted command can also return `in-progress` for 30 seconds and then `outcome-unknown`.

After a timeout or `outcome-unknown`, check the device, destination and any pending requests.
Use a new key only after confirming the action did not happen and cannot still run.

## Print a label, ask a scale and call a local container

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
The app cannot send a login to a local device. The edge never queues or retries a direct device write.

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

## Publish a reading

The command `reading.publish` of the [device application](../../packages/fixtures/edge_device/README.md) publishes each frame as a [topic message](../architecture/edge.md#topic-messages).

1. [Connect to the platform](#connect-to-the-platform) and configure `[platform]`.
2. Set `device.attachment` to `reading-publish-http`.
   Make sure that the role in `device.role` has `reading.publish` in the [grants file](#build-and-install-a-bundle) of the bundle.
3. To keep messages while the platform is not available, set `store_and_forward = true` in `[platform]`.
4. In a package of the project, add a [topic handler](../architecture/platform-services.md#topic-handlers) for `edge_device.reading.captured`.

The body is JSON with the trimmed `frame` and `captured_at`.
`captured_at` is the time when the edge reads the newline of the frame. A slow call for an earlier frame does not change this time.

## Understand dropped and lost frames

The edge keeps reading the serial port while a call runs. New frames wait in a queue in memory, and the loop calls the operation for each frame in order.
The queue holds at most `device.max_waiting_frames` frames.
A full queue can use about `max_waiting_frames` times `max_frame` bytes of memory. Choose both limits to fit the memory available on the device.

The edge drops these frames and counts each one in `dropped_frames`:

- An empty frame, a frame that is not UTF-8, or a frame longer than `max_frame`.
- A new frame that arrives while the queue is full. The frames in the queue stay.

The edge logs the first invalid frame and the first frame that a full queue drops. It does not log later drops.

At a stop, the edge finishes the call in flight and takes no more frames.
The frames that still wait are lost. The edge logs their number, and `dropped_frames` does not include them.

## Read the status of a running edge

```bash
wamn-edge --config /etc/wamn-edge/edge.toml status
curl --unix-socket /var/lib/wamn-edge/edge.db.sock http://localhost/status
```

The command prints one tab-separated name and value per line, such as `connection.readings.waiting` and its count.
The socket beside the database serves JSON with mode `0600`.
Device counts and `lost` start at zero at `started_at`. For dropped frames, check the serial settings and the log for a [full queue](#understand-dropped-and-lost-frames). For failed calls, check the application errors.

With `[platform]`, check `platform.up` for the current NATS connection state.
`platform.last_success` gives the time when the connection last came up.
`platform.last_error` gives the latest cause of failure. The edge clears it when it connects.

For stored topic messages, `platform.topics` gives the state of their sender. Its fields have the same meaning as for an HTTP connection.

- `up` is false until JetStream accepts or refuses a message. It is false again after an attempt without an answer.
- `waiting` counts the messages to send. `oldest` is the time when the edge saved the oldest one.
- `failed` counts the messages that the edge no longer tries to send.
- `lost` counts the messages deleted or refused because the store was full.
- `last_success` is the time of the last message that JetStream accepted.
- `last_error` is the latest cause of failure. It stays after a later success.

If `platform.topics.last_error` reports another device or project, check the login. At the attempt limit, `platform.topics.failed` includes these messages.
If `platform.up` is true but `waiting` grows, read `platform.topics.last_error`. A missing topic stream shows there, not in `platform.last_error`.
[Stored messages](../architecture/edge.md#stored-messages) explains which results count as attempts.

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
- **Lost**. `lost` counts requests deleted or refused because the store was full. The edge logs the first deletion and first refusal for each connection and for the topic messages. Increase `max_bytes` or restore connectivity. Recover lost readings from the source if possible.

After inserting a request, the edge multiplies the number of used SQLite pages by the page size to check the limit.
With `refuse_new`, the application gets an error. With `delete_oldest`, the edge deletes failed requests first, oldest first, then other requests in age order.
If the new request still cannot fit, the edge refuses it and rolls back the deletions.

## Manage stored requests

Use these commands while the edge runs or while it is stopped. Set `WAMN_EDGE_CONFIG` or use `--config` before `requests`.

```bash
wamn-edge requests list
wamn-edge requests list --failed
wamn-edge requests retry 42
wamn-edge requests retry --all
wamn-edge requests delete 42
```

Use the row ID from the list. The store never uses a row ID again. The columns show ID, connection, method, path, creation time, attempts, next attempt and last error.
For a topic message, the connection is empty, the method is `publish` and the path is the complete NATS subject. The list omits bodies and headers.
Retry resets the attempt count for one failed request or all failed requests. On a running edge, each affected sender starts at once, even during a reconnect delay. On a stopped edge, the sender starts at the next start of the edge.
Delete permanently removes one waiting or failed request. It cannot stop a message that the edge is sending.

The command first tries the socket for `store.db`, such as `edge.db.sock`. It opens the store directly only if the socket is absent or refuses the connection.
If the file is busy, the edge can be starting or stopping, or another command can hold the file. Try again.
After a connection succeeds, the command never tries the file. If the connection fails during retry or delete, the result is unknown. Check `requests list` before you repeat the command.
If the edge reports an unknown ID or no failed request for that ID, check the current list.

The platform remembers a request key for 30 days.
If the platform stored a write but its answer was lost, delivery after 30 days offline can store the write twice.
The same limit applies to the message ID of a topic message in a handler with a transaction.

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

Web watches Services with the `wamn.dev/web-release=true` or `wamn.dev/web-clients=true` label and Namespaces with the `wamn.dev/org-name` label.
It keeps its route table in memory.
Web returns HTTP 503 for routed requests and `/healthz` until it receives the initial Service and Namespace lists. Then `/healthz` returns HTTP 200, even for an empty route table.
If a route watch ends, web keeps its routes while it requests a fresh list.

Web also lists and watches EndpointSlices with the `wasmcloud.dev/route-manager=true` label in all namespaces.
Web uses this list for application connection retries. Readiness does not wait for it.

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

Each web process allows 512 concurrent [screen update streams](screen-updates.md) by default.
Set `edge.maxStreams` to a positive integer to change the limit.
The chart writes `max_streams` to `web.json` only when configured.
Excess requests receive HTTP 503 before reaching the host.
Streams also count toward the connection limit.
The 60-second proxy deadline covers response headers.
Web forwards events as they arrive without buffering or a response body deadline.
A load balancer in front of web can end a stream earlier.
Google's default timeout is 30 seconds (`wamn-vz7sy`).
The browser runtime then opens a new stream.

Set `edge.replicas` in the platform Helm values to change the edge pod count. The default is 1.
The chart spreads the edge pods evenly over the nodes that they can use, with a skew of at most one pod. The spread does not count tainted database and host nodes. When the pod count equals the node count, each node holds one edge pod.
With more than one pod, a rollout removes one old pod before it adds a new pod, so the new pod goes to the free node. With one pod, a rollout adds the new pod first.
Any count of 1 or more is correct:

- Each pod watches the routes and keeps its own route table. A new pod serves HTTP 503 for routes until it receives its own route lists.
- Browser sessions live in cookies. The edge sends them to identity and keeps no session state.
- Each pod keeps its own pool of idle upstream connections.
- The connection limit applies to each pod. The limit of the service is the pod count times `max_connections`.
- Throttling happens upstream. The edge only forwards the client address.
