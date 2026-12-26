# Edge device

The [device component](component/) declares two HTTP connections and two device connections in [wamn.k](wamn.k).
It uses no SQL. Set both HTTP URLs to the platform HTTPS API root, including the application mount and ending in `/api`.
The edge supplies any configured bearer token and trusts the configured CA.

## Print a label and read a weight

Configure `printer` for TCP and `scale-command` for a serial port reserved for commands.
The `label.print` command sends `value.text` unchanged as UTF-8 and returns `{"sent":true}` after handing over the bytes.
The `weight.read` command sends `value.command` unchanged and returns one UTF-8 line in `value.line`.
Include any required line ending in each input.
See [local device calls](../../../docs/operations/edge.md#print-a-label-ask-a-scale-and-call-a-local-container) for examples and limits.

## Post a reading

Set `device.connection` to `scale` and configure the serial path, baud rate and
`max_frame` under `[connection.scale]` with `type = "serial"`. Only the loop uses
this connection. Leave it out of `wamn.k`.
Set `device.attachment` to `reading-send-http` and enable `store_and_forward`
on `connection.readings`. For each serial line the edge calls `reading.send`
with a request ID, `value.frame` and `value.captured_at`. The command trims the
frame and refuses a blank `value.frame`. For a frame containing `12 kg`, it
posts this JSON to `/counter/create` using the original request ID.

```json
[{"request_id":"scale-42","idempotency_key":"scale-42","label":"12 kg"}]
```

The app must set an `idempotency_key` for each create. An update or delete uses its `request_id`.
The command returns `{"status":202}` once the edge saves the request.
Check `wamn-edge status` for delivery. After an outage new readings wait behind
saved ones. A retry can arrive after a later reading. The platform remembers
request keys for 30 days. If it stored a reading and the reply was lost,
reconnecting after 30 days can create a duplicate.

## Publish a reading

The `reading.publish` command takes the same input as `reading.send`.
It trims the frame, refuses a blank `value.frame` and publishes the topic message `edge_device.reading.captured` with this JSON body.

```json
{"captured_at":"2026-12-26T09:00:00Z","frame":"12 kg"}
```

The command returns `{"published":true}`. If the edge cannot send the message, it returns the error `unavailable`.
To publish each serial frame, set `device.attachment` to `reading-publish-http`.
Because this component can publish, the edge refuses to start without `[platform]`.
The handler `events.receive` of the [platform fixture](../platform_fixture/wamn.k) stores the message with the name of the device.

## Ask a question

Leave `connection.platform` direct. For a counter with ID `42`, set `value.id` to `"42"` in the operation input.
`counter.ask` sends `GET /counter/get?id=%2242%22` on the read-only connection.
Its answer contains the counter's `value.label`. A connection failure or missing
answer produces an error. The edge never queues the question.

[Build and install the bundle](../../../docs/operations/edge.md#build-and-install-a-bundle) with [grants.yaml](grants.yaml).
`cargo xtask prepare-tests` builds the same bundle for the [edge tests](../../../docs/operations/running-tests.md).
