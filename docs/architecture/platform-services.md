# Platform services

A host service implements an interface through which a component accesses platform resources.
A binding connects a declared requirement to an authorized environment resource.
The guest names its requirement and logical input. The host owns endpoints, credentials, and deployment target.

## Import admission

The code-owned [platform import registry](../../crates/component-policy/src/lib.rs) defines the closed project import set.
It admits package and version pairs.
A `wamn:*`, `wasmcloud:*` or `wasi:logging` row names an exact version.
A `wasi:io`, `wasi:clocks` or `wasi:random` row names the family `0.2`.
The family admits every `0.2.N` patch.
The host checks whether it implements the imported functions when it loads the component.
An absent pair refuses, without other version ranges, normalization, or namespace guesses.
An application component can import `wamn:postgres/statements@0.4.0` with the Postgres grant.
Each query uses the operation transaction.
The platform's own native workloads use their separate publication authority.

| Package | Version | Security class |
| --- | --- | --- |
| `wamn:node` | `0.2.0` | Ambient |
| `wamn:postgres` | `0.1.0` | Effect |
| `wamn:postgres` | `0.4.0` | Effect |
| `wamn:connection` | `0.1.0` | Effect |
| `wasmcloud:blobstore` | `0.1.0` | Effect |
| `wasi:logging` | `0.1.0-draft` | Ambient |
| `wasi:io` | family `0.2` | Ambient |
| `wasi:clocks` | family `0.2` | Ambient |
| `wasi:random` | family `0.2` | Ambient |

Ambient interfaces support execution without a declared external effect.
Effect interfaces require the admitted effect and binding facts.
Both admission and component modeling classify platform packages from this same declaration.
They classify the package independently of version, then enforce the admitted version or family.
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
Native file handlers and file collection use the same trusted deployment context.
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
The system database holds a separate [public integration catalogue](../../deploy/sql/system-schema.sql) shared by all organizations.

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
It reads the project's Kubernetes Secret by name on a cache miss.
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

## Outbound HTTP

The public contract is [`wamn:connection/http@0.1.0`](../../wit/wamn-connection/package.wit).
A request names a requirement, method, relative path and query, headers, optional body, and optional idempotency key.
The guest does not supply an endpoint or credential.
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
Absolute next links return a terminal error, because the guest does not see the binding's origin (`wamn-62h0t`).
A 429 returns `rate-limited` with numeric `Retry-After` seconds converted to milliseconds.
HTTP 408 and 5xx responses return `retryable`. Other 4xx responses return `terminal`.
The [REST connector](../../apps/rest_connector/README.md) carries the schedule due time and maps items with JSONata.
It calls the registered command of the separate consumer application, then advances its checkpoint after success.

