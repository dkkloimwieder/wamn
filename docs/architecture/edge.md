# Edge

## Operation storage

The edge authorizes HTTP and device calls before it runs application code.
The edge owns one SQLite file through SQLx. One connection holds the file exclusively, with WAL and full synchronization.
The pool keeps idle connections open and sets no age limit.
The edge adds `.lock` to the database file name for its process lock.
It holds that lock until SQLite closes, including while the pool replaces a failed connection.
Each replacement takes the SQLite lock before it serves work.

HTTP write claims use the organization ID as the partition, the stable operation reference and the caller key.
A completed claim returns its stored result. A changed input under a stored key is a conflict.
An unfinished claim returns `in-progress` for 30 seconds, then `outcome-unknown`. Unfinished claims expire after 30 days.
The HTTP list revision has the form `<id>-<counter>`. The edge creates a new UUID and starts the counter at zero when it opens the store.
Each claim completion increments the counter after its database commit.
After a restart, the new store ID makes clients read their lists again.

The device loop opens the serial connection named by `device.connection` at startup.
Each serial path belongs to one connection. The edge refuses a release that declares the loop connection in an application component.
The device loop calls one operation per frame with a fresh request ID and the configured principal.
It checks for a matching result with a value. It makes no claim and stores no result.

## Direct device calls

The edge binds `wamn:device/bytes@0.1.0` only to TCP and serial connections declared with mode `write`.
Each TCP call opens a new connection.
After a write the edge shuts down its sending side and discards status bytes until the peer closes.
It waits at most one second within the call deadline. A read error fails the write.
After an answer the edge discards available bytes and closes without waiting for more.
The first serial call opens the port. The edge keeps it open after success and reopens it on the next call after failure.
Each port handles one call at a time. The edge discards old input before each serial write.
Both serial calls wait for the driver to drain output before returning success.
On failure the edge discards queued input and output before closing the port.

Both `write` and `ask` send up to 8 MiB. Only `ask` waits for one answer line.
The edge removes the newline and one preceding carriage return.
The direct HTTP deadline also applies to device calls, including time waiting for a port and writing bytes.
The edge never saves or retries a device write. It logs one warning per failure with the connection name and cause.
It never logs device bytes.

## HTTP connections

A component can use only its declared HTTP connections through `wamn:connection/http@0.1.0`.
The edge checks the declarations against the local settings before it takes work.
Each request stays under its configured HTTP or HTTPS base path.
The edge refuses an application authorization header. It reads a configured bearer token before each send and otherwise sends no authorization header.
Only HTTPS connections can use a token. Store and forward requires one.
Direct calls return the server answer or an error. They stop one second before the application deadline and take at most 30 seconds.

A connection with store and forward still sends GET, HEAD and OPTIONS directly.
For POST, PUT, PATCH and DELETE, the edge commits the request to `pending_request` before returning 202.
This transaction includes any deletions needed to make space. It stores no bearer token.
It runs separately from HTTP claim completion. Sending a request leaves the HTTP list revision unchanged.

One sender per configured connection with store and forward selects the earliest next attempt, breaking ties by creation time and then row ID.
It releases SQLite before it sends the request. It deletes the row after a 2xx answer with a value for every request ID.
A lost answer, timeout, unavailable token or HTTP 401 delays the whole connection without counting an attempt.
Other unsuccessful answers delay only that request. The attempt count and failure flag change together.
Stopping the edge interrupts a send. The next start resumes pending work.
See [device operations](../operations/edge.md) for retry limits and recovery.

## Platform connection

With `[platform]`, the edge opens a secure WebSocket to NATS at startup.
Startup, HTTPS requests and the device loop do not wait for NATS.
The edge uses only the configured address and sends a ping every 20 seconds.
It logs one warning with the cause when the connection goes down.
It keeps trying to connect and logs each successful connection.

The device login permits a subscription only to `edge.<org>.<env>.<project>.<device>`.
It permits one reply within 60 seconds of each call and no other publication.
The edge does not yet listen for calls.

## Status

The edge serves `GET /status` on `status.sock` beside the database.
After it takes the process lock, it removes a stale socket and binds a new one.
It sets mode `0600` before listening. It removes the socket on shutdown.
The socket uses its own accept loop and has no TCP port.

The JSON answer contains `started_at`, `device`, `platform` and `connections`.
Without `[platform]`, `platform` is null. Otherwise it contains `up`, `last_success` and `last_error`.
Without a device, `device` is null. Otherwise it contains `dropped_frames` and `failed_calls`.
Each connection entry reports `up`, `waiting`, `oldest`, `failed`, `lost`, `last_success` and `last_error`.
A full store adds each deletion and refusal to `lost` for the affected connection.
The connection down warning and `last_error` include the cause, limited to 1 KiB.
Device counts and `lost` start at zero at `started_at`. Waiting and failed counts come from SQLite.
