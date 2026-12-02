# Edge

## Operation storage

HTTP and device calls enter the same operation boundary. The boundary authorizes the caller before it claims a key or runs application code.
The edge owns its SQLx SQLite file. One connection holds the file exclusively, with WAL and full synchronization. The pool does not retire idle or old connections. The edge adds `.lock` to the database file name for its process lock file. It keeps the process lock until SQLite closes, including while the pool replaces a failed connection. Each replacement takes the SQLite lock before it serves work.
Claims use the partition, stable operation reference and caller key. The partition holds the organization ID.
A completed HTTP claim returns its stored result. A changed input under a stored key is a conflict.
An unfinished claim returns `in-progress` for 30 seconds, then `outcome-unknown`. Unfinished claims expire after 30 days.
The device stores each sample body once. In the same transaction, it records the sample key as the claim outcome.
If a device call fails after it claims a key, the edge releases the claim.
The edge deletes the sample and its claim together when the platform accepts it or an operator resolves it.
The HTTP list revision has the form `<id>-<counter>`. The edge creates a new UUID and starts the counter at zero when it opens the store.
Each claim completion increments the counter after its database commit.
Sample deletion leaves the revision in place. After a restart, the new store ID makes clients read their lists again.
Operators resolve refused samples through a local decision type. There is no intent listing or resolution command.

## Status

A running edge reports its status on a local socket.

- The edge serves `GET /status` on the Unix socket `status.sock` in the directory of the run-state file. It binds the socket before the host takes work and removes it when it stops. At startup, the edge removes any leftover socket after it takes the run-state lock.
- Only processes on the edge device can reach the socket. The socket has no port or configuration key. It tests no credential, as the host's probe listener tests none. Its own accept loop keeps it apart from the release routes.
- The JSON answer includes `started_at`, `device.dropped_frames`, `device.failed_calls`, `forward.credential_failures`, `forward.stopped`, `samples.pending`, and `samples.refused`. `device` and `forward` are null when the configuration names no device or no forward. The counters count since `started_at`, because they live in memory.
- `forward.stopped` is true after a 404 or 405 response or when credential failures reach `credential_bound`. Each refused sample reports its `sample_key`, `captured_at` and `reason`, and no body.
- `wamn-edge status` prints the answer as text: one name and value per line, separated by a tab, and one `refused` line per refused sample. It finds the socket from the run-state path in the configuration.