The integration selects its authentication scheme with `auth_type`.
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
Canceling an integration call retires its store and aborts its socket work before the connection lease ends.
After a successful export, the host retains the store only if its resource table is empty.
Otherwise, it drops the store and aborts its socket work before returning.
A queued caller starts a fresh store after it acquires the instance mutex.
Dropping the invocation cancels its HTTP requests and connection tasks.
Blob storage follows the [same invocation lifetime](#object-storage).
HTTP clients pool connections within one invocation. Requests still share host and connection capacity limits.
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
An S3 endpoint must be an HTTP or HTTPS origin. The host filters private and special addresses for that endpoint.
The guest supplies a key relative to that prefix.
Path confinement refuses a `..` segment without refusing a harmless substring.
Key construction does not double a separator.

A write commits only after bounded intake establishes a complete body.
Guest writes and native file uploads accept at most 64 MiB.
Native uploads stream through multipart storage and cancel upload tasks on cancellation or deadline expiry.
Remote abort attempts share the original invocation deadline. Bucket lifecycle cleanup removes remaining incomplete uploads.
Guest effects and native file operations share their caller's absolute deadline.
Native HTTP file requests use the host's 30-second limit.
Storage clients cap requests and retries at that limit. The caller timeout enforces any earlier invocation deadline.
The collector lists live and staged objects beneath the environment's file prefix.
Collection has no invocation deadline. Client request and retry limits bound each maintenance request.
Its storage API promotes staging with a metadata row and removes staging without a row after 90 seconds.
The host must supply the catalog lookup before it calls that API.
Bucket creation installs a [one-day rule for incomplete multipart uploads](../operations/gcp.md#2-project-resources).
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

## Events

PostgreSQL change capture publishes the [event contract](../../crates/event/src/lib.rs).
`wamn-event` decodes records and verifies the source identity of CDC records.
CDC records carry `"type": "cdc"` and use underscore field names.
The `old` and `new` objects hold the row values before and after the change. The record omits any absent image.
The `unavailable` list names each omitted value by `image` (`old` or `new`) and `column`. The record omits an empty list.
PostgreSQL can omit unchanged TOAST values, which are large values stored outside the row. SQL NULL appears as `null`.

When an event exceeds the NATS limit of 1 MiB, the reader removes the largest encoded values from `old`, then from `new`.
It keeps primary keys, replica identity columns, generated identity columns, and `project_id`.
The reader logs the event subject, message ID, table, removed columns, and original body size.
If the remaining event still exceeds the limit, the reader reports it and stops without advancing the slot.
If a handler needs an unavailable value, it reads the current row.

Workflow admission rejects invalid envelopes. Capture recovery skips them.
Subjects use `evt.<org>.<env>.<project>.<entity>.<op>`.
Each project has its own source stream. Length-prefixed stream names distinguish the full org, environment, and project coordinates.
The stream keeps messages for up to seven days and holds up to 256 MiB. It discards the oldest messages first.

The platform runs one NATS server in operator mode. TLS protects the connection, and NATS user JWTs authenticate clients.
Identity signs account and user JWTs. NATS stores account JWTs in its full resolver.
The `purpose` field of a `POST /nats/users` request selects the NATS permissions for the user.
The system database records the signing key type in `identity.nats_key.key_type`.
Identity encrypts each seed with the JSON context `["nats-key", issuer, key type, org, env]`.
An absent org or env uses JSON null.
The `PLATFORM` account contains a user for the runtime operator and a separate scheduler user for each host pod.
The scheduler user subscribes to `runtime.host.<pod-name>.>` and publishes its ready marker and heartbeat.
It can publish and subscribe under its own key-based inbox prefix. It publishes operator replies to `_INBOX_wasmcloud-operator.>`.
Each environment has its own account for project events and for the host group's data user.
The system database stores the environment's limits. The defaults are 64 connections, 2,000 consumers per stream, and 10,000 subscriptions per connection.
The account and server both default to a 1 MiB message limit. The account allows unlimited total data.
Each project adds capacity for two streams and 512 MiB of file storage to the account. JetStream memory storage is zero for environment accounts.
Identity reserves file storage across environments in a short SQL transaction.
Identity publishes the signed account revision after commit and keeps the previous reservation until the resolver acknowledges a decrease.
The account contains all the environment's project streams. Accounts exchange no imports or exports.

The environment boundary chart owns the shared host Secrets and one CDC Secret for the environment.
The worker writes each project's credential to `<project>.creds` before it starts the reader. Each reader mounts its project's key as `user.creds`.
A CDC credential can publish to its own project's event subjects.
Stream administration and recovery Jobs keep their keys and credentials in memory.
Identity limits each Job JWT to the verified Job deadline.
A recovery JWT grants stream information and message reads for the Job's project.
Each JWT authorizes its own reply inbox.

Identity records the public keys of shared host users and project users in `identity.nats_user`.
Project deactivation revokes its project user keys. The Secret keeps the revoked credential until the next apply for that project replaces it.
The account key and shared host credentials stay when the last project deactivates.

Environment deactivation revokes all recorded user keys for that environment and blocks new credentials.
An issued `StreamAdmin` credential remains valid until its Job deadline.
Identity publishes project and environment revocations in the retained account JWT. The environment keeps its namespace and streams.
After reactivation, apply the environment again to replace revoked credentials.

The host group mounts shared data credentials and separate credentials for the `workflow` binding and the native workflow client.
The NATS plugin sets `workloadConfig: deny`.
The `workflow` binding limits access to the application's project stream and subjects.
The NATS HTTP monitor binds to loopback.

The workflow service acknowledges admitted data change messages and ends delivery on permanent refusals.

## Org password login

`POST /password/session` accepts an org audience in `aud` and performs one password check.
An active user with an active membership in that org receives one RFC 9068 access token.
Identity reads no application roles and opens no project database connection for login or renewal.
Session target declarations and the environment discovery route are removed.
Identity returns tokens in JSON. The web proxy owns the browser cookies.
For unsafe requests with a session cookie, the proxy checks `Sec-Fetch-Site` or, if that header is absent, compares `Origin` with `Host`.
The [execution page](execution.md#caller-authentication) owns the token profile and renewal bounds.

## PAT issuance

Control issues personal access tokens, or PATs, for active service principals in one project environment.
Use `pat.issue` with `project`, `env`, `principal_id`, `label`, and `lifetime_seconds`.
A trimmed label contains 1 through 200 bytes. The lifetime is one second through 365 days.

The response contains `token`, `token_prefix`, `principal_id`, `created_at`, and `expires_at`.
Times use UTC RFC 3339. Control sets `Cache-Control: no-store`.
The response carries the raw token once. The project database stores its hash.

Use `pat.list` with `project`, `env`, and `principal_id` to read token metadata.
Use `pat.revoke` with `project`, `env`, and `token_prefix` to revoke one token.

## Registry credentials

A release-backed host takes exactly one registry credential: `--registry-auth-file` or `--registry-token-metadata`.
With `--registry-auth-file`, server pulls read one explicitly configured projected credential file.
For pulls and pushes, the file must have an exact registry authority entry.
An explicit empty entry, `{"auths":{"<registry>":{}}}`, allows anonymous access.
An authenticated entry must contain a plaintext username and password.
A missing or partial entry causes the reader to refuse the request.
It does not consult `DOCKER_CONFIG`, invoke helpers, normalize Docker Hub names, or accept identity tokens and base64-only entries.
With `--registry-token-metadata`, the host reads no credential file.
Each pull gets its credential from the shared pod metadata service and sends it as the password of `oauth2accesstoken`.
Registry, GCS and KMS share that service's token and account email.
The service serializes token refreshes and stops reusing a token thirty seconds before expiry.
Each pull builds a new upstream registry client because that client remembers its first credential.
The registry credential module owns the file and metadata readers. [Source](../../crates/oci/src/package_artifact/registry_credentials.rs)
The artifact crate also owns the shared registry client configuration, trust roots and release artifact transfer.
Platform endpoint calls share its Hyper client. They use explicit trust, bounded bodies and request deadlines, without proxies or redirects.
The upstream transports inside `oci-client` and `object_store` stay with those libraries.

The host image also carries [`docker-credential-wamn`](../../crates/oci/src/bin/docker-credential-wamn.rs), a Docker credential helper for wash-runtime's own pulls.
It answers `get` with the same token function, and supports no other command.
A `config.json` that names it under `credHelpers` holds no credential.

Client certificate loading and OCI transfer retain their WAMN artifact contracts.
The [native alignment page](native-alignment.md) names the conditions for replacing those native adapters.

- The kind clusters keep the projected docker configuration file for their in-cluster registry. Only the GKE host changes.

- `wamn publish` and source-based `wamn deploy` read `WAMN_REGISTRY_AUTH_FILE`. Operators run these commands outside the cluster.

- A host that is set up for the metadata server and cannot get a token refuses the pull with a named outcome. It never falls back to an anonymous pull.

The host gets its registry token from the GKE metadata server: `GET http://metadata.google.internal/computeMetadata/v1/instance/service-accounts/default/token` with `Metadata-Flavor: Google`. The token is the `access_token` field. The registry credential is `oauth2accesstoken` and that token, the form Artifact Registry accepts and the CronJob writes today. The shared metadata service supplies the token. It never writes tokens to a file or a log.

A ConfigMap mounted at `DOCKER_CONFIG` holds `{"credHelpers":{"us-central1-docker.pkg.dev":"wamn"}}`. The ConfigMap holds no credential. wash-runtime runs the helper at each pull.

- The host's existing Google service account, `wamn-blob`, gets `roles/artifactregistry.reader` on repository `wamn`. A pod has one Workload Identity binding, and the host needs both roles. The name `wamn-blob` now understates the account. Renaming it is not this finding.

- `wamn-edge`. It pulls nothing from a registry.
