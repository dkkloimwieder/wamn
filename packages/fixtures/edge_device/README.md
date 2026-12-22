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

## Ask a question

Leave `connection.platform` direct. POST the following list to the local
`/counter/ask` route with the ID of an existing counter.

```json
[{"request_id":"question-1","value":{"id":"42"}}]
```

`counter.ask` sends `GET /counter/get?id=%2242%22` on the read-only connection.
Its answer contains the counter's `value.label`. A connection failure or missing
answer produces an error. The edge never queues the question.

The [bundle test](../../../services/edge/tests/bundle.rs) compares the committed
[fixture](../../../services/edge/tests/fixtures/edge-device) with the prepared
build. See [running tests](../../../docs/operations/running-tests.md).
