# Platform services

A host service implements an interface through which a component accesses platform resources.
A binding connects a declared requirement to an authorized environment resource.
The guest names its requirement and logical input. The host owns endpoints, credentials, and deployment target.

## Import admission

[`PLATFORM_IMPORT_REGISTRY`](../../crates/component-policy/src/lib.rs) lists the package and version pairs that a project component can import.
The host checks whether it implements the imported functions when it loads the component.
An absent pair refuses, without other version ranges, normalization, or namespace guesses.
An application component can import `wamn:postgres/statements@0.4.0` with the Postgres grant.
Each query uses the operation transaction.
Every package component can import `wamn:topic/publisher@0.1.0` to [publish a topic message](#publish-a-topic-message). On an edge device, [other rules](edge.md#topic-messages) apply.
A component with an event handler imports [`wamn:event@0.2.0`](../../wit/wamn-event/package.wit), which holds the type of the handler input.
The platform's own native workloads use their separate publication authority.

Ambient interfaces support execution without a declared external effect.
Effect interfaces require the admitted effect and binding facts.
Both admission and component modeling classify platform packages from this same declaration.
They classify the package before they enforce the admitted version.
A foreign namespace alone does not make an import an application dependency.

A guest-visible host service requires one pinned WIT contract and its corresponding host world.
The implementation translates failures to that contract's error types.
Its publication mapping, binding coordinates, and plugin registration must agree.
Per-effect spans and latency series belong to the implementation.
The [native alignment page](native-alignment.md) records retained differences and their removal conditions.

Host services used only by the platform need no guest import or project admission row.
A new security class or unsupported method needs an explicit owner decision.
The existing code declaration records that decision and does not infer it from a guest's imports.

## Invocation and connection authority

The host records the original graph, node occurrence, component digest, operation, and exact dependency path.
A guest cannot replace that identity through request fields.
`InvocationScopes` holds the trusted authority of each workload and invocation.
Each record selects an immutable release and the connection reader of its project deployment.
HTTP, blob storage, route authentication, and integration imports use that selected authority.
A shared component digest shares code only. It grants no credential or project access.

Each project deployment owns one `ConnectionFacts` instance across its loaded releases.
Its generation, secret, and storage client maps stay separate from those of other projects.
Each release keeps its own binding facts under its digest.
A missing or revoked scope refuses the call before an external effect.
Native file handlers use the trusted deployment context.
Nested calls retain their original caller and require the destination's authority.

The environment owns concrete endpoints, schemas, container names, prefixes, and credentials.
Authors declare portable requirement aliases and supported connection types.
Graph validation refuses string values with the existing secret prefixes: `Bearer `, `-----BEGIN`, and `AKIA`.
It inspects nested values, including case inputs, without copying rejected values into errors.
Reference names remain valid. This pattern test cannot identify every arbitrary secret.
The platform supplies the complete connection semantics.
Publication and activation refuse absent or incompatible bindings before executing effects.

Control writes the connection and its generations in a [project database transaction](../../services/control/src/connections/project/administration.rs).
The active generation holds the parameters and a reference to private credentials.
The system database holds a separate [public integration catalogue](../../deploy/sql/system/0001_initial.sql) shared by all organizations.

A package declares each connection name, WIT interfaces, and access mode in `wamn.k`.
Install refuses a declared interface that the component does not import.
Application aliases reference bare connection names from the environment YAML.
The environment pins one integration type version for each connection name.
The registry stores the pin once for all projects in the environment.
Several aliases can use the same connection.
Apply refuses missing pins, inactive connections, or versions that lack a required interface.
Interface versions follow component-model compatibility rules.
Apply writes no connection generation and changes no connection lifecycle.

The host reads connection names, modes, and versions from the loaded release.
Deploy resolves each selected Wasm digest from the system integration catalogue. The host reads active connection parameters from the project database.
The host refuses a name that the calling component did not declare.
HTTP method authorization and object-store access enforce a declaration's read mode.

The host resolves private credentials through one reader shared by its workloads.
The reader uses the trusted organization, environment, project, and credential UUID.
On a cache miss, it reads the encrypted credential from the project database and decrypts it.
Credential changes use the current generation without a host restart.

Guest SQL, queue maintenance, HTTP admission, and event materialization use distinct authority classes.
Private event binding files remain outside guest configuration, and workload configuration cannot replace them.
Credential generations remain separate from invocation identity.
Control can remove a rotated value once its replacement generation is five minutes old.
Deactivation deletes all encrypted values for the connection and preserves their metadata.
A resource or connection cannot silently cross a project, environment, or generation boundary.
The [database contract](data-access.md) owns SQL-specific authorization and transaction behavior.

`wamn:postgres` binds no connection instance, so it has no connection generation.
The host selects the one project-environment database from its trusted project.
Each [authority class](../../crates/identity-protocol/src/authority_class.rs) selects a project login that inherits the class's database role.
CloudNativePG manages the [certificate logins](../../deploy/charts/project/templates/cluster.yaml), and cert-manager writes their client certificates and keys into [Secrets](../../deploy/charts/project/templates/login-certificates.yaml).
The cluster, its consumers, and its Secrets share the org namespace. The shared SQLx constructor verifies the server certificate with the cluster CA.

## Database backups

CloudNativePG uses the Barman Cloud plugin for base backups and write-ahead logs.
Project databases share the database service account and bucket of their environment.
The system database has a separate account and bucket.
Each Cluster writes to its own path. [Recovery](../operations/backup-and-recovery.md) reads a source archive and starts a new archive there.
The registry keeps the project recovery source and target time for later applies.

## Local devices

Only the edge serves [`wamn:device/bytes@0.1.0`](../../wit/wamn-device/package.wit).
Declare the connection with mode `write` to send bytes or send bytes and read one line.

## Outbound HTTP

The public contract is [`wamn:connection/http@0.1.0`](../../wit/wamn-connection/package.wit).
A request names a requirement, method, relative path and query, headers, optional body, and optional idempotency key.
The guest does not supply an endpoint or credential.
The host connection type `edge` uses this interface with authentication `none` and no parameters.
The device name is the requirement. See [calling a device](../operations/edge.md#call-a-device).

HTTP and object storage use one authority resolver.
It reads component declarations and connection modes from the loaded release.
A configured palette declaration keeps its parameter reference.
Publication seals its modes by package and alias beside that declaration.
The resolver considers bindings within the admitted application.
Shared aliases must select the same connection, version and mode.
It reads the workflow position and node configuration from the admitted invocation.
Connection memory supplies the binding, status and current generation.
A configured alias must match the node configuration.
The host confines the request to that connection.
Before sending confidential data, check the connection's [outbound HTTP diagnostics](execution.md#outbound-http-diagnostics) for body capture and redaction rules.

The `http-request` palette node sends one request through this contract.
Its `method` stays a fixed parameter.

The optional `path-input-pointer` selects the request path from the input through a JSON pointer, a path into a JSON value.
The required `path-and-query` parameter stays declared. The pointer overrides its value for that request.
Without the pointer, `path-and-query` supplies the path.
Both forms require a relative absolute-path that starts with `/`, but not `//`.
A missing target or a target that is not a string returns a terminal error.

The optional `body-input-pointer` selects the JSON body from the input.
A missing body target returns a terminal error. JSON null is a valid body.
Without that parameter, the node sends the original input bytes as its body.
Headers retain their configured values in both forms.

The `jsonata` node accepts optional `parameters`, an object bound to `$parameters` during evaluation.
The input remains unchanged.
Its optional `port-input-pointer` selects `main` or `items` from the expression result through a JSON pointer.
A missing target, a non-string target, or an unknown port returns a terminal error.
Without that pointer, the existing `port` parameter supplies the output port.
The required `input-schema` declares the schema for both input ports.
The required `output-schema` declares the result schema for the selected output port.
A dynamic port selector uses the same promised schema for both outputs.
Both input ports use the same handler and declared input schema.
Edges into either input port name that port explicitly.

The `http-page` node collects items from up to 1,000 pages and emits them on `main`.
Its parameters are `requirement`, `path-and-query`, optional `headers`, `page`, `items`, and optional `carry-input-pointer`.
The optional `method` defaults to GET and accepts GET, HEAD, POST, PUT, DELETE, OPTIONS, and PATCH, as `http-request` does.
The optional `body-input-pointer` selects a value from the node input through a JSON pointer, a path into a JSON value.
Each request sends that value as JSON with `Content-Type: application/json`, which replaces any configured content type.
A missing body target returns a terminal error. A selected JSON null is a valid body.
When `carry-input-pointer` is set, the output is `{"items":[…],"carry":<value>}`.
The JSON pointer selects the carried value from the node input, including for an empty item array.
A missing target returns a terminal error.
Without that parameter, the output remains the plain item array.
The `items` parameter is a JSON pointer to each response's item array.
Offset paging uses `page = {"style":"offset","limit":"limit","offset":"offset"}` and reads the positive limit from `path-and-query`.
A short page ends offset paging.
The offset and limit remain query parameters for POST requests, including an initial `offset=0` when no offset is supplied.
An optional `page.has-more`, for example `"/hasMore"`, replaces the short-page rule with a boolean from each response.
False ends the loop after that page, without another request. True continues even after a short page.
A missing or nonboolean value returns an `invalid-page` terminal error.
Cursor paging uses `{"style":"cursor","pointer":"/next","param":"cursor"}` and stops on an absent, null, or empty cursor.
Link paging uses `{"style":"link-header"}` and follows relative links with `rel="next"` unchanged.
If the next path repeats the current path, the node returns `invalid-page`.
The node returns the same error if page 1,000 requests another page.
The node checks the invocation deadline around each request and returns `cancelled` if it has passed.
Absolute next links return a terminal error because the guest does not see the binding's origin.
A 429 returns `rate-limited` with numeric `Retry-After` seconds converted to milliseconds.
HTTP 408 and 5xx responses return `retryable`. Other 4xx responses return `terminal`.
The [REST connector](../../packages/integrations/rest_connector/README.md) carries the schedule due time and maps items with JSONata.
It calls the registered command of the separate consumer application, then advances its checkpoint after success.

The integration selects its authentication scheme with `auth_type`.
Control and the environment host use the same environment key for connection credentials and OAuth tokens.
Control also uses this key for the OAuth verifier.
In Cloud KMS, the environment key is `<org>--<env>` in the `wamn` key ring.
Identity alone uses the `platform` key in that ring for session and NATS signing keys.

`platform.credential_value` holds encrypted secret fields. The connection generation holds public authentication fields under `parameters.auth`.
Connection administration accepts only the `parameters.auth` fields that the selected auth type declares.
The host reads both objects and applies the selected scheme.

| `auth_type` | Credential | `parameters.auth` |
| --- | --- | --- |
| `http_basic` | `{"username":"…","password":"…"}` | `{}` |
| `api_key` | `{"key":"…"}` | `{"in":"header","name":"x-api-key"}` or `{"in":"query","name":"api_key"}` |
| `hmac` | `{"secret":"…"}` | `{"algorithm":"sha256","header":"x-signature"}` |
| `oauth2_client_credentials` | `{"client_secret":"…"}` | `{"client_id":"…","token_url":"…","scopes":["…"]}` |
| `oauth2_client_credentials_jwt` | `{"private_key":"PEM"}` | `{"client_id":"…","token_url":"…","scopes":["…"],"key_id":"…","algorithm":"PS256","scope_separator":","}` |
| `oauth2_jwt_bearer` | `{"private_key":"PEM"}` | `{"issuer":"…","token_url":"…","scopes":["…"],"subject":"…","key_id":"…","algorithm":"RS256"}` |
| `aws_sigv4` | `{"access_key_id":"…","secret_access_key":"…"}` | `{"region":"…","service":"…"}` |
| `custom` | An object defined by the integration implementation | `{}` |
| `none` | No credential | `{}` |

HTTP Basic authentication sends the username and password in `Authorization`.
An API key uses the declared header or query parameter.
AWS SigV4 signs the request for the declared region and service.
Native integrations keep credentials inside the host. The `none` scheme applies no authentication.

For a Wasm integration, `bound.begin()` succeeds only when the connection is active. The call exposes no credential to the guest.

HMAC is a signature that uses a shared secret.
The host signs the exact outbound body bytes and injects `sha256=<lowercase hex>` in the declared header.
The secret and header name must be nonempty, and the name must be valid and not reserved by the host.
The HMAC shape refuses unknown fields and algorithms other than `sha256`.

The `oauth2_client_credentials` type uses the decrypted client secret and public fields from `parameters.auth`.
The `scopes` field is an array of strings.
The host requests a client-credentials token with HTTP Basic authentication and a form body.
The token endpoint stays inside the bound authority and base path and uses the same transport and address policy.
On each OAuth2 attempt, `oauth2_token` reads the encrypted token from the project database.
The host normally reuses the token only if more than 60 seconds remain before expiry.
A caller that waits for a refresh can reuse the new token until it expires.

The `oauth2_client_credentials_jwt` type authenticates with a signed JWT, a JSON Web Token, instead of a client secret.
The credential holds a PEM private key. RSA accepts PKCS#8 or PKCS#1, and P-256 accepts PKCS#8.
The host supports PS256, RS256, and ES256. ES256 uses the fixed 64-byte signature format.
The assertion header carries `alg`, `kid` from `key_id`, and `typ` set to `JWT`.

The JWT claims carry `iss` from `client_id`, `aud` from `token_url`, and `iat` from the host clock.
The expiry, `exp`, is 300 seconds later. Each assertion carries a fresh random 256-bit `jti`.
Optional `scopes` form the `scope` JWT claim and the form field. Empty scopes omit both.
The `scope_separator` accepts a space or comma and defaults to a space.

The token form carries `grant_type=client_credentials`, the RFC 7523 `client_assertion_type`, and `client_assertion`.
Malformed keys or keys that do not match the algorithm return `credential-unavailable` before dispatch.
Connection health uses the same assertion request and token response rules.
Both client credentials types share an encrypted token row with the JSON context `["oauth-token", connection id]`.

The `oauth2_jwt_bearer` type uses a signed JWT as the authorization grant itself (RFC 7523 section 2.1).
It takes the same credential, `key_id`, `algorithm`, `scopes` and `scope_separator` as `oauth2_client_credentials_jwt`.
The JWT claims carry `iss` from `issuer` and `sub` from the optional `subject`. The other claims are the same.
The token form carries only `grant_type=urn:ietf:params:oauth:grant-type:jwt-bearer` and `assertion`.
It has no client id, no client secret and no `Authorization` header. Scopes go only in the `scope` claim.
The answer has no refresh token. When a token is due, the host signs a new assertion.
This type uses the same token row, token authority rules and connection health as the client credentials types.
`wamn connection write --google-key-file` fills this type from a Google service account key file.
The [execution contract](execution.md#connection-memory) describes the locked refresh path.

The host injects `Authorization: Bearer` into the API request.
For every authentication type, an API 401 or 403 causes the host to reload the connection fact and refresh the credential.
If the connection is active, the host sends the request once more with the current credential.
Concurrent rejections of the same cached credential share the reload.
For OAuth2, the host also refreshes a rejected token if the generation stays the same.
If that token refresh fails, the guest receives the first API response.
The host returns a second 401 or 403 to the guest.
A token failure before any API request returns `credential-unavailable` without the token endpoint's response body.
The guest receives no credential. The workflow queue owns other retries.

The transport refuses unspecified, loopback and link-local addresses, including mapped IPv4 addresses.
It pins the approved peer and compares the connected peer.
Its client identity includes the connection target and credential generation.
It does not follow redirects or retry a request automatically.
Requests share bounded client, socket, and concurrent-request capacity.

The transport bounds request and response bodies to eight MiB.
It bounds headers to 100 entries and 32 KiB.
Each HTTP request ends at the earlier of its 30-second limit and the invocation deadline.
OAuth token requests use the same deadline.
Generic integration exports also share that deadline, including time spent waiting for an integration instance.
Canceling an integration call retires its store and aborts its socket work.
After a successful export, the host retains the store only if its resource table is empty.
Otherwise, it drops the store and aborts its socket work before returning.
A queued caller starts a fresh store after it acquires the instance mutex.
Dropping the invocation cancels its HTTP requests and connection tasks.
Blob storage follows the [same invocation lifetime](#object-storage).
Requests share host and connection capacity limits.
The host preserves the distinction between refusal before dispatch and a lost response after dispatch.
An idempotency key alone creates no remote same-result guarantee.

Contract failures remain `unbound`, `incompatible`, `authority-denied`, `attestation-invalid`, `credential-unavailable`, `timeout`, or `transport`.
A lost response cannot become a successful result or an editable application refusal.
The [transport owner](../../crates/http/src/transport.rs) defines aggregate capacity and intake bounds.

ConnectionHttp confines requests through administrator-bound connections.
RFC1918 and cluster service addresses are allowed because the administrator bound the target.
The host denies IPv4 and IPv6 link-local addresses and the IPv6 cloud metadata address `fd00:ec2::254`.
The IPv4 link-local range includes cloud metadata at `169.254.169.254`.
The same rules apply to IPv4 addresses mapped into IPv6.

After DNS resolution, the host selects an allowed address and pins that exact peer before transport use.
A later request resolves again and refuses if no allowed address remains.
Redirect responses return to the guest without a second request, including redirects into denied ranges.
Raw-socket admission owns a separate, stricter address policy.

## Object storage

The current contract is `wasmcloud:blobstore@0.1.0`, implemented through `object_store`.
The environment owns endpoint, container, and prefix.
An S3 endpoint must be an HTTP or HTTPS origin.
The optional `region` parameter selects the S3 signing region and defaults to `us-east-1`.
The optional `addressing_style` parameter defaults to `path`, which puts the bucket in the request path.
For `virtual-hosted`, supply a DNS endpoint without the bucket name.
The client prefixes the endpoint host with the bucket name for requests and health probes.
The S3 client refuses special addresses, including loopback, link-local, and metadata addresses.
The host allows private addresses only for the exact origin that the platform supplies through `objectStore`.
The environment chart permits host egress to the CIDR and TCP port pairs in that setting.
The connection supplies its own S3 credential.
The client does not follow redirects.
The guest supplies a key relative to that prefix.
Path confinement refuses a `..` segment without refusing a harmless substring.
Key construction does not double a separator.

A write commits only after bounded intake establishes a complete body.
Guest writes and native file uploads accept at most 64 MiB.
Native uploads stream through multipart storage and cancel upload tasks on cancellation or deadline expiry.
Remote abort attempts share the original invocation deadline.
Guest effects and native file operations share their caller's absolute deadline.
Native HTTP file requests use the host's 30-second limit.
Storage clients cap requests and retries at that limit. The caller timeout enforces any earlier invocation deadline.
A storage handle retains its connection generation.
Each operation reads the connection status before calling storage. It refuses an inactive connection or a changed generation.
The blobstore plugin shares storage clients by connection and generation in a bounded cache.
Each project retains one plugin for guest access and file routes across resident releases.
The host limits each guest read range to the object size and refuses ranges above 64 MiB.
A partial stream, over-limit body, or cancellation cannot publish a partial object.
The contract's own error variants carry backend failures.

`copy-object` and `move-object` refuse because their bare object identities cannot preserve cross-binding confinement.
Container creation and deletion remain environment policy.
The current backend cannot supply the creation time required by `info`.
It refuses instead of inventing a timestamp.

The shared blob writer requires the caller's deterministic key.
Repeated delivery overwrites that same object and does not invent another key.
Its asynchronous import requires the asynchronous node export.
The [components page](components.md#shared-label-renderer) describes its composition with label rendering.

## Screen updates

The build derives `read_tables` from declared SQL and resolves nested views to their base tables.
It keeps physical table names, including history tables.
The build omits `read_tables` for queries with their own connection.
It also omits the field when a statement or any view it uses calls a function or operator outside `pg_catalog`.
For unqualified calls, a matching name outside `pg_catalog` is enough to exclude a statement.
Deploy matches each history table to its logged model across all packages, including bases.
This also covers queries with `changes`.
Deploy sets `read-models` only if capture covers every application table and at least one model.

After a commit, PostgreSQL change capture publishes a Data change event to JetStream.
The host matches the package and model in the event subject against each query's `read-models` in `wamn.app`.
A match means the result may have changed, even if the changed row falls outside the screen's filters.
For a Data change, the host sends only query references.
The browser reads those queries again on their normal routes, where the server applies joins and permissions.

An app can also declare a public `manifest.ScreenTopic` with one or more nonoverlapping patterns in `topics`.
The [topic handler rules](#topic-handlers) for names, wildcards and missing source packages apply.
The build rejects Data change topics. Only `label` and `description` are optional additions.
A screen topic has no handler role, component code, SQL, transaction, input, result or HTTP route of its own.
Deploy writes it to `screen-topics` in `wamn.app`.
Its permission has the operation's name and covers all matching messages from every source in the project.

The native route `GET /api/<app>/updates` serves queries and topics on one stream.
Applications cannot register routes under this prefix.
The encoded query string can contain up to 64 references in total and at most 8 KiB.

- Use `query=<reference>` for a public read and `topic=<reference>` for a screen topic.
- After a topic, repeat `device=<name>` or `app=<name>` to select any of those sources.
  The next `query` or `topic` ends that list. Without filters, all project sources match.
  A filter narrows delivery but grants no permission.
- An invalid name or a filter outside a topic's list gives HTTP 400.

The host checks sign-in as for native file requests and returns HTTP 403 if the caller lacks permission for any reference.
It repeats both checks every 30 seconds using the [sign-in cache](execution.md#auth-memory).
A revoked grant can still pass a check until its cached entry expires.

The stream uses server-sent events. `ready` and `changed` carry JSON arrays.

- `ready` lists the query references the host can follow once the stream is active.
  A topic-only stream starts with an empty array.
- `changed` lists the references of queries that read a changed model.
  The host reports each query at most once per second.
  It combines changes during that second and keeps the last change pending until it can report it.
- `message` carries an object with the screen topic `reference`, the exact `topic`, the text `body` and exactly one source field, `app` or `device`.
  The host sends each new message once per matching reference in stream order. It never replays messages.
  It logs and skips invalid subjects. If the body is not UTF-8, the host logs the sequence number
  and ends each stream whose topic and source filter match the message.
- A comment line starting with `:` keeps the connection active every 15 seconds.

Apps in each project share up to two temporary JetStream consumers per host pod.
The Data change consumer requests only headers for followed queries and counts against the stream's default limit of 2,000 consumers.
While any screen follows a topic, the topic consumer receives every topic message in the project.
It uses no subject filter because filtering would leave gaps in the stream sequence that the host checks for lost messages.
Both consumers use the workflow login without acknowledgements and work with retention set to `none` or a number of days.
If either consumer fails, only streams that use it end.
The first subscription creates the consumer and the host requests deletion after the last subscription ends.
JetStream expires the consumer after 30 seconds of inactivity if the pod dies.

The host pulls up to 2 MiB of topic messages per project at a time.
It encodes each message once per matching reference and shares the bytes across streams.
Each stream can queue 256 messages. One more message can wait for the connection.
The host ends the stream if a new message would exceed the queue limit or its 8 MiB limit.
Web closes an updates connection if a write or flush to the browser makes no progress for 30 seconds.
Each pod allows 32 MiB of encoded messages to wait across all streams.
If the new message does not fit, the host ends the streams waiting for it.

A change can trigger more than one notification.
If the host cannot deliver a pending notification, it ends the affected stream.
This includes a slow reader, a failed consumer, a gap in delivery or a lost NATS connection.
A failed sign-in or permission check and removal of the app binding also end the stream.
A host stop ends streams immediately without waiting for browsers.
On every `ready`, the [browser runtime](../operations/screen-updates.md) reads all registered queries again to catch changes during a disconnect.

## Events

PostgreSQL change capture publishes the [event contract](../../crates/event/src/lib.rs).
`wamn-event` decodes records and verifies the source identity of CDC records.
An update on a table with `REPLICA IDENTITY FULL` looks like this.

```json
{
  "type": "cdc", "op": "update", "package_id": "shop", "entity": "order", "table": "orders",
  "key": {"id": "7"},
  "old": {"id": "7", "status": "open"},
  "new": {"id": "7", "status": "paid"},
  "identity": {"system_id": 42, "timeline": 1, "commit_lsn": 8192, "row_ordinal": 0},
  "txid": 17, "commit_ts": "2026-07-18T12:00:00Z",
  "actor": "00000000-0000-4000-8000-000000000001", "app": "store", "depth": 0
}
```

`key` contains only the primary key columns. Inserts use the new key. Updates and deletes use the previous key, even when the update changes it.
The reader stops and names the table if it cannot obtain the key.
Inserts and updates include `new`. Only updates and deletes on [FULL tables](../application-schema-changes.md#capture-previous-values) include `old`.
`actor` identifies the transaction user. `app` names the application that made the write.
[Direct SQL](../operations/queued-automation.md#write-through-sql) has a user and no app. Package migrations use `wamn:apply-package`.
A superuser can disable the [trigger](data-access.md#event-capture), so the format allows an absent actor.
Writes outside an event chain have [depth](execution.md#workflows) zero.

`"__wamn_nope"` means the reader did not send the value. PostgreSQL may omit an unchanged large value, or the reader may trim the event to fit the broker limit.
The marker says nothing about whether the value changed. SQL NULL appears as `null`. Real text equal to the marker looks identical.
A handler that needs the value reads the current row by its primary key.

The reader protects only primary key columns. It considers values from both images together, largest encoded value first.
It replaces a value only if the marker saves space. It logs the subject, message ID, table, replaced columns and original size.
If the event still exceeds the limit, the reader stops the session without confirming the commit and retries from the last confirmed position.

The message headers `traceparent` and `tracestate` carry the trace of the write. The reader takes them from the [transaction message](data-access.md#the-write-log).
It leaves out a missing or invalid value. Without a valid `traceparent` it sends no trace header.
The headers count toward the broker limit. The reader never replaces a row value to make room for them. If they do not fit, it leaves out `tracestate` first, then `traceparent`.

The stream provides at-least-once delivery within its retention limits. It does not guarantee order.
Handlers must tolerate duplicates of any age. Use the full event position to identify a repeated change.
The `identity` object contains the PostgreSQL system ID, timeline, commit position and zero-based row number.
`txid` identifies the transaction and `commit_ts` gives its commit time.
If a handler needs order, use the position. A later event can arrive before an earlier one.

Workflow admission rejects invalid envelopes.
Subjects use `evt.<org>.<env>.<project>.<package>.<model>.<op>`.
Each project has two streams: `EVT_` for Data change events and `TOPIC_` for [topic messages](#publish-a-topic-message).
Length-prefixed stream names distinguish the full org, environment, and project coordinates.
Each project sets [event retention](../operations/deployment.md#event-retention) independently for each stream.
The default, `none`, uses interest retention. NATS acknowledges a publish without storing the message if no consumer matches.
Otherwise NATS keeps the message until all interested consumers finish, subject to a seven-day limit.
A durable handler consumer keeps its interest while the host is stopped. NATS removes it after seven days of inactivity.
A duration such as `7d` uses limits retention. Messages can remain for that duration even after delivery.
Both policies limit each stream to 256 MiB. NATS discards the oldest messages first, including pending messages.
NATS checks duplicate message IDs for 120 seconds, even for messages it never stored.
After a restart it cannot rebuild that check for messages it never stored.
PostgreSQL record history supplies the audit trail.

The platform runs three NATS members in operator mode. Each member runs JetStream, and each project stream uses three replicas.
Consumers inherit the three replicas from their stream.
TLS protects standard client connections and traffic between members. NATS user JWTs authenticate clients.
Identity signs internal logins for `STANDARD` connections only.
At the next environment apply, the worker asks identity to sign the stored keys again.
The worker saves each new login in its Secret and keeps the key.

Device logins allow only `WEBSOCKET` connections at `wss://wamn-nats.<platform domain>:443`.
Traefik on kind or the Google load balancer on GCP terminates TLS.
The network policy allows only that provider's proxy and its health checks to reach the NATS WebSocket listener on port 8080.
Traffic from the proxy to this listener uses no TLS. Standard clients still use port 4222.
NATS sends clients no list of member addresses.
Ordinary clients reconnect through the NATS Service.
[NATS cluster timings and known failure](../operations/deployment.md#nats-cluster-timings-and-known-failure)

The environment worker looks up both project streams through the NATS Service.
For an existing stream, the worker disables atomic publishing in place.
The worker updates retention and maximum age in place. Pending messages remain subject to the new limits.
Switching to interest can remove stored messages. Switching back cannot recover them.
NATS 2.15.4 refuses to disable per-message expiry once enabled, so the worker leaves that setting unchanged.
The reader sends no expiry header. The stream enforces the age and byte limits.
The worker preserves all other fields and compares the proposed configuration and the NATS response with the stream declaration.
If a required field differs, provisioning fails. The worker never recreates an existing stream.
If NATS reports that a stream is missing or that JetStream is not enabled for the account, the worker connects directly to each member.
It uses its stream administrator credentials for these connections.
Each connection loads the environment account and enables JetStream on that member.
The worker keeps those connections open until it gets the stream request result.

If a member refuses the login, the worker waits about one second and tries that member once more, inside the same deadline.
If the member refuses the login again, provisioning stops and names that member in the error.
If a member is down, provisioning stops at once and names that member in the error.
A rerun can finish after the member accepts connections.

Identity uses the operator root key to sign the operator JWT and every account JWT.
Each account key signs its own user JWTs. NATS stores account JWTs in its full resolver.
The `purpose` field of a `POST /nats/users` request selects the NATS permissions for the user.
The system database stores the operator root key. The `identity.nats_key.key_type` column records these key types.
`operator-root` is the operator root key. `system-account`, `platform-account`, and `env` are account keys.
`runtime-operator` is the runtime operator's user key.
Identity encrypts each seed with the JSON context `["nats-key", issuer, key type, org, env]`.
An absent org or env uses JSON null.
The `PLATFORM` account contains a user for the runtime operator and a separate scheduler user for each host pod.
The scheduler user subscribes to `runtime.host.<pod-name>.>` and publishes its ready marker and heartbeat.
It can publish and subscribe under its own key-based inbox prefix. It publishes operator replies to `_INBOX_wasmcloud-operator.>`.
Each environment has one account for project events, the host group's data user and [edge devices](edge.md#platform-connection).
Devices and internal clients share the environment connection limit.
Each host pod uses one additional connection for all its device calls.
The host data login can publish only to `edge.<org>.<env>.>` and subscribe only under its own inbox prefix.
The next environment apply refreshes this login in the shared Secret with the same key.
The [host](../../services/host/src/host.rs) reads the file at startup. Restart any host pods still using the previous login.
The [pod template](../../deploy/charts/env/templates/host.yaml) checks the host settings for changes. Updating the Secret alone does not restart pods.
The system database stores the environment's limits. The defaults are 64 connections, 2,000 consumers per stream, and 10,000 subscriptions per connection.
The account and server both default to a 1 MiB message limit. The account allows unlimited total data.
Each project adds capacity for two streams and 512 MiB of file storage per member. Identity multiplies the disk limit in the account JWT by the NATS member count.
JetStream memory storage is zero for environment accounts.
Identity reserves file storage across environments against the capacity of one member in a short SQL transaction.
Identity reads usage from every NATS member before lowering account limits.
Identity publishes the signed account revision after commit and keeps the previous reservation until every NATS member acknowledges a decrease.
The account contains all the environment's project streams. Accounts exchange no imports or exports.

The environment boundary chart owns the shared host Secrets and one CDC Secret for the environment.
The worker writes each project's credential to `<project>.creds` before it starts the reader. Each reader mounts its project's key as `user.creds`.
During environment apply, the worker stores the latest signed CDC JWT with the existing key before it applies the project chart.
### Change capture permissions

The reader can publish to `evt.<org>.<env>.<project>.*.*.*` and receive replies under its own `_INBOX_<key>.>` prefix.
It cannot read stream information or stored events. It has no Kubernetes API permissions.
Recovery users cannot publish or subscribe to any NATS subject.

The reader sends each event with only its `Nats-Msg-Id` header. It keeps up to 256 events in flight.
JetStream remembers message IDs for 120 seconds. A restart can repeat an event after that time.
The reader retries an unacknowledged event with the same ID, even when the stream is full.
It waits up to 60 seconds per attempt. The retry delay doubles from 500 milliseconds to a maximum of 30 seconds.
If the oldest publish blocks progress for five minutes, the reader closes the session.
It stays live but unready until it reopens replication from the confirmed position.
If the reader cannot process a row, it reports the failure once and retries every ten seconds.
It stays unready until it can confirm a commit.
The reader confirms a commit to PostgreSQL only after JetStream acknowledges all its events and all earlier events.
It continues to read while PostgreSQL processes feedback.
A replacement resumes at the position that PostgreSQL confirmed. It needs no records from the prior reader.
Each project has one reader, because PostgreSQL allows one active connection for each replication slot.
If the node of the reader is lost, Kubernetes removes the reader 30 seconds after it marks the node as lost, and then starts a replacement.
While the old connection holds the slot, PostgreSQL refuses the replacement, which tries again every ten seconds.
PostgreSQL ends a connection that sends no reply after `wal_sender_timeout`. CloudNativePG sets it to 5 seconds.
If PostgreSQL loses that position, the reader stays live but unready until [recovery](../operations/backup-and-recovery.md#recover-a-lost-cdc-slot).

Only control can ask identity to sign or revoke a device login.
Identity records the public keys of shared host users, project users and devices in `identity.nats_user`.
Each device name in a project and environment has at most one active key.
Identity revokes the previous key and records the new key in one transaction.
It publishes the account claim before it answers control.
Plain project deletion keeps the registered reader key. Data deletion revokes it.
Both operations revoke the other project user keys. Each Secret keeps its revoked credential until the next apply replaces it.
The account key and shared host credentials stay when the last project deactivates.

Environment deactivation revokes all recorded user keys for that environment.
In an inactive environment of an active org, identity issues only the worker Job's short-lived `StreamAdmin` credential for data deletion.
Activation sets the account limits from the current project count, including retained streams.
An issued `StreamAdmin` credential remains valid until its Job deadline.
Identity publishes project and environment revocations in the retained account JWT. The environment keeps its namespace and streams.
If the NATS file store lacks space for an increase, identity publishes pending revocations with the current limits. Identity retries the increase on the next refresh.
On reactivation, the worker replaces revoked host and reader credentials before it starts the pods.

The host group mounts shared data credentials and separate credentials for the `workflow` binding and the native workflow client.
The NATS plugin sets `workloadConfig: deny`.
The `workflow` binding limits access to the two streams of the application's project and their subjects.
Only the native workflow login and [device logins](edge.md#platform-connection) can publish to subjects under `topic.<org>.<env>.>`. NATS refuses a publish from the `workflow` login to these subjects.
The NATS HTTP monitor binds to loopback.

### Publish a topic message

A topic message is text that application code sends to the handlers of a project.
Use Data change when a message must not be lost. The host can [lose a topic message](#what-can-be-lost).
An edge device publishes with the same call. This section describes the host, and [topic messages of a device](edge.md#topic-messages) gives the differences.

```wit
publish: async func(topic: string, body: string) -> result<_, publish-error>;

variant publish-error {
    invalid-topic(string),
    too-large,
    read-operation,
    unavailable,
}
```

`topic` is the full name `<package>.<topic>` without wildcards. It has at most 200 characters.
`<topic>` has one or more parts separated by dots. A part uses letters, digits, `_` and `-`. The first part cannot be `wamn`.
No package declares the topics that it publishes, so a new topic needs no deploy.

A component can publish under its own package name and under the name of each base package that its manifest pins.
The host cannot tell the members of a composed component apart. All code in the component can use each of these names.

The host builds the subject `topic.<org>.<env>.<project>.<app>.<package>.<topic>`. The app is the one that runs the operation.
A message from an edge device has the [device part](naming.md#environment-names) in the place of the app.
The host also sets these headers:

- `Nats-Msg-Id` is a new UUIDv7.
- `wamn-depth` is the [depth](execution.md#workflows) of the publishing operation.
- `traceparent` and `tracestate` carry the trace of the call.

The host does not interpret the body. The publisher chooses the format.

| Error | Cause |
| --- | --- |
| `invalid-topic` | The name breaks a rule, or the component cannot use the package name. The text gives the rule. |
| `too-large` | The body has more than 1,000,000 bytes, or the messages of one transaction have more than 4 MiB. The host also returns this error when the headers and body exceed the NATS message limit. |
| `read-operation` | The caller entered through a read operation, which cannot publish. |
| `unavailable` | The host holds too many messages, a send without a transaction failed, or the transaction already ended. |

The 4 MiB limit counts the subject, headers and body of each message. A batch write has one transaction for each item.
Each host holds at most 64 MiB of messages, from the call until it sends or drops them. Above that limit, `publish` returns `unavailable`.

### When the host sends

In an operation with a transaction, `publish` keeps the message with the transaction and returns without a call to NATS.
The host sends the message after the commit succeeds. After a rollback, it drops the message.
This applies to commands, workflow nodes and handlers. The send continues if the request ends or the caller cancels it after the commit.
Success means that the host holds the message. A later failure appears only in the host log.
A repeated request with a completed [write-log claim](data-access.md#the-write-log) returns the stored result and publishes nothing.

The host waits at most five seconds for each JetStream acknowledgement and retries with the same message ID. The delay starts at 500 milliseconds and doubles to at most five seconds.
If each attempt fails at once, the host makes attempts at 0, 0.5, 1.5, 3.5, 7.5, 12.5, 17.5, 22.5 and 27.5 seconds after the commit.
JetStream remembers message IDs for 120 seconds, so these retries store one copy.
The host drops the message 30 seconds after the commit. It then logs one `topic message lost` error with the app, topic, message ID and cause.

In an operation without a transaction, `publish` sends once and waits for the acknowledgement.
It waits at most five seconds and never past the operation deadline. A failure returns `unavailable`.
NATS can store a message although `publish` returned `unavailable`. A new call uses a new message ID and can store a second copy.
If a command sent the message, got no answer and then returns an error, the host keeps the claim and answers `outcome-unknown`. A repeat with the same key does not publish again. See [unknown outcomes](execution.md#unknown-outcome).
After a failure before the send or a refusal from JetStream, the host releases the claim, and a repeat can publish.
Background work that publishes after the host ended the operation's transaction also gets `unavailable`.

The host does not promise an order. Parallel sends and retries can change it.

### What can be lost

A topic message is lost in these cases:

- The host stops after the commit and before the send. At shutdown, the host sends the remaining messages within its [drain budget](execution.md#process-lifecycle). A host that fails leaves no log of the messages that it held.
- Each attempt to send fails. When attempts fail at once, the host makes the last one 27.5 seconds after the commit and drops the message at 30 seconds. A NATS outage of about 28 seconds or more can therefore lose a message. A shorter one can lose a message if an attempt hangs. If one commit has more than 384 messages and each attempt waits its full 5 seconds, a message can get no attempt, and the log cause is `no attempt before the retry limit`.
- The result of the commit is unknown, for example after a lost PostgreSQL connection or a request that ends during the commit. The host does not send, even if PostgreSQL completed the commit. It logs one error with the message IDs: `topic messages not sent because the commit outcome is unknown`.
- The Topic stream is full or the message reaches its age limit. The oldest messages go first.
- The handler's consumer did not exist when the publisher sent the message.
- Delivery to the handler ends after a permanent refusal or at the [delivery limit](#data-change-delivery).

The last three cases also apply to a Data change event and to a message from an edge device. The first three do not apply to a Data change event, because the reader publishes committed changes from the PostgreSQL log and retries until JetStream acknowledges them.

### Data change handlers

This section covers Data change topics and the rules for handlers of both types. [Topic handlers](#topic-handlers) lists what differs for topic messages.

Declare a private `event_handler` in `custom_operations` in `wamn.k`.
Give it an active role and at least one topic. For example, this handler observes inserts.

```kcl
"events.observe" = manifest.EventHandler("events.observe") {
    topics = ["platform_fixture.wamn.cdc.counter.insert"]
    role = "admin"
}
```

Write `<package>.wamn.cdc.<model>.<op>`. Use `insert`, `update`, `delete` or `*` for the operation.
Name the source package and model exactly.
One handler can list topics of both types. Topics within one handler must not overlap, wildcards included. Different handlers can listen to the same topic.
The handler has no public route, workflow call, custom input, result value or declared errors.
Handlers default to `transaction = "explicit_per_input"`, like commands. They declare neither `automatic_retry` nor `idempotent_by`.
An overlay that only calls a base needs no model of its own. Without a base, a handler needs a model unless it sets `transaction = None`.

```wit
interface observe {
    use wamn:event/event@0.2.0.{event-input};
    use wamn:node/types@0.2.0.{node-error};
    run: async func(input: event-input) -> result<_, node-error>;
}
```

The type `event-input` has its own package, [`wamn:event`](../../wit/wamn-event/package.wit). Each change of the type changes the package version.
Deploy refuses a package if the component of a handler does not import the current `wamn:event` version. Build and publish that package again.

`message-id` is the broker message ID. Optional `app` identifies the writing application. `device` is empty for a Data change event.
`subject` is the full broker subject. `body` is the whole event as JSON text, without a CloudEvents wrapper.
`topic` is the exact topic without wildcards, for example `platform_fixture.wamn.cdc.counter.insert`. Use it to tell the messages of one handler apart.
A Rust handler can return success without SQL.

```rust
impl observe::Guest for crate::Component {
    async fn run(_input: EventInput) -> Result<(), NodeError> {
        Ok(())
    }
}
```

See [how to add a handler](../operations/building.md#add-a-data-change-handler) for the component files.
The host checks the subject and `Nats-Msg-Id` against the declaration and event.
The handler runs as the workflow user with its declared role in the app that pulled the message.
The host limits the call to 30 seconds. The handler runs at the incoming depth plus one.
Its writes carry that depth. Depth 15 runs at 16. An event at depth 16 ends delivery immediately.
The handler continues the trace that the message headers carry. If the trace headers are missing, repeated or invalid, it still runs, without that trace. A workflow run does not use these headers.

By default, the host claims the unversioned operation and message ID in `platform.write_log`, runs the handler and commits in one transaction.
A base command uses that same transaction. The host sends queued topic messages only after commit.
The service acknowledges after commit. A completed claim lets it acknowledge a repeat without running the handler again.
With `transaction = None`, the host skips the claim and transaction. Make outside calls safe to repeat.
Such a handler can publish a message twice. A repeated delivery runs it again, and each publish gets a new message ID, so JetStream stores both copies. For example, NATS can store a message without an acknowledgement, and the handler then returns an error.
Keep SQL and outside calls separate. As for commands, the host does not enforce this practice.

### Topic handlers

Write `<package>.<topic>` in `topics`. This handler receives each message that has one part after `notice`.

```kcl
"events.receive" = manifest.EventHandler("events.receive") {
    topics = ["platform_fixture.notice.*"]
    role = "admin"
}
```

Wildcards are valid only in `<topic>`. `*` is one part. `>` is the rest of the name and is valid only at the end.
`platform_fixture.>` selects every topic message of the package. It never includes a Data change event, because those use another stream.
Deploy cannot tell whether a component publishes the topic. If the source package is missing, deploy prints a warning and continues. The warning says that the source can also be an edge device.

`event-input` has the same fields for a topic message:

- `app` is the publishing app and `device` is the publishing edge device, both from the subject. Exactly one of them is set.
- `topic` is the exact name `<package>.<topic>`.
- `body` is the text that the publisher sent.

The host needs exactly one `Nats-Msg-Id` header and one valid `wamn-depth` header.
Delivery ends immediately if one of these headers is missing, repeated or invalid, or if the depth is 16 or more. It also ends for a wrong subject or a body that is not UTF-8.
The handler runs at `wamn-depth` plus one and continues the trace of the publish call.

If two apps run the same package, either app can run the handler for a message of the other app.
The app that pulls the message supplies the code and the connections. Its name goes on the rows and topic messages that the handler writes.
Read the publishing app or device from `event-input`.

### Data change delivery

This policy covers handlers of both types.
Each project has one durable pull consumer per handler package, local handler name and topic.
Its name is `handler_` followed by the SHA-256 digest in hexadecimal of those three values, with lengths for the first two.
Apps that run the same package share the consumer. Different versions of the package compete for the same messages when the handler and topic are the same.
When the workflow service requests its list, the host creates missing consumers. A new consumer starts with new messages.
Messages before the first creation of the consumer are not delivered. JetStream removes a consumer after seven days of inactivity.
Delivery is at least once within retention and retry limits. There is no order guarantee.

The workflow service pulls messages and extends the acknowledgement wait during execution.
On a handler error or unknown commit it requests delivery again after 500 ms. Each delay doubles up to 60 seconds.
JetStream has no delivery count limit. The host uses the broker delivery count and ends delivery after 32 failed deliveries.
A long database outage can exhaust all 32. A permanent refusal ends delivery immediately.
The host logs one error at the end with the handler or workflow, subject and message ID, without the body.
The same policy applies to [Data change workflow admission](execution.md#workflows).

## Org password login

`POST /password/session` accepts an org audience in `aud` and performs one password check.
An active user with an active membership in that org receives one RFC 9068 access token.
Identity reads no application roles and opens no project database connection for login or renewal.
Identity returns tokens in JSON. The web proxy owns the browser cookies.
For unsafe requests with a session cookie, the proxy checks `Sec-Fetch-Site` or, if that header is absent, compares `Origin` with `Host`.
The [execution page](execution.md#caller-authentication) owns the token profile and renewal bounds.

## PAT issuance

Control issues personal access tokens, or PATs, for active service principals in one project environment.
Use `pat.issue` with `project`, `env`, `principal_id`, `label`, and `lifetime_seconds`.
A trimmed label contains 1 through 200 bytes. The lifetime is one second through 365 days.
Control refuses the service user of an edge device. If the device is not revoked, use `edge_device.create` to renew its login.

The response contains `token`, `token_prefix`, `principal_id`, `created_at`, and `expires_at`.
Times use UTC RFC 3339. Control sets `Cache-Control: no-store`.
The response carries the raw token once. The project database stores its hash.

Use `pat.list` with `project`, `env`, and `principal_id` to read token metadata.
Use `pat.revoke` with `project`, `env`, and `token_prefix` to revoke one token.

## Registry credentials

The environment chart sets `DOCKER_CONFIG` to `/etc/wamn/registry` on the host.
If `registryTokenMetadata` is `true`, the chart mounts the `wamn-registry-helper` ConfigMap there.
If it is `false`, the chart mounts the `wamn-registry-pull` Secret and exposes its `.dockerconfigjson` key as `config.json`.

The ConfigMap sets the registry's `credHelpers` value to `wamn` in `config.json`.
For that registry, wash-runtime calls `docker-credential-wamn get`.
The helper reads an access token from the GKE metadata server and returns it as the password for `oauth2accesstoken`.
The ConfigMap contains no credentials. [Credential helper source](../../crates/oci/src/bin/docker-credential-wamn.rs)

The CLI gets [org registry access](../operations/building.md#org-registry-access) from control.
The registry credential module owns the file and metadata readers. [Source](../../crates/oci/src/package_artifact/registry_credentials.rs)
The artifact crate also owns the shared registry client configuration, trust roots and release artifact transfer.
Platform endpoint calls share its Hyper client. They use explicit trust, bounded bodies and request deadlines, without proxies or redirects.
The upstream transports inside `oci-client` and `object_store` stay with those libraries.

Client certificate loading and OCI transfer retain their WAMN artifact contracts.
The [native alignment page](native-alignment.md) names the conditions for replacing those native adapters.
